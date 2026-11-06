//! One creator's Story check during its scheduled profile visit: identity,
//! viewer traversal, per-Story downloads, and the creator's check record.
use super::archive::{story_folder, AssetError, Archiver};
use super::identity::{self, IdentityOutcome, ObservedIdentity};
use super::media::{card_photos, card_video, parse_item_detail, ExtractError, ItemMedia, MediaCandidate};
use super::model::{update_stories, Story, StoryErrorKind, StoryMediaType, StoryStatus};
use super::traverse::{traverse, Limits, StopTraversal, TraversalOutcome, ViewerSnapshot};
use super::viewer::{close_viewer, fetch_item_detail, media_cookie_header, open_viewer, BrowserViewer, OpenResult};
use crate::browser::BrowserSession;
use crate::db::{atomic_write_text, config::Config, logger::Log, state_dir};
use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::Path};

/// Media links are refreshed at most this many times per Story per visit.
const MAX_LINK_REFRESHES: u32 = 1;
const FAILURE_BACKOFF_BASE_MINUTES: i64 = 10;
const FAILURE_BACKOFF_CAP_MINUTES: i64 = 24 * 60;
/// TikTok Stories expire after 24 hours; allow slack before inferring expiry by age.
const STORY_LIFETIME_HOURS: i64 = 26;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    NoStories,
    Complete,
    Partial,
    Blocked,
    Failed,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CreatorStoryCheck {
    pub last_checked_at: DateTime<Utc>,
    pub outcome: CheckOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub stories_seen: usize,
    #[serde(default)]
    pub archived: usize,
    #[serde(default)]
    pub failed: usize,
    #[serde(default)]
    pub consecutive_failures: u32,
    /// Persisted so a restart keeps the creator's backoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<DateTime<Utc>>,
}

pub type StoryChecks = HashMap<String, CreatorStoryCheck>;

fn checks_file() -> std::path::PathBuf {
    state_dir().join("story_checks.json")
}

pub fn load_checks() -> StoryChecks {
    crate::db::read_bytes(checks_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_check(username: &str, check: CreatorStoryCheck) -> Result<()> {
    if crate::db::storage::managed(&checks_file()) {
        return crate::db::storage::update::<StoryChecks, _>(&checks_file(), |checks| { checks.insert(username.to_string(), check); });
    }
    let mut checks = load_checks();
    checks.insert(username.to_string(), check);
    atomic_write_text(&checks_file(), &serde_json::to_string_pretty(&checks)?)
}

/// Desktop Retry: the creator's next scheduled visit checks Stories again.
pub fn clear_backoff(username: &str) -> Result<()> {
    if crate::db::storage::managed(&checks_file()) {
        return crate::db::storage::update::<StoryChecks, _>(&checks_file(), |checks| {
            if let Some(check) = checks.get_mut(username) { check.next_check_at = None; check.consecutive_failures = 0; }
        });
    }
    let mut checks = load_checks();
    if let Some(check) = checks.get_mut(username) {
        check.next_check_at = None;
        check.consecutive_failures = 0;
        atomic_write_text(&checks_file(), &serde_json::to_string_pretty(&checks)?)?;
    }
    Ok(())
}

/// A failing creator waits at least its configured interval, growing
/// exponentially to a cap; backoff never shortens the configured schedule.
pub fn failure_backoff(configured_minutes: u32, failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(16);
    let exponential = (FAILURE_BACKOFF_BASE_MINUTES << exponent).min(FAILURE_BACKOFF_CAP_MINUTES);
    Duration::minutes(exponential.max(i64::from(configured_minutes)))
}

pub fn next_check(previous: Option<&CreatorStoryCheck>, outcome: CheckOutcome, configured_minutes: u32, now: DateTime<Utc>) -> (u32, Option<DateTime<Utc>>) {
    let failures = previous.map_or(0, |p| p.consecutive_failures);
    match outcome {
        CheckOutcome::Failed => {
            let failures = failures + 1;
            (failures, Some(now + failure_backoff(configured_minutes, failures)))
        }
        // A blocked session is not this creator's failure; keep its record as is.
        CheckOutcome::Blocked => (failures, previous.and_then(|p| p.next_check_at)),
        _ => (0, None),
    }
}

pub fn is_due(checks: &StoryChecks, username: &str, now: DateTime<Utc>) -> bool {
    checks.get(username).and_then(|c| c.next_check_at).is_none_or(|at| at <= now)
}

/// What to download for one Story.
#[derive(Debug, Clone, PartialEq)]
pub enum AssetPlan {
    Assets(StoryMediaType, Vec<Vec<MediaCandidate>>),
    /// Video shown with only a `blob:` source and no item data: use yt-dlp.
    YtDlpVideo,
    Unavailable(String),
    Nothing(String),
}

/// Prefer exact item data; fall back to the verified current card.
pub fn plan_assets(detail: &std::result::Result<ItemMedia, ExtractError>, card: &ViewerSnapshot) -> AssetPlan {
    match detail {
        Ok(media) => return AssetPlan::Assets(media.media_type, media.assets.clone()),
        Err(error) if error.kind == StoryErrorKind::Unavailable => return AssetPlan::Unavailable(error.message.clone()),
        Err(_) => {}
    }
    if let Some(video) = card_video(&card.media) {
        return AssetPlan::Assets(StoryMediaType::Video, vec![vec![video]]);
    }
    if card.media.iter().any(|m| m.kind == "video" && !m.duplicate) {
        return AssetPlan::YtDlpVideo;
    }
    let photos = card_photos(&card.media);
    if !photos.is_empty() {
        return AssetPlan::Assets(StoryMediaType::Photo, photos.into_iter().map(|p| vec![p]).collect());
    }
    AssetPlan::Nothing(match detail {
        Err(error) => error.message.clone(),
        Ok(_) => "no media found".into(),
    })
}

#[derive(Debug, Default)]
struct Counts {
    archived: usize,
    failed: usize,
}

pub struct StoryCheckReport {
    pub outcome: CheckOutcome,
    pub message: Option<String>,
}

/// Run the Story check for `username` if enabled and due. The profile must
/// already be open. Errors are returned only for session- or browser-wide
/// problems the poll loop must handle; creator-level failures are recorded.
pub fn check_creator(session: &BrowserSession, username: &str, config: &Config) -> Result<Option<StoryCheckReport>> {
    if !config.stories_enabled_for(username) {
        return Ok(None);
    }
    let now = Utc::now();
    let checks = load_checks();
    if !is_due(&checks, username, now) {
        Log::dev(format!("[stories] @{username}: skipped until failure backoff ends"));
        return Ok(None);
    }
    let identity = match identity::observe_identity(username, &ObservedIdentity { username: username.into(), ..Default::default() })? {
        IdentityOutcome::Known(record) => record,
        IdentityOutcome::Conflict(reason) => {
            return finish(username, config, &checks, CheckOutcome::Failed, Some(reason), 0, Counts::default()).map(Some);
        }
    };
    let folder = story_folder(Path::new(&config.download_dir), &identity.folder);
    let opened = match open_viewer(session, username) {
        Ok(opened) => opened,
        Err(error) => {
            session.ensure_tiktok_authenticated(&format!("stories-{username}-open"))?;
            ensure_browser_alive(session)?;
            let _ = close_viewer(session, username);
            return finish(username, config, &checks, CheckOutcome::Failed, Some(format!("{error:#}")), 0, Counts::default()).map(Some);
        }
    };
    if let OpenResult::NoStories = opened {
        expire_by_age(&identity.folder, &[], now)?;
        return finish(username, config, &checks, CheckOutcome::NoStories, None, 0, Counts::default()).map(Some);
    }

    let cookie_header = media_cookie_header(session).unwrap_or_default();
    let archiver = Archiver::new(folder, cookie_header).map_err(|e| anyhow!(e.message))?;
    let mut counts = Counts::default();
    let mut viewer = BrowserViewer::new(session);
    viewer.pause();
    let report = traverse(&mut viewer, username, &Limits::default(), |card| {
        process_story(session, &archiver, username, &identity.folder, card, &mut counts)
    });
    // Cleanup runs whatever the traversal outcome was.
    let closed = close_viewer(session, username);
    session.ensure_tiktok_authenticated(&format!("stories-{username}-done"))?;
    ensure_browser_alive(session)?;

    let (outcome, message) = match &report.outcome {
        TraversalOutcome::Complete => {
            let shown = report.visited.clone();
            update_stories(|store| store.mark_missing_from_complete_traversal(&identity.folder, &shown))?;
            expire_by_age(&identity.folder, &shown, now)?;
            (CheckOutcome::Complete, None)
        }
        TraversalOutcome::Partial(reason) => (CheckOutcome::Partial, Some(reason.clone())),
        TraversalOutcome::Blocked(reason) => (CheckOutcome::Blocked, Some(reason.clone())),
        TraversalOutcome::Failed(reason) => (CheckOutcome::Failed, Some(reason.clone())),
    };
    let message = match (&closed, message) {
        (Err(error), None) => Some(format!("viewer cleanup failed: {error:#}")),
        (_, message) => message,
    };
    let result = finish(username, config, &checks, outcome, message, report.visited.len(), counts)?;
    closed?;
    if outcome == CheckOutcome::Blocked {
        // Session-wide: hand the poll loop a TikTok block so it stops this cycle.
        return Err(anyhow!("TikTok blocked the Story check for @{username}: {}", result.message.as_deref().unwrap_or("session refused")));
    }
    Ok(Some(result))
}

fn ensure_browser_alive(session: &BrowserSession) -> Result<()> {
    session.tab()?.evaluate("1", false)?;
    Ok(())
}

fn finish(username: &str, config: &Config, checks: &StoryChecks, outcome: CheckOutcome, message: Option<String>, seen: usize, counts: Counts) -> Result<StoryCheckReport> {
    let now = Utc::now();
    let configured = config.creator_interval_minutes(username).unwrap_or(u32::from(config.poll_interval_minutes));
    let (consecutive_failures, next_check_at) = next_check(checks.get(username), outcome, configured, now);
    let message = message.map(|m| super::model::sanitize_error(&m));
    save_check(username, CreatorStoryCheck {
        last_checked_at: now,
        outcome,
        message: message.clone(),
        stories_seen: seen,
        archived: counts.archived,
        failed: counts.failed,
        consecutive_failures,
        next_check_at,
    })?;
    let summary = format!(
        "@{username} Stories: {outcome:?}, {seen} seen, {} archived, {} failed{}",
        counts.archived,
        counts.failed,
        message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default()
    );
    match outcome {
        CheckOutcome::Failed | CheckOutcome::Blocked | CheckOutcome::Partial => Log::error(summary),
        _ => Log::info(summary),
    }
    Ok(StoryCheckReport { outcome, message })
}

/// Pending Stories older than a Story's lifetime and not shown now are gone.
fn expire_by_age(folder: &str, shown: &[String], now: DateTime<Utc>) -> Result<()> {
    update_stories(|store| {
        for story in store.stories.iter_mut().filter(|s| s.creator_folder == folder && !shown.contains(&s.story_id)) {
            if story.published_at.unwrap_or(story.discovered_at) + Duration::hours(STORY_LIFETIME_HOURS) < now {
                story.mark_source_gone();
            }
        }
    })
}

fn detail_for(session: &BrowserSession, story_id: &str) -> std::result::Result<std::result::Result<ItemMedia, ExtractError>, StopTraversal> {
    let extract = |kind, message: String| Ok(Err(ExtractError { kind, message }));
    match fetch_item_detail(session, story_id) {
        Ok((200, body)) => match serde_json::from_str(&body) {
            Ok(json) => Ok(parse_item_detail(&json, story_id)),
            Err(_) => extract(StoryErrorKind::IncompleteExtraction, "item detail was not JSON".into()),
        },
        Ok((status @ (403 | 429), _)) => {
            if let Err(error) = session.ensure_tiktok_authenticated(&format!("story-{story_id}-detail")) {
                return Err(StopTraversal::Blocked(format!("{error:#}")));
            }
            extract(StoryErrorKind::IncompleteExtraction, format!("item detail refused (HTTP {status})"))
        }
        Ok((status, _)) => extract(StoryErrorKind::IncompleteExtraction, format!("item detail returned HTTP {status}")),
        Err(error) => extract(StoryErrorKind::IncompleteExtraction, format!("{error:#}")),
    }
}

/// The verified author must be this creator; a mismatch never creates a record.
fn author_conflict(username: &str, detail: &std::result::Result<ItemMedia, ExtractError>) -> Option<String> {
    let author = &detail.as_ref().ok()?.author;
    if author.username.is_empty() && author.user_id.is_none() && author.sec_uid.is_none() {
        return None;
    }
    match identity::observe_identity(username, author) {
        Ok(IdentityOutcome::Known(_)) => None,
        Ok(IdentityOutcome::Conflict(reason)) => Some(reason),
        Err(error) => Some(format!("identity check failed: {error:#}")),
    }
}

fn process_story(session: &BrowserSession, archiver: &Archiver, username: &str, folder: &str, card: &ViewerSnapshot, counts: &mut Counts) -> std::result::Result<(), StopTraversal> {
    let Some(story_id) = card.story_id.clone() else { return Ok(()) };
    let mut detail = detail_for(session, &story_id)?;
    if let Some(reason) = author_conflict(username, &detail) {
        Log::error(format!("Story {story_id} skipped while visiting @{username}: {reason}"));
        return Ok(());
    }
    let now = Utc::now();
    let mut story = Story::new(&story_id, username, folder, now);
    if let Ok(media) = &detail {
        story.published_at = media.published_at;
        story.creator_user_id = media.author.user_id.clone();
        story.creator_sec_uid = media.author.sec_uid.clone();
    }
    let mut story = save_story(story, true).unwrap_or_else(|error| {
        Log::error(format!("Story {story_id} not saved: {error:#}"));
        Story::new(&story_id, username, folder, now)
    });
    let files_present = story.assets.iter().all(|a| a.file_name.as_ref().is_some_and(|f| archiver.folder.join(f).is_file()));
    if story.status == StoryStatus::Complete && files_present {
        return Ok(());
    }
    if story.status == StoryStatus::Complete || story.status == StoryStatus::Unavailable {
        // A completed archive lost its files, or an expired record is shown
        // again: it is downloadable now, so restore automatic attempts.
        story.status = StoryStatus::Pending;
        story.next_attempt_at = None;
    }
    if !story.is_due(now) {
        return Ok(());
    }

    let mut refreshes = 0;
    let mut tried_ytdlp = false;
    let result = loop {
        let attempt = match plan_assets(&detail, card) {
            AssetPlan::Unavailable(message) => Err(AssetError { kind: StoryErrorKind::Unavailable, message }),
            AssetPlan::Nothing(message) => Err(AssetError { kind: StoryErrorKind::IncompleteExtraction, message }),
            AssetPlan::YtDlpVideo => {
                tried_ytdlp = true;
                story.set_expected_assets(StoryMediaType::Video, 1);
                archiver.download_video_with_ytdlp(&story_id, &story.source_url).map(|asset| story.record_asset_complete(asset))
            }
            AssetPlan::Assets(media_type, assets) => {
                story.set_expected_assets(media_type, assets.len() as u32);
                download_assets(archiver, &mut story, media_type, &assets, detail.as_ref().ok().and_then(|m| m.duration_seconds))
            }
        };
        match attempt {
            Err(error) if error.kind == StoryErrorKind::LinkExpired && refreshes < MAX_LINK_REFRESHES => {
                refreshes += 1;
                let fresh = detail_for(session, &story_id)?;
                // The refreshed item must be the same Story from the same author.
                let same_author = match (&fresh, &detail) {
                    (Ok(new), Ok(old)) => new.author.user_id == old.author.user_id || old.author.user_id.is_none(),
                    _ => true,
                };
                if !same_author {
                    break Err(AssetError { kind: StoryErrorKind::IncompleteExtraction, message: "refreshed Story belongs to a different author".into() });
                }
                detail = fresh;
            }
            Err(error)
                if !tried_ytdlp
                    && story.media_type == StoryMediaType::Video
                    && !matches!(error.kind, StoryErrorKind::LocalWrite | StoryErrorKind::Unavailable | StoryErrorKind::Blocked | StoryErrorKind::TooLarge) =>
            {
                // Direct links failed; try yt-dlp once (every branch below breaks).
                match archiver.download_video_with_ytdlp(&story_id, &story.source_url) {
                    Ok(asset) => {
                        story.set_expected_assets(StoryMediaType::Video, 1);
                        story.record_asset_complete(asset);
                        break Ok(());
                    }
                    Err(fallback) => break Err(AssetError { kind: error.kind, message: format!("{}; yt-dlp: {}", error.message, fallback.message) }),
                }
            }
            other => break other,
        }
    };
    let now = Utc::now();
    match result {
        Ok(()) if story.finish_if_complete(now) => counts.archived += 1,
        Ok(()) => {
            story.record_failure(StoryErrorKind::IncompleteExtraction, "not every Story asset was archived", now);
            counts.failed += 1;
        }
        Err(error) => {
            story.record_failure(error.kind, &error.message, now);
            counts.failed += 1;
        }
    }
    if let Err(error) = save_story(story, false) {
        Log::error(format!("Story {story_id} result not saved: {error:#}"));
    }
    Ok(())
}

/// Download every incomplete asset; keep completed ones when another fails.
fn download_assets(archiver: &Archiver, story: &mut Story, media_type: StoryMediaType, assets: &[Vec<MediaCandidate>], duration: Option<f64>) -> std::result::Result<(), AssetError> {
    let total = assets.len() as u32;
    let mut first_error = None;
    for (index, renditions) in assets.iter().enumerate() {
        let index = index as u32;
        let done = story.assets.iter().any(|a| a.index == index && a.complete && a.file_name.as_ref().is_some_and(|f| archiver.folder.join(f).is_file()));
        if done {
            continue;
        }
        match archiver.download(&story.story_id, index, total, media_type, renditions) {
            Ok(mut asset) => {
                asset.duration_seconds = duration.filter(|_| media_type == StoryMediaType::Video);
                story.record_asset_complete(asset);
            }
            Err(error) if error.kind == StoryErrorKind::LocalWrite => return Err(error),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Persist one Story. `discovering` merges a fresh observation; otherwise the
/// processed record replaces the stored one unless the user reset it meanwhile.
fn save_story(story: Story, discovering: bool) -> Result<Story> {
    update_stories(|store| {
        if discovering {
            return store.observe(story).clone();
        }
        match store.get_mut(&story.story_id) {
            Some(existing) => {
                *existing = story;
                existing.clone()
            }
            None => {
                store.stories.push(story.clone());
                story
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::story::media::DomMedia;

    fn card(media: Vec<DomMedia>) -> ViewerSnapshot {
        ViewerSnapshot { in_viewer: true, story_id: Some("1".into()), media, ..Default::default() }
    }

    fn element(kind: &str, src: &str) -> DomMedia {
        DomMedia { kind: kind.into(), src: src.into(), width: None, height: None, duplicate: false }
    }

    fn missing() -> std::result::Result<ItemMedia, ExtractError> {
        Err(ExtractError { kind: StoryErrorKind::IncompleteExtraction, message: "no detail".into() })
    }

    #[test]
    fn backoff_never_shortens_the_configured_interval() {
        assert_eq!(failure_backoff(60, 1), Duration::minutes(60));
        assert_eq!(failure_backoff(5, 1), Duration::minutes(10));
        assert_eq!(failure_backoff(5, 3), Duration::minutes(40));
        assert_eq!(failure_backoff(5, 30), Duration::minutes(FAILURE_BACKOFF_CAP_MINUTES));
        // A weekly schedule stays weekly even past the cap.
        assert_eq!(failure_backoff(10_080, 30), Duration::minutes(10_080));
    }

    #[test]
    fn blocked_sessions_do_not_count_against_the_creator() {
        let now = Utc::now();
        let failed = CreatorStoryCheck {
            last_checked_at: now, outcome: CheckOutcome::Failed, message: None, stories_seen: 0,
            archived: 0, failed: 0, consecutive_failures: 2, next_check_at: Some(now),
        };
        assert_eq!(next_check(Some(&failed), CheckOutcome::Blocked, 5, now), (2, Some(now)));
        assert_eq!(next_check(Some(&failed), CheckOutcome::Failed, 5, now).0, 3);
        assert_eq!(next_check(Some(&failed), CheckOutcome::Complete, 5, now), (0, None));
        assert_eq!(next_check(Some(&failed), CheckOutcome::NoStories, 5, now), (0, None));
    }

    #[test]
    fn creators_in_backoff_are_skipped_until_due() {
        let now = Utc::now();
        let mut checks = StoryChecks::new();
        checks.insert("a".into(), CreatorStoryCheck {
            last_checked_at: now, outcome: CheckOutcome::Failed, message: None, stories_seen: 0,
            archived: 0, failed: 0, consecutive_failures: 1, next_check_at: Some(now + Duration::minutes(10)),
        });
        assert!(!is_due(&checks, "a", now));
        assert!(is_due(&checks, "a", now + Duration::minutes(10)));
        assert!(is_due(&checks, "never-checked", now));
    }

    #[test]
    fn card_fallbacks_choose_https_video_then_ytdlp_then_photos() {
        assert!(matches!(plan_assets(&missing(), &card(vec![element("video", "https://v16.tiktok.com/a.mp4")])), AssetPlan::Assets(StoryMediaType::Video, _)));
        assert_eq!(plan_assets(&missing(), &card(vec![element("video", "blob:https://www.tiktok.com/x")])), AssetPlan::YtDlpVideo);
        match plan_assets(&missing(), &card(vec![element("img", "https://p16.example/a~x.jpeg"), element("img", "https://p16.example/b~x.jpeg")])) {
            AssetPlan::Assets(StoryMediaType::Photo, assets) => assert_eq!(assets.len(), 2),
            other => panic!("{other:?}"),
        }
        assert!(matches!(plan_assets(&missing(), &card(vec![])), AssetPlan::Nothing(_)));
    }

    #[test]
    fn unavailable_item_data_is_not_overridden_by_stale_card_media() {
        let gone = Err(ExtractError { kind: StoryErrorKind::Unavailable, message: "removed".into() });
        assert!(matches!(plan_assets(&gone, &card(vec![element("img", "https://p16.example/a.jpeg")])), AssetPlan::Unavailable(_)));
    }
}
