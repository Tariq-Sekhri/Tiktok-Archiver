use crate::db::config::load_config;
use crate::db::logger::Log;
use crate::db::{atomic_write_text, ensure_file, state_dir};
use anyhow::{Context, Error, Result};
use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone, Copy)]
pub enum DownloadStatus {
    Downloaded,
    NotDownloaded,
    DownloadFailed(u8),
}
pub fn serialize_download_date<S>(
    opt: &Option<NaiveDateTime>,
    s: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match opt {
        Some(dt) => s.serialize_str(&dt.format("%Y-%m-%d %I:%M:%S %p").to_string()),
        None => s.serialize_none(),
    }
}
pub fn deserialize_download_date<'de, D>(
    d: D,
) -> std::result::Result<Option<NaiveDateTime>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt: Option<String> = Option::deserialize(d)?;
    match opt {
        None => Ok(None),
        Some(s) => {
            if s.len() == 10 {
                NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                    .map_err(serde::de::Error::custom)
                    .and_then(|d| {
                        d.and_hms_opt(0, 0, 0)
                            .map(Some)
                            .ok_or_else(|| serde::de::Error::custom("invalid date"))
                    })
            } else if s.contains('T') {
                NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S")
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            } else {
                NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %I:%M:%S %p")
                    .map(Some)
                    .map_err(serde::de::Error::custom)
            }
        }
    }
}
pub const VIDEO_EXT: &str = "mp4";
pub const MAX_DOWNLOAD_FAILURES: u8 = 5;

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone, Copy)]
pub struct VideoResolution {
    pub width: u16,
    pub height: u16,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct Video {
    pub url: String,
    pub id: i64,
    pub username: String,
    #[serde(default)]
    pub is_fav: bool,
    pub download_status: DownloadStatus,
    #[serde(default = "default_source_available")]
    pub source_available: bool,
    #[serde(default)]
    pub browser_download_attempted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<VideoResolution>,
    #[serde(
        serialize_with = "serialize_download_date",
        deserialize_with = "deserialize_download_date"
    )]
    pub download_date: Option<NaiveDateTime>,
}
fn default_source_available() -> bool {
    true
}

impl Video {
    pub fn new(url: String, video_id: i64, username: String) -> Self {
        Self {
            url,
            id: video_id,
            username,
            is_fav: false,
            download_status: DownloadStatus::NotDownloaded,
            source_available: true,
            browser_download_attempted: false,
            resolution: None,
            download_date: None,
        }
    }

    pub fn record_file_resolution(&mut self) -> Result<()> {
        let path = self.file_path()?;
        self.resolution =
            mp4_dimensions(&path)?.map(|(width, height)| VideoResolution { width, height });
        Ok(())
    }
    pub fn is_pending(&self) -> bool {
        if !self.source_available {
            return false;
        }
        match self.download_status {
            DownloadStatus::Downloaded => false,
            DownloadStatus::NotDownloaded => true,
            DownloadStatus::DownloadFailed(failed_count) => failed_count < MAX_DOWNLOAD_FAILURES,
        }
    }

    pub fn file_path(&self) -> Result<PathBuf> {
        let config = load_config()?;
        Ok(PathBuf::from(&config.download_dir)
            .join(config.video_folder(&self.username, self.is_fav))
            .join(format!("{}.{}", self.id, VIDEO_EXT)))
    }
    pub fn download_failed(&mut self, e: &Error) -> u8 {
        self.browser_download_attempted = true;
        let failures = match self.download_status {
            DownloadStatus::Downloaded => {
                Log::critical_fail("download failed on a video already download??".to_string());
            }
            DownloadStatus::NotDownloaded => 1,
            DownloadStatus::DownloadFailed(n) => n.saturating_add(1),
        };
        self.download_status = DownloadStatus::DownloadFailed(failures);
        if failures < MAX_DOWNLOAD_FAILURES {
            // A SnapTik handoff can fail transiently even when the creator post
            // is still available. Keep it eligible for a later monitored retry
            // instead of treating that source failure as a missing TikTok post.
            Log::error(format!(
                "Video {} from @{} has {} SnapTik download failure(s); it remains retryable: {e:#}",
                self.id, self.username, failures
            ));
        } else {
            // Desktop automatic retries stop permanently at five failures.
            // An explicit Retry action can still reset this unavailable record.
            self.source_available = false;
            Log::error(format!(
                "Video {} from @{} assumed unavailable after maximum download failures ({}/{MAX_DOWNLOAD_FAILURES}); automatic retries stopped: {e:#}",
                self.id, self.username, failures
            ));
        }
        failures
    }

    pub fn video_not_found_on_profile(&mut self) -> u8 {
        self.browser_download_attempted = true;
        let failures = match self.download_status {
            DownloadStatus::Downloaded => 0,
            DownloadStatus::NotDownloaded => 1,
            DownloadStatus::DownloadFailed(n) => n.saturating_add(1),
        };
        self.download_status = DownloadStatus::DownloadFailed(failures);
        // The loaded profile has passed this globally increasing post ID, so
        // the post is no longer available from its source profile.
        self.source_available = false;
        failures
    }
}

/// Extract dimensions from ISO-BMFF AVC/HEVC visual sample entries without a
/// separate ffprobe dependency. Desktop upgrade providers can place metadata at
/// the end of an MP4, so inspect a bounded 2 MiB at either end instead of loading
/// the entire video. Existing front-metadata files retain the fast path.
pub fn mp4_dimensions(path: &Path) -> Result<Option<(u16, u16)>> {
    const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
    let mut file = fs::File::open(path).context("open MP4 video dimensions")?;
    let length = file.metadata()?.len();
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_METADATA_BYTES)
        .read_to_end(&mut bytes)
        .context("read MP4 video dimensions")?;
    if let Some(dimensions) = dimensions_in_metadata(&bytes) {
        return Ok(Some(dimensions));
    }
    if length > MAX_METADATA_BYTES {
        bytes.clear();
        file.seek(SeekFrom::Start(length.saturating_sub(MAX_METADATA_BYTES)))?;
        file.take(MAX_METADATA_BYTES).read_to_end(&mut bytes)?;
        return Ok(dimensions_in_metadata(&bytes));
    }
    Ok(None)
}

fn dimensions_in_metadata(bytes: &[u8]) -> Option<(u16, u16)> {
    for index in 4..bytes.len().saturating_sub(32) {
        if !matches!(&bytes[index..index + 4], b"avc1" | b"hvc1" | b"hev1") {
            continue;
        }
        let width = u16::from_be_bytes([bytes[index + 28], bytes[index + 29]]);
        let height = u16::from_be_bytes([bytes[index + 30], bytes[index + 31]]);
        if width > 0 && height > 0 {
            return Some((width, height));
        }
    }
    None
}

pub fn videos_file() -> Result<PathBuf> {
    let path = state_dir().join("seen_videos.json");
    ensure_file(&path, "{}\n")?;
    Ok(path)
}

// Desktop threads/processes keep a baseline so saves apply only their own edits.
// The OS lock is released even when Pause terminates a worker mid-operation.
type VideoMap = HashMap<String, Vec<Video>>;
thread_local! {
    static SQLITE_BASELINE: std::cell::RefCell<Option<crate::db::storage::VideoBaseline>> = const { std::cell::RefCell::new(None) };
    static SAVE_BASELINE: std::cell::RefCell<Option<VideoMap>> = const { std::cell::RefCell::new(None) };
}
fn desktop_store() -> bool { std::env::var_os("TTA_DATA_DIR").is_some() }
fn store_lock() -> Result<fs::File> {
    fs::create_dir_all(state_dir())?;
    let lock = fs::File::options().read(true).write(true).create(true).truncate(false)
        .open(state_dir().join("seen_videos.lock"))?;
    lock.lock().context("lock video database")?;
    Ok(lock)
}

/// Desktop library reads do not retain a save baseline or duplicate the map.
pub fn read_snapshot() -> Result<HashMap<String, Vec<Video>>> {
    let path = videos_file()?;
    if crate::db::storage::managed(&path) { return crate::db::storage::load_videos(&path); }
    serde_json::from_slice(&crate::db::read_bytes(path)?).context("Error loading videos")
}

pub fn load_all() -> Result<HashMap<String, Vec<Video>>> {
    let guard = if desktop_store() { Some(store_lock()?) } else { None };
    // Desktop reads stream SQLite records directly into the working map.
    let mut videos = read_snapshot()?;
    if crate::db::storage::managed(&videos_file()?) {
        let baseline = crate::db::storage::video_baseline(&videos)?;
        SQLITE_BASELINE.with(|slot| *slot.borrow_mut() = Some(baseline));
    } else if desktop_store() { SAVE_BASELINE.with(|baseline| *baseline.borrow_mut() = Some(videos.clone())); }
    drop(guard);
    // Retire exhausted records from older desktop versions before the legacy
    // migration can re-enable them. Keep downloaded files and metadata intact.
    let mut retired = 0usize;
    for video in videos.values_mut().flatten() {
        if matches!(video.download_status, DownloadStatus::DownloadFailed(n) if n >= MAX_DOWNLOAD_FAILURES)
            && (video.source_available || !video.browser_download_attempted)
        {
            video.source_available = false;
            video.browser_download_attempted = true;
            retired += 1;
        }
    }
    let migrated = reenable_legacy_browser_retries(&mut videos);
    // User confirmations are authoritative even if an active worker saved an
    // older video snapshot after the desktop confirmed the source unavailable.
    let confirmed = confirmed_unavailable()?;
    for video in videos.values_mut().flatten() {
        if confirmed.contains(&video.id.to_string()) && video.download_status != DownloadStatus::Downloaded {
            video.source_available = false;
            video.browser_download_attempted = true;
        }
    }
    if migrated > 0 {
        Log::info(format!(
            "Re-enabled {migrated} legacy downloader failure(s) for one browser-download attempt"
        ));
    }
    if retired > 0 {
        Log::info(format!("Assumed {retired} exhausted video(s) unavailable; automatic retries stopped"));
    }
    if migrated > 0 || retired > 0 {
        save_all(&videos)?;
    }
    Ok(videos)
}

// Separate confirmations prevent active desktop worker snapshots overwriting
// the user's decision. An explicit Retry removes the ID from this file.
pub fn confirmed_unavailable() -> Result<HashSet<String>> {
    let path = state_dir().join("confirmed_unavailable.json");
    if !crate::db::data_exists(&path)? { return Ok(HashSet::new()); }
    serde_json::from_slice(&crate::db::read_bytes(path)?).context("load unavailable confirmations")
}

pub fn save_unavailable_confirmations(ids: &HashSet<String>) -> Result<()> {
    atomic_write_text(&state_dir().join("confirmed_unavailable.json"), &serde_json::to_string(ids)?)
}

fn reenable_legacy_browser_retries(videos: &mut HashMap<String, Vec<Video>>) -> usize {
    let mut migrated = 0usize;
    for video in videos.values_mut().flat_map(|videos| videos.iter_mut()) {
        if !video.browser_download_attempted
            && !video.source_available
            && matches!(video.download_status, DownloadStatus::DownloadFailed(_))
        {
            video.source_available = true;
            video.download_status = DownloadStatus::DownloadFailed(1);
            migrated += 1;
        }
    }
    migrated
}

pub fn save_all(map: &HashMap<String, Vec<Video>>) -> Result<()> {
    // SQLite commits only edited rows, preserving concurrent desktop/worker
    // field changes without rereading or rewriting the entire archive.
    let path = videos_file()?;
    if crate::db::storage::managed(&path) {
        return SQLITE_BASELINE.with(|slot| {
            let next = crate::db::storage::save_videos(&path, map, slot.borrow().as_ref())?;
            *slot.borrow_mut() = Some(next);
            Ok(())
        });
    }
    let guard = if desktop_store() { Some(store_lock()?) } else { None };
    let path = videos_file()?;
    let mut merged;
    let output = if desktop_store() {
        merged = serde_json::from_slice::<VideoMap>(&crate::db::read_bytes(&path)?)?;
        SAVE_BASELINE.with(|baseline| {
            let baseline = baseline.borrow();
            for (source, videos) in map {
                let previous = baseline.as_ref().and_then(|old| old.get(source));
                let previous: HashMap<_, _> = previous.into_iter().flatten().map(|v| (v.id, v)).collect();
                let current = merged.entry(source.clone()).or_default();
                let positions: HashMap<_, _> = current.iter().enumerate().map(|(i, v)| (v.id, i)).collect();
                for incoming in videos {
                    let old = previous.get(&incoming.id).copied();
                    if old == Some(incoming) { continue; }
                    if let Some(index) = positions.get(&incoming.id) {
                        let existing = &mut current[*index];
                        if let Some(old) = old {
                            // Merge fields independently: a resolution scan cannot undo a download.
                            macro_rules! edit { ($field:ident) => { if incoming.$field != old.$field { existing.$field = incoming.$field.clone(); } }; }
                            edit!(url); edit!(username); edit!(is_fav); edit!(download_status);
                            edit!(source_available); edit!(browser_download_attempted);
                            edit!(resolution); edit!(download_date);
                        }
                        // Rediscovery of an existing ID must keep its saved download state.
                    } else if old.is_none() { current.push(incoming.clone()); }
                }
            }
            if let Some(previous) = baseline.as_ref() {
                for (source, videos) in previous {
                    if let Some(current) = merged.get_mut(source) {
                        let old_ids: HashSet<_> = videos.iter().map(|v| v.id).collect();
                        let next_ids: HashSet<_> = map.get(source).into_iter().flatten().map(|v| v.id).collect();
                        current.retain(|v| !old_ids.contains(&v.id) || next_ids.contains(&v.id));
                    }
                }
            }
        });
        &merged
    } else { map };
    let json = if cfg!(debug_assertions) {
        serde_json::to_string_pretty(output)?
    } else {
        serde_json::to_string(output)?
    };
    atomic_write_text(&path, &json)?;
    if desktop_store() { SAVE_BASELINE.with(|baseline| *baseline.borrow_mut() = Some(map.clone())); }
    drop(guard);
    Ok(())
}

pub fn append_videos(
    map: &mut HashMap<String, Vec<Video>>,
    username: &str,
    vids: &[Video],
) -> usize {
    let user_vids = map.entry(username.to_string()).or_default();
    let mut existing_ids: HashSet<i64> = user_vids.iter().map(|v| v.id).collect();
    let mut added = 0;
    for vid in vids {
        if existing_ids.insert(vid.id) {
            user_vids.push(vid.clone());
            added += 1;
        }
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_unavailable_video_gets_one_browser_retry() {
        let mut video = Video::new(
            "https://www.tiktok.com/@person/video/123".to_string(),
            123,
            "person".to_string(),
        );
        video.download_status = DownloadStatus::DownloadFailed(5);
        video.source_available = false;
        let mut videos = HashMap::from([("person".to_string(), vec![video])]);

        assert_eq!(reenable_legacy_browser_retries(&mut videos), 1);
        let migrated = &videos["person"][0];
        assert_eq!(migrated.download_status, DownloadStatus::DownloadFailed(1));
        assert!(migrated.source_available);

        let attempted = {
            let video = &mut videos.get_mut("person").unwrap()[0];
            video.browser_download_attempted = true;
            video.download_status = DownloadStatus::DownloadFailed(2);
            video.source_available = false;
            video.clone()
        };
        assert!(attempted.browser_download_attempted);
        assert!(!attempted.source_available);
        assert_eq!(reenable_legacy_browser_retries(&mut videos), 0);
    }
}
