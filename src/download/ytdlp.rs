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

// Desktop: the installed copy is verified once per file size/modified time.
// Spawning `--version` before every download cost a cold start each time, and
// its 10s limit often expired (single-file exe unpacking plus antivirus scans),
// which was treated as "outdated": the working exe was re-downloaded and its
// replacement failed with os error 32 while another yt-dlp still had it open.
static VERIFIED: Mutex<Option<(u64, std::time::SystemTime)>> = Mutex::new(None);
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct TimedOut(u64);
impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "yt-dlp exceeded {} seconds", self.0)
    }
}
impl std::error::Error for TimedOut {}

enum Probe {
    Supported,
    /// Missing, not runnable, or older than MIN_VERSION: install a new copy.
    Replace,
    /// Did not answer in time or could not be started right now (for example
    /// held by another process). Keep the existing copy and fail this attempt.
    Unavailable(anyhow::Error),
}

fn fingerprint(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

fn probe(path: &Path) -> Probe {
    if !path.is_file() {
        return Probe::Replace;
    }
    let mut command = hidden_command(path);
    command.arg("--version");
    let error_path = path.with_extension(format!("{}.version-error", std::process::id()));
    match run_command(command, &error_path, VERSION_TIMEOUT) {
        Ok(version) if version_is_supported(&version) => Probe::Supported,
        Ok(_) => Probe::Replace,
        Err(error) if error.downcast_ref::<TimedOut>().is_some() => Probe::Unavailable(error),
        // 193/216: not a valid Windows executable, so a fresh copy is needed.
        Err(error) => match error.downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error()) {
            Some(193 | 216) | None => Probe::Replace,
            Some(_) => Probe::Unavailable(error),
        },
    }
}

/// Removes leftovers from interrupted installs (best effort; in-use files stay).
fn remove_stale_installs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("yt-dlp.") && (name.ends_with(".download.exe") || name.ends_with(".old.exe")) {
            let _ = fs::remove_file(entry.path());
        }
    }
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
    let stamp = fingerprint(&path);
    if stamp.is_some() && *VERIFIED.lock().map_err(|_| anyhow!("yt-dlp cache lock failed"))? == stamp {
        return Ok(path);
    }
    match probe(&path) {
        Probe::Supported => {
            *VERIFIED.lock().map_err(|_| anyhow!("yt-dlp cache lock failed"))? = stamp;
            return Ok(path);
        }
        Probe::Unavailable(error) => {
            return Err(error.context("yt-dlp did not answer its version check; keeping the installed copy"));
        }
        Probe::Replace => {}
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
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    remove_stale_installs(dir);
    // Unique names: the watcher and a manual quality-check worker are separate
    // processes and may install at the same time.
    let candidate = path.with_extension(format!("{:016x}.download.exe", rand::random::<u64>()));
    fs::write(&candidate, &bytes)?;
    match probe(&candidate) {
        Probe::Supported => {}
        Probe::Unavailable(error) => {
            let _ = fs::remove_file(&candidate);
            return Err(error.context("downloaded yt-dlp did not answer its version check"));
        }
        Probe::Replace => {
            let _ = fs::remove_file(&candidate);
            bail!("Downloaded yt-dlp is not runnable or is older than {MIN_VERSION}");
        }
    }
    // Windows cannot delete a running exe but can rename it, so move the old
    // copy aside instead of failing with os error 32 while it is in use.
    let old = path.with_extension(format!("{:016x}.old.exe", rand::random::<u64>()));
    let moved_old = path.exists();
    if moved_old {
        fs::rename(&path, &old).context("move previous yt-dlp aside")?;
    }
    if let Err(error) = fs::rename(&candidate, &path) {
        if moved_old {
            let _ = fs::rename(&old, &path);
        }
        let _ = fs::remove_file(&candidate);
        return Err(error).context("install downloaded yt-dlp");
    }
    if moved_old {
        let _ = fs::remove_file(&old);
    }
    *VERIFIED.lock().map_err(|_| anyhow!("yt-dlp cache lock failed"))? = fingerprint(&path);
    Ok(path)
}

/// The single-file yt-dlp exe runs a child copy of itself; killing only the
/// launcher left that child holding yt-dlp.exe and the output files open.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        let mut taskkill = Command::new("taskkill");
        taskkill
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000);
        let _ = taskkill.status();
    }
    let _ = child.kill();
    let _ = child.wait();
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
                    kill_tree(&mut child);
                    return Err(TimedOut(timeout.as_secs()).into());
                }
                Err(error) => {
                    kill_tree(&mut child);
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
        let before = crate::db::read_bytes(&cookies).ok();
        let bytes = download(&url, 1, &target).unwrap();
        assert!(bytes > 1024);
        assert!(mp4_dimensions(&target).unwrap().is_some());
        assert_eq!(crate::db::read_bytes(cookies).ok(), before);
    }
}
