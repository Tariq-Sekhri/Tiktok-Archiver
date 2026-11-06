use crate::db::ensure_file;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub accounts: Vec<String>,
    pub download_dir: String,
    #[serde(default)]
    pub download_fav: bool,
    #[serde(default = "default_poll_accounts")]
    pub poll_accounts: bool,
    // Desktop-configured delay between runs; old configurations keep five minutes.
    #[serde(default = "default_poll_interval_minutes", deserialize_with = "deserialize_poll_interval_minutes")]
    pub poll_interval_minutes: u16,
    /// Desktop-selectable downloader routes, tried in order. SnapTik is intentionally not
    /// included: it frequently returns a low-resolution variant.
    #[serde(default = "default_download_providers")]
    pub download_providers: Vec<String>,
    /// Omitted users and omitted enabled flags never upload.
    #[serde(default, deserialize_with = "deserialize_discord_uploads")]
    pub discord_uploads: HashMap<String, Vec<DiscordUploadConfig>>,
    // Desktop master switches pause a source without overwriting destination flags.
    // Missing entries preserve uploads from existing desktop and legacy configs.
    #[serde(default)]
    pub discord_source_enabled: HashMap<String, bool>,
    // Desktop reusable webhook choices; destinations still store resolved URLs
    // so the worker retains its existing routing and queue behavior.
    #[serde(default)]
    pub discord_saved_webhooks: Vec<SavedWebhook>,
    // Desktop imports existing destination URLs once. Remember completion so
    // removing a reusable choice does not recreate it on the next page visit.
    #[serde(default)]
    pub discord_saved_webhooks_migrated: bool,
    #[serde(default = "default_discord_max_upload_bytes")]
    pub discord_max_upload_bytes: u64,
    // Desktop custom check schedules. The built-in Normal schedule is implicit
    // (every run), so existing configs and unassigned creators keep today's behavior.
    #[serde(default)]
    pub tracking_schedules: Vec<TrackingSchedule>,
    /// Creator username -> custom schedule id. Missing entries use Normal.
    #[serde(default)]
    pub creator_schedules: HashMap<String, String>,
    // Desktop Story archiving. Off unless enabled globally and per creator;
    // existing configs keep their current behavior.
    #[serde(default)]
    pub archive_stories: bool,
    /// Creator username -> explicit Story choice. Missing entries mean off.
    #[serde(default)]
    pub story_creators: HashMap<String, bool>,
    /// Creator username -> folder name inside download_dir. Lets several
    /// accounts (or a renamed folder shared with other apps) save together.
    /// Missing entries use the username, so existing archives are unchanged.
    #[serde(default)]
    pub folder_aliases: HashMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TrackingSchedule {
    pub id: String,
    pub name: String,
    pub interval_minutes: u32,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SavedWebhook {
    pub id: String,
    pub name: String,
    pub webhook_url: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DiscordUploadConfig {
    // Desktop display metadata only; routing still uses the webhook URL.
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub webhook_url: String,
}

impl Config {
    pub fn discord_source_is_enabled(&self, source: &str) -> bool {
        self.discord_source_enabled
            .get(source)
            .copied()
            .unwrap_or(true)
    }

    /// Folder inside download_dir that holds this video's file.
    pub fn video_folder<'a>(&'a self, username: &'a str, is_fav: bool) -> &'a str {
        if is_fav {
            return "favs";
        }
        self.folder_aliases
            .get(username)
            .map(String::as_str)
            .filter(|folder| !folder.trim().is_empty())
            .unwrap_or(username)
    }

    pub fn stories_enabled_for(&self, username: &str) -> bool {
        self.archive_stories && self.story_creators.get(username).copied().unwrap_or(false)
    }

    /// Minimum minutes between checks for a creator, or None for Normal
    /// (checked every run). Unknown schedule ids fall back to Normal.
    pub fn creator_interval_minutes(&self, username: &str) -> Option<u32> {
        let id = self.creator_schedules.get(username)?;
        self.tracking_schedules
            .iter()
            .find(|schedule| &schedule.id == id)
            .map(|schedule| schedule.interval_minutes)
    }
}

// Desktop destinations allow several channels per source. Accept the original
// single-webhook YAML too, so existing PM2/desktop settings keep their flags.
fn deserialize_discord_uploads<'de, D>(
    deserializer: D,
) -> std::result::Result<HashMap<String, Vec<DiscordUploadConfig>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Destinations {
        Many(Vec<DiscordUploadConfig>),
        Legacy(DiscordUploadConfig),
    }
    let values = HashMap::<String, Destinations>::deserialize(deserializer)?;
    Ok(values
        .into_iter()
        .map(|(source, value)| {
            (
                source,
                match value {
                    Destinations::Many(rows) => rows,
                    Destinations::Legacy(row) => vec![row],
                },
            )
        })
        .collect())
}

fn default_discord_max_upload_bytes() -> u64 {
    10_000_000
}

fn default_poll_accounts() -> bool {
    true
}

fn default_poll_interval_minutes() -> u16 {
    5
}

#[cfg(test)]
mod interval_tests {
    use super::Config;

    #[test]
    fn existing_configs_default_to_five_minutes_and_edits_round_trip() {
        let mut config: Config = serde_json::from_str(r#"{"accounts":[],"download_dir":"downloads"}"#).unwrap();
        assert_eq!(config.poll_interval_minutes, 5);
        config.poll_interval_minutes = 10;
        let saved = serde_yaml::to_string(&config).unwrap();
        assert_eq!(serde_yaml::from_str::<Config>(&saved).unwrap().poll_interval_minutes, 10);
    }

    #[test]
    fn saved_webhooks_round_trip_and_old_configs_default_to_empty() {
        let mut config: Config = serde_json::from_str(r#"{"accounts":[],"download_dir":"downloads"}"#).unwrap();
        assert!(config.discord_saved_webhooks.is_empty());
        config.discord_saved_webhooks.push(super::SavedWebhook {
            id: "archive".into(), name: "Archive".into(), webhook_url: "placeholder".into(),
        });
        let saved = serde_yaml::to_string(&config).unwrap();
        let reloaded: Config = serde_yaml::from_str(&saved).unwrap();
        assert_eq!(reloaded.discord_saved_webhooks[0].name, "Archive");
        assert_eq!(reloaded.discord_saved_webhooks[0].webhook_url, "placeholder");
        assert!(reloaded.discord_uploads.is_empty());
    }

    #[test]
    fn creators_without_a_known_custom_schedule_use_normal() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "accounts": ["a", "b", "c"],
            "download_dir": "downloads",
            "tracking_schedules": [{"id": "weekly", "name": "Weekly", "interval_minutes": 10080}],
            "creator_schedules": {"a": "weekly", "b": "deleted"}
        }))
        .unwrap();
        assert_eq!(config.creator_interval_minutes("a"), Some(10080));
        assert_eq!(config.creator_interval_minutes("b"), None);
        assert_eq!(config.creator_interval_minutes("c"), None);
    }

    #[test]
    fn stories_are_off_unless_enabled_globally_and_per_creator() {
        let mut config: Config = serde_json::from_str(r#"{"accounts":["a","b"],"download_dir":"downloads"}"#).unwrap();
        assert!(!config.archive_stories);
        config.story_creators.insert("a".into(), true);
        assert!(!config.stories_enabled_for("a"));
        config.archive_stories = true;
        assert!(config.stories_enabled_for("a"));
        assert!(!config.stories_enabled_for("b"));
    }

    #[test]
    fn folder_aliases_redirect_creators_but_not_favorites() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "accounts": ["alt", "main"],
            "download_dir": "downloads",
            "folder_aliases": {"alt": "main", "blank": " "}
        }))
        .unwrap();
        assert_eq!(config.video_folder("alt", false), "main");
        assert_eq!(config.video_folder("main", false), "main");
        assert_eq!(config.video_folder("blank", false), "blank");
        assert_eq!(config.video_folder("alt", true), "favs");
        let old: Config = serde_json::from_str(r#"{"accounts":[],"download_dir":"downloads"}"#).unwrap();
        assert!(old.folder_aliases.is_empty());
    }

    #[test]
    fn invalid_intervals_are_rejected_before_the_worker_runs() {
        for minutes in [0, 61, 65535] {
            let value = serde_json::json!({"accounts":[],"download_dir":"downloads","poll_interval_minutes":minutes});
            assert!(serde_json::from_value::<Config>(value).is_err());
        }
    }
}

fn deserialize_poll_interval_minutes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<u16, D::Error> {
    let minutes = u16::deserialize(deserializer)?;
    if !(1..=60).contains(&minutes) {
        return Err(serde::de::Error::custom("Wait between runs must be between 1 and 60 minutes"));
    }
    Ok(minutes)
}

fn default_download_providers() -> Vec<String> {
    vec!["ttsave".to_string(), "documentaves".to_string()]
}

pub fn load_config() -> Result<Config> {
    let path = config_file()?;
    Ok(serde_yaml::from_str(&crate::db::read_text(&path)?)?)
}

pub fn config_file() -> Result<PathBuf> {
    // Tauri opts into a per-user data root. Legacy CLI/PM2 paths stay unchanged.
    if let Some(root) = env::var_os("TTA_DATA_DIR") {
        let path = PathBuf::from(root).join("config.yaml");
        ensure_file(&path, "accounts: []\ndownload_dir: downloads\n")?;
        return Ok(path);
    }
    let dir = if cfg!(debug_assertions) {
        env::var("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    } else {
        let exe = env::current_exe()?;
        exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf()
    };
    let path = dir.join("config.yaml");
    ensure_file(&path, "accounts:\n# - username1\ndownload_dir: downloads\n")?;
    Ok(path)
}

pub fn is_tracked(entry: &str) -> bool {
    let entry = entry.trim();
    !entry.ends_with(":false")
}

pub fn load_tracked_accounts() -> Result<Vec<String>> {
    Ok(load_config()?
        .accounts
        .into_iter()
        .filter(|acc| is_tracked(acc))
        .collect())
}
