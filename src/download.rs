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

// Desktop provider selection restores the historical yt-dlp route without
// replacing the queue's retry, hardlink, or Discord completion handling.
mod ytdlp;

/// Desktop Story archiving: video Stories whose exact item data cannot be read
/// fall back to the existing yt-dlp installer and disposable cookie export.
/// Stories never enter this module's MP4 queue, retries, or Discord uploads.
pub fn download_story_video_with_ytdlp(url: &str, id: i64, target: &Path) -> Result<u64> {
    ytdlp::download(url, id, target)
}

const BETWEEN_VIDEO_DELAY: Duration = Duration::from_secs(12);
const MIN_VIDEO_BYTES: u64 = 1024;
const PROVIDER_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(75);
// TTSave spends ~20s server-side before sending each MP4. Measured on
// 2026-10-05: 1 request ≈ 22s/video, 3 concurrent ≈ 12s/video, 6 concurrent
// ≈ 15s/video (its workers saturate). Three keeps the win without hammering it.
const TTSAVE_HTTP_WORKERS: usize = 3;
const TTSAVE_HTTP_TIMEOUT: Duration = Duration::from_secs(150);
const TTSAVE_AJAX: &str = "https://ttsave.net/wp-admin/admin-ajax.php";
// TTSave answered but refused this video. The browser flow asks the same
// endpoint, so replaying it in Chrome only burns ~75s per broken video.
const TTSAVE_REJECTED: &str = "TTSave rejected the video";
const HTTP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

#[derive(Clone, Copy, Debug)]
enum DownloadProvider {
    YtDlp,
    TTSave,
    Documentaves,
}

impl DownloadProvider {
    fn name(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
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
            "yt-dlp" | "ytdlp" => providers.push(DownloadProvider::YtDlp),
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
            "No enabled download providers. Select yt-dlp, ttsave, and/or documentaves"
        ));
    }
    Ok(providers)
}

// Desktop queue runs beside discovery and through poll cooldowns. Reload
// between bounded batches; keep existing providers, hardlinks and Discord.
pub fn continuous_queue() {
    let mut retry_after = HashMap::<i64, Instant>::new();
    let mut loaded: Option<(Instant, Option<StoreStamp>)> = None;
    Log::info("independent download queue started".into());
    loop {
        if std::env::var_os("TTA_DESKTOP_CONTROL").is_some_and(|root|
            PathBuf::from(root).join("stop").exists()) { return; }
        // Desktop: re-parsing the multi-MB video store every second kept the
        // disk busy while idle. Reload only when the store changes, a retry
        // deadline expires, or the fallback interval picks up external files.
        let stamp = store_stamp();
        let retry_due = retry_after.values().any(|deadline| *deadline <= Instant::now());
        if !retry_due && loaded.as_ref().is_some_and(|(at, previous)|
            *previous == stamp && at.elapsed() < IDLE_QUEUE_RELOAD) {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        loaded = Some((Instant::now(), stamp));
        let result = (|| -> Result<()> {
            let mut seen = crate::db::video::load_all()?;
            let before_links = seen.clone();
            propagate_hardlinks(&mut seen)?;
            if seen != before_links { save_all(&seen)?; }
            let now = Instant::now();
            // A manual Retry resets a video to NotDownloaded; it must not wait
            // out the automatic backoff left by its earlier failures.
            let reset: std::collections::HashSet<i64> = seen.values().flatten()
                .filter(|video| video.download_status == crate::db::video::DownloadStatus::NotDownloaded)
                .map(|video| video.id).collect();
            retry_after.retain(|id, deadline| *deadline > now && !reset.contains(id));
            let mut queue: Vec<_> = seen.iter().flat_map(|(source, videos)| {
                videos.iter().enumerate().filter(|(_, v)| v.is_pending()
                    && !retry_after.contains_key(&v.id))
                    .map(|(index, v)| (v.id, source.clone(), index)).collect::<Vec<_>>()
            }).collect();
            queue.sort_by_key(|(id, _, _)| *id);
            queue.dedup_by_key(|(id, _, _)| *id);
            queue.truncate(TTSAVE_HTTP_WORKERS);
            if queue.is_empty() { return Ok(()); }
            let ids: Vec<_> = queue.iter().map(|(id, _, _)| *id).collect();
            let result = run_download_queue(&mut seen,
                queue.into_iter().map(|(_, source, index)| (source, index)).collect(),
                "independent queue");
            for id in ids {
                let failures = seen.values().flatten().find(|video| video.id == id)
                    .and_then(|video| match video.download_status {
                        crate::db::video::DownloadStatus::DownloadFailed(n) if video.is_pending() => Some(n),
                        _ => None,
                    })
                    .unwrap_or(0);
                retry_after.insert(id, Instant::now() + retry_delay(failures));
            }
            result
        })();
        if let Err(error) = result { Log::error(format!("independent download queue: {error:#}")); }
        std::thread::sleep(Duration::from_secs(1));
    }
}

const IDLE_QUEUE_RELOAD: Duration = Duration::from_secs(30);

/// Desktop: a fixed 60s retry let all five automatic attempts happen within
/// minutes, so a short network or provider outage permanently retired every
/// pending video. Back off by attempt so five failures span about 8.5 hours.
fn retry_delay(failures: u8) -> Duration {
    Duration::from_secs(match failures {
        0 => 60,
        1 => 5 * 60,
        2 => 30 * 60,
        3 => 2 * 60 * 60,
        _ => 6 * 60 * 60,
    })
}
type StoreStamp = (Option<std::time::SystemTime>, u64);

fn store_stamp() -> Option<StoreStamp> {
    let metadata = fs::metadata(crate::db::video::videos_file().ok()?).ok()?;
    Some((metadata.modified().ok(), metadata.len()))
}

/// Manual desktop requests become durable Pending state without stopping discovery.
pub fn queue_selected(ids: &[i64]) -> Result<()> {
    let mut seen = crate::db::video::load_all()?;
    let mut confirmed = crate::db::video::confirmed_unavailable()?;
    for id in ids { confirmed.remove(&id.to_string()); }
    crate::db::video::save_unavailable_confirmations(&confirmed)?;
    for video in seen.values_mut().flatten().filter(|v| ids.contains(&v.id)) {
        if !video.file_path()?.is_file() {
            video.download_status = crate::db::video::DownloadStatus::NotDownloaded;
            video.source_available = true;
            video.browser_download_attempted = false;
            video.resolution = None;
            video.download_date = None;
        }
    }
    save_all(&seen)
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

// A creator profile that cannot be opened blocks every pending video in its
// queue. Desktop health and retry limits must count that failed attempt too.
pub fn record_pending_profile_failure(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    source: &str,
    error: &anyhow::Error,
) -> Result<()> {
    if let Some(videos) = seen_vids.get_mut(source) {
        for video in videos.iter_mut().filter(|video| video.is_pending()) {
            video.download_failed(error);
        }
        save_all(seen_vids).context("save pending profile failure attempts")?;
    }
    Ok(())
}

pub fn download_selected(seen_vids: &mut HashMap<String, Vec<Video>>, ids: &[i64]) -> Result<()> {
    // Manual Retry restores the video to Failed/Pending and automatic retries.
    let mut confirmed = crate::db::video::confirmed_unavailable()?;
    let previous_count = confirmed.len();
    for id in ids { confirmed.remove(&id.to_string()); }
    if confirmed.len() != previous_count {
        crate::db::video::save_unavailable_confirmations(&confirmed)?;
    }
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
    // Persist Pending before network work, so Missing does not reappear while
    // the desktop retry worker starts or a provider takes time to respond.
    save_all(seen_vids).context("save queued retry state")?;
    run_download_queue(seen_vids, queue, "targeted retry")
}

fn run_download_queue(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    queue: Vec<(String, usize)>,
    label: &str,
) -> Result<()> {
    // Re-read confirmations before starting queued network work.
    let confirmed = crate::db::video::confirmed_unavailable()?;
    let queue: Vec<_> = queue.into_iter().filter(|(source, index)| {
        seen_vids.get(source).and_then(|videos| videos.get(*index))
            .is_none_or(|video| !confirmed.contains(&video.id.to_string()))
    }).collect();
    if queue.is_empty() {
        Log::dev(format!("[browser-download] {label}: no videos queued"));
        return Ok(());
    }

    let providers = configured_providers()?;
    // Desktop health must include failed downloads in the full check result.
    // Drain the same queue and persist every attempt before reporting errors.
    let mut errors = Vec::new();
    // Keep this browser separate from the signed-in TikTok session. TikTok is
    // used for discovery only; public providers receive the exact post URL.
    Log::console(format!("{} video(s) to download from {label}", queue.len()));
    // Fast path: fetch TTSave MP4s over plain HTTP, several at once, without
    // Chrome. Anything it cannot finish falls through to the unchanged browser
    // flow below, which still owns retry/failure accounting.
    // Only batch the first provider: choosing yt-dlp first must actually try
    // it before TTSave, and later providers remain fallbacks for that item.
    let (queue, rejected_by_ttsave) = if matches!(providers.first(), Some(DownloadProvider::TTSave)) {
        download_queue_over_http(seen_vids, queue, providers.iter().any(|p| matches!(p, DownloadProvider::YtDlp)), &mut errors)?
    } else {
        (queue, std::collections::HashSet::new())
    };
    for (queue_index, (source_key, video_index)) in queue.iter().enumerate() {
        let started = Instant::now();
        let snapshot = seen_vids
            .get(source_key)
            .and_then(|videos| videos.get(*video_index))
            .cloned()
            .ok_or_else(|| anyhow!("queued video disappeared from {source_key}"))?;
        // A hard-linked copy of a video finished on the fast path is done.
        if snapshot.download_status == Downloaded {
            continue;
        }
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
        let item_providers: Vec<_> = providers.iter().copied().filter(|provider| {
            !rejected_by_ttsave.contains(&snapshot.id) || !matches!(provider, DownloadProvider::TTSave)
        }).collect();
        match download_video_from_providers(&snapshot, &item_providers) {
            Ok(fresh_download) => record_downloaded(seen_vids, source_key, *video_index, &snapshot, started, fresh_download)?,
            Err(error) => {
                if !is_missing_profile_card_error(&error) {
                    errors.push(format!("video {}: {error:#}", snapshot.id));
                }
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
        // Clear the desktop's browser-blocked state only after durable progress.
        if seen_vids[source_key][*video_index].download_status == Downloaded {
            crate::db::poll_health::record_download_success();
        }
        // Release Chrome before the inter-video delay, not after it.
        if queue_index + 1 < queue.len() {
            Log::dev(format!(
                "[browser-download] waiting {}s before the next video",
                BETWEEN_VIDEO_DELAY.as_secs()
            ));
            std::thread::sleep(BETWEEN_VIDEO_DELAY);
        }
    }
    if errors.is_empty() || std::env::var_os("TTA_DESKTOP_CONTROL").is_none() {
        Ok(())
    } else {
        Err(anyhow!("{} download(s) failed: {}", errors.len(), errors.join("\n")))
    }
}

fn record_downloaded(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    source_key: &str,
    video_index: usize,
    snapshot: &Video,
    started: Instant,
    fresh_download: bool,
) -> Result<()> {
    let entry = &mut seen_vids.get_mut(source_key).expect("source key exists")[video_index];
    entry.download_status = Downloaded;
    entry.source_available = true;
    entry.browser_download_attempted = true;
    entry.download_date = Some(chrono::Local::now().naive_local());
    record_resolution(entry);
    // Desktop reconciliation must never turn an archived file into a Discord
    // upload. Only an actual provider transfer authorizes a new upload.
    if fresh_download { crate::discord::enqueue_download(entry); }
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
    Ok(())
}

/// Downloads every queued video it can over direct HTTP with a small worker
/// pool. Workers only touch the network and their own temp files; this thread
/// applies each result to the database as it arrives, so state handling and
/// crash-safety match the browser loop. Returns the items still to download.
fn download_queue_over_http(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    queue: Vec<(String, usize)>,
    has_fallback: bool,
    errors: &mut Vec<String>,
) -> Result<(Vec<(String, usize)>, std::collections::HashSet<i64>)> {
    let mut jobs = Vec::new();
    let mut leftover = Vec::new();
    let mut rejected = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    for (source_key, index) in queue {
        let video = seen_vids
            .get(&source_key)
            .and_then(|videos| videos.get(index))
            .cloned()
            .ok_or_else(|| anyhow!("queued video disappeared from {source_key}"))?;
        let target = video.file_path()?;
        // Existing files/links and duplicate IDs stay on the browser loop,
        // which links them without a network request.
        if target.is_file() || existing_video_path(&video)?.is_some() || !ids.insert(video.id) {
            leftover.push((source_key, index));
        } else {
            jobs.push((source_key, index, video, target));
        }
    }
    if jobs.is_empty() {
        return Ok((leftover, rejected));
    }
    Log::dev(format!(
        "[ttsave-http] downloading {} video(s) with {TTSAVE_HTTP_WORKERS} workers",
        jobs.len()
    ));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| -> Result<()> {
        for _ in 0..TTSAVE_HTTP_WORKERS.min(jobs.len()) {
            let sender = sender.clone();
            let (jobs, next) = (&jobs, &next);
            scope.spawn(move || {
                let client = match ttsave_http_client() {
                    Ok(client) => Some(client),
                    Err(error) => {
                        Log::error(format!("[ttsave-http] client setup failed: {error:#}"));
                        None
                    }
                };
                loop {
                    let job = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some((_, _, video, target)) = jobs.get(job) else {
                        break;
                    };
                    let started = Instant::now();
                    let result = match &client {
                        Some(client) => download_video_from_ttsave_http(client, &video.url, video.id, target),
                        None => Err(anyhow!("TTSave HTTP client unavailable")),
                    };
                    if sender.send((job, started, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (job, started, result) in receiver {
            let (source_key, index, snapshot, _) = &jobs[job];
            match result {
                Ok(bytes) => {
                    Log::info(format!(
                        "Video {} downloaded through TTSave direct ({bytes} bytes)",
                        snapshot.id
                    ));
                    record_downloaded(seen_vids, source_key, *index, snapshot, started, true)?;
                    save_all(seen_vids).context("save database after direct download")?;
                    crate::db::poll_health::record_download_success();
                }
                Err(error) if error.chain().any(|cause| cause.to_string().starts_with(TTSAVE_REJECTED))
                    && !has_fallback => {
                    errors.push(format!("video {}: {error:#}", snapshot.id));
                    // Same retry accounting as a failed browser attempt.
                    let entry = &mut seen_vids.get_mut(source_key).expect("source key exists")[*index];
                    let failures = entry.download_failed(&error);
                    Log::error(format!(
                        "browser download {} failed (attempt {failures}/{}): {error:#}",
                        snapshot.id,
                        crate::db::video::MAX_DOWNLOAD_FAILURES
                    ));
                    save_all(seen_vids).context("save database after direct download failure")?;
                }
                Err(error) => {
                    // A rejected TTSave item goes straight to another enabled
                    // provider (including yt-dlp), without replaying its denial
                    // in Chrome or charging a second failure to the queue.
                    if error.chain().any(|cause| cause.to_string().starts_with(TTSAVE_REJECTED)) {
                        rejected.insert(snapshot.id);
                    }
                    Log::error(format!(
                        "[ttsave-http] video {} failed, falling back to browser: {error:#}",
                        snapshot.id
                    ));
                    leftover.push((source_key.clone(), *index));
                }
            }
        }
        Ok(())
    })?;
    Ok((leftover, rejected))
}

fn ttsave_http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .cookie_store(true)
        .user_agent(HTTP_USER_AGENT)
        .timeout(TTSAVE_HTTP_TIMEOUT)
        .build()
        .context("build TTSave HTTP client")
}

/// The same requests TTSave's own page makes: read its nonce, `tktdl_fetch`
/// the post for a token, then GET `tktdl_download_mp4`, which streams the MP4.
fn download_video_from_ttsave_http(
    client: &reqwest::blocking::Client,
    video_url: &str,
    video_id: i64,
    target: &Path,
) -> Result<u64> {
    let page = client
        .get("https://ttsave.net/")
        .send()?
        .error_for_status()?
        .text()?;
    let nonce = regex::Regex::new(r#"tktdl_ajax\s*=\s*\{[^}]*"nonce":"([^"]+)""#)
        .unwrap()
        .captures(&page)
        .map(|captures| captures[1].to_string())
        .ok_or_else(|| anyhow!("TTSave page has no request nonce"))?;
    let form = reqwest::blocking::multipart::Form::new()
        .text("action", "tktdl_fetch")
        .text("nonce", nonce.clone())
        .text("url", video_url.to_string());
    let fetched: serde_json::Value = client
        .post(TTSAVE_AJAX)
        .header("Origin", "https://ttsave.net")
        .header("Referer", "https://ttsave.net/")
        .multipart(form)
        .send()?
        .error_for_status()?
        .json()
        .context("TTSave lookup returned invalid JSON")?;
    let data = &fetched["data"];
    if fetched["success"] != true {
        return Err(anyhow!("{TTSAVE_REJECTED}: lookup failed: {}", data));
    }
    if data["type"] != "video" {
        return Err(anyhow!("TTSave lookup returned type {}, not a video", data["type"]));
    }
    let token = data["token"]
        .as_str()
        .ok_or_else(|| anyhow!("TTSave lookup returned no download token"))?;
    let nonce = data["nonce"].as_str().unwrap_or(&nonce);
    let download_url = reqwest::Url::parse_with_params(
        TTSAVE_AJAX,
        &[
            ("nonce", nonce),
            ("token", token),
            ("tiktok_url", video_url),
            ("action", "tktdl_download_mp4"),
        ],
    )?;
    let mut response = client
        .get(download_url)
        .header("Referer", "https://ttsave.net/")
        .send()?
        .error_for_status()
        .context(TTSAVE_REJECTED)?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !content_type.starts_with("video/") {
        return Err(anyhow!("TTSave download returned {content_type}, not a video"));
    }
    let download_dir = crate::db::state_dir().join("provider_downloads").join("ttsave-http");
    fs::create_dir_all(&download_dir).context("create TTSave HTTP download directory")?;
    let partial = download_dir.join(format!(
        "{video_id}-{}.mp4.part",
        chrono::Local::now().timestamp_millis()
    ));
    let written = (|| -> Result<u64> {
        let mut file = fs::File::create(&partial)?;
        let bytes = response.copy_to(&mut file)?;
        file.sync_all()?;
        drop(file);
        validate_mp4(&partial, bytes)?;
        let (width, height) = mp4_dimensions(&partial)?
            .ok_or_else(|| anyhow!("TTSave MP4 has no readable video dimensions"))?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&partial, target).context("publish completed TTSave MP4")?;
        Log::info(format!(
            "[ttsave-http] video {video_id}: archived {width}x{height}, {bytes} bytes"
        ));
        Ok(bytes)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

fn is_missing_profile_card_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .to_string()
            .contains("was not found on its creator profile")
    })
}

fn download_video_from_providers(
    video: &Video,
    providers: &[DownloadProvider],
) -> Result<bool> {
    let target = video.file_path()?;
    Log::dev(format!(
        "[browser-download] video {} target={} favorite={}",
        video.id,
        target.display(),
        video.is_fav
    ));
    if target.is_file() {
        Log::info(format!("Video {} already on disk", video.id));
        return Ok(false);
    }
    if let Some(existing) = existing_video_path(video)? {
        link_video_to(existing, target, video.id)?;
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut failures = Vec::new();
    // yt-dlp works without Chrome. Launch a public browser only if the
    // configured fallback reaches a browser provider, then reuse it per item.
    let mut downloader = None;
    for provider in providers {
        let result = match provider {
            // Desktop: the Documentaves browser flow always ends in an error
            // (its HD redirect never becomes a Chrome download), yet each try
            // launched Chrome and waited up to ~55s. Skip it until it can save
            // a file; quality upgrades still use its HTTP route.
            DownloadProvider::Documentaves => {
                failures.push(format!("{}: browser download not supported yet (skipped)", provider.name()));
                continue;
            }
            DownloadProvider::YtDlp => ytdlp::download(&video.url, video.id, &target),
            _ => (|| {
                if downloader.is_none() {
                    downloader = Some(launch_public_downloader("https://ttsave.net", true)
                        .context("launch public downloader browser")?);
                }
                download_video_from_provider(downloader.as_ref().unwrap(), *provider, &video.url, video.id, &target)
            })(),
        };
        match result {
            Ok(bytes) => {
                Log::info(format!(
                    "Video {} downloaded through {} ({} bytes)",
                    video.id,
                    provider.name(),
                    bytes
                ));
                return Ok(true);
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
        DownloadProvider::YtDlp => ytdlp::download(video_url, video_id, target),
        DownloadProvider::TTSave => {
            download_video_from_ttsave(session, video_url, video_id, target)
        }
        DownloadProvider::Documentaves => {
            download_video_from_documentaves(session, video_url, video_id, target)
        }
    }
}

/// Runs the observed TTSave flow: paste URL, Search, then its own Download
/// Video link. Valid MP4s are kept at their supplied resolution.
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
    fs::rename(&downloaded, target).context("publish completed TTSave MP4")?;
    Log::info(format!(
        "[ttsave-download] video {video_id}: archived {width}x{height}, {bytes} bytes"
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
    // Desktop: read only the header instead of the whole video for this check.
    let mut header = Vec::with_capacity(64);
    std::io::Read::read_to_end(&mut std::io::Read::take(fs::File::open(path)?, 64), &mut header)?;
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
    find_existing_file_in(&download_folders()?, id)
}

// Desktop: propagate_hardlinks lists folders once per pass rather than
// reloading config and rescanning the archive root for every pending ID.
fn download_folders() -> Result<Vec<PathBuf>> {
    let download_root = PathBuf::from(crate::db::config::load_config()?.download_dir);
    if !download_root.is_dir() {
        return Ok(Vec::new());
    }
    let mut folders = Vec::new();
    for entry in fs::read_dir(download_root)? {
        let path = entry?.path();
        if path.is_dir() {
            folders.push(path);
        }
    }
    Ok(folders)
}

fn find_existing_file_in(folders: &[PathBuf], id: i64) -> Result<Option<PathBuf>> {
    let file_name = format!("{id}.{VIDEO_EXT}");
    Ok(folders
        .iter()
        .map(|folder| folder.join(&file_name))
        .find(|candidate| candidate.is_file()))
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
    if ids.is_empty() {
        return Ok(());
    }
    let folders = download_folders()?;
    for id in ids {
        if let Some(source) = find_existing_file_in(&folders, id)? {
            link_existing_source(seen_vids, id, source)?;
        }
    }
    Ok(())
}

fn propagate_hardlinks_for_id(seen_vids: &mut HashMap<String, Vec<Video>>, id: i64) -> Result<()> {
    let Some(source) = find_existing_file_for_id(id)? else {
        return Ok(());
    };
    link_existing_source(seen_vids, id, source)
}

fn link_existing_source(
    seen_vids: &mut HashMap<String, Vec<Video>>,
    id: i64,
    source: PathBuf,
) -> Result<()> {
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
                    // Existing archive reconciliation is local only, never Discord backfill.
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
            // A hardlink reuses an old download; it must never enqueue an upload.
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
    #[ignore = "requires an isolated TTA_DATA_DIR with a fake enabled Discord destination; never sends HTTP"]
    fn archive_reconciliation_never_queues_existing_files() {
        let root = PathBuf::from(std::env::var("TTA_DATA_DIR").expect("isolated test root"));
        let config = crate::db::config::load_config().unwrap();
        assert_eq!(config.discord_uploads["alice"][0].webhook_url, "https://discord.com/api/webhooks/456/test-only");
        let queue_path = root.join("state/discord_uploads.json");
        assert!(!crate::db::data_exists(&queue_path).unwrap());
        let old = Video::new(String::new(), 123, "alice".into());
        let old_path = old.file_path().unwrap();
        fs::create_dir_all(old_path.parent().unwrap()).unwrap();
        fs::write(&old_path, b"old archive fixture").unwrap();
        let mut favorite = old.clone();
        favorite.is_fav = true;
        let mut seen = HashMap::from([("alice".into(), vec![old.clone()]), ("favorite".into(), vec![favorite])]);
        propagate_hardlinks(&mut seen).unwrap();
        assert!(seen.values().flatten().all(|video| video.download_status == Downloaded));
        assert!(!crate::db::data_exists(&queue_path).unwrap(), "neither an existing target nor a new hardlink may enqueue");
        // Provider fallback also returns a distinct reuse result for both paths.
        assert!(!download_video_from_providers(&old, &[]).unwrap());
        fs::remove_file(seen["favorite"][0].file_path().unwrap()).unwrap();
        assert!(!download_video_from_providers(&seen["favorite"][0], &[]).unwrap());
        record_downloaded(&mut seen, "alice", 0, &old, Instant::now(), false).unwrap();
        assert!(!crate::db::data_exists(&queue_path).unwrap());
        let fresh = Video::new(String::new(), 124, "alice".into());
        fs::write(fresh.file_path().unwrap(), b"new download fixture").unwrap();
        seen.get_mut("alice").unwrap().push(fresh.clone());
        record_downloaded(&mut seen, "alice", 1, &fresh, Instant::now(), true).unwrap();
        let jobs: serde_json::Value = serde_json::from_slice(&crate::db::read_bytes(queue_path).unwrap()).unwrap();
        assert_eq!(jobs.as_object().unwrap().len(), 1);
        assert_eq!(jobs["456::124"]["fresh_download"], true);
        assert_eq!(jobs["456::124"]["status"], "pending");
    }

    #[test]
    fn automatic_retries_back_off_so_short_outages_do_not_exhaust_them() {
        let total: Duration = (1..crate::db::video::MAX_DOWNLOAD_FAILURES).map(retry_delay).sum();
        assert!(total >= Duration::from_secs(8 * 60 * 60));
        assert_eq!(retry_delay(0), Duration::from_secs(60));
    }

    #[test]
    fn recognizes_mp4_file_type_box() {
        let header = [0, 0, 0, 24, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm'];
        assert!(looks_like_mp4(&header));
        assert!(!looks_like_mp4(b"<!doctype html>"));
    }

    #[test]
    #[ignore = "runs the yt-dlp queue in an isolated data directory with Discord disabled"]
    fn ytdlp_queue_records_a_completed_live_download() {
        std::env::var("TTA_DATA_DIR").expect("set an isolated TTA_DATA_DIR");
        let config = crate::db::config::load_config().unwrap();
        assert_eq!(config.download_providers, ["yt-dlp"]);
        assert!(config.discord_uploads.is_empty(), "test must have no Discord destinations");
        let url = std::env::var("TTA_TEST_TIKTOK_URL").expect("set TTA_TEST_TIKTOK_URL");
        let id = url.rsplit('/').next().unwrap().parse::<i64>().unwrap();
        let username = url.split('/').find_map(|p| p.strip_prefix('@')).unwrap().to_string();
        let video = Video::new(url, id, username.clone());
        let target = video.file_path().unwrap();
        assert!(!target.exists(), "use a fresh test directory");
        let mut seen = HashMap::from([(username.clone(), vec![video])]);
        // Desktop manual downloads enter this queue inside Tokio. A missing
        // or old executable must be installed without a blocking-runtime panic.
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            download_selected(&mut seen, &[id]).unwrap();
        });
        let downloaded = &seen[&username][0];
        assert_eq!(downloaded.download_status, Downloaded);
        assert!(downloaded.download_date.is_some());
        assert!(downloaded.resolution.is_some());
        assert!(mp4_dimensions(&target).unwrap().is_some());
        let saved = crate::db::video::load_all().unwrap();
        assert_eq!(saved[&username][0].download_status, Downloaded);
    }

    #[test]
    #[ignore = "downloads one live video from TTSave into a temp directory"]
    fn ttsave_http_downloads_a_valid_mp4() {
        let url = std::env::var("TTA_TEST_TIKTOK_URL").expect("set TTA_TEST_TIKTOK_URL");
        let target = std::env::temp_dir().join(format!("tta-ttsave-http-{}.mp4", std::process::id()));
        let client = ttsave_http_client().unwrap();
        let started = Instant::now();
        let bytes = download_video_from_ttsave_http(&client, &url, 1, &target).unwrap();
        eprintln!("{bytes} bytes in {:?}", started.elapsed());
        assert!(mp4_dimensions(&target).unwrap().is_some());
        fs::remove_file(target).unwrap();
    }
}
