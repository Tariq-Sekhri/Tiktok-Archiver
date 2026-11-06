//! Desktop SQLite persistence. Legacy files are read ONLY during the first,
//! all-or-nothing import. A failed import leaves user_version=0 and is retried;
//! after commit SQLite is authoritative, including intentionally empty values.
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const DATABASE: &str = "archiver.sqlite3";
const STATE: &[&str] = &[
    "seen_videos.json",
    "stories.json",
    "discord_uploads.json",
    "confirmed_unavailable.json",
    "creator_identities.json",
    "creator_checks.json",
    "story_checks.json",
    "profile_reconcile.json",
    "quality_checks.json",
    "saved_cookies.json",
    "tray_state.json",
    "poll_health.json",
    "critical_recovery.json",
];
const ROOT: &[&str] = &[
    "config.yaml",
    "desktop.json",
    "todo-notes.txt",
    "todo-notes.previous.txt",
];

fn location(path: &Path) -> Option<(PathBuf, String)> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?;
    if ROOT.contains(&name) {
        Some((parent.to_path_buf(), name.into()))
    } else if STATE.contains(&name) && parent.file_name()? == "state" {
        Some((parent.parent()?.to_path_buf(), format!("state/{name}")))
    } else {
        None
    }
}

pub fn managed(path: &Path) -> bool {
    location(path).is_some_and(|(root, _)| {
        std::env::var_os("TTA_DATA_DIR").is_some_and(|value| Path::new(&value) == root)
            || root.join(DATABASE).exists()
    })
}

pub fn initialize(root: &Path) -> Result<()> {
    open(root).map(|_| ())
}

fn open(root: &Path) -> Result<Connection> {
    fs::create_dir_all(root)?;
    let mut db = Connection::open(root.join(DATABASE)).context("open archive SQLite database")?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > 1 {
        bail!("Archive database is newer than this app; refusing to modify it");
    }
    if version == 0 {
        db.pragma_update(None, "journal_mode", "WAL")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A second process may have completed migration while we waited.
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version == 0 {
            tx.execute_batch("CREATE TABLE documents(name TEXT PRIMARY KEY, header TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1);
                CREATE TABLE records(document TEXT NOT NULL REFERENCES documents(name) ON DELETE CASCADE,
                    bucket TEXT NOT NULL, key TEXT NOT NULL, position INTEGER NOT NULL, data TEXT NOT NULL,
                    PRIMARY KEY(document,bucket,key));
                CREATE TABLE imported_sources(path TEXT PRIMARY KEY, bytes INTEGER NOT NULL, sha256 TEXT NOT NULL);
                CREATE TABLE metadata(key TEXT PRIMARY KEY,value TEXT NOT NULL);")?;
            for name in ROOT
                .iter()
                .map(|s| s.to_string())
                .chain(STATE.iter().map(|s| format!("state/{s}")))
            {
                let path = root.join(&name);
                if !path.exists() {
                    continue;
                }
                let bytes = fs::read(&path).with_context(|| format!("read legacy {name}"))?;
                let text = std::str::from_utf8(&bytes)
                    .with_context(|| format!("legacy {name} is not UTF-8"))?;
                let value = decode(&name, text)
                    .with_context(|| format!("import {name}; original file was preserved"))?;
                validate_import(&name, &value)?;
                put(&tx, &name, &value)?;
                tx.execute(
                    "INSERT INTO imported_sources VALUES(?1,?2,?3)",
                    params![
                        name,
                        bytes.len() as i64,
                        format!("{:x}", Sha256::digest(&bytes))
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO metadata VALUES('migrated_at',?1)",
                [chrono::Utc::now().to_rfc3339()],
            )?;
            tx.pragma_update(None, "user_version", 1)?;
        }
        tx.commit().context("commit legacy archive migration")?;
    }
    Ok(db)
}

fn decode(name: &str, text: &str) -> Result<Value> {
    if name.ends_with(".txt") {
        return Ok(Value::String(text.into()));
    }
    if name.ends_with(".yaml") {
        return Ok(serde_yaml::from_str(text)?);
    }
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_str(text)?)
}
fn encode(name: &str, value: &Value) -> Result<String> {
    if name.ends_with(".txt") {
        return Ok(value.as_str().context("invalid text record")?.into());
    }
    if name.ends_with(".yaml") {
        return Ok(serde_yaml::to_string(value)?);
    }
    Ok(serde_json::to_string(value)?)
}
fn validate_import(name: &str, value: &Value) -> Result<()> {
    // Reject invalid core records before committing ANY imported store.
    match name {
        "config.yaml" => {
            let _: super::config::Config =
                serde_json::from_value(value.clone()).context("invalid legacy configuration")?;
        }
        "state/seen_videos.json" => {
            let _: HashMap<String, Vec<super::video::Video>> =
                serde_json::from_value(value.clone()).context("invalid legacy videos")?;
        }
        "state/stories.json" => {
            let _: crate::story::model::StoryStore =
                serde_json::from_value(value.clone()).context("invalid legacy stories")?;
        }
        "state/saved_cookies.json" => {
            anyhow::ensure!(value["cookies"].is_array(), "invalid legacy cookies");
        }
        _ => {}
    }
    Ok(())
}

struct Record {
    bucket: String,
    key: String,
    position: i64,
    data: String,
}
fn split(name: &str, value: &Value) -> Result<(Value, Vec<Record>)> {
    let mut records = Vec::new();
    if name == "state/seen_videos.json" {
        let mut header = json!({});
        for (source, videos) in value.as_object().context("video store must be an object")? {
            header[source] = json!([]);
            for (position, video) in videos
                .as_array()
                .context("video source must be an array")?
                .iter()
                .enumerate()
            {
                let id = video["id"]
                    .as_i64()
                    .context("video ID must be an exact integer")?;
                records.push(Record {
                    bucket: source.clone(),
                    key: id.to_string(),
                    position: position as i64,
                    data: serde_json::to_string(video)?,
                });
            }
        }
        return Ok((header, records));
    }
    if name == "state/stories.json" {
        let mut header = value.clone();
        if let Some(stories) = value.get("stories").and_then(Value::as_array) {
            header["stories"] = json!([]);
            for (position, story) in stories.iter().enumerate() {
                records.push(Record {
                    bucket: "stories".into(),
                    key: story["story_id"]
                        .as_str()
                        .context("missing Story ID")?
                        .into(),
                    position: position as i64,
                    data: serde_json::to_string(story)?,
                });
            }
        }
        return Ok((header, records));
    }
    if let Some(map) = value.as_object() {
        for (key, value) in map {
            records.push(Record {
                bucket: String::new(),
                key: key.clone(),
                position: 0,
                data: serde_json::to_string(value)?,
            });
        }
        Ok((json!({}), records))
    } else {
        Ok((value.clone(), records))
    }
}

fn put(db: &Connection, name: &str, value: &Value) -> Result<()> {
    let (header, records) = split(name, value)?;
    // A temporary key set detects removals without loading old record bodies.
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS incoming(bucket TEXT,key TEXT,PRIMARY KEY(bucket,key)); DELETE FROM incoming;")?;
    db.execute("INSERT INTO documents(name,header) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET header=excluded.header,revision=revision+1", params![name, header.to_string()])?;
    let mut insert = db.prepare_cached("INSERT INTO records VALUES(?1,?2,?3,?4,?5) ON CONFLICT(document,bucket,key) DO UPDATE SET position=excluded.position,data=excluded.data WHERE records.data!=excluded.data OR records.position!=excluded.position")?;
    let mut keys = db.prepare_cached("INSERT INTO incoming VALUES(?1,?2)")?;
    for record in records {
        keys.execute(params![record.bucket, record.key])
            .context("duplicate archive record identity")?;
        insert.execute(params![
            name,
            record.bucket,
            record.key,
            record.position,
            record.data
        ])?;
    }
    db.execute("DELETE FROM records WHERE document=?1 AND NOT EXISTS(SELECT 1 FROM incoming WHERE incoming.bucket=records.bucket AND incoming.key=records.key)", [name])?;
    Ok(())
}
fn get(db: &Connection, name: &str) -> Result<Option<Value>> {
    let header: Option<String> = db
        .query_row("SELECT header FROM documents WHERE name=?1", [name], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(header) = header else {
        return Ok(None);
    };
    let mut value: Value = serde_json::from_str(&header)?;
    let mut statement = db.prepare_cached(
        "SELECT bucket,key,data FROM records WHERE document=?1 ORDER BY bucket,position,key",
    )?;
    let mut rows = statement.query([name])?;
    while let Some(row) = rows.next()? {
        let bucket: String = row.get(0)?;
        let key: String = row.get(1)?;
        let data: String = row.get(2)?;
        let data = serde_json::from_str(&data)?;
        if name != "state/seen_videos.json" && name != "state/stories.json" {
            value[&key] = data;
        } else {
            value[&bucket]
                .as_array_mut()
                .context("invalid SQLite collection header")?
                .push(data);
        }
    }
    Ok(Some(value))
}

pub fn read(path: &Path) -> Result<String> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    let mut db = open(&root)?;
    let tx = db.transaction()?;
    let value = get(&tx, &name)?.with_context(|| format!("missing SQLite store {name}"))?;
    encode(&name, &value)
}
pub fn exists(path: &Path) -> Result<bool> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    Ok(open(&root)?.query_row(
        "SELECT EXISTS(SELECT 1 FROM documents WHERE name=?1)",
        [name],
        |r| r.get(0),
    )?)
}
pub fn write(path: &Path, text: &str) -> Result<()> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    let value = decode(&name, text)?;
    let mut db = open(&root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    put(&tx, &name, &value)?;
    tx.commit()?;
    Ok(())
}
pub fn ensure(path: &Path, default: &str) -> Result<()> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    let mut db = open(&root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let present: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM documents WHERE name=?1)",
        [&name],
        |r| r.get(0),
    )?;
    if !present {
        put(&tx, &name, &decode(&name, default)?)?;
    }
    tx.commit()?;
    Ok(())
}
pub fn revision(path: &Path) -> Result<i64> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    Ok(open(&root)?
        .query_row(
            "SELECT revision FROM documents WHERE name=?1",
            [name],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Small state changes run under SQLite's cross-process write transaction.
pub fn update<T, R>(path: &Path, edit: impl FnOnce(&mut T) -> R) -> Result<R>
where
    T: serde::de::DeserializeOwned + serde::Serialize + Default,
{
    let (root, name) = location(path).context("unmanaged archive path")?;
    let mut db = open(&root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut value: T = match get(&tx, &name)? {
        Some(v) => serde_json::from_value(v)?,
        None => T::default(),
    };
    let result = edit(&mut value);
    put(&tx, &name, &serde_json::to_value(value)?)?;
    tx.commit()?;
    Ok(result)
}

/// Read records directly into the engine model, avoiding an additional complete
/// JSON document/string and serde_json::Value tree for the growing video library.
pub fn load_videos(path: &Path) -> Result<HashMap<String, Vec<super::video::Video>>> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    let mut db = open(&root)?;
    let tx = db.transaction()?;
    let header = get_header(&tx, &name)?.context("missing video store")?;
    let mut videos: HashMap<String, Vec<super::video::Video>> = serde_json::from_str(&header)?;
    let mut statement = tx.prepare_cached(
        "SELECT bucket,data FROM records WHERE document=?1 ORDER BY bucket,position,key",
    )?;
    let mut rows = statement.query([name])?;
    while let Some(row) = rows.next()? {
        let source: String = row.get(0)?;
        let data: String = row.get(1)?;
        videos
            .entry(source)
            .or_default()
            .push(serde_json::from_str(&data)?);
    }
    Ok(videos)
}

pub fn save_notes(root: &Path, text: &str) -> Result<()> {
    let mut db = open(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(previous) = get(&tx, "todo-notes.txt")? {
        put(&tx, "todo-notes.previous.txt", &previous)?;
    }
    put(&tx, "todo-notes.txt", &Value::String(text.into()))?;
    tx.commit()?;
    Ok(())
}

/// SQLite's backup API includes committed WAL content while the installed app
/// is running. Copying only the .sqlite3 file could silently lose recent data.
pub fn clone_database(installed: &Path, development: &Path) -> Result<bool> {
    if !installed.join(DATABASE).exists() {
        return Ok(false);
    }
    fs::create_dir_all(development)?;
    let source = open(installed)?;
    let destination = development.join(DATABASE);
    source.backup(rusqlite::MAIN_DB, &destination, None)?;
    Ok(true)
}

/// The engine retains its current working map, but saves only changed rows.
/// Baselines are compact serialized records rather than a second VideoMap.
pub type VideoBaseline = HashMap<(String, i64), String>;
pub fn video_baseline(map: &HashMap<String, Vec<super::video::Video>>) -> Result<VideoBaseline> {
    map.iter()
        .flat_map(|(source, videos)| {
            videos
                .iter()
                .map(move |video| ((source.clone(), video.id), video))
        })
        .map(|(key, video)| Ok((key, serde_json::to_value(video)?.to_string())))
        .collect()
}
pub fn save_videos(
    path: &Path,
    map: &HashMap<String, Vec<super::video::Video>>,
    baseline: Option<&VideoBaseline>,
) -> Result<VideoBaseline> {
    let (root, name) = location(path).context("unmanaged archive path")?;
    let next = video_baseline(map)?;
    let mut db = open(&root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if get_header(&tx, &name)?.is_none() {
        put(&tx, &name, &json!({}))?;
    }
    let mut header: Value = serde_json::from_str(&get_header(&tx, &name)?.unwrap())?;
    let mut changed = false;
    for source in map.keys() {
        if header.get(source).is_none() {
            header[source] = json!([]);
            changed = true;
        }
    }
    for ((source, id), serialized) in &next {
        let old = baseline.and_then(|b| b.get(&(source.clone(), *id)));
        if old == Some(serialized) {
            continue;
        }
        let current: Option<String> = tx
            .query_row(
                "SELECT data FROM records WHERE document=?1 AND bucket=?2 AND key=?3",
                params![name, source, id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let merged = if let Some(current) = current {
            // Preserve rediscovered records and merge only fields this caller edited.
            let Some(old) = old else {
                continue;
            };
            let mut current: Value = serde_json::from_str(&current)?;
            let old: Value = serde_json::from_str(old)?;
            let incoming: Value = serde_json::from_str(serialized)?;
            for key in [
                "url",
                "username",
                "is_fav",
                "download_status",
                "source_available",
                "browser_download_attempted",
                "resolution",
                "download_date",
            ] {
                if old.get(key) != incoming.get(key) {
                    if let Some(value) = incoming.get(key) {
                        current[key] = value.clone();
                    } else {
                        current
                            .as_object_mut()
                            .context("invalid video record")?
                            .remove(key);
                    }
                }
            }
            current.to_string()
        } else if old.is_some() {
            continue;
        } else {
            serialized.clone()
        };
        let count = tx.execute("INSERT INTO records VALUES(?1,?2,?3,(SELECT COALESCE(MAX(position)+1,0) FROM records WHERE document=?1 AND bucket=?2),?4) ON CONFLICT(document,bucket,key) DO UPDATE SET data=excluded.data WHERE data!=excluded.data", params![name, source, id.to_string(), merged])?;
        changed |= count > 0;
    }
    if let Some(baseline) = baseline {
        for ((source, id), old) in baseline {
            if !next.contains_key(&(source.clone(), *id)) {
                // A concurrent edit wins over deletion from a stale snapshot.
                let current: Option<String> = tx
                    .query_row(
                        "SELECT data FROM records WHERE document=?1 AND bucket=?2 AND key=?3",
                        params![name, source, id.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(current) = current {
                    let video: super::video::Video = serde_json::from_str(&current)?;
                    if serde_json::to_value(video)?.to_string() == *old {
                        changed |= tx.execute(
                            "DELETE FROM records WHERE document=?1 AND bucket=?2 AND key=?3",
                            params![name, source, id.to_string()],
                        )? > 0;
                    }
                }
            }
        }
    }
    if changed {
        tx.execute(
            "UPDATE documents SET header=?2,revision=revision+1 WHERE name=?1",
            params![name, header.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(next)
}
fn get_header(db: &Connection, name: &str) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT header FROM documents WHERE name=?1", [name], |r| {
            r.get(0)
        })
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::super::video::{DownloadStatus, Video, VideoResolution};
    use super::*;
    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "tta-sqlite-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(root.join("state")).unwrap();
            Self(root)
        }
        fn file(&self, name: &str, text: &str) {
            fs::write(self.0.join(name), text).unwrap();
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn migration_preserves_sources_exact_ids_and_empty_values_across_restarts() -> Result<()> {
        let root = Sandbox::new();
        let video = Video::new(
            "https://www.tiktok.com/@alice/video/7000000000000000009".into(),
            7000000000000000009,
            "alice".into(),
        );
        let videos = json!({"alice":[video], "empty":[]}).to_string();
        root.file("state/seen_videos.json", &videos);
        root.file(
            "config.yaml",
            "accounts: [alice]\ndownload_dir: downloads\n",
        );
        root.file(
            "state/saved_cookies.json",
            "{\"cookies\":[{\"name\":\"sessionid\",\"value\":\"test-only\"}]}",
        );
        root.file(
            "desktop.json",
            "{\"setup_complete\":true,\"watcher_enabled\":true}",
        );
        root.file("todo-notes.txt", "legacy notes");
        initialize(&root.0)?;
        let path = root.0.join("state/seen_videos.json");
        let imported: Value = serde_json::from_str(&read(&path)?)?;
        assert_eq!(
            imported["alice"][0]["id"].as_i64(),
            Some(7000000000000000009)
        );
        assert_eq!(imported["empty"], json!([]));
        assert_eq!(fs::read_to_string(&path)?, videos);
        write(&root.0.join("todo-notes.txt"), "")?;
        ensure(
            &root.0.join("todo-notes.txt"),
            "default must not replace blank notes",
        )?;
        write(&root.0.join("state/saved_cookies.json"), "{\"cookies\":[]}")?;
        initialize(&root.0)?;
        assert_eq!(read(&root.0.join("todo-notes.txt"))?, "");
        assert_eq!(
            read(&root.0.join("state/saved_cookies.json"))?,
            "{\"cookies\":[]}"
        );
        assert_eq!(
            fs::read_to_string(root.0.join("todo-notes.txt"))?,
            "legacy notes"
        );
        assert!(fs::read_to_string(root.0.join("state/saved_cookies.json"))?.contains("test-only"));
        assert_eq!(
            open(&root.0)?.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?,
            "ok"
        );
        Ok(())
    }

    #[test]
    fn failed_import_rolls_back_every_store_and_can_be_retried() -> Result<()> {
        let root = Sandbox::new();
        root.file(
            "config.yaml",
            "accounts: [alice]\ndownload_dir: downloads\n",
        );
        root.file("state/discord_uploads.json", "broken JSON");
        assert!(initialize(&root.0).is_err());
        let db = Connection::open(root.0.join(DATABASE))?;
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
            0
        );
        let tables: i64 = db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(tables, 0);
        drop(db);
        assert_eq!(
            fs::read_to_string(root.0.join("state/discord_uploads.json"))?,
            "broken JSON"
        );
        root.file("state/discord_uploads.json", "{}");
        initialize(&root.0)?;
        assert!(exists(&root.0.join("config.yaml"))?);
        Ok(())
    }

    #[test]
    fn stale_desktop_and_worker_edits_merge_without_rewriting_other_rows() -> Result<()> {
        let root = Sandbox::new();
        initialize(&root.0)?;
        let path = root.0.join("state/seen_videos.json");
        let mut map = HashMap::from([(
            "alice".into(),
            vec![Video::new(
                "url".into(),
                7000000000000000009,
                "alice".into(),
            )],
        )]);
        let baseline = save_videos(&path, &map, None)?;
        let stale_baseline = baseline.clone();
        let mut desktop = map.clone();
        map.get_mut("alice").unwrap()[0].download_status = DownloadStatus::Downloaded;
        save_videos(&path, &map, Some(&baseline))?;
        desktop.get_mut("alice").unwrap()[0].resolution = Some(VideoResolution {
            width: 1080,
            height: 1920,
        });
        save_videos(&path, &desktop, Some(&stale_baseline))?;
        let current: HashMap<String, Vec<Video>> = serde_json::from_str(&read(&path)?)?;
        assert_eq!(
            current["alice"][0].download_status,
            DownloadStatus::Downloaded
        );
        assert_eq!(
            current["alice"][0].resolution,
            desktop["alice"][0].resolution
        );
        let revision_before = revision(&path)?;
        let current_baseline = video_baseline(&current)?;
        save_videos(&path, &current, Some(&current_baseline))?;
        assert_eq!(
            revision(&path)?,
            revision_before,
            "unchanged saves must not write rows"
        );
        let mut cleared = current.clone();
        cleared.get_mut("alice").unwrap()[0].resolution = None;
        let cleared_baseline = save_videos(&path, &cleared, Some(&current_baseline))?;
        assert!(
            load_videos(&path)?["alice"][0].resolution.is_none(),
            "omitted optional fields must be cleared"
        );
        save_videos(&path, &HashMap::new(), Some(&stale_baseline))?;
        let remaining: Value = serde_json::from_str(&read(&path)?)?;
        assert_eq!(
            remaining["alice"].as_array().unwrap().len(),
            1,
            "stale deletion must preserve concurrent edits"
        );
        save_videos(&path, &HashMap::new(), Some(&cleared_baseline))?;
        assert_eq!(
            serde_json::from_str::<Value>(&read(&path)?)?["alice"],
            json!([])
        );
        Ok(())
    }

    #[test]
    fn backup_captures_wal_and_development_writes_stay_isolated() -> Result<()> {
        let installed = Sandbox::new();
        let development = Sandbox::new();
        initialize(&installed.0)?;
        let db = open(&installed.0)?;
        db.pragma_update(None, "wal_autocheckpoint", 0)?;
        write(
            &installed.0.join("desktop.json"),
            "{\"watcher_enabled\":true}",
        )?;
        assert!(clone_database(&installed.0, &development.0)?);
        write(
            &development.0.join("desktop.json"),
            "{\"watcher_enabled\":false}",
        )?;
        assert_eq!(
            read(&installed.0.join("desktop.json"))?,
            "{\"watcher_enabled\":true}"
        );
        assert_eq!(
            read(&development.0.join("desktop.json"))?,
            "{\"watcher_enabled\":false}"
        );
        Ok(())
    }

    #[test]
    fn concurrent_connections_serialize_state_edits_without_losing_updates() -> Result<()> {
        let root = Sandbox::new();
        initialize(&root.0)?;
        let mut threads = Vec::new();
        for _ in 0..4 {
            let path = root.0.join("state/tray_state.json");
            threads.push(std::thread::spawn(move || -> Result<()> {
                for _ in 0..20 {
                    update::<HashMap<String, u64>, _>(&path, |state| {
                        *state.entry("count".into()).or_default() += 1;
                    })?;
                }
                Ok(())
            }));
        }
        for thread in threads {
            thread.join().unwrap()?;
        }
        let state: Value = serde_json::from_str(&read(&root.0.join("state/tray_state.json"))?)?;
        assert_eq!(state["count"], 80);
        Ok(())
    }

    #[test]
    fn migration_of_real_archive_copy_matches_every_source() -> Result<()> {
        let Some(source) = std::env::var_os("TTA_MIGRATION_FIXTURE_ROOT") else {
            return Ok(());
        };
        let source = PathBuf::from(source);
        let root = Sandbox::new();
        let mut expected = Vec::new();
        for name in ROOT
            .iter()
            .map(|s| s.to_string())
            .chain(STATE.iter().map(|s| format!("state/{s}")))
        {
            let path = source.join(&name);
            if path.exists() {
                let bytes = fs::read(path)?;
                fs::write(root.0.join(&name), &bytes)?;
                expected.push((name, bytes));
            }
        }
        let started = std::time::Instant::now();
        initialize(&root.0)?;
        for (name, bytes) in &expected {
            let old = decode(name, std::str::from_utf8(bytes)?)?;
            let new = decode(name, &read(&root.0.join(name))?)?;
            assert!(old == new, "imported content differs for {name}");
            assert!(
                fs::read(root.0.join(name))? == *bytes,
                "migration changed a legacy source"
            );
        }
        eprintln!(
            "Verified {} real legacy stores in {:?}; database bytes={}",
            expected.len(),
            started.elapsed(),
            fs::metadata(root.0.join(DATABASE))?.len()
        );
        Ok(())
    }
}
