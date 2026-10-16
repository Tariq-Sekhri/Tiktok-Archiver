//! Downloads one Story asset from its candidate renditions and mirrors,
//! validates it, and publishes it into the creator's Story folder.
use super::media::{image_info, looks_like_mp4, MediaCandidate};
use super::model::{StoryAsset, StoryErrorKind, StoryMediaType};
use super::transfer::{self, TransferError};
use crate::db::video::mp4_dimensions;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_PHOTO_BYTES: u64 = 64 * 1024 * 1024;
const MIN_VIDEO_BYTES: u64 = 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct AssetError {
    pub kind: StoryErrorKind,
    pub message: String,
}

impl AssetError {
    fn new(kind: StoryErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into() }
    }
}

pub struct Archiver {
    client: reqwest::blocking::Client,
    cookie_header: String,
    pub folder: PathBuf,
}

/// File stem for an asset: `<id>` for single-asset Stories, `<id>_<n>` otherwise.
pub fn asset_stem(story_id: &str, index: u32, total: u32) -> String {
    if total > 1 {
        format!("{story_id}_{}", index + 1)
    } else {
        story_id.to_string()
    }
}

/// Story folder inside the archive: `<download dir>/stories/<creator folder>`.
pub fn story_folder(download_dir: &Path, creator_folder: &str) -> PathBuf {
    download_dir.join("stories").join(creator_folder)
}

fn host(url: &str) -> &str {
    url.split("://").nth(1).unwrap_or("").split(['/', '?', '#', ':']).next().unwrap_or("")
}

impl Archiver {
    pub fn new(folder: PathBuf, cookie_header: String) -> Result<Self, AssetError> {
        let client = transfer::client(Duration::from_secs(180)).map_err(|e| AssetError::new(StoryErrorKind::Network, e.to_string()))?;
        Ok(Self { client, cookie_header, folder })
    }

    fn headers(&self, url: &str) -> Vec<(&'static str, String)> {
        let mut headers = vec![("Referer", "https://www.tiktok.com/".to_string())];
        // Browsers only send TikTok cookies to *.tiktok.com media hosts; never
        // hand the session to third-party CDN hosts.
        let host = host(url);
        if !self.cookie_header.is_empty() && (host == "tiktok.com" || host.ends_with(".tiktok.com")) {
            headers.push(("Cookie", self.cookie_header.clone()));
        }
        headers
    }

    /// Try every rendition and mirror in order. Stops early on local write
    /// failures, session blocks and size-limit hits, which other mirrors cannot fix.
    pub fn download(&self, story_id: &str, index: u32, total: u32, media_type: StoryMediaType, renditions: &[MediaCandidate]) -> Result<StoryAsset, AssetError> {
        let stem = asset_stem(story_id, index, total);
        let staging = transfer::staging_path(&self.folder.join(&stem));
        let max_bytes = if media_type == StoryMediaType::Photo { MAX_PHOTO_BYTES } else { transfer::DEFAULT_MAX_BYTES };
        let mut expired = false;
        let mut invalid = false;
        let mut last_network = None;
        for url in renditions.iter().flat_map(|r| r.urls.iter()) {
            match transfer::fetch_to_staging(&self.client, url, &self.headers(url), &staging, max_bytes) {
                Ok(bytes) => match self.validate_and_publish(&staging, &stem, index, media_type, bytes) {
                    Ok(asset) => return Ok(asset),
                    Err(error) if error.kind == StoryErrorKind::LocalWrite => return Err(error),
                    Err(_) => invalid = true,
                },
                Err(TransferError::LocalWrite(e)) => return Err(AssetError::new(StoryErrorKind::LocalWrite, e)),
                Err(TransferError::Blocked(status)) => return Err(AssetError::new(StoryErrorKind::Blocked, format!("media request rate limited (HTTP {status})"))),
                Err(TransferError::TooLarge(limit)) => return Err(AssetError::new(StoryErrorKind::TooLarge, format!("media exceeded {limit} bytes"))),
                Err(TransferError::LinkExpired(_)) => expired = true,
                Err(error) => last_network = Some(error.to_string()),
            }
        }
        transfer::discard_staging(&staging);
        Err(if expired {
            AssetError::new(StoryErrorKind::LinkExpired, "every media link was refused or expired")
        } else if invalid {
            AssetError::new(StoryErrorKind::InvalidMedia, "downloaded content was not valid media")
        } else if let Some(message) = last_network {
            AssetError::new(StoryErrorKind::Network, message)
        } else {
            AssetError::new(StoryErrorKind::IncompleteExtraction, "no media URLs to download")
        })
    }

    fn validate_and_publish(&self, staging: &Path, stem: &str, index: u32, media_type: StoryMediaType, bytes: u64) -> Result<StoryAsset, AssetError> {
        let local = |e: std::io::Error| AssetError::new(StoryErrorKind::LocalWrite, e.to_string());
        let (extension, width, height) = match media_type {
            StoryMediaType::Photo => {
                let data = fs::read(staging).map_err(local)?;
                let (format, width, height) = image_info(&data).ok_or_else(|| {
                    transfer::discard_staging(staging);
                    AssetError::new(StoryErrorKind::InvalidMedia, "response was not a complete image")
                })?;
                (format.extension(), Some(width), Some(height))
            }
            _ => {
                let mut header = [0u8; 12];
                let read = fs::File::open(staging).and_then(|mut f| std::io::Read::read(&mut f, &mut header)).map_err(local)?;
                let dimensions = mp4_dimensions(staging).ok().flatten();
                if bytes < MIN_VIDEO_BYTES || !looks_like_mp4(&header[..read]) || dimensions.is_none() {
                    transfer::discard_staging(staging);
                    return Err(AssetError::new(StoryErrorKind::InvalidMedia, "response was not a playable MP4"));
                }
                let (width, height) = dimensions.expect("checked above");
                ("mp4", Some(u32::from(width)), Some(u32::from(height)))
            }
        };
        let file_name = format!("{stem}.{extension}");
        transfer::publish(staging, &self.folder.join(&file_name)).map_err(|e| AssetError::new(StoryErrorKind::LocalWrite, e.to_string()))?;
        Ok(StoryAsset {
            index,
            media_type,
            file_name: Some(file_name),
            width,
            height,
            duration_seconds: None,
            bytes,
            complete: true,
        })
    }

    /// yt-dlp fallback for video Stories, using the existing installer.
    pub fn download_video_with_ytdlp(&self, story_id: &str, source_url: &str) -> Result<StoryAsset, AssetError> {
        let id: i64 = story_id.parse().map_err(|_| AssetError::new(StoryErrorKind::IncompleteExtraction, "Story ID is not numeric"))?;
        fs::create_dir_all(&self.folder).map_err(|e| AssetError::new(StoryErrorKind::LocalWrite, e.to_string()))?;
        let file_name = format!("{story_id}.mp4");
        let target = self.folder.join(&file_name);
        let bytes = crate::download::download_story_video_with_ytdlp(source_url, id, &target)
            .map_err(|e| AssetError::new(StoryErrorKind::Network, super::model::sanitize_error(&format!("{e:#}"))))?;
        let dimensions = mp4_dimensions(&target).ok().flatten();
        Ok(StoryAsset {
            index: 0,
            media_type: StoryMediaType::Video,
            file_name: Some(file_name),
            width: dimensions.map(|d| u32::from(d.0)),
            height: dimensions.map(|d| u32::from(d.1)),
            duration_seconds: None,
            bytes,
            complete: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_image_stories_get_numbered_files_and_singles_keep_the_id() {
        assert_eq!(asset_stem("7000000000000000201", 0, 1), "7000000000000000201");
        assert_eq!(asset_stem("7000000000000000202", 1, 2), "7000000000000000202_2");
    }

    #[test]
    fn cookies_are_only_sent_to_tiktok_hosts() {
        let archiver = Archiver::new(PathBuf::from("."), "sessionid=x".into()).unwrap();
        assert!(archiver.headers("https://v16-webapp.tiktok.com/video/tos/a").iter().any(|(n, _)| *n == "Cookie"));
        assert!(!archiver.headers("https://p16-sign.tiktokcdn-us.com/obj/a").iter().any(|(n, _)| *n == "Cookie"));
        assert!(!archiver.headers("https://tiktok.com.evil.example/a").iter().any(|(n, _)| *n == "Cookie"));
    }

    #[test]
    fn unwritable_destination_fails_locally_without_trying_mirrors() {
        let root = std::env::temp_dir().join(format!("tta-archive-{:016x}", rand::random::<u64>()));
        fs::create_dir_all(&root).unwrap();
        // A file where the Story folder should be makes staging impossible.
        let blocked = root.join("stories");
        fs::write(&blocked, b"not a folder").unwrap();
        let archiver = Archiver::new(blocked.join("creator"), String::new()).unwrap();
        let mirrors = [MediaCandidate { urls: vec!["https://127.0.0.1:9/a.jpg".into(), "https://127.0.0.1:9/b.jpg".into()], width: None, height: None }];
        let error = archiver.download("1", 0, 1, StoryMediaType::Photo, &mirrors).unwrap_err();
        assert_eq!(error.kind, StoryErrorKind::LocalWrite);
        fs::remove_dir_all(root).unwrap();
    }
}
