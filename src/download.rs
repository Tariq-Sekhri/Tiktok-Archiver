use crate::browser::{dump_html_if_dev, launch_public_downloader, BrowserSession};
use crate::db::logger::Log;
use crate::db::tray_state;
use crate::db::video::save_all;
use crate::db::video::DownloadStatus::Downloaded;
use crate::db::video::{mp4_dimensions, Video, VIDEO_EXT};
use anyhow::{anyhow, Context, Result};
use headless_chrome::protocol::cdp::Page;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BETWEEN_VIDEO_DELAY: Duration = Duration::from_secs(12);
const MIN_VIDEO_BYTES: u64 = 1024;
const PROVIDER_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(75);
const MIN_HD_WIDTH: u16 = 720;
const MIN_HD_HEIGHT: u16 = 1280;

#[derive(Clone, Copy, Debug)]
enum DownloadProvider {
    TTSave,
    Documentaves,
}

impl DownloadProvider {
    fn name(self) -> &'static str {
        match self {
            Self::TTSave => "TTSave",
            Self::Documentaves => "Documentaves",
        }
    }
}

fn configured_providers() -> Result<Vec<DownloadProvider>> {
    let configured = crate::db::config::load_config()?.download_providers;
    let mut providers = Vec::new();
    for provider in configured {
        match provider.trim().to_ascii_lowercase().as_str() {
            "ttsave" => providers.push(DownloadProvider::TTSave),
            "documentaves" | "ssstik" => providers.push(DownloadProvider::Documentaves),
            "snaptik" => Log::info(
                "SnapTik is disabled by configuration and will not be used for media downloads"
                    .to_string(),
            ),
            "" => {}
            unknown => Log::error(format!(
                "Ignoring unknown download provider `{unknown}` in config.yaml"
            )),
        }
    }
    if providers.is_empty() {
        return Err(anyhow!(
            "No enabled download providers. Set download_providers to ttsave and/or documentaves"
        ));
    }
    Ok(providers)
}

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
                    video.resolution = None;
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

    let providers = configured_providers()?;
    // Keep this browser separate from the signed-in TikTok session. TikTok is
    // used for discovery only; public providers receive the exact post URL.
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

        // Provider pages accumulate redirects, ads, and result-page state.
        // Keep each item independent so a bad page cannot strand the rest of
        // the live queue.
        let downloader = launch_public_downloader("https://ttsave.net", true)
            .context("launch public downloader browser")?;
        match download_video_from_browser(&downloader, &snapshot, &providers) {
            Ok(()) => {
                let entry =
                    &mut seen_vids.get_mut(source_key).expect("source key exists")[*video_index];
                entry.download_status = Downloaded;
                entry.source_available = true;
                entry.browser_download_attempted = true;
                entry.download_date = Some(chrono::Local::now().naive_local());
                record_resolution(entry);
                crate::discord::enqueue_download(entry);
                propagate_hardlinks_for_id(seen_vids, snapshot.id)?;
                let tray_source = if source_key == "favorite" {
                    "fav"
                } else {
                    &snapshot.username
                };
                if let Err(error) = tray_state::record_download(tray_source) {
                    Log::error(format!(
                        "Video {} downloaded, but tray notification state could not be saved: {error:#}",
                        snapshot.id
                    ));
                }
                Log::info(format!(
                    "Video {} downloaded from configured public provider ({}ms)",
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
                        snapshot.id,
                        crate::db::video::MAX_DOWNLOAD_FAILURES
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

fn download_video_from_browser(
    downloader: &BrowserSession,
    video: &Video,
    providers: &[DownloadProvider],
) -> Result<()> {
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

    let mut failures = Vec::new();
    for provider in providers {
        match download_video_from_provider(downloader, *provider, &video.url, video.id, &target) {
            Ok(bytes) => {
                Log::info(format!(
                    "Video {} downloaded through {} ({} bytes)",
                    video.id,
                    provider.name(),
                    bytes
                ));
                return Ok(());
            }
            Err(error) => {
                Log::error(format!(
                    "[{}] video {} failed: {error:#}",
                    provider.name(),
                    video.id
                ));
                failures.push(format!("{}: {error:#}", provider.name()));
            }
        }
    }
    Err(anyhow!(
        "all configured HD providers failed for video {}: {}",
        video.id,
        failures.join(" | ")
    ))
}

fn download_video_from_provider(
    session: &BrowserSession,
    provider: DownloadProvider,
    video_url: &str,
    video_id: i64,
    target: &Path,
) -> Result<u64> {
    match provider {
        DownloadProvider::TTSave => {
            download_video_from_ttsave(session, video_url, video_id, target)
        }
        DownloadProvider::Documentaves => {
            download_video_from_documentaves(session, video_url, video_id, target)
        }
    }
}

/// Runs the observed TTSave flow: paste URL, Search, then its own Download
/// Video link. The resulting MP4 is accepted only when it is at least 720x1280.
fn download_video_from_ttsave(
    session: &BrowserSession,
    video_url: &str,
    video_id: i64,
    target: &Path,
) -> Result<u64> {
    let tab = session.tab()?;
    let download_dir = crate::db::state_dir()
        .join("provider_downloads")
        .join("ttsave")
        .join(format!(
            "{video_id}-{}",
            chrono::Local::now().timestamp_millis()
        ));
    fs::create_dir_all(&download_dir).context("create isolated TTSave download directory")?;
    tab.call_method(Page::SetDownloadBehavior {
        behavior: Page::SetDownloadBehaviorBehaviorOption::Allow,
        download_path: Some(download_dir.to_string_lossy().into_owned()),
    })
    .context("configure Chrome's TTSave download location")?;
    tab.navigate_to("https://ttsave.net")?;
    tab.wait_for_element_with_custom_timeout("input", Duration::from_secs(30))?;
    dump_html_if_dev(session, &format!("ttsave-{video_id}-ready"));

    // TTSave's page occasionally leaves a DevTools `Runtime.evaluate` request
    // pending after its ad scripts load. Use Chrome's native input/click
    // protocol instead, which also exercises the site's normal event handlers.
    let input = tab
        .wait_for_element_with_custom_timeout("#tktdl-url", Duration::from_secs(15))
        .context("TTSave input was not found")?;
    input.click().context("focus TTSave input")?;
    input
        .type_into(video_url)
        .context("enter TTSave video URL")?;
    let search = tab
        .wait_for_element_with_custom_timeout("#tktdl-search", Duration::from_secs(15))
        .context("TTSave Search button was not found")?;
    search.click().context("submit TTSave search")?;
    let ready_deadline = Instant::now() + Duration::from_secs(35);
    let mut download_clicked = false;
    while Instant::now() < ready_deadline && !download_clicked {
        download_clicked = tab
            .evaluate(
                r#"(() => { const link = Array.from(document.querySelectorAll('a')).find(a => a.innerText.trim() === 'Download Video' && a.href.includes('tktdl_download_mp4')); if (!link) return false; link.click(); return true; })()"#,
                true,
            )?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !download_clicked {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if !download_clicked {
        return Err(anyhow!("TTSave Download Video link was not found"));
    }
    let downloaded = wait_for_provider_download(&download_dir, video_id, "TTSave")?;
    let bytes = fs::metadata(&downloaded)?.len();
    validate_mp4(&downloaded, bytes)?;
    let (width, height) = mp4_dimensions(&downloaded)?
        .ok_or_else(|| anyhow!("TTSave MP4 has no readable video dimensions"))?;
    let low_quality = width.min(height) < MIN_HD_WIDTH || width.max(height) < MIN_HD_HEIGHT;
    if low_quality {
        return Err(anyhow!(
            "TTSave returned low quality {width}x{height}; expected at least {MIN_HD_WIDTH}x{MIN_HD_HEIGHT}"
        ));
    }
    fs::rename(&downloaded, target).context("publish completed TTSave MP4")?;
    Log::info(format!(
        "[ttsave-download] video {video_id}: archived HD {width}x{height}, {bytes} bytes"
    ));
    Ok(bytes)
}

/// Documentaves exposes a clear HD result link, but redirects the browser to a
/// media URL rather than reliably emitting a Chrome download in every setup.
/// It remains a fallback until that response becomes an MP4 download.
fn download_video_from_documentaves(
    session: &BrowserSession,
    video_url: &str,
    video_id: i64,
    _target: &Path,
) -> Result<u64> {
    let tab = session.tab()?;
    tab.navigate_to("https://documentaves.com.co")?;
    tab.wait_for_element_with_custom_timeout("input", Duration::from_secs(30))?;
    let url_json = serde_json::to_string(video_url)?;
    let entered = tab.evaluate(&format!(r#"(() => {{ const input = document.querySelector('input[placeholder*="Paste TikTok video URL"]'); if (!input) return false; const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; setter.call(input, {url_json}); input.dispatchEvent(new Event('input', {{ bubbles: true }})); input.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()"#), true)?.value.and_then(|value| value.as_bool()).unwrap_or(false);
    if !entered {
        return Err(anyhow!("Documentaves input was not found"));
    }
    let submitted = tab.evaluate(r#"(() => { const button = Array.from(document.querySelectorAll('button')).find(b => b.innerText.trim() === 'Download'); if (!button) return false; button.click(); return true; })()"#, true)?.value.and_then(|value| value.as_bool()).unwrap_or(false);
    if !submitted {
        return Err(anyhow!("Documentaves Download button was not found"));
    }
    let ready_deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < ready_deadline {
        let hd_link = tab.evaluate(r#"(() => Array.from(document.querySelectorAll('a')).find(a => a.innerText.includes('Download [HD] NO_WATERMARK'))?.href || null)()"#, true)?.value.and_then(|value| value.as_str().map(str::to_owned));
        if let Some(href) = hd_link {
            return Err(anyhow!(
                "Documentaves exposed its HD link for video {video_id}, but its redirect does not produce a reliable browser download yet ({href})"
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(anyhow!("Documentaves HD link was not found"))
}

fn wait_for_provider_download(
    download_dir: &Path,
    video_id: i64,
    provider: &str,
) -> Result<PathBuf> {
    let started = Instant::now();
    while started.elapsed() < PROVIDER_DOWNLOAD_TIMEOUT {
        let files = fs::read_dir(download_dir)
            .with_context(|| format!("inspect {provider} download directory"))?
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
                "[{}-download] video {video_id}: Chrome saved {}",
                provider.to_ascii_lowercase(),
                path.display()
            ));
            return Ok(path);
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(anyhow!(
        "{provider} did not finish a Chrome download within {}s (directory: {})",
        PROVIDER_DOWNLOAD_TIMEOUT.as_secs(),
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
                    crate::discord::enqueue_download(video);
                }
                record_resolution(video);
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
            crate::discord::enqueue_download(video);
            record_resolution(video);
        }
    }
    Ok(())
}

fn record_resolution(video: &mut Video) {
    if let Err(error) = video.record_file_resolution() {
        Log::error(format!(
            "Video {} downloaded, but its resolution could not be recorded: {error:#}",
            video.id
        ));
    }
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
