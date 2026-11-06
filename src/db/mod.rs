//v0
pub mod config;
pub mod creator_checks;
pub mod critical_alert;
pub mod critical_recovery;
pub mod logger;
pub mod poll_health;
pub mod tray_state;
pub mod video;
pub mod storage;

use crate::{
    browser::{cookies_have_any, log_auth_storage_status},
    db::{
        config::{load_config, Config},
        video::videos_file,
    },
    discover::login,
    print_how_to_use_and_exit, RunMode,
};
use anyhow::Result;
use std::{
    fs,
    path::{Path, PathBuf},
};

//v1
fn ensure_state_dir(state_dir: &Path) {
    if state_dir.exists() {
        return;
    }
    if let Err(e) = fs::create_dir_all(state_dir) {
        print_how_to_use_and_exit(&format!(
            "Failed to create state directory {}: {}",
            state_dir.display(),
            e
        ));
    }
}
//v1
pub fn state_dir() -> PathBuf {
    // Only the Tauri adapter sets this override; PM2 retains its adjacent state.
    if let Some(root) = std::env::var_os("TTA_DATA_DIR") {
        let desktop_state = PathBuf::from(root).join("state");
        ensure_state_dir(&desktop_state);
        return desktop_state;
    }
    if cfg!(debug_assertions) {
        let manifest_state = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("state");
        ensure_state_dir(&manifest_state);
        return manifest_state;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let exe_state = exe.parent().unwrap_or_else(|| Path::new(".")).join("state");
    ensure_state_dir(&exe_state);
    exe_state
}

//v1
pub fn ensure_file(path: &PathBuf, default_contents: &str) -> Result<()> {
    // Desktop state lives in SQLite; legacy paths are import-only identifiers.
    if storage::managed(path) {
        return storage::ensure(path, default_contents);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        if fs::metadata(path)?.len() == 0 {
            atomic_write_text(path, default_contents)?;
        }
        return Ok(());
    }
    atomic_write_text(path, default_contents)?;
    Ok(())
}

//v1
pub fn atomic_write_text(path: &Path, contents: &str) -> Result<()> {
    // Keep all desktop/worker writes off the preserved migration source files.
    if storage::managed(path) {
        return storage::write(path, contents);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&tmp_path)?;
        std::io::Write::write_all(&mut file, contents.as_bytes())?;
        std::io::Write::flush(&mut file)?;
        file.sync_all()?;
    }
    match fs::rename(&tmp_path, path) {
        Ok(_) => {}
        Err(_) => {
            if path.exists() {
                fs::remove_file(path)?;
            }
            fs::rename(&tmp_path, path)?;
        }
    }
    Ok(())
}

/// Shared reads keep the desktop and worker on the same SQLite source of truth.
pub fn read_text(path: impl AsRef<Path>) -> Result<String> {
    let path = path.as_ref();
    if storage::managed(path) { storage::read(path) } else { Ok(fs::read_to_string(path)?) }
}
pub fn read_bytes(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    Ok(read_text(path)?.into_bytes())
}
pub fn data_exists(path: impl AsRef<Path>) -> Result<bool> {
    let path = path.as_ref();
    if storage::managed(path) { storage::exists(path) } else { Ok(path.exists()) }
}

//v1
pub async fn check_state(mode: &RunMode) {
    let (cookies_path, _) = general_check();
    match mode {
        RunMode::Login => {
            log_auth_storage_status();
        }
        RunMode::Default | RunMode::Dev | RunMode::Retry(_) => {
            log_auth_storage_status();
            if !cookies_have_any(&cookies_path) {
                println!("No TikTok login detected, starting login flow.");
                if let Err(e) = login().await {
                    print_how_to_use_and_exit(&format!("Login failed: {}", e));
                }
                if !cookies_have_any(&cookies_path) {
                    print_how_to_use_and_exit(
                        "Login completed but no cookies were saved. Please try again.",
                    );
                }
            }
        }
        RunMode::RecheckFavorites(_) => {}
    }
}

//v0
fn general_check() -> (PathBuf, Config) {
    let state_dir = state_dir();

    if let Err(e) = videos_file() {
        print_how_to_use_and_exit(&format!("Failed to init seen_videos.json: {}", e));
    }
    let cookies_path = state_dir.join("saved_cookies.json");
    if let Err(e) = ensure_file(&cookies_path, "{\n  \"cookies\": []\n}\n") {
        print_how_to_use_and_exit(&format!("Failed to init saved_cookies.json: {}", e));
    }
    let config = match load_config() {
        Ok(c) => c,
        Err(e) => {
            print_how_to_use_and_exit(&format!("Failed to load config.yaml: {}", e));
        }
    };

    if config.accounts.iter().all(|a| a.trim().is_empty()) {
        print_how_to_use_and_exit(
            "No accounts configured in config.yaml. Add at least one username under `accounts:`.",
        );
    }
    (cookies_path, config)
}
