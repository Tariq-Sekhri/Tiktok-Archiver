use crate::browser::{BrowserSession, VideoCandidate};
use crate::db::logger::Log;
use crate::db::video::save_all;
use crate::db::video::DownloadStatus::Downloaded;
use crate::db::video::{Video, VIDEO_EXT};
use anyhow::{anyhow, Context, Result};
use reqwest::header::{ACCEPT, COOKIE, REFERER};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const BETWEEN_VIDEO_DELAY: Duration = Duration::from_secs(12);
const MEDIA_REQUEST_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const MIN_VIDEO_BYTES: u64 = 1024;
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn download_pending_for_source(
    session: &BrowserSession,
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

    run_download_queue(session, seen_vids, queue, source_key)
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

pub fn download_selected(
    session: &BrowserSession,
    seen_vids: &mut HashMap<String, Vec<Video>>,
    ids: &[i64],
) -> Result<()> {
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
    run_download_queue(session, seen_vids, queue, "targeted retry")
}

fn run_download_queue(
    session: &BrowserSession,
    seen_vids: &mut HashMap<String, Vec<Video>>,
    queue: Vec<(String, usize)>,
    label: &str,
) -> Result<()> {

    if queue.is_empty() {
        Log::dev(format!("[browser-download] {label}: no videos queued"));
        return Ok(());
    }

    Log::console(format!(
        "{} video(s) to download from {label}",
        queue.len()
    ));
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

        match download_video_from_browser(session, &snapshot) {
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
                if is_missing_profile_card_error(&error) {
                    let entry = &mut seen_vids.get_mut(source_key).expect("source key exists")
                        [*video_index];
                    let failures = entry.video_not_found_on_profile();
                    Log::info(format!(
                        "Video {} was not present on @{}'s loaded profile; recorded non-blocking failure {failures}",
                        snapshot.id, snapshot.username
                    ));
                } else {
                    seen_vids.get_mut(source_key).expect("source key exists")[*video_index]
                        .download_failed(&error);
                }
                Log::error(format!(
                    "browser download {} failed: {error:#}",
                    snapshot.id
                ));
                Log::console(format!(
                    "Video {} — browser download failed; it will retry next cycle",
                    snapshot.id
                ));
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
    error
        .chain()
        .any(|cause| cause.to_string().contains("was not found on its creator profile"))
}

fn download_video_from_browser(session: &BrowserSession, video: &Video) -> Result<()> {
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

    let candidates = session.video_candidates(&video.url, video.id, video.is_fav)?;
    let cookies = browser_cookie_header(session)?;
    let mut failures = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        Log::dev(format!(
            "[browser-download] video {}: trying candidate {}/{} source={} mime={}",
            video.id,
            index + 1,
            candidates.len(),
            candidate.source,
            candidate.mime_type
        ));
        match save_candidate(candidate, &video.url, &cookies, &target) {
            Ok(bytes) => {
                Log::dev(format!(
                    "[browser-download] video {}: candidate {} saved {} bytes",
                    video.id,
                    index + 1,
                    bytes
                ));
                return Ok(());
            }
            Err(error) => failures.push(format!(
                "candidate {} ({}, {}): {error:#}",
                index + 1,
                candidate.source,
                candidate.mime_type
            )),
        }
    }

    Err(anyhow!(
        "all {} browser media candidates failed:\n{}",
        candidates.len(),
        failures.join("\n")
    ))
}

fn browser_cookie_header(session: &BrowserSession) -> Result<String> {
    let cookies = session
        .tab()?
        .get_cookies()
        .context("read browser cookies")?;
    Ok(cookies
        .into_iter()
        .filter(|cookie| cookie.domain.contains("tiktok.com"))
        .map(|cookie| format!("{}={}", cookie.name, cookie.value))
        .collect::<Vec<_>>()
        .join("; "))
}

fn save_candidate(
    candidate: &VideoCandidate,
    referer: &str,
    cookies: &str,
    target: &Path,
) -> Result<u64> {
    let client = reqwest::blocking::Client::builder()
        .timeout(MEDIA_REQUEST_TIMEOUT)
        .user_agent(BROWSER_USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()?;
    let mut request = client
        .get(&candidate.url)
        .header(ACCEPT, "video/mp4,video/*;q=0.9,*/*;q=0.5")
        .header(REFERER, referer);
    if !cookies.is_empty() {
        request = request.header(COOKIE, cookies);
    }
    let mut response = request.send().context("request browser media URL")?;
    if !response.status().is_success() {
        return Err(anyhow!("media server returned HTTP {}", response.status()));
    }

    let part_path = target.with_extension(format!("{VIDEO_EXT}.part"));
    if part_path.exists() {
        fs::remove_file(&part_path).context("remove stale partial video")?;
    }
    let write_result = (|| -> Result<u64> {
        let mut file = fs::File::create(&part_path).context("create partial video")?;
        let bytes = std::io::copy(&mut response, &mut file).context("stream browser media")?;
        file.flush()?;
        file.sync_all()?;
        validate_mp4(&part_path, bytes)?;
        fs::rename(&part_path, target).context("publish completed browser video")?;
        Ok(bytes)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&part_path);
    }
    write_result
}

fn validate_mp4(path: &Path, bytes: u64) -> Result<()> {
    if bytes < MIN_VIDEO_BYTES {
        return Err(anyhow!(
            "downloaded response is only {bytes} bytes, expected a video"
        ));
    }
    let mut file = fs::File::open(path)?;
    let mut header = [0u8; 64];
    let read = file.read(&mut header)?;
    if !looks_like_mp4(&header[..read]) {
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
