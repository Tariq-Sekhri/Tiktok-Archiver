//! Stable creator identity (numeric user ID and secUid) beside the current
//! username. Handles can be renamed and reused, so a matching handle alone
//! never merges accounts, and conflicting stable IDs are rejected.
use crate::db::{atomic_write_text, state_dir};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CreatorIdentity {
    /// Archive folder chosen when the creator was first recorded. Kept through
    /// renames so existing Story files stay associated.
    pub folder: String,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sec_uid: Option<String>,
    /// Previous usernames, for display and lookups after a rename.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

/// What the profile or a verified post author says about an account. Any field
/// may be missing; missing IDs never disable tracking.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedIdentity {
    pub username: String,
    pub user_id: Option<String>,
    pub sec_uid: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IdentityOutcome {
    /// Matches (or newly creates) this record; its folder is authoritative.
    Known(CreatorIdentity),
    /// The tracked handle now belongs to a different stable account, or the
    /// observed IDs point at two different records.
    Conflict(String),
}

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct IdentityStore {
    #[serde(default)]
    pub creators: Vec<CreatorIdentity>,
}

fn same(a: &Option<String>, b: &Option<String>) -> Option<bool> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a == b),
        _ => None,
    }
}

fn eq_handle(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl IdentityStore {
    pub fn by_username(&self, username: &str) -> Option<&CreatorIdentity> {
        self.creators.iter().find(|c| eq_handle(&c.username, username))
    }

    /// Record an observation for the tracked `tracked_username`.
    pub fn observe(&mut self, tracked_username: &str, observed: &ObservedIdentity, now: DateTime<Utc>) -> IdentityOutcome {
        let stable_matches: Vec<usize> = self
            .creators
            .iter()
            .enumerate()
            .filter(|(_, c)| same(&c.user_id, &observed.user_id) == Some(true) || same(&c.sec_uid, &observed.sec_uid) == Some(true))
            .map(|(index, _)| index)
            .collect();
        if stable_matches.len() > 1 {
            return IdentityOutcome::Conflict(format!(
                "@{} matches two different archived accounts by user ID and secUid",
                observed.username
            ));
        }
        if let Some(&index) = stable_matches.first() {
            let record = &self.creators[index];
            if same(&record.user_id, &observed.user_id) == Some(false) || same(&record.sec_uid, &observed.sec_uid) == Some(false) {
                return IdentityOutcome::Conflict(format!(
                    "@{} has a user ID and secUid belonging to different accounts",
                    observed.username
                ));
            }
            // The tracked handle may already belong to a different record; a
            // stable-ID match says the observed account is that other record.
            if let Some(owner) = self.by_username(tracked_username) {
                if owner.folder != record.folder && !eq_handle(&observed.username, tracked_username) {
                    return IdentityOutcome::Conflict(format!(
                        "@{tracked_username} showed content from @{}, a different archived account",
                        observed.username
                    ));
                }
            }
            let record = &mut self.creators[index];
            record.user_id = record.user_id.clone().or(observed.user_id.clone());
            record.sec_uid = record.sec_uid.clone().or(observed.sec_uid.clone());
            if !observed.username.is_empty() && !eq_handle(&record.username, &observed.username) {
                let old = std::mem::replace(&mut record.username, observed.username.clone());
                if !record.aliases.iter().any(|alias| eq_handle(alias, &old)) {
                    record.aliases.push(old);
                }
            }
            record.updated_at = now;
            return IdentityOutcome::Known(record.clone());
        }
        // No stable match: either a new creator or a record that lacks IDs.
        if let Some(index) = self.creators.iter().position(|c| eq_handle(&c.username, tracked_username)) {
            let record = &mut self.creators[index];
            let has_ids = record.user_id.is_some() || record.sec_uid.is_some();
            let observed_ids = observed.user_id.is_some() || observed.sec_uid.is_some();
            if has_ids && observed_ids {
                // Both sides have IDs and none matched: the handle was reused.
                return IdentityOutcome::Conflict(format!(
                    "@{tracked_username} now belongs to a different TikTok account than the archived one"
                ));
            }
            record.user_id = record.user_id.clone().or(observed.user_id.clone());
            record.sec_uid = record.sec_uid.clone().or(observed.sec_uid.clone());
            record.updated_at = now;
            return IdentityOutcome::Known(record.clone());
        }
        let username = if observed.username.is_empty() { tracked_username } else { &observed.username };
        let record = CreatorIdentity {
            folder: self.unique_folder(username),
            username: username.to_string(),
            user_id: observed.user_id.clone(),
            sec_uid: observed.sec_uid.clone(),
            aliases: Vec::new(),
            updated_at: now,
        };
        self.creators.push(record.clone());
        IdentityOutcome::Known(record)
    }

    fn unique_folder(&self, username: &str) -> String {
        let taken = |name: &str| self.creators.iter().any(|c| c.folder.eq_ignore_ascii_case(name));
        if !taken(username) {
            return username.to_string();
        }
        (2..).map(|n| format!("{username}-{n}")).find(|name| !taken(name)).expect("unbounded range")
    }
}

fn identities_file() -> PathBuf {
    state_dir().join("creator_identities.json")
}

pub fn load_identities() -> Result<IdentityStore> {
    let path = identities_file();
    if !crate::db::data_exists(&path)? {
        return Ok(IdentityStore::default());
    }
    serde_json::from_slice(&crate::db::read_bytes(path)?).context("load creator_identities.json")
}

pub fn save_identities(store: &IdentityStore) -> Result<()> {
    atomic_write_text(&identities_file(), &serde_json::to_string_pretty(store)?)
}

/// Only the watcher process writes identities, so load/observe/save is enough.
pub fn observe_identity(tracked_username: &str, observed: &ObservedIdentity) -> Result<IdentityOutcome> {
    let mut store = load_identities()?;
    let outcome = store.observe(tracked_username, observed, Utc::now());
    if matches!(outcome, IdentityOutcome::Known(_)) {
        save_identities(&store)?;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(username: &str, uid: Option<&str>, sec: Option<&str>) -> ObservedIdentity {
        ObservedIdentity {
            username: username.into(),
            user_id: uid.map(Into::into),
            sec_uid: sec.map(Into::into),
        }
    }

    fn known(outcome: IdentityOutcome) -> CreatorIdentity {
        match outcome {
            IdentityOutcome::Known(record) => record,
            IdentityOutcome::Conflict(reason) => panic!("unexpected conflict: {reason}"),
        }
    }

    #[test]
    fn rename_keeps_folder_and_records_alias() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        known(store.observe("old_name", &seen("old_name", Some("1"), Some("S1")), now));
        let renamed = known(store.observe("old_name", &seen("new_name", Some("1"), None), now));
        assert_eq!(renamed.folder, "old_name");
        assert_eq!(renamed.username, "new_name");
        assert_eq!(renamed.aliases, vec!["old_name".to_string()]);
        assert_eq!(store.creators.len(), 1);
    }

    #[test]
    fn reused_handle_with_different_ids_is_rejected_not_merged() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        known(store.observe("handle", &seen("handle", Some("1"), Some("S1")), now));
        let outcome = store.observe("handle", &seen("handle", Some("2"), Some("S2")), now);
        assert!(matches!(outcome, IdentityOutcome::Conflict(_)));
        assert_eq!(store.creators.len(), 1);
        assert_eq!(store.creators[0].user_id.as_deref(), Some("1"));
    }

    #[test]
    fn user_id_and_sec_uid_pointing_at_different_records_conflict() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        known(store.observe("a", &seen("a", Some("1"), Some("SA")), now));
        known(store.observe("b", &seen("b", Some("2"), Some("SB")), now));
        assert!(matches!(store.observe("a", &seen("a", Some("1"), Some("SB")), now), IdentityOutcome::Conflict(_)));
    }

    #[test]
    fn username_only_entries_migrate_and_gain_ids_later() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        let first = known(store.observe("legacy", &seen("legacy", None, None), now));
        assert_eq!(first.user_id, None);
        let upgraded = known(store.observe("legacy", &seen("legacy", Some("9"), None), now));
        assert_eq!(upgraded.user_id.as_deref(), Some("9"));
        assert_eq!(upgraded.folder, "legacy");
    }

    #[test]
    fn content_from_another_archived_account_is_rejected() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        known(store.observe("a", &seen("a", Some("1"), None), now));
        known(store.observe("b", &seen("b", Some("2"), None), now));
        // While visiting @a, the viewer showed an item authored by @b.
        assert!(matches!(store.observe("a", &seen("b", Some("2"), None), now), IdentityOutcome::Conflict(_)));
    }

    #[test]
    fn a_new_account_never_takes_an_existing_folder() {
        let now = Utc::now();
        let mut store = IdentityStore::default();
        known(store.observe("old", &seen("old", Some("1"), None), now));
        known(store.observe("old", &seen("renamed", Some("1"), None), now));
        // A different account later registers the freed handle.
        let newcomer = known(store.observe("old", &seen("old", Some("2"), None), now));
        assert_eq!(newcomer.folder, "old-2");
    }
}
