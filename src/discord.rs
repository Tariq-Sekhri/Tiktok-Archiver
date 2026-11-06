//! Optional per-creator Discord uploads. This worker never changes download status.
use crate::db::{
    atomic_write_text,
    config::{load_config, DiscordUploadConfig},
    logger::Log,
    state_dir,
    video::Video,
};
use anyhow::{anyhow, Context, Result};
use reqwest::{
    blocking::{multipart, Client},
    StatusCode, Url,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

static QUEUE: OnceLock<Mutex<BTreeMap<String, UploadJob>>> = OnceLock::new();
static WORKER: OnceLock<()> = OnceLock::new();

#[derive(Clone, Serialize, Deserialize)]
struct UploadJob {
    id: i64,
    username: String,
    #[serde(default)]
    upload_source: String,
    url: String,
    path: PathBuf,
    status: UploadStatus,
    attempts: u32,
    message_id: Option<String>,
    // Desktop safety: legacy jobs may have come from archive reconciliation.
    // Only new provider completions carry affirmative upload provenance.
    #[serde(default)]
    fresh_download: bool,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UploadStatus {
    Pending,
    Uploaded,
    SkippedTooLarge,
    Failed,
    SkippedExisting,
}

enum UploadResult {
    Uploaded(String),
    TooLarge,
    Permanent(String),
}

fn queue_path() -> PathBuf {
    state_dir().join("discord_uploads.json")
}

fn queue() -> Result<&'static Mutex<BTreeMap<String, UploadJob>>> {
    if let Some(queue) = QUEUE.get() {
        return Ok(queue);
    }
    let path = queue_path();
    let mut jobs: BTreeMap<String, UploadJob> = if crate::db::data_exists(&path)? {
        serde_json::from_slice(&crate::db::read_bytes(&path)?).context("read Discord upload queue")?
    } else {
        BTreeMap::new()
    };
    // Quarantine ambiguous pre-fix pending work before the worker can send it.
    // Keep every receipt/key so restarting or rediscovering cannot replay it.
    if jobs.values().any(|job| job.status == UploadStatus::Pending && !job.fresh_download) {
        // SQLite migration already preserves the original queue unchanged.
        if !crate::db::storage::managed(&path) {
            fs::copy(&path, path.with_extension(format!("before-fresh-only-{}.json", chrono::Utc::now().timestamp_millis())))?;
        }
        suppress_legacy_pending(&mut jobs);
        save_queue(&jobs)?;
    }
    let _ = QUEUE.set(Mutex::new(jobs));
    Ok(QUEUE.get().expect("queue initialized"))
}

fn save_queue(jobs: &BTreeMap<String, UploadJob>) -> Result<()> {
    atomic_write_text(&queue_path(), &serde_json::to_string_pretty(jobs)?)
}

/// Only called for an actual completed provider download, never archive repair/links.
pub fn enqueue_download(video: &Video) {
    if let Err(error) = enqueue(video) {
        Log::error(format!("Discord queue for video {}: {error:#}", video.id));
    }
}

fn enqueue(video: &Video) -> Result<()> {
    let config = load_config()?;
    let source = upload_source(video);
    // Desktop source switches gate new jobs while retaining webhook preferences.
    if !config.discord_source_is_enabled(source) {
        return Ok(());
    }
    let Some(destinations) = config.discord_uploads.get(source) else {
        return Ok(());
    };
    if !destinations.iter().any(|user| user.enabled) {
        return Ok(());
    }
    let path = video.file_path()?;
    let mut jobs = queue()?
        .lock()
        .map_err(|_| anyhow!("Discord queue lock failed"))?;
    // Desktop fan-out keeps a separate durable attempt for each destination;
    // the existing destination/video keys still deduplicate shared channels.
    let mut updated = jobs.clone();
    add_destination_jobs(&mut updated, video, &path, destinations);
    save_queue(&updated)?;
    *jobs = updated;
    Ok(())
}

fn add_destination_jobs(
    jobs: &mut BTreeMap<String, UploadJob>,
    video: &Video,
    path: &Path,
    destinations: &[DiscordUploadConfig],
) {
    let source = upload_source(video);
    for user in destinations.iter().filter(|user| user.enabled) {
        let key = upload_key(source, &user.webhook_url, video.id);
        if let Some(existing) = jobs.get_mut(&key) {
            // Prefer the latest available copy if the creator/favorites copy moved.
            if existing.status == UploadStatus::Pending && !existing.path.is_file() {
                existing.path = path.to_path_buf();
            }
            continue;
        }
        jobs.insert(
            key,
            UploadJob {
                id: video.id,
                username: video.username.clone(),
                upload_source: source.to_string(),
                url: video.url.clone(),
                path: path.to_path_buf(),
                status: UploadStatus::Pending,
                attempts: 0,
                message_id: None,
                fresh_download: true,
            },
        );
    }
}

fn upload_source(video: &Video) -> &str {
    if video.is_fav {
        "favorite"
    } else {
        &video.username
    }
}

fn can_attempt(job: &UploadJob, user: &DiscordUploadConfig) -> bool {
    user.enabled && job.fresh_download && job.status == UploadStatus::Pending && job.attempts == 0
}

fn suppress_legacy_pending(jobs: &mut BTreeMap<String, UploadJob>) {
    for job in jobs.values_mut() {
        if job.status == UploadStatus::Pending && !job.fresh_download {
            job.status = UploadStatus::SkippedExisting;
        }
    }
}

fn upload_key(source: &str, webhook: &str, id: i64) -> String {
    // Deduplicate profile/Favorites copies only when they share a destination.
    // Persist the webhook ID and optional thread ID, never its secret token.
    match webhook_url(webhook) {
        Ok(url) => {
            let webhook_id = url.path_segments().unwrap().nth(2).unwrap();
            let thread_id = url
                .query_pairs()
                .find(|(k, _)| k == "thread_id")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            format!("{webhook_id}:{thread_id}:{id}")
        }
        Err(_) => format!("{source}:{id}"),
    }
}

pub fn start_worker() {
    WORKER.get_or_init(|| {
        std::thread::spawn(|| {
            // A reqwest blocking client belongs on this dedicated OS thread.
            let client = match Client::builder()
                .timeout(Duration::from_secs(120))
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                Ok(client) => client,
                Err(_) => {
                    Log::error("Could not initialize Discord HTTP client".into());
                    return;
                }
            };
            loop {
                if let Err(error) = process_next(&client) {
                    Log::error(format!("Discord upload worker: {error:#}"));
                    std::thread::sleep(Duration::from_secs(60));
                } else {
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        });
    });
}

fn process_next(client: &Client) -> Result<()> {
    let config = load_config()?;
    // Do not even create Discord state when all users are disabled.
    if !config.discord_uploads.iter().any(|(source, users)| {
        config.discord_source_is_enabled(source) && users.iter().any(|user| user.enabled)
    }) {
        return Ok(());
    }
    let selected = {
        let jobs = queue()?
            .lock()
            .map_err(|_| anyhow!("Discord queue lock failed"))?;
        jobs.iter().find_map(|(key, job)| {
            let source = if job.upload_source.is_empty() {
                &job.username
            } else {
                &job.upload_source
            };
            // Match the queued destination rather than the first configured URL.
            // Desktop master switches also pause jobs queued before disabling.
            if !config.discord_source_is_enabled(source) {
                return None;
            }
            // Removing/disabling a destination pauses its pending jobs, while
            // adding another channel never redirects an existing upload to it.
            let user = matching_destination(key, job, source, config.discord_uploads.get(source)?)?;
            Some((key.clone(), job.clone(), user.clone()))
        })
    };
    let Some((key, mut job, user)) = selected else {
        return Ok(());
    };
    // Persist the attempt BEFORE sending. A crash or lost response must never
    // cause this video to be sent a second time, even after restart.
    job.attempts = 1;
    job.status = UploadStatus::Failed;
    {
        let mut jobs = queue()?
            .lock()
            .map_err(|_| anyhow!("Discord queue lock failed"))?;
        let mut updated = jobs.clone();
        updated.insert(key.clone(), job.clone());
        save_queue(&updated)?;
        *jobs = updated;
    }
    let result = match upload_file(client, &user, &job.path, config.discord_max_upload_bytes) {
        Ok(result) => result,
        Err(error) => UploadResult::Permanent(format!("attachment preparation failed: {error:#}")),
    };
    match result {
        UploadResult::Uploaded(message_id) => {
            Log::info(format!(
                "Discord uploaded video {} (@{}), message {message_id}",
                job.id, job.username
            ));
            job.message_id = Some(message_id);
            job.status = UploadStatus::Uploaded;
        }
        UploadResult::TooLarge => {
            job.status = UploadStatus::SkippedTooLarge;
            Log::info(format!(
                "Discord skipped oversized video {} (@{})",
                job.id, job.username
            ));
        }
        UploadResult::Permanent(reason) => {
            job.status = UploadStatus::Failed;
            Log::error(format!(
                "Discord video {} (@{}): {reason}",
                job.id, job.username
            ));
        }
    }
    let mut jobs = queue()?
        .lock()
        .map_err(|_| anyhow!("Discord queue lock failed"))?;
    // Keep confirmed success in memory even if persisting the receipt fails.
    jobs.insert(key, job);
    save_queue(&jobs)
}

fn matching_destination<'a>(
    key: &str,
    job: &UploadJob,
    source: &str,
    destinations: &'a [DiscordUploadConfig],
) -> Option<&'a DiscordUploadConfig> {
    destinations
        .iter()
        .find(|user| can_attempt(job, user) && upload_key(source, &user.webhook_url, job.id) == key)
}

fn webhook_url(raw: &str) -> Result<Url> {
    // Never include a secret webhook URL in an error or HTTP redirect.
    let mut url = Url::parse(raw).map_err(|_| anyhow!("invalid Discord webhook URL"))?;
    let segments = url
        .path_segments()
        .map(|s| s.collect::<Vec<_>>())
        .unwrap_or_default();
    if url.scheme() != "https"
        || url.host_str() != Some("discord.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || segments.len() != 4
        || segments[0] != "api"
        || segments[1] != "webhooks"
        || segments[2].is_empty()
        || !segments[2].bytes().all(|b| b.is_ascii_digit())
        || segments[3].is_empty()
    {
        return Err(anyhow!(
            "expected https://discord.com/api/webhooks/ID/TOKEN"
        ));
    }
    // Retain thread_id supplied in the URL for existing thread targets.
    let query = url
        .query_pairs()
        .filter(|(name, _)| name != "wait")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.set_query(None);
    url.query_pairs_mut()
        .extend_pairs(query)
        .append_pair("wait", "true");
    url.set_fragment(None);
    Ok(url)
}

fn upload_file(
    client: &Client,
    user: &DiscordUploadConfig,
    path: &Path,
    max_bytes: u64,
) -> Result<UploadResult> {
    let url = match webhook_url(&user.webhook_url) {
        Ok(url) => url,
        Err(_) => {
            return Ok(UploadResult::Permanent(
                "invalid or missing webhook URL".into(),
            ))
        }
    };
    let bytes = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(_) => {
            return Ok(UploadResult::Permanent(
                "video attachment is missing or unreadable".into(),
            ))
        }
    };
    if bytes > max_bytes {
        return Ok(UploadResult::TooLarge);
    }
    let file = match multipart::Part::file(path) {
        Ok(file) => file.mime_str("video/mp4")?,
        Err(_) => {
            return Ok(UploadResult::Permanent(
                "cannot open video attachment".into(),
            ))
        }
    };
    let payload = serde_json::json!({
        "allowed_mentions": {"parse": []}
    });
    let form = multipart::Form::new()
        .text("payload_json", payload.to_string())
        .part("files[0]", file);
    let response = match client.post(url).multipart(form).send() {
        Ok(response) => response,
        Err(error) => return Ok(UploadResult::Permanent(error.without_url().to_string())),
    };
    let status = response.status();
    // Do not log response bodies: they can contain request data.
    let body: serde_json::Value = match response.json() {
        Ok(body) => body,
        Err(error) if status.is_success() => {
            return Ok(UploadResult::Permanent(error.without_url().to_string()))
        }
        Err(_) => serde_json::Value::Null,
    };
    if status.is_success() {
        return match body.get("id").and_then(|v| v.as_str()) {
            Some(id) => Ok(UploadResult::Uploaded(id.to_string())),
            None => Ok(UploadResult::Permanent(
                "Discord response missing message ID".into(),
            )),
        };
    }
    if status == StatusCode::PAYLOAD_TOO_LARGE
        || body.get("code").and_then(|v| v.as_u64()) == Some(40005)
    {
        return Ok(UploadResult::TooLarge);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Ok(UploadResult::Permanent(
            "rate limited; not retrying this video".into(),
        ));
    }
    Ok(UploadResult::Permanent(format!(
        "HTTP {status}; check webhook and channel settings"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_configs_and_per_user_flags_default_off() {
        let config: crate::db::config::Config =
            serde_yaml::from_str("accounts: [alice]\ndownload_dir: downloads\n").unwrap();
        assert!(config.discord_uploads.is_empty());
        assert_eq!(config.discord_max_upload_bytes, 10_000_000);
        let user: DiscordUploadConfig = serde_yaml::from_str("webhook_url: placeholder\n").unwrap();
        assert!(!user.enabled);
    }

    #[test]
    fn legacy_and_multiple_destination_configs_keep_their_enabled_flags() {
        let config: crate::db::config::Config = serde_yaml::from_str("accounts: [alice]\ndownload_dir: downloads\ndiscord_uploads:\n  alice:\n    enabled: true\n    webhook_url: https://discord.com/api/webhooks/123/token\n  favorite:\n    - enabled: false\n      webhook_url: https://discord.com/api/webhooks/456/token\n    - enabled: true\n      webhook_url: https://discord.com/api/webhooks/789/token\n").unwrap();
        assert_eq!(config.discord_uploads["alice"].len(), 1);
        assert!(config.discord_uploads["alice"][0].enabled);
        assert_eq!(config.discord_uploads["favorite"].len(), 2);
        assert!(!config.discord_uploads["favorite"][0].enabled);
        assert!(config.discord_uploads["favorite"][1].enabled);
        let roundtrip: crate::db::config::Config =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(roundtrip.discord_uploads["favorite"].len(), 2);
    }

    #[test]
    fn desktop_source_switch_and_nicknames_roundtrip_without_changing_webhook_flags() {
        let mut config: crate::db::config::Config = serde_yaml::from_str(
            "accounts: [alice]\ndownload_dir: downloads\ndiscord_uploads:\n  alice:\n    - enabled: true\n      nickname: Archive channel\n      webhook_url: placeholder\n    - enabled: false\n      webhook_url: other\n",
        ).unwrap();
        assert!(config.discord_source_is_enabled("alice"));
        config.discord_source_enabled.insert("alice".into(), false);
        let saved = serde_yaml::to_string(&config).unwrap();
        let mut reloaded: crate::db::config::Config = serde_yaml::from_str(&saved).unwrap();
        assert!(!reloaded.discord_source_is_enabled("alice"));
        assert!(reloaded.discord_source_is_enabled("favorite"));
        assert_eq!(
            reloaded.discord_uploads["alice"][0].nickname,
            "Archive channel"
        );
        assert!(reloaded.discord_uploads["alice"][1].nickname.is_empty());
        reloaded.discord_source_enabled.insert("alice".into(), true);
        assert!(reloaded.discord_source_is_enabled("alice"));
        assert!(reloaded.discord_uploads["alice"][0].enabled);
        assert!(!reloaded.discord_uploads["alice"][1].enabled);
    }

    #[test]
    fn multiple_destinations_queue_and_route_independently_without_retries() {
        let mut video = Video::new(
            "https://www.tiktok.com/@alice/video/123".into(),
            123,
            "alice".into(),
        );
        let destinations = vec![
            DiscordUploadConfig {
                nickname: String::new(),
                enabled: true,
                webhook_url: "https://discord.com/api/webhooks/456/token".into(),
            },
            DiscordUploadConfig {
                nickname: String::new(),
                enabled: true,
                webhook_url: "https://discord.com/api/webhooks/789/token".into(),
            },
            DiscordUploadConfig {
                nickname: String::new(),
                enabled: false,
                webhook_url: "https://discord.com/api/webhooks/999/token".into(),
            },
        ];
        let mut jobs = BTreeMap::new();
        add_destination_jobs(&mut jobs, &video, Path::new("video.mp4"), &destinations);
        assert_eq!(jobs.len(), 2);
        for (key, job) in &jobs {
            let target = matching_destination(key, job, "alice", &destinations).unwrap();
            assert_eq!(*key, upload_key("alice", &target.webhook_url, 123));
            assert!(matching_destination(key, job, "alice", &[]).is_none());
        }
        let first_key = upload_key("alice", &destinations[0].webhook_url, 123);
        let first = jobs.get_mut(&first_key).unwrap();
        first.status = UploadStatus::Failed;
        first.attempts = 1;
        add_destination_jobs(&mut jobs, &video, Path::new("video.mp4"), &destinations);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[&first_key].attempts, 1);
        assert!(
            matching_destination(&first_key, &jobs[&first_key], "alice", &destinations).is_none()
        );
        let second_key = upload_key("alice", &destinations[1].webhook_url, 123);
        assert!(
            matching_destination(&second_key, &jobs[&second_key], "alice", &destinations[..1])
                .is_none()
        );
        video.is_fav = true;
        add_destination_jobs(&mut jobs, &video, Path::new("favorite.mp4"), &destinations);
        assert_eq!(jobs.len(), 2);
    }

    #[test]
    fn favorites_route_independently_and_shared_destinations_deduplicate() {
        let mut video = Video::new(
            "https://www.tiktok.com/@other/video/123".into(),
            123,
            "other".into(),
        );
        assert_eq!(upload_source(&video), "other");
        video.is_fav = true;
        assert_eq!(upload_source(&video), "favorite");
        let webhook = "https://discord.com/api/webhooks/456/secret";
        assert_eq!(
            upload_key("favorite", webhook, 123),
            upload_key("other", webhook, 123)
        );
        assert_ne!(
            upload_key("favorite", webhook, 123),
            upload_key("other", "https://discord.com/api/webhooks/789/secret", 123)
        );
        assert!(!upload_key("favorite", webhook, 123).contains("secret"));
    }

    #[test]
    fn legacy_backlog_is_suppressed_without_losing_receipts_or_allowing_reenqueue() {
        let legacy = r#"{"id":123,"username":"alice","url":"","path":"old.mp4","status":"pending","attempts":0,"message_id":null}"#;
        let old: UploadJob = serde_json::from_str(legacy).unwrap();
        let destination = DiscordUploadConfig {
            enabled: true, webhook_url: "https://discord.com/api/webhooks/456/token".into(),
            ..Default::default()
        };
        assert!(!can_attempt(&old, &destination));
        let key = upload_key("alice", &destination.webhook_url, 123);
        let mut jobs = BTreeMap::from([(key.clone(), old)]);
        let video = Video::new(String::new(), 124, "alice".into());
        add_destination_jobs(&mut jobs, &video, Path::new("new.mp4"), &[destination.clone()]);
        suppress_legacy_pending(&mut jobs);
        let new_key = upload_key("alice", &destination.webhook_url, 124);
        assert!(can_attempt(&jobs[&new_key], &destination));
        assert!(jobs[&key].status == UploadStatus::SkippedExisting);
        let old_video = Video::new(String::new(), 123, "alice".into());
        add_destination_jobs(&mut jobs, &old_video, Path::new("copy.mp4"), &[destination.clone()]);
        let restarted: BTreeMap<String, UploadJob> = serde_json::from_str(&serde_json::to_string(&jobs).unwrap()).unwrap();
        assert!(!can_attempt(&restarted[&key], &destination));
        assert!(can_attempt(&restarted[&new_key], &destination));
        jobs.get_mut(&new_key).unwrap().status = UploadStatus::Uploaded;
        jobs.get_mut(&new_key).unwrap().message_id = Some("receipt".into());
        suppress_legacy_pending(&mut jobs);
        assert_eq!(jobs[&new_key].message_id.as_deref(), Some("receipt"));
    }

    #[test]
    fn attempted_and_failed_uploads_are_never_eligible_after_restart() {
        let user = DiscordUploadConfig {
            nickname: String::new(),
            enabled: true,
            webhook_url: String::new(),
        };
        let mut job = UploadJob {
            id: 123,
            username: "alice".into(),
            upload_source: "favorite".into(),
            url: String::new(),
            path: PathBuf::from("video.mp4"),
            status: UploadStatus::Pending,
            attempts: 0,
            message_id: None,
            fresh_download: true,
        };
        assert!(can_attempt(&job, &user));
        assert!(!can_attempt(&job, &DiscordUploadConfig::default()));
        // Includes legacy pending jobs that had already failed an attempt.
        job.attempts = 1;
        assert!(!can_attempt(&job, &user));
        job.status = UploadStatus::Failed;
        let restarted: UploadJob =
            serde_json::from_str(&serde_json::to_string(&job).unwrap()).unwrap();
        assert!(!can_attempt(&restarted, &user));
    }

    #[test]
    fn webhook_validation_preserves_thread_and_requires_confirmation() {
        let url =
            webhook_url("https://discord.com/api/webhooks/123/token?thread_id=456&wait=false")
                .unwrap();
        assert!(url
            .query_pairs()
            .any(|(k, v)| k == "thread_id" && v == "456"));
        assert!(url.query_pairs().any(|(k, v)| k == "wait" && v == "true"));
        assert!(!url.query_pairs().any(|(k, v)| k == "wait" && v == "false"));
        assert!(webhook_url("https://example.com/api/webhooks/123/token").is_err());
        assert!(webhook_url("http://discord.com/api/webhooks/123/token").is_err());
    }

    #[test]
    #[ignore = "posts one real video; requires explicitly provided webhook and file"]
    fn live_webhook_upload() {
        let user = DiscordUploadConfig {
            nickname: String::new(),
            enabled: true,
            webhook_url: std::env::var("TTA_DISCORD_TEST_WEBHOOK").expect("test webhook"),
        };
        let path = PathBuf::from(std::env::var("TTA_DISCORD_TEST_FILE").expect("test file"));
        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let destination: serde_json::Value = client
            .get(webhook_url(&user.webhook_url).unwrap())
            .send()
            .map_err(|e| e.without_url())
            .expect("read webhook destination")
            .error_for_status()
            .map_err(|e| e.without_url())
            .expect("webhook exists")
            .json()
            .map_err(|e| e.without_url())
            .expect("webhook JSON");
        match upload_file(&client, &user, &path, 10_000_000).unwrap() {
            UploadResult::Uploaded(id) => {
                let mut receipt_url = webhook_url(&user.webhook_url).unwrap();
                receipt_url.set_query(None);
                receipt_url.set_path(&format!("{}/messages/{id}", receipt_url.path()));
                let receipt: serde_json::Value = client
                    .get(receipt_url)
                    .send()
                    .map_err(|e| e.without_url())
                    .expect("read uploaded message")
                    .error_for_status()
                    .map_err(|e| e.without_url())
                    .expect("message exists")
                    .json()
                    .map_err(|e| e.without_url())
                    .expect("message JSON");
                let attachments = receipt["attachments"].as_array().expect("attachments");
                println!(
                    "Discord confirmed message_id={id}; attachment={}; bytes={}; channel={}",
                    path.file_name().unwrap().to_string_lossy(),
                    fs::metadata(&path).unwrap().len(),
                    receipt["channel_id"]
                );
                assert_eq!(attachments.len(), 1);
                assert_eq!(
                    attachments[0]["size"].as_u64(),
                    Some(fs::metadata(&path).unwrap().len())
                );
                assert_eq!(receipt["channel_id"], destination["channel_id"]);
            }
            UploadResult::TooLarge => panic!("random test video was oversized"),
            UploadResult::Permanent(reason) => {
                panic!("upload failed: {reason}")
            }
        }
    }
}
