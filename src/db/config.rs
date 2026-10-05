use crate::db::ensure_file;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub accounts: Vec<String>,
    pub download_dir: String,
    #[serde(default)]
    pub download_fav: bool,
    #[serde(default = "default_poll_accounts")]
    pub poll_accounts: bool,
    /// Public downloader routes, tried in order. SnapTik is intentionally not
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
    #[serde(default = "default_discord_max_upload_bytes")]
    pub discord_max_upload_bytes: u64,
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

fn default_download_providers() -> Vec<String> {
    vec!["ttsave".to_string(), "documentaves".to_string()]
}

pub fn load_config() -> Result<Config> {
    let path = config_file()?;
    let file = fs::File::open(&path)?;
    Ok(serde_yaml::from_reader(&file)?)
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
