//! Desktop-only record of when each creator was last checked successfully, so
//! creators on a custom schedule (e.g. weekly) are skipped until they are due.
use crate::db::{atomic_write_text, state_dir};
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use std::{collections::HashMap, path::PathBuf};

pub type CreatorChecks = HashMap<String, DateTime<Utc>>;

fn checks_file() -> PathBuf {
    state_dir().join("creator_checks.json")
}

pub fn load_checks() -> CreatorChecks {
    crate::db::read_text(checks_file())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Creators never checked before are due immediately.
pub fn is_due(checks: &CreatorChecks, username: &str, interval_minutes: u32, now: DateTime<Utc>) -> bool {
    checks
        .get(username)
        .is_none_or(|last| now - *last >= Duration::minutes(i64::from(interval_minutes)))
}

pub fn record_check(username: &str) -> Result<()> {
    if crate::db::storage::managed(&checks_file()) {
        return crate::db::storage::update::<CreatorChecks, _>(&checks_file(), |checks| { checks.insert(username.to_string(), Utc::now()); });
    }
    let mut checks = load_checks();
    checks.insert(username.to_string(), Utc::now());
    atomic_write_text(&checks_file(), &serde_json::to_string_pretty(&checks)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creators_are_due_once_their_interval_has_passed() {
        let now = Utc::now();
        let checks = CreatorChecks::from([("a".to_string(), now - Duration::days(2))]);
        assert!(!is_due(&checks, "a", 3 * 24 * 60, now));
        assert!(is_due(&checks, "a", 2 * 24 * 60, now));
        assert!(is_due(&checks, "never", 7 * 24 * 60, now));
    }
}
