//! Installed browser interface. Only Tailscale Serve and local clients can
//! reach this loopback listener; commands share the native desktop and worker.
use include_dir::{include_dir, Dir};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tauri::AppHandle;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

static UI: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../dist");
const PORT: u16 = 1422;
const BODY_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Default)]
struct Library {
    root: PathBuf,
    paths: HashSet<String>,
}

pub fn start(app: AppHandle) -> anyhow::Result<()> {
    let server = Arc::new(Server::http(("127.0.0.1", PORT)).map_err(|e| anyhow::anyhow!("{e}"))?);
    let library = Arc::new(Mutex::new(Library::default()));
    // Bound concurrency while allowing video streams and settings requests together.
    for _ in 0..16 {
        let server = server.clone();
        let app = app.clone();
        let library = library.clone();
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                serve(request, &app, &library);
            }
        });
    }
    Ok(())
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn authorized(
    host: &str,
    origin: Option<&str>,
    identity: Option<&str>,
    site: Option<&str>,
) -> bool {
    let Ok(url) = tauri::Url::parse(&format!("http://{host}")) else {
        return false;
    };
    if url.path() != "/" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let name = url.host_str().unwrap_or_default();
    let local = matches!(name, "localhost" | "127.0.0.1") && url.port() == Some(PORT);
    // Serve replaces spoofed identity headers. Keep the listener on loopback so
    // another LAN/tailnet client cannot bypass that proxy or forge an identity.
    let tailnet = name.ends_with(".ts.net") && identity.is_some_and(|value| !value.is_empty());
    if (!local && !tailnet) || site == Some("cross-site") {
        return false;
    }
    origin
        .is_none_or(|origin| origin == format!("{}://{host}", if local { "http" } else { "https" }))
}

fn response_headers(content_type: &str) -> Vec<Header> {
    [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "same-origin"),
        ("Content-Security-Policy", "default-src 'self'; connect-src 'self'; img-src 'self' data:; media-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self'; frame-ancestors 'none'"),
    ].into_iter().map(|(name, value)| Header::from_bytes(name, value).unwrap()).collect()
}

fn json_response(request: Request, status: u16, value: Value) {
    let mut response = Response::from_string(value.to_string()).with_status_code(status);
    for header in response_headers("application/json") {
        response.add_header(header);
    }
    let _ = request.respond(response);
}

fn error(request: Request, status: u16, message: &str) {
    json_response(request, status, json!({ "error": message }));
}

fn entry_navigation(method: &Method, target: &str, mode: Option<&str>, dest: Option<&str>) -> bool {
    // Links opened from chat or another app are cross-site navigations. Serve
    // the public UI entrypoint, then require same-origin access to archive data.
    method == &Method::Get
        && matches!(target.split('?').next(), Some("/" | "/index.html"))
        && mode == Some("navigate")
        && dest == Some("document")
}

fn serve(mut request: Request, app: &AppHandle, library: &Mutex<Library>) {
    let navigation = entry_navigation(
        request.method(),
        request.url(),
        header(&request, "Sec-Fetch-Mode"),
        header(&request, "Sec-Fetch-Dest"),
    );
    if !authorized(
        header(&request, "Host").unwrap_or_default(),
        header(&request, "Origin"),
        header(&request, "Tailscale-User-Login"),
        if navigation {
            None
        } else {
            header(&request, "Sec-Fetch-Site")
        },
    ) {
        return error(
            request,
            403,
            "Local or authenticated Tailscale access required",
        );
    }
    let Ok(url) = tauri::Url::parse(&format!("http://localhost{}", request.url())) else {
        return error(request, 400, "Invalid URL");
    };
    if url.path() == "/__preview/invoke" && request.method() == &Method::Post {
        if !header(&request, "Content-Type").is_some_and(|v| v.starts_with("application/json")) {
            return error(request, 415, "JSON required");
        }
        if request
            .body_length()
            .is_some_and(|len| len as u64 > BODY_LIMIT)
        {
            return error(request, 413, "Request too large");
        }
        let mut body = Vec::new();
        if request
            .as_reader()
            .take(BODY_LIMIT + 1)
            .read_to_end(&mut body)
            .is_err()
        {
            return error(request, 400, "Could not read request");
        }
        if body.len() as u64 > BODY_LIMIT {
            return error(request, 413, "Request too large");
        }
        let Ok(value) = serde_json::from_slice::<Value>(&body) else {
            return error(request, 400, "Invalid JSON");
        };
        let snapshot = value["command"] == "snapshot";
        match tauri::async_runtime::block_on(crate::desktop::browser_invoke(app.clone(), value)) {
            Ok(value) => {
                if snapshot {
                    let mut library = library.lock().unwrap();
                    library.root =
                        PathBuf::from(value["config"]["download_dir"].as_str().unwrap_or_default());
                    library.paths = value["videos"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|video| video["status"] == "downloaded")
                        .filter_map(|video| video["path"].as_str().map(str::to_owned))
                        // Archived Story assets are listed by the snapshot only
                        // after their names passed containment checks.
                        .chain(
                            value["stories"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .flat_map(|story| story["assets"].as_array().cloned().unwrap_or_default())
                                .filter_map(|asset| asset["path"].as_str().map(str::to_owned)),
                        )
                        .collect();
                }
                json_response(request, 200, value);
            }
            Err(message) => error(request, 400, &message),
        }
        return;
    }
    if request.method() != &Method::Get && request.method() != &Method::Head {
        return error(request, 405, "Method not allowed");
    }
    if url.path() == "/__preview/media" {
        let target = url
            .query_pairs()
            .find(|(name, _)| name == "path")
            .map(|(_, value)| value.into_owned());
        let Some(target) = target else {
            return error(request, 400, "Choose an archive video");
        };
        let path = {
            let library = library.lock().unwrap();
            if !library.paths.contains(&target) {
                return error(request, 404, "Archive video not found");
            }
            let Ok(root) = library.root.canonicalize() else {
                return error(request, 404, "Archive unavailable");
            };
            let Ok(path) = Path::new(&target).canonicalize() else {
                return error(request, 404, "Video missing");
            };
            if !path.starts_with(root) {
                return error(request, 403, "Outside the archive");
            }
            path
        };
        let Ok(mut file) = File::open(path) else {
            return error(request, 404, "Video unavailable");
        };
        let Ok(metadata) = file.metadata() else {
            return error(request, 404, "Video unavailable");
        };
        let size = metadata.len();
        let range_header = header(&request, "Range");
        let Ok((start, end)) = byte_range(range_header, size) else {
            let response = Response::empty(416).with_header(
                Header::from_bytes("Content-Range", format!("bytes */{size}")).unwrap(),
            );
            let _ = request.respond(response);
            return;
        };
        let partial = range_header.is_some();
        if file.seek(SeekFrom::Start(start)).is_err() {
            return error(request, 500, "Could not read video");
        }
        let mime = match Path::new(&target).extension().and_then(|v| v.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("png") => "image/png",
            Some("webp") => "image/webp",
            Some("heic") => "image/heic",
            _ => "video/mp4",
        };
        let mut headers = response_headers(mime);
        headers.push(Header::from_bytes("Accept-Ranges", "bytes").unwrap());
        if partial {
            headers.push(
                Header::from_bytes("Content-Range", format!("bytes {start}-{end}/{size}")).unwrap(),
            );
        }
        let length = end - start + 1;
        let response = Response::new(
            StatusCode(if partial { 206 } else { 200 }),
            headers,
            file.take(length),
            Some(length as usize),
            None,
        );
        let _ = request.respond(response);
        return;
    }
    let path = url.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let Some(file) = UI.get_file(path) else {
        return error(request, 404, "Not found");
    };
    let mime = match Path::new(path).extension().and_then(|v| v.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        _ => "application/octet-stream",
    };
    let mut response = Response::from_data(file.contents());
    for header in response_headers(mime) {
        response.add_header(header);
    }
    let _ = request.respond(response);
}

fn byte_range(value: Option<&str>, size: u64) -> Result<(u64, u64), ()> {
    let last = size.checked_sub(1).ok_or(())?;
    let Some(value) = value else {
        return Ok((0, last));
    };
    let (start, end) = value
        .strip_prefix("bytes=")
        .ok_or(())?
        .split_once('-')
        .ok_or(())?;
    if start.is_empty() {
        let suffix = end.parse::<u64>().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        return Ok((size.saturating_sub(suffix), last));
    }
    let start = start.parse::<u64>().map_err(|_| ())?;
    let end = if end.is_empty() {
        last
    } else {
        end.parse::<u64>().map_err(|_| ())?.min(last)
    };
    if start > end {
        return Err(());
    }
    Ok((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_from_other_apps_allow_only_top_level_ui_navigation() {
        for target in ["/", "/?page=creators", "/index.html"] {
            assert!(entry_navigation(
                &Method::Get,
                target,
                Some("navigate"),
                Some("document")
            ));
        }
        assert!(!entry_navigation(
            &Method::Post,
            "/",
            Some("navigate"),
            Some("document")
        ));
        assert!(!entry_navigation(
            &Method::Get,
            "/__preview/invoke",
            Some("navigate"),
            Some("document")
        ));
        assert!(!entry_navigation(
            &Method::Get,
            "/__preview/media?path=video",
            Some("navigate"),
            Some("document")
        ));
        assert!(!entry_navigation(
            &Method::Get,
            "/",
            Some("navigate"),
            Some("iframe")
        ));
        assert!(!entry_navigation(
            &Method::Get,
            "/",
            Some("cors"),
            Some("document")
        ));
    }

    #[test]
    fn local_and_tailscale_origins_work_without_cross_site_or_rebinding_access() {
        assert!(authorized(
            "localhost:1422",
            Some("http://localhost:1422"),
            None,
            Some("same-origin")
        ));
        assert!(authorized("127.0.0.1:1422", None, None, None));
        assert!(authorized(
            "desktop.example.ts.net:8443",
            Some("https://desktop.example.ts.net:8443"),
            Some("user"),
            Some("same-origin")
        ));
        assert!(!authorized("desktop.example.ts.net:8443", None, None, None));
        assert!(!authorized("evil.example:1422", None, None, None));
        assert!(!authorized(
            "localhost:1422",
            Some("https://evil.example"),
            None,
            None
        ));
        assert!(!authorized(
            "localhost:1422",
            None,
            None,
            Some("cross-site")
        ));
    }

    #[test]
    fn video_ranges_support_seeking_suffixes_and_reject_invalid_requests() {
        assert_eq!(byte_range(None, 100), Ok((0, 99)));
        assert_eq!(byte_range(Some("bytes=20-40"), 100), Ok((20, 40)));
        assert_eq!(byte_range(Some("bytes=90-"), 100), Ok((90, 99)));
        assert_eq!(byte_range(Some("bytes=-10"), 100), Ok((90, 99)));
        assert_eq!(byte_range(Some("bytes=90-999"), 100), Ok((90, 99)));
        for value in [
            "bytes=100-",
            "bytes=20-10",
            "bytes=-0",
            "bytes=0-1,3-4",
            "invalid",
        ] {
            assert!(byte_range(Some(value), 100).is_err());
        }
        assert!(byte_range(None, 0).is_err());
    }
}
