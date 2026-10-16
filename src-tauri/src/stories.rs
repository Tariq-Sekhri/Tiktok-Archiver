//! Desktop view of archived Stories. Records come from the engine's separate
//! Story store and never enter regular video counts or status calculations.
use archiver_engine::story::model::{Story, StoryStatus, StoryStore};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A Story folder or file name is a single plain path component.
fn plain_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && Path::new(name).components().count() == 1
}

/// Absolute path of a Story asset, or None when the stored names would
/// escape `<download dir>/stories/`.
pub fn asset_path(download_dir: &Path, folder: &str, file_name: &str) -> Option<PathBuf> {
    (plain_component(folder) && plain_component(file_name))
        .then(|| download_dir.join("stories").join(folder).join(file_name))
}

fn status(story: &Story, files_present: bool) -> &'static str {
    match story.status {
        StoryStatus::Complete if files_present => "downloaded",
        StoryStatus::Complete => "missing",
        StoryStatus::Pending if story.attempts == 0 && story.error_kind.is_none() => "pending",
        StoryStatus::Pending => "failed",
        StoryStatus::Exhausted => "failed",
        StoryStatus::Unavailable => "unavailable",
    }
}

pub fn rows(download_dir: &Path, store: &StoryStore) -> Vec<Value> {
    let mut rows: Vec<Value> = store
        .stories
        .iter()
        .map(|story| {
            let assets: Vec<Value> = story
                .assets
                .iter()
                .filter(|asset| asset.complete)
                .filter_map(|asset| {
                    let path = asset_path(download_dir, &story.creator_folder, asset.file_name.as_deref()?)?;
                    let bytes = std::fs::metadata(&path).ok()?.len();
                    Some(json!({
                        "index": asset.index, "media_type": asset.media_type, "path": path,
                        "bytes": bytes, "width": asset.width, "height": asset.height,
                        "duration": asset.duration_seconds,
                    }))
                })
                .collect();
            let files_present = assets.len() == story.assets.iter().filter(|a| a.complete).count();
            json!({
                "id": story.story_id, "creator": story.creator, "folder": story.creator_folder,
                "url": story.source_url, "media_type": story.media_type,
                "status": status(story, files_present), "attempts": story.attempts,
                "error": story.last_error, "error_kind": story.error_kind,
                "next_attempt_at": story.next_attempt_at, "discovered_at": story.discovered_at,
                "published_at": story.published_at, "completed_at": story.completed_at,
                "expected_assets": story.assets.len(), "assets": assets,
            })
        })
        .collect();
    // Story IDs grow over time: newest first, like the video library.
    rows.sort_by(|a, b| {
        let key = |v: &Value| v["id"].as_str().map(|id| (id.len(), id.to_string())).unwrap_or_default();
        key(b).cmp(&key(a))
    });
    rows
}

/// Explicit Retry: restore automatic attempts and lift the creator's backoff so
/// the next scheduled visit tries again while TikTok still offers the Story.
pub fn reset_for_retry(store: &mut StoryStore, ids: &[String]) -> Vec<String> {
    let mut creators = Vec::new();
    for story in store.stories.iter_mut().filter(|s| ids.contains(&s.story_id)) {
        story.reset_for_retry();
        if !creators.contains(&story.creator) {
            creators.push(story.creator.clone());
        }
    }
    creators
}

#[cfg(test)]
mod tests {
    use super::*;
    use archiver_engine::story::model::{StoryAsset, StoryMediaType};
    use chrono::Utc;

    #[test]
    fn stored_names_cannot_escape_the_story_folder() {
        let root = Path::new("C:/archive");
        assert!(asset_path(root, "creator", "1.jpg").is_some());
        for (folder, file) in [("..", "1.jpg"), ("creator", "../1.jpg"), ("creator", "..\\x"), ("a/b", "1.jpg"), ("creator", "C:x"), ("", "1.jpg")] {
            assert!(asset_path(root, folder, file).is_none(), "{folder} {file}");
        }
    }

    #[test]
    fn completed_story_with_deleted_files_is_missing_not_downloaded() {
        let mut story = Story::new("7000000000000000101", "c", "c", Utc::now());
        story.set_expected_assets(StoryMediaType::Photo, 1);
        story.record_asset_complete(StoryAsset { complete: true, file_name: Some("gone.jpg".into()), ..story.assets[0].clone() });
        story.finish_if_complete(Utc::now());
        let store = StoryStore { stories: vec![story] };
        let rows = rows(Path::new("C:/definitely/not/here"), &store);
        assert_eq!(rows[0]["status"], "missing");
        assert_eq!(rows[0]["assets"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn retry_returns_creators_and_keeps_completed_stories() {
        let mut done = Story::new("1", "a", "a", Utc::now());
        done.status = StoryStatus::Complete;
        let mut failed = Story::new("2", "b", "b", Utc::now());
        failed.status = StoryStatus::Exhausted;
        let mut store = StoryStore { stories: vec![done, failed] };
        let creators = reset_for_retry(&mut store, &["1".into(), "2".into()]);
        assert_eq!(creators, ["a", "b"]);
        assert_eq!(store.stories[0].status, StoryStatus::Complete);
        assert_eq!(store.stories[1].status, StoryStatus::Pending);
    }
}
