use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::db::{atomic_write_text, critical_recovery, ensure_file, logger::Log, state_dir};

const SUSTAINED_FAILURE_COUNT: u64 = 2;

#[derive(Debug, Serialize, Deserialize, Default)]
struct PollHealth {
    #[serde(default)]
    streak_started_at: Option<DateTime<Local>>,
    #[serde(default)]
    consecutive_failures: u64,
    #[serde(default)]
    last_error: Option<String>,
}

fn health_path() -> PathBuf {
    state_dir().join("poll_health.json")
}

fn load() -> PollHealth {
    let path = health_path();
    if let Ok(file) = fs::File::open(&path) {
        if let Ok(state) = serde_json::from_reader(file) {
            return state;
        }
    }
    PollHealth::default()
}

fn save(state: &PollHealth) -> Result<()> {
    let path = health_path();
    ensure_file(&path, "{}")?;
    let body = serde_json::to_string_pretty(state)?;
    atomic_write_text(&path, &body)
}

pub fn record_poll_success() {
    let _ = save(&PollHealth::default());
    critical_recovery::record_poll_success();
}

pub fn reset_poll_failures() {
    let _ = save(&PollHealth::default());
}

fn record_poll_failure(error: &str) -> Option<String> {
    let mut state = load();
    if state.streak_started_at.is_none() {
        state.streak_started_at = Some(Local::now());
    }
    state.consecutive_failures += 1;
    state.last_error = Some(error.chars().take(2000).collect());
    let count = state.consecutive_failures;
    let _ = save(&state);

    if count < SUSTAINED_FAILURE_COUNT {
        return None;
    }

    Some(format!(
        "Poll cycle errors occurred {} times in a row. Fix the issue (often: run login to refresh cookies), then dismiss this alert to resume.\n\nRecent errors:\n{}\n\nSee state/error.log for full details.",
        count,
        error
    ))
}

pub fn handle_poll_cycle_errors(errors: &[String]) {
    if errors.is_empty() {
        record_poll_success();
        return;
    }

    let combined = errors.join("\n\n");
    if is_port_exhaustion_error(&combined) {
        match critical_recovery::kill_archiver_chrome() {
            Ok(killed) => {
                Log::info(format!(
                    "port exhaustion: killed {killed} stale Chrome process(es); failure streak reset"
                ));
            }
            Err(e) => Log::error(format!(
                "port exhaustion: failed to kill stale Chrome: {e:#}"
            )),
        }
        reset_poll_failures();
        return;
    }

    if let Some(message) = record_poll_failure(&combined) {
        Log::pause_for_user_attention(message);
        reset_poll_failures();
    }
}

pub fn is_port_exhaustion_error(error: &str) -> bool {
    error.contains("no available ports between")
}

pub fn is_tiktok_slow_down_error(error: &str) -> bool {
    error
        .to_ascii_lowercase()
        .contains("err_http_response_code_failure")
}

pub fn maybe_critical_fail_on_poll_error(error: &str) {
    handle_poll_cycle_errors(&[error.to_string()]);
}
