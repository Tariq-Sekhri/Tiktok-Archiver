use crate::browser::{dump_html_if_dev, launch_snaptik_downloader, BrowserSession};
use crate::db::logger::Log;
use crate::db::video::save_all;
use crate::db::video::DownloadStatus::Downloaded;
use crate::db::video::{Video, VIDEO_EXT};
use anyhow::{anyhow, Context, Result};
use headless_chrome::protocol::cdp::Page;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BETWEEN_VIDEO_DELAY: Duration = Duration::from_secs(12);
const MIN_VIDEO_BYTES: u64 = 1024;
const SNAPTIK_REWARDED_WAIT: Duration = Duration::from_secs(16);
const SNAPTIK_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(75);
const MIN_HD_WIDTH: u16 = 720;
const MIN_HD_HEIGHT: u16 = 1280;

pub fn download_pending_for_source(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    source_key: &str,
) -> Result<()> {
    propagate_hardlinks(seen_vids)?;
    let queue: Vec<(String, usize)> = seen_vids
        .get(source_key)
        .map(|videos| {
            videos
                .iter()
                .enumerate()
                .filter(|(_, video)| video.is_pending())
                .map(|(index, _)| (source_key.to_string(), index))
                .collect()
        })
        .unwrap_or_default();

    run_download_queue(seen_vids, queue, source_key)
}

pub fn pending_profile_sources(seen_vids: &HashMap<String, Vec<Video>>) -> Vec<String> {
    let mut sources = seen_vids
        .iter()
        .filter(|(source, videos)| {
            source.as_str() != "favorite" && videos.iter().any(Video::is_pending)
        })
        .map(|(source, _)| source.clone())
        .collect::<Vec<_>>();
    sources.sort();
    sources
}

pub fn download_selected(seen_vids: &mut HashMap<String, Vec<Video>>, ids: &[i64]) -> Result<()> {
    propagate_hardlinks(seen_vids)?;
    let mut queue = Vec::new();
    for id in ids {
        let found = seen_vids.iter().find_map(|(source, videos)| {
            videos
                .iter()
                .position(|video| video.id == *id)
                .map(|index| (source.clone(), index))
        });
        match found {
            Some((source, index)) => {
                let video = &mut seen_vids.get_mut(&source).expect("source exists")[index];
                if !video.file_path()?.is_file() {
                    video.download_status = crate::db::video::DownloadStatus::NotDownloaded;
                    video.source_available = true;
                    video.browser_download_attempted = false;
                    video.download_date = None;
                }
                queue.push((source, index));
            }
            None => Log::error(format!(
                "targeted browser retry: video {id} was not found in seen_videos.json"
            )),
        }
    }
    run_download_queue(seen_vids, queue, "targeted retry")
}

fn run_download_queue(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    queue: Vec<(String, usize)>,
    label: &str,
) -> Result<()> {
    if queue.is_empty() {
        Log::dev(format!("[browser-download] {label}: no videos queued"));
        return Ok(());
    }

    // Keep this browser distinct from the signed-in TikTok session.  The
    // detector stays alive while this cookie-free browser handles public HD
    // downloads through SnapTik.
    // SnapTik is the only media-download route. The authenticated TikTok
    // browser is retained solely for discovery and locating the exact post.
    let snaptik = launch_snaptik_downloader(true)
        .context("launch SnapTik downloader; no TikTok-browser media fallback is enabled")?;

    Log::console(format!("{} video(s) to download from {label}", queue.len()));
    for (queue_index, (source_key, video_index)) in queue.iter().enumerate() {
        let started = Instant::now();
        let snapshot = seen_vids
            .get(source_key)
            .and_then(|videos| videos.get(*video_index))
            .cloned()
            .ok_or_else(|| anyhow!("queued video disappeared from {source_key}"))?;
        Log::dev(format!(
            "[browser-download] {}/{}: video {} (@{}) starting",
            queue_index + 1,
            queue.len(),
            snapshot.id,
            snapshot.username
        ));

        match download_video_from_browser(&snaptik, &snapshot) {
            Ok(()) => {
                let entry =
                    &mut seen_vids.get_mut(source_key).expect("source key exists")[*video_index];
                entry.download_status = Downloaded;
                entry.source_available = true;
                entry.browser_download_attempted = true;
                entry.download_date = Some(chrono::Local::now().naive_local());
                propagate_hardlinks_for_id(seen_vids, snapshot.id)?;
                Log::info(format!(
                    "Video {} downloaded from authenticated browser session ({}ms)",
                    snapshot.id,
                    started.elapsed().as_millis()
                ));
            }
            Err(error) => {
                let (failures, is_pending) = if is_missing_profile_card_error(&error) {
                    let entry = &mut seen_vids.get_mut(source_key).expect("source key exists")
                        [*video_index];
                    let failures = entry.video_not_found_on_profile();
                    Log::info(format!(
                        "Video {} was not present on @{}'s loaded profile; recorded non-blocking failure {failures}",
                        snapshot.id, snapshot.username
                    ));
                    (failures, entry.is_pending())
                } else {
                    let entry = &mut seen_vids.get_mut(source_key).expect("source key exists")
                        [*video_index];
                    let failures = entry.download_failed(&error);
                    (failures, entry.is_pending())
                };
                Log::error(format!(
                    "browser download {} failed: {error:#}",
                    snapshot.id
                ));
                if is_pending {
                    Log::console(format!(
                        "Video {} — browser download failed (attempt {}/{}); it will retry next cycle: {error:#}",
                        snapshot.id, failures, crate::db::video::MAX_DOWNLOAD_FAILURES
                    ));
                } else {
                    Log::console(format!(
                        "Video {} — failed to download after {} attempts: {error:#}",
                        snapshot.id, crate::db::video::MAX_DOWNLOAD_FAILURES
                    ));
                }
            }
        }

        save_all(seen_vids).context("save database after browser download attempt")?;
        if queue_index + 1 < queue.len() {
            Log::dev(format!(
                "[browser-download] waiting {}s before the next video",
                BETWEEN_VIDEO_DELAY.as_secs()
            ));
            std::thread::sleep(BETWEEN_VIDEO_DELAY);
        }
    }
    Ok(())
}

fn is_missing_profile_card_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .to_string()
            .contains("was not found on its creator profile")
    })
}

fn download_video_from_browser(snaptik: &BrowserSession, video: &Video) -> Result<()> {
    let target = video.file_path()?;
    Log::dev(format!(
        "[browser-download] video {} target={} favorite={}",
        video.id,
        target.display(),
        video.is_fav
    ));
    if target.is_file() {
        Log::info(format!("Video {} already on disk", video.id));
        return Ok(());
    }
    if let Some(existing) = existing_video_path(video)? {
        return link_video_to(existing, target, video.id);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let bytes = download_video_from_snaptik(snaptik, &video.url, video.id, &target)
        .with_context(|| format!("SnapTik-only download failed for video {}", video.id))?;
    Log::info(format!(
        "Video {} downloaded through SnapTik browser handoff ({} bytes)",
        video.id, bytes
    ));
    Ok(())
}

/// Runs the observed public SnapTik HD path in its own browser. Chrome is told
/// through CDP to download into an isolated job directory, bypassing its native
/// Save As picker; the completed MP4 is then validated and published to target.
fn download_video_from_snaptik(
    session: &BrowserSession,
    video_url: &str,
    video_id: i64,
    target: &Path,
) -> Result<u64> {
    let tab = session.tab()?;
    let download_dir = crate::db::state_dir()
        .join("snaptik_downloads")
        .join(format!(
            "{video_id}-{}",
            chrono::Local::now().timestamp_millis()
        ));
    fs::create_dir_all(&download_dir).context("create isolated SnapTik download directory")?;
    tab.call_method(Page::SetDownloadBehavior {
        behavior: Page::SetDownloadBehaviorBehaviorOption::Allow,
        download_path: Some(download_dir.to_string_lossy().into_owned()),
    })
    .context("configure Chrome's SnapTik download location")?;
    tab.navigate_to("https://snaptik.app/en3")?;
    tab.wait_for_element_with_custom_timeout("input", Duration::from_secs(30))?;
    dump_html_if_dev(session, &format!("snaptik-{video_id}-ready"));

    let url_json = serde_json::to_string(video_url)?;
    let entered = tab
        .evaluate(
            &format!(
                r#"(() => {{
                    const input = document.querySelector('input[placeholder*="TikTok video link"]');
                    if (!input) return false;
                    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
                    setter.call(input, {url_json});
                    input.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    input.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return true;
                }})()"#
            ),
            true,
        )?
        .value
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !entered {
        return Err(anyhow!("SnapTik input was not found"));
    }
    let submitted = tab
        .evaluate(
            r#"(() => { const button = Array.from(document.querySelectorAll('button')).find(b => b.innerText.trim() === 'Download'); if (!button) return false; button.click(); return true; })()"#,
            true,
        )?
        .value
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !submitted {
        return Err(anyhow!("SnapTik Download button was not found"));
    }
    tab.wait_for_element_with_custom_timeout("button", Duration::from_secs(20))?;
    std::thread::sleep(Duration::from_secs(2));
    dump_html_if_dev(session, &format!("snaptik-{video_id}-result"));

    let hd_ready_deadline = Instant::now() + Duration::from_secs(12);
    let mut hd_clicked = false;
    while Instant::now() < hd_ready_deadline && !hd_clicked {
        hd_clicked = tab
            .evaluate(
                r#"(() => { const button = Array.from(document.querySelectorAll('button')).find(b => b.innerText.includes('Download HD') && !b.disabled); if (!button) return false; button.click(); return true; })()"#,
                true,
            )?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !hd_clicked {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if !hd_clicked {
        return Err(anyhow!("SnapTik HD button was not found"));
    }
    // Retry/probe runs are development modes, but SnapTik's normal observed
    // handoff is sufficient. Do not add diagnostic delay while testing.
    let rewarded_wait = SNAPTIK_REWARDED_WAIT;
    Log::dev(format!(
        "[snaptik-download] video {video_id}: waiting {}s for SnapTik HD handoff",
        rewarded_wait.as_secs()
    ));
    std::thread::sleep(rewarded_wait);
    dump_html_if_dev(session, &format!("snaptik-{video_id}-rewarded-prompt"));
    dump_html_if_dev(session, &format!("snaptik-{video_id}-handoff"));
    let downloaded = wait_for_snaptik_download(&download_dir, video_id)?;
    let bytes = fs::metadata(&downloaded)?.len();
    validate_mp4(&downloaded, bytes)?;
    let (width, height) = mp4_dimensions(&downloaded)?
        .ok_or_else(|| anyhow!("SnapTik MP4 has no readable video dimensions"))?;
    let low_quality = width.min(height) < MIN_HD_WIDTH || width.max(height) < MIN_HD_HEIGHT;
    fs::rename(&downloaded, target).context("publish completed SnapTik MP4")?;
    if low_quality {
        let warning = format!(
            "Video {video_id} downloaded at low quality ({width}x{height}); archived anyway. Expected at least {MIN_HD_WIDTH}x{MIN_HD_HEIGHT}."
        );
        // This is deliberately a visible error-level warning, not a returned
        // error: the MP4 passed container validation and is usable media.
        Log::error(warning.clone());
        Log::console(format!("Warning — {warning}"));
    }
    Log::info(format!(
        "[snaptik-download] video {video_id}: archived {} {width}x{height}, {bytes} bytes",
        if low_quality { "low-quality" } else { "HD" }
    ));
    Ok(bytes)
}

fn wait_for_snaptik_download(download_dir: &Path, video_id: i64) -> Result<PathBuf> {
    let started = Instant::now();
    while started.elapsed() < SNAPTIK_DOWNLOAD_TIMEOUT {
        let files = fs::read_dir(download_dir)
            .context("inspect SnapTik download directory")?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        if files
            .iter()
            .any(|path| path.extension().is_some_and(|ext| ext == "crdownload"))
        {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if let Some(path) = files.into_iter().find(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"))
        }) {
            // Chrome only gives the final .mp4 name after it has removed its
            // .crdownload companion. The subsequent MP4/container and quality
            // checks protect the archive; avoiding a second stability wait
            // keeps targeted developer runs from idling here.
            Log::dev(format!(
                "[snaptik-download] video {video_id}: Chrome saved {}",
                path.display()
            ));
            return Ok(path);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(anyhow!(
        "SnapTik did not finish a Chrome download within {}s (directory: {})",
        SNAPTIK_DOWNLOAD_TIMEOUT.as_secs(),
        download_dir.display()
    ))
}

fn validate_mp4(path: &Path, bytes: u64) -> Result<()> {
    if bytes < MIN_VIDEO_BYTES {
        return Err(anyhow!(
            "downloaded response is only {bytes} bytes, expected a video"
        ));
    }
    let header = fs::read(path)?.into_iter().take(64).collect::<Vec<_>>();
    if !looks_like_mp4(&header) {
        return Err(anyhow!("downloaded response is not an MP4 container"));
    }
    Ok(())
}

/// Extract dimensions from ISO-BMFF AVC/HEVC visual sample entries.  SnapTik
/// returns a regular MP4, so this avoids depending on a separately-installed
/// ffprobe binary just to reject TikTok's 576x1024 browser fallback.
pub fn mp4_dimensions(path: &Path) -> Result<Option<(u16, u16)>> {
    let bytes = fs::read(path).context("read MP4 video dimensions")?;
    for index in 4..bytes.len().saturating_sub(32) {
        if !matches!(&bytes[index..index + 4], b"avc1" | b"hvc1" | b"hev1") {
            continue;
        }
        let width = u16::from_be_bytes([bytes[index + 28], bytes[index + 29]]);
        let height = u16::from_be_bytes([bytes[index + 30], bytes[index + 31]]);
        if width > 0 && height > 0 {
            return Ok(Some((width, height)));
        }
    }
    Ok(None)
}

fn looks_like_mp4(header: &[u8]) -> bool {
    header.windows(4).take(32).any(|window| window == b"ftyp")
}

fn link_video_to(source: PathBuf, target: PathBuf, id: i64) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    Log::info(format!(
        "Video {} linked from existing file: {}",
        id,
        source.display()
    ));
    fs::hard_link(source, target)?;
    Ok(())
}

fn find_existing_file_for_id(id: i64) -> Result<Option<PathBuf>> {
    let download_root = PathBuf::from(crate::db::config::load_config()?.download_dir);
    if !download_root.is_dir() {
        return Ok(None);
    }
    let file_name = format!("{id}.{VIDEO_EXT}");
    for entry in fs::read_dir(download_root)? {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let candidate = path.join(&file_name);
        if candidate.is_file() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn existing_video_path(video: &Video) -> Result<Option<PathBuf>> {
    let target = video.file_path()?;
    Ok(find_existing_file_for_id(video.id)?.filter(|path| *path != target))
}

fn propagate_hardlinks(seen_vids: &mut HashMap<String, Vec<Video>>) -> Result<()> {
    let ids: Vec<i64> = seen_vids
        .values()
        .flat_map(|videos| {
            videos
                .iter()
                .filter(|video| video.is_pending())
                .map(|video| video.id)
        })
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    for id in ids {
        propagate_hardlinks_for_id(seen_vids, id)?;
    }
    Ok(())
}

fn propagate_hardlinks_for_id(seen_vids: &mut HashMap<String, Vec<Video>>, id: i64) -> Result<()> {
    let Some(source) = find_existing_file_for_id(id)? else {
        return Ok(());
    };
    for videos in seen_vids.values_mut() {
        for video in videos.iter_mut() {
            if video.id != id {
                continue;
            }
            let target = video.file_path()?;
            if target.exists() {
                if video.is_pending() {
                    video.download_status = Downloaded;
                    video.source_available = true;
                    video.browser_download_attempted = true;
                    video.download_date = Some(chrono::Local::now().naive_local());
                }
                continue;
            }
            if !video.is_pending() {
                continue;
            }
            link_video_to(source.clone(), target, id)?;
            video.download_status = Downloaded;
            video.source_available = true;
            video.browser_download_attempted = true;
            video.download_date = Some(chrono::Local::now().naive_local());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_mp4_file_type_box() {
        let header = [0, 0, 0, 24, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
        assert!(looks_like_mp4(&header));
        assert!(!looks_like_mp4(b"<!doctype html>"));
    }
}
