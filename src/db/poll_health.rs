use std::path::PathBuf;

use anyhow::Result;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::db::{atomic_write_text, critical_recovery, ensure_file, logger::Log, state_dir};

// Desktop recovery gets ten completed failed checks before requiring attention.
// Individual video attempts are separate from this persisted check streak.
const CRITICAL_FAILURE_COUNT: u64 = 10;

#[derive(Debug, Serialize, Deserialize, Default)]
struct PollHealth {
    #[serde(default)]
    streak_started_at: Option<DateTime<Local>>,
    #[serde(default)]
    consecutive_failures: u64,
    #[serde(default)]
    last_error: Option<String>,
    // Persist desktop health through cooldowns and app/worker restarts. A live
    // process is not proof that pending downloads can make progress.
    #[serde(default)]
    status: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    alerted: bool,
}

impl PollHealth {
    fn failure(&mut self, error: &str) -> bool {
        self.streak_started_at.get_or_insert_with(Local::now);
        self.consecutive_failures += 1;
        self.last_error = Some(error.chars().take(2000).collect());
        self.status = if is_browser_failure(error) {
            "blocked"
        } else {
            "degraded"
        }
        .into();
        self.message = Some(if is_browser_failure(error) {
            "Downloads are blocked because Chrome could not start or stay connected. Automatic recovery will retry.".into()
        } else {
            "The last check failed. The archiver will retry; some pending videos may not have been reached.".into()
        });
        if self.consecutive_failures >= critical_failure_threshold(error) && !self.alerted {
            // Persist acknowledgement only after the popup returns OK. A
            // worker restart while it opens must not suppress the next alert.
            self.status = "attention".into();
            self.message = Some("Repeated failures prevented a successful check. Dismiss the critical error popup to resume recovery.".into());
            true
        } else {
            false
        }
    }
}

fn health_path() -> PathBuf {
    state_dir().join("poll_health.json")
}

fn load() -> PollHealth {
    let path = health_path();
    if let Ok(contents) = crate::db::read_bytes(&path) {
        if let Ok(state) = serde_json::from_slice(&contents) {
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
    persist(&PollHealth::default());
    critical_recovery::record_poll_success();
}

// The desktop stops the old worker before this explicit user reset, so a late
// failed check cannot overwrite it. Keep the error in the support log.
pub fn acknowledge_failure() -> Result<()> {
    let previous = load();
    save(&PollHealth::default())?;
    critical_recovery::record_poll_success();
    Log::info(format!(
        "User acknowledged {} failed checks and resumed recovery. Previous error: {}",
        previous.consecutive_failures,
        previous.last_error.as_deref().unwrap_or("none")
    ));
    Ok(())
}

pub fn record_download_success() {
    let mut state = load();
    // A saved video proves browser progress, but cannot erase failed checks:
    // another creator may still fail later in the same desktop run.
    if state.last_error.as_deref().is_some_and(is_browser_failure) {
        state.status = "degraded".into();
        state.message = Some("Downloads are progressing again. A successful full check is still needed to clear the failure streak.".into());
        persist(&state);
        Log::info("browser recovery confirmed: a pending video finished downloading".into());
    }
}

pub fn browser_recovering(error: &str) {
    let mut state = load();
    state.status = "recovering".into();
    state.message =
        Some("Chrome failed to start. Cleaning up its browser processes and retrying once.".into());
    state.last_error = Some(format!(
        "browser launch failed: {}",
        error.chars().take(1900).collect::<String>()
    ));
    state.streak_started_at.get_or_insert_with(Local::now);
    persist(&state);
}

pub fn browser_blocked(error: &str) {
    let mut state = load();
    state.status = "blocked".into();
    state.message = Some(
        "Downloads are blocked because Chrome could not start after cleanup and retry.".into(),
    );
    state.last_error = Some(error.chars().take(2000).collect());
    state.streak_started_at.get_or_insert_with(Local::now);
    persist(&state);
}

fn persist(state: &PollHealth) {
    if let Err(error) = save(state) {
        Log::error(format!("Could not persist archiver health: {error:#}"));
    }
}

fn record_poll_failure(error: &str) -> Option<String> {
    let mut state = load();
    let alert = state.failure(error);
    let count = state.consecutive_failures;
    persist(&state);

    let critical_threshold = critical_failure_threshold(error);
    if !alert {
        return None;
    }

    Some(format!(
        // The desktop's concise support log replaces the separate error file.
        "Poll cycle errors occurred {count} times in a row (critical threshold: {critical_threshold}). Fix the issue, then dismiss this alert to resume.\n\nRecent errors:\n{error}\n\nSee state/archiver.log for details.",
    ))
}

pub fn handle_poll_cycle_errors(errors: &[String]) {
    if errors.is_empty() {
        record_poll_success();
        return;
    }

    let combined = errors.join("\n\n");
    if is_browser_failure(&combined) {
        // Discovery recovery must preserve independent provider Chrome sessions.
        let cleanup = if std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
            critical_recovery::kill_chrome_for_profile(&state_dir().join("tiktok_profile"))
        } else { critical_recovery::kill_archiver_chrome() };
        match cleanup {
            Ok(killed) => {
                Log::info(format!(
                    "browser recovery: removed {killed} leftover Chrome process(es); failure streak preserved"
                ));
            }
            Err(e) => Log::error(format!(
                "browser recovery: failed to kill leftover Chrome: {e:#}"
            )),
        }
    }

    if let Some(message) = record_poll_failure(&combined) {
        // Desktop recovery is acknowledged on the home screen. A worker-owned
        // blocking popup can strand polling behind an inaccessible window.
        if std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
            Log::error(format!("Critical check failure: {message}"));
            let mut state = load();
            state.alerted = true;
            state.message = Some("Repeated checks failed. Automatic retries continue. Choose OK, resume to reset the failure count and start a fresh check.".into());
            persist(&state);
            return;
        }
        let acknowledged = Log::pause_for_user_attention(message);
        // Acknowledgement is not recovery. Keep the streak and warning until
        // a genuinely successful poll, without repeating the same modal.
        let mut state = load();
        state.alerted = acknowledged;
        state.status = if is_browser_failure(&combined) {
            "blocked"
        } else {
            "degraded"
        }
        .into();
        state.message = Some(if acknowledged {
            "Critical error acknowledged. Recovery will retry; a successful check is still needed."
        } else {
            "The critical error popup could not open. Recovery will retry, and the next failed check will try the popup again."
        }.into());
        persist(&state);
    }
}

pub fn is_port_exhaustion_error(error: &str) -> bool {
    error.contains("no available ports between")
}

pub fn is_browser_failure(error: &str) -> bool {
    is_port_exhaustion_error(error)
        || error.contains("browser launch failed")
        || error.contains("launch public downloader browser")
        || error.contains("Chrome cleanup failed")
        || error.contains("underlying connection is closed")
}

pub fn is_tiktok_slow_down_error(error: &str) -> bool {
    is_tiktok_blocking_error(error)
}

fn critical_failure_threshold(_error: &str) -> u64 {
    CRITICAL_FAILURE_COUNT
}

fn is_tiktok_blocking_error(error: &str) -> bool {
    let normalized = error.to_ascii_lowercase();
    normalized.contains("err_http_response_code_failure")
        || (normalized.contains("tiktok")
            && (normalized.contains("403")
                || normalized.contains("forbidden")
                || normalized.contains("access denied")
                || normalized.contains("blocked")))
}

pub fn maybe_critical_fail_on_poll_error(error: &str) {
    handle_poll_cycle_errors(&[error.to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiktok_blocking_errors_escalate_after_ten_failures() {
        assert_eq!(
            critical_failure_threshold("TikTok returned HTTP 403 Forbidden"),
            CRITICAL_FAILURE_COUNT
        );
        assert_eq!(
            critical_failure_threshold("ERR_HTTP_RESPONSE_CODE_FAILURE"),
            CRITICAL_FAILURE_COUNT
        );
    }

    #[test]
    fn transient_errors_need_ten_consecutive_failures() {
        assert_eq!(
            critical_failure_threshold("profile navigation timed out"),
            CRITICAL_FAILURE_COUNT
        );
    }

    #[test]
    fn repeated_port_failures_alert_even_after_cleanup_and_restart() {
        let error = "There are no available ports between 8000 and 9000 for debugging";
        let mut state = PollHealth::default();
        assert!(!state.failure(error));
        assert_eq!(state.status, "blocked");
        // The persisted state must survive a worker restart and cleanup.
        let mut restored: PollHealth =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        for _ in 2..CRITICAL_FAILURE_COUNT {
            assert!(!restored.failure(error));
        }
        assert!(restored.failure(error));
        assert_eq!(restored.status, "attention");
        assert_eq!(restored.consecutive_failures, CRITICAL_FAILURE_COUNT);
        restored.alerted = true;
        assert!(
            !restored.failure(error),
            "one alert per unresolved failure streak"
        );
        assert_eq!(restored.status, "blocked");
        let mut recovered = PollHealth::default();
        for _ in 1..CRITICAL_FAILURE_COUNT {
            assert!(!recovered.failure(error));
        }
        assert!(
            recovered.failure(error),
            "a new failure streak must alert again"
        );
    }

    #[test]
    fn browser_timeout_and_closed_connection_escalate_without_the_old_port_text() {
        assert_eq!(
            critical_failure_threshold("browser launch failed after Chrome cleanup: timeout"),
            CRITICAL_FAILURE_COUNT
        );
        assert_eq!(
            critical_failure_threshold("underlying connection is closed"),
            CRITICAL_FAILURE_COUNT
        );
    }
}
