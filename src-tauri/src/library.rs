//! Display one library card per TikTok ID while preserving its usable file source.
use serde_json::Value;
use std::collections::HashMap;

pub fn deduplicate_videos(videos: Vec<Value>) -> Vec<Value> {
    let mut unique: HashMap<String, Value> = HashMap::new();
    for video in videos {
        let id = video["id"].as_str().unwrap_or_default().to_owned();
        match unique.entry(id) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(video);
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                let favorite = existing["favorite"] == true || video["favorite"] == true;
                let available = existing["available"] == true || video["available"] == true;
                // A downloaded copy wins so a missing Favorites copy cannot
                // disable playback. Otherwise prefer the Favorites source.
                let (mut selected, other) = if rank(&video) > rank(existing) {
                    (video, existing.clone())
                } else {
                    (existing.clone(), video)
                };
                for field in ["resolution", "downloaded_at"] {
                    if selected[field].is_null() {
                        selected[field] = other[field].clone();
                    }
                }
                selected["favorite"] = favorite.into();
                selected["available"] = available.into();
                *existing = selected;
            }
        }
    }
    unique.into_values().collect()
}

fn rank(video: &Value) -> (u8, bool) {
    let status = match video["status"].as_str() {
        Some("downloaded") => 3,
        Some("pending") => 2,
        Some("failed") => 1,
        _ => 0,
    };
    (status, video["source"] == "favorite")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(source: &str, status: &str) -> Value {
        json!({
            "id": "7000000000000000011", "source": source,
            "favorite": source == "favorite", "status": status,
            "path": format!("{source}/7000000000000000011.mp4"),
            "available": true,
        })
    }

    #[test]
    fn duplicate_is_one_favorite_card_regardless_of_source_order() {
        let favorite = row("favorite", "downloaded");
        let creator = row("example_creator", "downloaded");
        for input in [
            vec![favorite.clone(), creator.clone()],
            vec![creator, favorite],
        ] {
            let result = deduplicate_videos(input);
            assert_eq!(result.len(), 1);
            assert_eq!(result[0]["favorite"], true);
            assert_eq!(result[0]["source"], "favorite");
            assert_eq!(result[0]["id"], "7000000000000000011");
        }
    }

    #[test]
    fn missing_favorite_keeps_the_playable_creator_copy_and_heart() {
        let result = deduplicate_videos(vec![
            row("favorite", "missing"),
            row("example_creator", "downloaded"),
        ]);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["favorite"], true);
        assert_eq!(result[0]["status"], "downloaded");
        assert_eq!(result[0]["source"], "example_creator");
        assert_eq!(result[0]["path"], "example_creator/7000000000000000011.mp4");
    }

    #[test]
    fn different_video_ids_stay_separate() {
        let first = row("example_creator", "downloaded");
        let mut second = first.clone();
        second["id"] = "7000000000000000012".into();
        assert_eq!(deduplicate_videos(vec![first, second]).len(), 2);
    }
}
