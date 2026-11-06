use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::db::{atomic_write_text, ensure_file, state_dir};

static TRAY_STATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TrayState {
    #[serde(default)]
    pub unread_by_username: BTreeMap<String, u64>,
    #[serde(default = "default_polling_enabled")]
    pub polling_enabled: bool,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            unread_by_username: BTreeMap::new(),
            polling_enabled: true,
        }
    }
}

fn default_polling_enabled() -> bool {
    true
}

fn state_path() -> PathBuf {
    state_dir().join("tray_state.json")
}

fn load_state(path: &PathBuf) -> Result<TrayState> {
    ensure_file(path, "{}\n")?;
    Ok(crate::db::read_bytes(path)
        .ok()
        .and_then(|contents| serde_json::from_slice(&contents).ok())
        .unwrap_or_default())
}

fn with_state<T>(action: impl FnOnce(&mut TrayState) -> T) -> Result<T> {
    let _guard = TRAY_STATE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("tray state mutex poisoned");
    let path = state_path();
    if crate::db::storage::managed(&path) { return crate::db::storage::update::<TrayState, T>(&path, action); }
    let mut state = load_state(&path)?;
    let output = action(&mut state);
    atomic_write_text(&path, &serde_json::to_string_pretty(&state)?)?;
    Ok(output)
}

pub fn snapshot() -> TrayState {
    let _guard = TRAY_STATE_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("tray state mutex poisoned");
    load_state(&state_path()).unwrap_or_default()
}

pub fn record_download(username: &str) -> Result<()> {
    let username = username.trim_start_matches('@').trim();
    if username.is_empty() {
        return Ok(());
    }
    with_state(|state| {
        *state
            .unread_by_username
            .entry(username.to_string())
            .or_default() += 1;
    })
}

pub fn clear_unread_downloads() -> Result<()> {
    with_state(|state| state.unread_by_username.clear())
}

pub fn set_polling_enabled(enabled: bool) -> Result<()> {
    with_state(|state| state.polling_enabled = enabled)
}

pub fn polling_enabled() -> bool {
    snapshot().polling_enabled
}
