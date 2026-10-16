//! Direct HTTP transfers for Story media: staged beside the destination,
//! bounded by actual streamed bytes, resumed only when validators make it
//! safe, and published atomically after validation.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq)]
pub enum TransferError {
    /// Transport failure or retryable HTTP status.
    Network(String),
    /// 403/404/410 from a signed CDN link: refresh metadata before retrying.
    LinkExpired(u16),
    /// TikTok refused the session (429).
    Blocked(u16),
    /// Staging or publication failed locally. Other mirrors cannot help.
    LocalWrite(String),
    /// More bytes arrived (or were announced) than the ceiling allows.
    TooLarge(u64),
    /// Range response did not match the requested offset.
    BadRange(String),
}

impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(e) => write!(f, "network error: {e}"),
            Self::LinkExpired(s) => write!(f, "media link refused or expired (HTTP {s})"),
            Self::Blocked(s) => write!(f, "TikTok rate limited the download (HTTP {s})"),
            Self::LocalWrite(e) => write!(f, "could not write archive file: {e}"),
            Self::TooLarge(n) => write!(f, "media exceeded the {n}-byte limit"),
            Self::BadRange(e) => write!(f, "invalid ranged response: {e}"),
        }
    }
}

/// How to treat a response to a (possibly ranged) request.
#[derive(Debug, Clone, PartialEq)]
pub enum RangeDecision {
    /// Keep the bytes already written and append.
    Append,
    /// The server ignored Range (or nothing was written): truncate and restart.
    Restart,
    Reject(String),
}

/// `written` is the size of the staged partial actually on disk.
pub fn range_decision(written: u64, status: u16, content_range: Option<&str>) -> RangeDecision {
    match status {
        200 => RangeDecision::Restart,
        206 => {
            let Some(start) = content_range
                .and_then(|v| v.trim().strip_prefix("bytes "))
                .and_then(|v| v.split('-').next())
                .and_then(|v| v.trim().parse::<u64>().ok())
            else {
                return RangeDecision::Reject("206 without a parsable Content-Range".into());
            };
            if start == written {
                RangeDecision::Append
            } else {
                RangeDecision::Reject(format!("206 starts at {start}, expected {written}"))
            }
        }
        other => RangeDecision::Reject(format!("unexpected HTTP {other}")),
    }
}

pub fn classify_status(status: u16) -> Option<TransferError> {
    match status {
        200..=299 => None,
        403 | 404 | 410 => Some(TransferError::LinkExpired(status)),
        429 => Some(TransferError::Blocked(status)),
        _ => Some(TransferError::Network(format!("HTTP {status}"))),
    }
}

/// Validators recorded beside a partial; resume is only attempted with one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Validators {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

impl Validators {
    fn if_range(&self) -> Option<&str> {
        // Weak ETags are not valid for If-Range.
        self.etag.as_deref().filter(|e| !e.starts_with("W/")).or(self.last_modified.as_deref())
    }
}

/// Copy at most `max_total - already` bytes; error as soon as the actual
/// stream exceeds the ceiling, regardless of announced lengths.
pub fn copy_limited(reader: &mut impl Read, writer: &mut impl Write, already: u64, max_total: u64) -> Result<u64, TransferError> {
    let mut buffer = [0u8; 64 * 1024];
    let mut total = already;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(TransferError::Network(e.to_string())),
        };
        total += read as u64;
        if total > max_total {
            return Err(TransferError::TooLarge(max_total));
        }
        writer.write_all(&buffer[..read]).map_err(|e| TransferError::LocalWrite(e.to_string()))?;
    }
}

pub fn staging_path(destination: &Path) -> PathBuf {
    let name = destination.file_name().and_then(|n| n.to_str()).unwrap_or("story");
    destination.with_file_name(format!(".{name}.part"))
}

fn validators_path(staging: &Path) -> PathBuf {
    staging.with_extension("part.json")
}

pub fn discard_staging(staging: &Path) {
    let _ = fs::remove_file(staging);
    let _ = fs::remove_file(validators_path(staging));
}

/// Publish a validated staged file. Staging sits beside the destination, so
/// the rename never crosses filesystems.
pub fn publish(staging: &Path, destination: &Path) -> Result<(), TransferError> {
    let local = |e: std::io::Error| TransferError::LocalWrite(e.to_string());
    if fs::rename(staging, destination).is_err() {
        if destination.exists() {
            fs::remove_file(destination).map_err(local)?;
        }
        fs::rename(staging, destination).map_err(local)?;
    }
    let _ = fs::remove_file(validators_path(staging));
    Ok(())
}

pub fn client(timeout: Duration) -> reqwest::Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(timeout)
        .build()
}

/// Download `url` into `staging`, resuming a previous partial only when its
/// validators allow it. Returns the staged size.
pub fn fetch_to_staging(
    client: &reqwest::blocking::Client,
    url: &str,
    headers: &[(&str, String)],
    staging: &Path,
    max_bytes: u64,
) -> Result<u64, TransferError> {
    let local = |e: std::io::Error| TransferError::LocalWrite(e.to_string());
    if let Some(parent) = staging.parent() {
        fs::create_dir_all(parent).map_err(local)?;
    }
    // Open before any request so an unwritable destination never costs a mirror.
    let mut file = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(staging).map_err(local)?;
    let saved: Option<Validators> = fs::read(validators_path(staging)).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut written = file.metadata().map_err(local)?.len();
    let if_range = saved.as_ref().and_then(|v| v.if_range().map(str::to_string));
    if written > 0 && if_range.is_none() {
        // Without a validator the partial may belong to a different resource.
        file.set_len(0).map_err(local)?;
        written = 0;
    }
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if written > 0 {
        request = request.header("Range", format!("bytes={written}-"));
        if let Some(value) = &if_range {
            request = request.header("If-Range", value);
        }
    }
    let mut response = request.send().map_err(|e| TransferError::Network(e.without_url().to_string()))?;
    let status = response.status().as_u16();
    if let Some(error) = classify_status(status) {
        if status == 416 {
            discard_staging(staging);
        }
        return Err(error);
    }
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let content_range = header("content-range");
    let validators = Validators { etag: header("etag"), last_modified: header("last-modified") };
    match range_decision(written, status, content_range.as_deref()) {
        RangeDecision::Append => {}
        RangeDecision::Restart => {
            file.set_len(0).map_err(local)?;
            written = 0;
        }
        RangeDecision::Reject(reason) => {
            discard_staging(staging);
            return Err(TransferError::BadRange(reason));
        }
    }
    if let Some(length) = response.content_length() {
        if written + length > max_bytes {
            discard_staging(staging);
            return Err(TransferError::TooLarge(max_bytes));
        }
    }
    let _ = fs::write(validators_path(staging), serde_json::to_vec(&validators).unwrap_or_default());
    file.seek(SeekFrom::Start(written)).map_err(local)?;
    let result = copy_limited(&mut response, &mut file, written, max_bytes);
    if matches!(result, Err(TransferError::TooLarge(_)) | Err(TransferError::LocalWrite(_))) {
        drop(file);
        discard_staging(staging);
        return result;
    }
    let total = result?;
    file.sync_all().map_err(local)?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignored_range_restarts_instead_of_appending() {
        assert_eq!(range_decision(1000, 200, None), RangeDecision::Restart);
    }

    #[test]
    fn matching_partial_content_appends_and_mismatched_offsets_are_rejected() {
        assert_eq!(range_decision(1000, 206, Some("bytes 1000-1999/2000")), RangeDecision::Append);
        assert!(matches!(range_decision(1000, 206, Some("bytes 0-1999/2000")), RangeDecision::Reject(_)));
        assert!(matches!(range_decision(1000, 206, None), RangeDecision::Reject(_)));
    }

    #[test]
    fn byte_ceiling_counts_actual_stream_not_headers() {
        let data = vec![7u8; 10_000];
        let mut out = Vec::new();
        assert_eq!(copy_limited(&mut data.as_slice(), &mut out, 0, 10_000), Ok(10_000));
        let mut out = Vec::new();
        assert_eq!(copy_limited(&mut data.as_slice(), &mut out, 500, 10_000), Err(TransferError::TooLarge(10_000)));
    }

    #[test]
    fn expired_links_and_rate_limits_are_classified_separately() {
        assert_eq!(classify_status(403), Some(TransferError::LinkExpired(403)));
        assert_eq!(classify_status(429), Some(TransferError::Blocked(429)));
        assert!(matches!(classify_status(503), Some(TransferError::Network(_))));
        assert_eq!(classify_status(206), None);
    }

    #[test]
    fn weak_etags_are_not_used_for_if_range() {
        let weak = Validators { etag: Some("W/\"x\"".into()), last_modified: None };
        assert_eq!(weak.if_range(), None);
        let strong = Validators { etag: Some("\"x\"".into()), last_modified: Some("date".into()) };
        assert_eq!(strong.if_range(), Some("\"x\""));
    }

    #[test]
    fn publication_replaces_atomically_and_leaves_no_staging() {
        let dir = std::env::temp_dir().join(format!("tta-transfer-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("1.jpg");
        fs::write(&destination, b"old").unwrap();
        let staging = staging_path(&destination);
        assert_eq!(staging.file_name().unwrap(), ".1.jpg.part");
        fs::write(&staging, b"new").unwrap();
        publish(&staging, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert!(!staging.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
