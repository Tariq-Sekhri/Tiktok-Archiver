//! Durable Story records. Stories never enter `seen_videos.json`: that store and
//! its download queue are MP4-only, and Story photos must not be uploaded or
//! retried through the regular video path.
use crate::db::{atomic_write_text, state_dir};
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

/// Automatic download attempts per Story before it is left for an explicit retry.
pub const MAX_STORY_ATTEMPTS: u8 = 5;
const RETRY_BASE_MINUTES: i64 = 5;
const RETRY_CAP_MINUTES: i64 = 6 * 60;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StoryMediaType {
    Photo,
    Video,
    Unknown,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StoryStatus {
    /// Discovered; at least one required asset still needs downloading.
    Pending,
    /// Every required asset is archived locally. Expiry never changes this.
    Complete,
    /// Automatic attempts are exhausted while the source may still exist.
    Exhausted,
    /// TikTok no longer offers the Story (expired or removed) before it completed.
    Unavailable,
}

/// Distinct failure classes; retry exhaustion is a status, not one of these.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StoryErrorKind {
    /// Transport failure or unexpected HTTP status; retryable.
    Network,
    /// The signed media link expired or was refused; needs fresh metadata.
    LinkExpired,
    /// TikTok blocked the session (logged out, rate limited, challenge).
    Blocked,
    /// The viewer showed the Story but its media could not be identified.
    IncompleteExtraction,
    /// The archive destination could not be written.
    LocalWrite,
    /// The server returned content that is not valid media for this Story.
    InvalidMedia,
    /// The media exceeded the streamed-byte ceiling.
    TooLarge,
    /// TikTok reports the Story's media as gone.
    Unavailable,
}

impl StoryErrorKind {
    /// Local and session problems are not the Story's fault and must not
    /// consume its automatic attempts.
    pub fn counts_as_attempt(self) -> bool {
        !matches!(self, Self::LocalWrite | Self::Blocked)
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct StoryAsset {
    /// Position among the Story's genuine images; 0 for a single photo or video.
    pub index: u32,
    pub media_type: StoryMediaType,
    /// File name inside the creator's Story folder; set once published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub complete: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Story {
    /// TikTok item ID: the only persistent identity. Signed CDN URLs never are.
    pub story_id: String,
    /// Username when first discovered.
    pub creator: String,
    /// Stable archive folder for this creator; survives username changes.
    pub creator_folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_sec_uid: Option<String>,
    pub source_url: String,
    pub media_type: StoryMediaType,
    pub discovered_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<DateTime<Utc>>,
    pub last_seen_at: DateTime<Utc>,
    pub status: StoryStatus,
    #[serde(default)]
    pub assets: Vec<StoryAsset>,
    #[serde(default)]
    pub attempts: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<StoryErrorKind>,
    /// Persisted so a restarted worker keeps the cooldown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<DateTime<Utc>>,
}

impl Story {
    pub fn new(story_id: &str, creator: &str, creator_folder: &str, now: DateTime<Utc>) -> Self {
        Self {
            story_id: story_id.to_string(),
            creator: creator.to_string(),
            creator_folder: creator_folder.to_string(),
            creator_user_id: None,
            creator_sec_uid: None,
            source_url: story_url(creator, story_id),
            media_type: StoryMediaType::Unknown,
            discovered_at: now,
            published_at: None,
            last_seen_at: now,
            status: StoryStatus::Pending,
            assets: Vec::new(),
            attempts: 0,
            last_error: None,
            error_kind: None,
            next_attempt_at: None,
            completed_at: None,
        }
    }

    /// Whether an automatic attempt may run now.
    pub fn is_due(&self, now: DateTime<Utc>) -> bool {
        self.status == StoryStatus::Pending && self.next_attempt_at.is_none_or(|at| at <= now)
    }

    /// Replace the asset list with the media found for this Story while keeping
    /// already-completed assets and their files.
    pub fn set_expected_assets(&mut self, media_type: StoryMediaType, count: u32) {
        self.media_type = media_type;
        let mut assets: Vec<StoryAsset> = (0..count)
            .map(|index| StoryAsset {
                index,
                media_type,
                file_name: None,
                width: None,
                height: None,
                duration_seconds: None,
                bytes: 0,
                complete: false,
            })
            .collect();
        for asset in &mut assets {
            if let Some(done) = self
                .assets
                .iter()
                .find(|old| old.index == asset.index && old.complete && old.media_type == media_type)
            {
                *asset = done.clone();
            }
        }
        self.assets = assets;
    }

    pub fn record_asset_complete(&mut self, asset: StoryAsset) {
        match self.assets.iter_mut().find(|old| old.index == asset.index) {
            Some(old) => *old = asset,
            None => self.assets.push(asset),
        }
        self.assets.sort_by_key(|asset| asset.index);
    }

    /// Complete only when every required asset is archived.
    pub fn finish_if_complete(&mut self, now: DateTime<Utc>) -> bool {
        if !self.assets.is_empty() && self.assets.iter().all(|asset| asset.complete) {
            self.status = StoryStatus::Complete;
            self.completed_at = Some(now);
            self.last_error = None;
            self.error_kind = None;
            self.next_attempt_at = None;
            return true;
        }
        false
    }

    /// Record a failed attempt with a sanitized message and persisted backoff.
    pub fn record_failure(&mut self, kind: StoryErrorKind, message: &str, now: DateTime<Utc>) {
        if self.status == StoryStatus::Complete {
            return;
        }
        self.last_error = Some(sanitize_error(message));
        self.error_kind = Some(kind);
        if kind == StoryErrorKind::Unavailable {
            self.status = StoryStatus::Unavailable;
            self.next_attempt_at = None;
            return;
        }
        if kind.counts_as_attempt() {
            self.attempts = self.attempts.saturating_add(1);
        }
        if self.attempts >= MAX_STORY_ATTEMPTS {
            self.status = StoryStatus::Exhausted;
            self.next_attempt_at = None;
        } else {
            self.next_attempt_at = Some(now + retry_delay(self.attempts.max(1)));
        }
    }

    /// TikTok stopped offering this Story. Completed archives stay complete.
    pub fn mark_source_gone(&mut self) {
        if matches!(self.status, StoryStatus::Pending | StoryStatus::Exhausted) {
            self.status = StoryStatus::Unavailable;
            self.error_kind = Some(StoryErrorKind::Unavailable);
            self.last_error
                .get_or_insert_with(|| "Story is no longer offered by TikTok".into());
            self.next_attempt_at = None;
        }
    }

    /// Explicit user retry: restore automatic attempts without touching files.
    pub fn reset_for_retry(&mut self) {
        if self.status != StoryStatus::Complete {
            self.status = StoryStatus::Pending;
            self.attempts = 0;
            self.next_attempt_at = None;
            self.error_kind = None;
            self.last_error = None;
        }
    }
}

pub fn story_url(creator: &str, story_id: &str) -> String {
    format!("https://www.tiktok.com/@{creator}/video/{story_id}")
}

pub fn retry_delay(attempts: u8) -> Duration {
    let exponent = u32::from(attempts.saturating_sub(1)).min(16);
    Duration::minutes((RETRY_BASE_MINUTES << exponent).min(RETRY_CAP_MINUTES))
}

/// Remove URLs (signed media links carry credentials in their query) and cap length.
pub fn sanitize_error(message: &str) -> String {
    let scrubbed = regex::Regex::new(r#"https?://[^\s"')]+"#)
        .expect("valid URL regex")
        .replace_all(message, "[URL]");
    scrubbed.chars().take(500).collect()
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct StoryStore {
    #[serde(default)]
    pub stories: Vec<Story>,
}

impl StoryStore {
    pub fn get(&self, story_id: &str) -> Option<&Story> {
        self.stories.iter().find(|story| story.story_id == story_id)
    }

    pub fn get_mut(&mut self, story_id: &str) -> Option<&mut Story> {
        self.stories.iter_mut().find(|story| story.story_id == story_id)
    }

    /// Insert a newly seen Story or refresh `last_seen_at`; never duplicates an ID.
    pub fn observe(&mut self, story: Story) -> &mut Story {
        let now = story.last_seen_at;
        match self.stories.iter().position(|old| old.story_id == story.story_id) {
            Some(index) => {
                let existing = &mut self.stories[index];
                existing.last_seen_at = now;
                existing.published_at = existing.published_at.or(story.published_at);
                existing.creator_user_id = existing.creator_user_id.clone().or(story.creator_user_id);
                existing.creator_sec_uid = existing.creator_sec_uid.clone().or(story.creator_sec_uid);
                existing
            }
            None => {
                self.stories.push(story);
                self.stories.last_mut().expect("just pushed")
            }
        }
    }

    /// After a complete traversal, Stories of this creator that were not shown
    /// are gone from TikTok. Partial traversals prove nothing and must not call this.
    pub fn mark_missing_from_complete_traversal(&mut self, creator_folder: &str, shown: &[String]) -> usize {
        let mut changed = 0;
        for story in self
            .stories
            .iter_mut()
            .filter(|story| story.creator_folder == creator_folder && !shown.contains(&story.story_id))
        {
            let before = story.status;
            story.mark_source_gone();
            changed += usize::from(before != story.status);
        }
        changed
    }
}

fn stories_file() -> PathBuf {
    state_dir().join("stories.json")
}

fn lock_store() -> Result<fs::File> {
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state_dir().join("stories.lock"))?;
    lock.lock().context("lock Story database")?;
    Ok(lock)
}

pub fn load_stories() -> Result<StoryStore> {
    let _guard = lock_store()?;
    read_unlocked()
}

fn read_unlocked() -> Result<StoryStore> {
    let path = stories_file();
    if !crate::db::data_exists(&path)? {
        return Ok(StoryStore::default());
    }
    let bytes = crate::db::read_bytes(&path)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(StoryStore::default());
    }
    serde_json::from_slice(&bytes).context("load stories.json")
}

/// Read-modify-write under one OS lock, so the desktop's Retry action and the
/// watcher never overwrite each other's Story edits.
pub fn update_stories<T>(edit: impl FnOnce(&mut StoryStore) -> T) -> Result<T> {
    let _guard = lock_store()?;
    let mut store = read_unlocked()?;
    let result = edit(&mut store);
    atomic_write_text(&stories_file(), &serde_json::to_string_pretty(&store)?)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(id: &str) -> Story {
        Story::new(id, "creator", "creator", Utc::now())
    }

    #[test]
    fn observing_an_id_twice_keeps_one_record_and_its_progress() {
        let mut store = StoryStore::default();
        let mut first = story("7000000000000000101");
        first.status = StoryStatus::Complete;
        store.observe(first);
        let mut again = story("7000000000000000101");
        again.published_at = Some(Utc::now());
        store.observe(again);
        assert_eq!(store.stories.len(), 1);
        assert_eq!(store.stories[0].status, StoryStatus::Complete);
        assert!(store.stories[0].published_at.is_some());
    }

    #[test]
    fn exhaustion_is_separate_from_unavailability() {
        let now = Utc::now();
        let mut exhausted = story("1");
        for _ in 0..MAX_STORY_ATTEMPTS {
            exhausted.record_failure(StoryErrorKind::Network, "timeout", now);
        }
        assert_eq!(exhausted.status, StoryStatus::Exhausted);
        assert_eq!(exhausted.error_kind, Some(StoryErrorKind::Network));

        let mut gone = story("2");
        gone.record_failure(StoryErrorKind::Unavailable, "item removed", now);
        assert_eq!(gone.status, StoryStatus::Unavailable);
        assert_eq!(gone.attempts, 0);
    }

    #[test]
    fn local_write_and_blocked_failures_do_not_consume_attempts() {
        let now = Utc::now();
        let mut story = story("1");
        story.record_failure(StoryErrorKind::LocalWrite, "disk full", now);
        story.record_failure(StoryErrorKind::Blocked, "logged out", now);
        assert_eq!(story.attempts, 0);
        assert_eq!(story.status, StoryStatus::Pending);
        assert!(story.next_attempt_at.is_some());
    }

    #[test]
    fn retry_deadline_survives_a_round_trip_and_blocks_early_attempts() {
        let now = Utc::now();
        let mut store = StoryStore::default();
        let mut failed = story("1");
        failed.record_failure(StoryErrorKind::Network, "reset", now);
        store.observe(failed);
        let reloaded: StoryStore =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        let story = reloaded.get("1").unwrap();
        assert!(!story.is_due(now));
        assert!(story.is_due(now + retry_delay(1)));
    }

    #[test]
    fn retry_delay_grows_and_is_capped() {
        assert_eq!(retry_delay(1), Duration::minutes(5));
        assert_eq!(retry_delay(2), Duration::minutes(10));
        assert_eq!(retry_delay(200), Duration::minutes(RETRY_CAP_MINUTES));
    }

    #[test]
    fn expiry_never_downgrades_a_completed_archive() {
        let mut store = StoryStore::default();
        let mut done = story("1");
        done.set_expected_assets(StoryMediaType::Photo, 1);
        done.record_asset_complete(StoryAsset { complete: true, ..done.assets[0].clone() });
        assert!(done.finish_if_complete(Utc::now()));
        store.observe(done);
        store.observe(story("2"));
        assert_eq!(store.mark_missing_from_complete_traversal("creator", &[]), 1);
        assert_eq!(store.get("1").unwrap().status, StoryStatus::Complete);
        assert_eq!(store.get("2").unwrap().status, StoryStatus::Unavailable);
    }

    #[test]
    fn partial_assets_keep_completed_files_and_block_completion() {
        let mut story = story("1");
        story.set_expected_assets(StoryMediaType::Photo, 2);
        let mut first = story.assets[0].clone();
        first.complete = true;
        first.file_name = Some("1_0.jpg".into());
        story.record_asset_complete(first);
        assert!(!story.finish_if_complete(Utc::now()));
        // A refresh that finds the same images keeps the completed one.
        story.set_expected_assets(StoryMediaType::Photo, 2);
        assert!(story.assets[0].complete);
        assert!(!story.assets[1].complete);
    }

    #[test]
    fn errors_never_keep_signed_urls() {
        let message = sanitize_error("GET https://p16.tiktokcdn.com/obj/x?x-signature=abc&expires=1 failed");
        assert!(!message.contains("signature"));
        assert!(message.contains("[URL]"));
    }

    #[test]
    fn explicit_retry_restores_attempts_without_touching_complete_records() {
        let now = Utc::now();
        let mut story = story("1");
        for _ in 0..MAX_STORY_ATTEMPTS {
            story.record_failure(StoryErrorKind::Network, "x", now);
        }
        story.reset_for_retry();
        assert_eq!(story.status, StoryStatus::Pending);
        assert!(story.is_due(now));
    }
}
