//! Restores the pre-c825a11 yt-dlp provider for desktop selection. Downloads
//! stay in the active installation's state directory and use the shared queue
//! for completion, retries, hardlinks, and Discord uploads.
use crate::{
    browser::load_cookie_params,
    db::video::mp4_dimensions,
    db::{logger::Log, state_dir},
};
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

const MIN_VERSION: &str = "2026.08.19";
const RELEASE_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

fn hidden_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

fn version_is_supported(version: &str) -> bool {
    // Stable and nightly versions both start with YYYY.MM.DD. July's runnable
    // executable has a broken TikTok extractor, so a launch check is insufficient.
    let date = version.trim().get(..10).unwrap_or("");
    date.len() == 10
        && date.chars().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                c == '.'
            } else {
                c.is_ascii_digit()
            }
        })
        && date >= MIN_VERSION
}

fn installed_version(path: &Path) -> Option<String> {
    let mut command = hidden_command(path);
    command.arg("--version");
    let result = run_command(
        command,
        &path.with_extension("version-error"),
        Duration::from_secs(10),
    );
    result.ok().filter(|v| version_is_supported(v))
}

fn executable() -> Result<PathBuf> {
    let _lock = INSTALL_LOCK
        .lock()
        .map_err(|_| anyhow!("yt-dlp installer lock failed"))?;
    let path = state_dir().join(if cfg!(windows) {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    });
    if installed_version(&path).is_some() {
        return Ok(path);
    }
    if !cfg!(windows) {
        bail!(
            "Install yt-dlp {MIN_VERSION} or newer at {}",
            path.display()
        );
    }
    Log::info(format!(
        "Installing current stable yt-dlp; TikTok needs {MIN_VERSION} or newer"
    ));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(90))
        .build()?;
    let bytes = client
        .get(format!("{RELEASE_URL}/yt-dlp.exe"))
        .send()?
        .error_for_status()?
        .bytes()?;
    let sums = client
        .get(format!("{RELEASE_URL}/SHA2-256SUMS"))
        .send()?
        .error_for_status()?
        .text()?;
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let hash = fields.next()?;
            (fields.next()?.trim_start_matches('*') == "yt-dlp.exe").then_some(hash)
        })
        .context("yt-dlp release has no Windows SHA256 checksum")?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    anyhow::ensure!(
        actual.eq_ignore_ascii_case(expected),
        "yt-dlp release checksum mismatch"
    );
    let candidate = path.with_extension("download.exe");
    fs::write(&candidate, &bytes)?;
    if installed_version(&candidate).is_none() {
        let _ = fs::remove_file(&candidate);
        bail!("Downloaded yt-dlp is not runnable or is older than {MIN_VERSION}");
    }
    if path.exists() {
        fs::remove_file(&path)?;
    }
    fs::rename(candidate, &path)?;
    Ok(path)
}

// Redirect output to files to avoid filling a child's pipe while enforcing a
// deadline. Errors are scrubbed before entering desktop/legacy logs.
fn run_command(mut command: Command, error_path: &Path, timeout: Duration) -> Result<String> {
    let output_path = error_path.with_extension("stdout");
    command
        .stdout(Stdio::from(fs::File::create(&output_path)?))
        .stderr(Stdio::from(fs::File::create(error_path)?));
    let result = (|| {
        let mut child = command.spawn().context("start yt-dlp")?;
        drop(command);
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("yt-dlp exceeded {} seconds", timeout.as_secs());
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        };
        if !status.success() {
            let error = fs::read_to_string(error_path).unwrap_or_default();
            let sanitized = regex::Regex::new(r"https?://\S+")
                .unwrap()
                .replace_all(&error, "[URL]");
            bail!(
                "yt-dlp: {}",
                sanitized.chars().take(1500).collect::<String>().trim()
            );
        }
        Ok(fs::read_to_string(&output_path).unwrap_or_default())
    })();
    let _ = fs::remove_file(error_path);
    let _ = fs::remove_file(output_path);
    result
}

fn cookie_jar(path: &Path) -> Result<bool> {
    let cookies = load_cookie_params()?;
    if cookies.is_empty() {
        return Ok(false);
    }
    let mut jar = String::from("# Netscape HTTP Cookie File\n");
    for cookie in cookies {
        let domain = cookie.domain.as_deref().unwrap_or(".tiktok.com");
        let cookie_path = cookie.path.as_deref().unwrap_or("/");
        // Netscape fields cannot contain tabs or line breaks.
        if [domain, cookie_path, &cookie.name, &cookie.value]
            .iter()
            .any(|s| s.contains(['\t', '\r', '\n']))
        {
            continue;
        }
        let expires = cookie.expires.filter(|v| *v > 0.0).unwrap_or(0.0) as i64;
        jar.push_str(&format!(
            "{}{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            if cookie.http_only.unwrap_or(false) {
                "#HttpOnly_"
            } else {
                ""
            },
            domain,
            if domain.starts_with('.') {
                "TRUE"
            } else {
                "FALSE"
            },
            cookie_path,
            if cookie.secure.unwrap_or(false) {
                "TRUE"
            } else {
                "FALSE"
            },
            expires,
            cookie.name,
            cookie.value
        ));
    }
    fs::write(path, jar)?;
    Ok(true)
}

pub(super) fn download(url: &str, id: i64, target: &Path) -> Result<u64> {
    // Queue entry points also run inside Tokio (desktop retry/manual download).
    // The installer uses blocking HTTP, so it needs its own thread even there.
    std::thread::scope(|scope| {
        scope
            .spawn(|| download_blocking(url, id, target))
            .join()
            .unwrap_or_else(|_| Err(anyhow!("yt-dlp worker panicked")))
    })
}

fn download_blocking(url: &str, id: i64, target: &Path) -> Result<u64> {
    let executable = executable()?;
    let work = state_dir()
        .join("provider_downloads")
        .join("ytdlp")
        .join(format!("{id}-{:016x}", rand::random::<u64>()));
    fs::create_dir_all(&work)?;
    let result = (|| {
        let candidate = work.join("video.mp4");
        let jar = work.join("cookies.txt");
        // Preserve the historical cookie-first / anonymous-fallback behavior,
        // but use a disposable export: yt-dlp rewrites its input cookie file.
        let has_cookies = match cookie_jar(&jar) {
            Ok(value) => value,
            Err(_) => {
                Log::info("yt-dlp: saved cookies unavailable; trying anonymously".into());
                false
            }
        };
        let mut failures = Vec::new();
        for with_cookies in if has_cookies {
            vec![true, false]
        } else {
            vec![false]
        } {
            let mut command = hidden_command(&executable);
            command
                .args([
                    "--ignore-config",
                    "--no-playlist",
                    "--no-progress",
                    "--no-warnings",
                    "--socket-timeout",
                    "15",
                    "--retries",
                    "0",
                    "--extractor-retries",
                    "0",
                    "-f",
                    "best[ext=mp4]/best",
                    "-o",
                ])
                .arg(&candidate);
            if with_cookies {
                command.arg("--cookies").arg(&jar);
            }
            command.arg(url);
            let attempt = run_command(command, &work.join("error.txt"), Duration::from_secs(75))
                .and_then(|_| {
                    let bytes = fs::metadata(&candidate)
                        .context("yt-dlp produced no MP4")?
                        .len();
                    anyhow::ensure!(
                        bytes >= super::MIN_VIDEO_BYTES && mp4_dimensions(&candidate)?.is_some(),
                        "yt-dlp produced an invalid MP4"
                    );
                    Ok(bytes)
                });
            match attempt {
                Ok(bytes) => {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    // State and the archive can live on different drives. Copy
                    // beside the final target before publishing atomically.
                    let publish = target
                        .with_extension(format!("{:016x}.ytdlp.partial", rand::random::<u64>()));
                    let published =
                        fs::copy(&candidate, &publish).and_then(|_| fs::rename(&publish, target));
                    if published.is_err() {
                        let _ = fs::remove_file(&publish);
                    }
                    published.context("publish completed yt-dlp MP4")?;
                    return Ok(bytes);
                }
                Err(error) => {
                    failures.push(format!(
                        "{}: {error:#}",
                        if with_cookies { "cookies" } else { "anonymous" }
                    ));
                    let _ = fs::remove_file(&candidate);
                }
            }
        }
        bail!("{}", failures.join(" | "))
    })();
    let _ = fs::remove_dir_all(&work);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_runnable_versions_with_the_broken_tiktok_extractor() {
        assert!(!version_is_supported("2026.07.23.234303\n"));
        assert!(!version_is_supported("not a version"));
        assert!(version_is_supported("2026.08.19\n"));
        assert!(version_is_supported("2026.09.27.232945\n"));
    }

    #[test]
    #[ignore = "downloads a live video into the isolated test data directory"]
    fn downloads_valid_mp4_without_mutating_saved_cookies() {
        let root = std::env::var("TTA_DATA_DIR").expect("set an isolated TTA_DATA_DIR");
        let url = std::env::var("TTA_TEST_TIKTOK_URL").expect("set TTA_TEST_TIKTOK_URL");
        let target = PathBuf::from(root).join("provider-test.mp4");
        let cookies = state_dir().join("saved_cookies.json");
        let before = fs::read(&cookies).ok();
        let bytes = download(&url, 1, &target).unwrap();
        assert!(bytes > 1024);
        assert!(mp4_dimensions(&target).unwrap().is_some());
        assert_eq!(fs::read(cookies).ok(), before);
    }
}
