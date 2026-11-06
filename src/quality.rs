//! Hourly resolution upgrades, separate from new downloads and Discord routing.
use crate::db::{
    atomic_write_text,
    config::{is_tracked, load_config},
    logger::Log,
    state_dir,
    video::{mp4_dimensions, save_all, DownloadStatus, Video, VideoResolution},
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use regex::Regex;
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CHECK_INTERVAL: i64 = 60 * 60;
const MAX_CHECKS_PER_PASS: usize = 32;
const PASS_BUDGET: Duration = Duration::from_secs(180);
const MAX_FILE_BYTES: u64 = 250 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Default, Serialize, Deserialize)]
struct Check {
    checked_at: i64,
    result: String,
    // Desktop: consecutive "no higher resolution" results. About 1% of checks
    // upgrade, so rechecking ~7k unchanged videos hourly kept every pass full.
    // Older schedules default to 0 and keep their next hourly check.
    #[serde(default, skip_serializing_if = "is_zero")]
    unchanged: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Unchanged videos back off 1h -> 1d -> 7d -> 30d; errors and upgrades stay hourly.
fn recheck_interval(unchanged: u32) -> i64 {
    match unchanged {
        0 => CHECK_INTERVAL,
        1 => 24 * 60 * 60,
        2 => 7 * 24 * 60 * 60,
        _ => 30 * 24 * 60 * 60,
    }
}

fn below_target(resolution: VideoResolution) -> bool {
    resolution.width.min(resolution.height) < 1080
}

fn better(candidate: VideoResolution, current: VideoResolution) -> bool {
    let sorted = |r: VideoResolution| (r.width.min(r.height), r.width.max(r.height));
    let (short, long) = sorted(candidate);
    let (old_short, old_long) = sorted(current);
    short >= old_short && long >= old_long && (short > old_short || long > old_long)
}

fn due_at(video: &Video, check: Option<&Check>) -> i64 {
    check
        .map(|check| check.checked_at + recheck_interval(check.unchanged))
        .unwrap_or_else(|| {
            video
                .download_date
                .and_then(|date| date.and_local_timezone(Local).single())
                .map(|date| date.timestamp() + CHECK_INTERVAL)
                .unwrap_or(0)
        })
}

/// Called on the polling thread after discovery/download writes finish. Bounded
/// passes keep normal checks responsive, while persisted per-ID deadlines make
/// the oldest overdue videos go first, without checking an ID twice per hour.
pub fn check_due(seen: &mut HashMap<String, Vec<Video>>) -> Result<()> {
    check(seen, None)
}

/// Desktop: quality passes used to run inline at the end of every poll cycle,
/// spending their full 180s budget before the next creator check could start.
/// This worker thread keeps the same bounded pass and roughly the same cadence
/// (one pass per ~10 minutes) beside discovery, like the download queue.
pub fn continuous_checks() {
    const PASS_SPACING: Duration = Duration::from_secs(10 * 60);
    loop {
        let started = Instant::now();
        if stopped() {
            return;
        }
        if crate::db::tray_state::polling_enabled() {
            let result = crate::db::video::load_all().and_then(|mut seen| check_due(&mut seen));
            if let Err(error) = result {
                Log::error(format!("quality checks: {error:#}"));
            }
        }
        while started.elapsed() < PASS_SPACING {
            if stopped() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Maintenance operation: only resolution upgrades, never a download retry or upload.
pub fn check_selected(ids: &[i64]) -> Result<()> {
    check(&mut crate::db::video::load_all()?, Some(ids))
}

fn check(seen: &mut HashMap<String, Vec<Video>>, selected: Option<&[i64]>) -> Result<()> {
    let checkpoint = state_dir().join("quality_checks.json");
    let mut checks: BTreeMap<String, Check> = if crate::db::data_exists(&checkpoint)? {
        serde_json::from_slice(&crate::db::read_bytes(&checkpoint)?).context("read quality check schedule")?
    } else {
        BTreeMap::new()
    };
    let now = Local::now().timestamp();
    let cfg = load_config()?;
    let tracked_accounts: HashSet<String> = cfg
        .accounts
        .iter()
        .filter(|account| is_tracked(account))
        .map(|account| {
            account
                .strip_suffix(":false")
                .unwrap_or(account)
                .trim()
                .to_ascii_lowercase()
        })
        .collect();
    // Older archive records did not retain dimensions. Fill those gradually
    // from local MP4 metadata so they can enter the same hourly upgrade schedule.
    let unknown: Vec<_> = seen
        .values()
        .flatten()
        .filter(|v| v.download_status == DownloadStatus::Downloaded && v.resolution.is_none())
        .filter(|v| selected.map_or(true, |ids| ids.contains(&v.id)))
        .filter(|v| {
            checks
                .get(&v.id.to_string())
                .map_or(true, |c| c.checked_at + CHECK_INTERVAL <= now)
        })
        .map(|v| {
            (
                v.id,
                cfg.download_dir.clone(),
                cfg.video_folder(&v.username, v.is_fav).to_owned(),
            )
        })
        .take(128)
        .collect();
    let mut filled = 0;
    for (id, root, folder) in unknown {
        match resolution(&PathBuf::from(root).join(folder).join(format!("{id}.mp4"))) {
            Ok(dimensions) => {
                update_resolution(seen, id, dimensions);
                filled += 1;
            }
            Err(_) => {
                checks.insert(
                    id.to_string(),
                    Check {
                        checked_at: now,
                        result: "local dimensions unavailable".into(),
                        unchanged: 0,
                    },
                );
            }
        }
    }
    if filled > 0 {
        save_all(seen)?;
    }
    if !checks.is_empty() {
        atomic_write_text(&checkpoint, &serde_json::to_string(&checks)?)?;
    }
    let mut unique = BTreeMap::new();
    for video in seen.values().flatten() {
        if video.download_status == DownloadStatus::Downloaded
            && video.resolution.is_some_and(below_target)
        {
            unique.entry(video.id).or_insert_with(|| video.clone());
        }
    }
    let mut due: Vec<_> = unique
        .into_values()
        .filter(|video| {
            selected.map_or_else(
                || due_at(video, checks.get(&video.id.to_string())) <= now,
                |ids| ids.contains(&video.id),
            )
        })
        .collect();
    // Desktop passes are time-bounded and include imported archive records;
    // prioritize creators the user still tracks before spending a pass on others.
    due.sort_by_key(|video| {
        (
            !tracked_accounts.contains(&video.username.trim().to_ascii_lowercase()),
            due_at(video, checks.get(&video.id.to_string())),
            std::cmp::Reverse(video.id),
        )
    });
    if due.is_empty() {
        return Ok(());
    }
    let client = Client::builder()
        .user_agent(USER_AGENT)
        .cookie_store(true)
        .timeout(Duration::from_secs(45))
        .build()?;
    let started = Instant::now();
    let mut checked = 0;
    let mut upgraded = 0;
    let mut failed = 0;
    for video in &due {
        if checked >= MAX_CHECKS_PER_PASS || started.elapsed() >= PASS_BUDGET || stopped() {
            break;
        }
        let id = video.id.to_string();
        // Persist before network work, so a restart does not hammer a provider.
        let unchanged = checks.get(&id).map_or(0, |check| check.unchanged);
        checks.insert(
            id.clone(),
            Check {
                checked_at: Local::now().timestamp(),
                result: "checking".into(),
                unchanged,
            },
        );
        atomic_write_text(&checkpoint, &serde_json::to_string(&checks)?)?;
        checked += 1;
        let result = check_video(&client, video, &cfg.download_providers, seen);
        let check = checks.get_mut(&id).unwrap();
        let outcome = match result {
            Ok(true) => {
                upgraded += 1;
                check.unchanged = 0;
                "upgraded".to_owned()
            }
            Ok(false) => {
                check.unchanged = check.unchanged.saturating_add(1);
                "no higher resolution".to_owned()
            }
            Err(error) => {
                failed += 1;
                let detail = format!("{error:#}").chars().take(240).collect::<String>();
                Log::error(format!("quality video {}: {detail}", video.id));
                detail
            }
        };
        check.result = outcome;
        atomic_write_text(&checkpoint, &serde_json::to_string(&checks)?)?;
    }
    if checked > 0 {
        Log::info(format!("quality checks: checked={checked} upgraded={upgraded} unchanged={} failed={failed} overdue={} retry=1h", checked-upgraded-failed, due.len()-checked));
    }
    Ok(())
}

fn stopped() -> bool {
    std::env::var_os("TTA_DESKTOP_CONTROL")
        .is_some_and(|root| PathBuf::from(root).join("stop").exists())
}

fn check_video(
    client: &Client,
    video: &Video,
    providers: &[String],
    seen: &mut HashMap<String, Vec<Video>>,
) -> Result<bool> {
    let paths: Vec<_> = seen
        .values()
        .flatten()
        .filter(|row| row.id == video.id)
        .map(Video::file_path)
        .collect::<Result<std::collections::BTreeSet<_>>>()?
        .into_iter()
        .filter(|path| path.is_file())
        .collect();
    let Some(path) = paths.first() else {
        bail!("archive file missing; normal retry remains available");
    };
    let current = resolution(path)?;
    if !below_target(current) {
        update_resolution(seen, video.id, current);
        save_all(seen)?;
        return Ok(false);
    }
    let candidate = state_dir().join(format!("quality-{}.mp4", video.id));
    let mut errors = Vec::new();
    let mut valid = false;
    let mut best = current;
    let mut best_provider = String::new();
    let mut best_bytes = Vec::new();
    for provider in providers {
        if stopped() {
            break;
        }
        let url = match provider.as_str() {
            "ttsave" => ttsave(client, &video.url),
            "documentaves" | "ssstik" => documentaves(client, &video.url),
            _ => continue,
        };
        let fetched = url
            .and_then(|url| download(client, &url))
            .and_then(|bytes| {
                fs::write(&candidate, &bytes)?;
                let dimensions = resolution(&candidate)?;
                Ok((bytes, dimensions))
            });
        match fetched {
            Ok((bytes, dimensions)) => {
                valid = true;
                if better(dimensions, best) {
                    best = dimensions;
                    best_provider = provider.clone();
                    best_bytes = bytes;
                }
                if !below_target(best) {
                    break;
                }
            }
            Err(error) => errors.push(format!("{provider}: {error:#}")),
        }
    }
    let _ = fs::remove_file(&candidate);
    if stopped() {
        return Ok(false);
    }
    if best_bytes.is_empty() {
        if !valid && !errors.is_empty() {
            bail!("{}", errors.join("; "));
        }
        return Ok(false);
    }
    replace_copies(&paths, &best_bytes)?;
    // Upgrade only metadata; preserve download dates, retry flags, and status.
    // Deliberately never call enqueue_download or normal hardlink propagation.
    update_resolution(seen, video.id, best);
    save_all(seen)?;
    Log::info(format!(
        "quality upgraded video {} (@{}): {}x{} -> {}x{} provider={} copies={} Discord=not queued",
        video.id,
        video.username,
        current.width,
        current.height,
        best.width,
        best.height,
        best_provider,
        paths.len()
    ));
    Ok(true)
}

fn update_resolution(seen: &mut HashMap<String, Vec<Video>>, id: i64, resolution: VideoResolution) {
    for row in seen
        .values_mut()
        .flatten()
        .filter(|row| row.id == id && row.download_status == DownloadStatus::Downloaded)
    {
        row.resolution = Some(resolution);
    }
}

fn resolution(path: &Path) -> Result<VideoResolution> {
    let (width, height) =
        mp4_dimensions(path)?.ok_or_else(|| anyhow!("not a readable MP4 video"))?;
    Ok(VideoResolution { width, height })
}

fn response(response: std::result::Result<Response, reqwest::Error>) -> Result<Response> {
    let response = response.map_err(|error| error.without_url())?;
    if !response.status().is_success() {
        bail!("provider HTTP {}", response.status());
    }
    Ok(response)
}

fn ttsave(client: &Client, video: &str) -> Result<String> {
    let html = response(client.get("https://ttsave.net/").send())?.text()?;
    let capture = Regex::new(r"var\s+tktdl_ajax\s*=\s*(\{[^<\n]+\})")?
        .captures(&html)
        .ok_or_else(|| anyhow!("TTSave settings missing"))?;
    let settings: Value = serde_json::from_str(&capture[1])?;
    let nonce = settings["nonce"]
        .as_str()
        .ok_or_else(|| anyhow!("TTSave nonce missing"))?;
    let result: Value = response(
        client
            .post("https://ttsave.net/wp-admin/admin-ajax.php")
            .header("Referer", "https://ttsave.net/")
            .form(&[("action", "tktdl_fetch"), ("nonce", nonce), ("url", video)])
            .send(),
    )?
    .json()?;
    if result["success"] != true {
        bail!("TTSave search did not return a video");
    }
    let data = &result["data"];
    let token = data["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| anyhow!("TTSave download token missing"))?;
    let mut url = reqwest::Url::parse("https://ttsave.net/wp-admin/admin-ajax.php")?;
    url.query_pairs_mut()
        .append_pair("action", "tktdl_download_mp4")
        .append_pair("nonce", data["nonce"].as_str().unwrap_or(nonce))
        .append_pair("token", token)
        .append_pair("tiktok_url", data["sourceUrl"].as_str().unwrap_or(video));
    Ok(url.into())
}

fn documentaves(client: &Client, video: &str) -> Result<String> {
    // Match the public form: fresh CSRF token, then multipart AJAX. Posting
    // the visible page itself simply returns another empty search form.
    let token: Value = response(
        client
            .get("https://documentaves.com.co/csrf-token.php")
            .send(),
    )?
    .json()
    .map_err(|error| error.without_url())?;
    let token = token["token"]
        .as_str()
        .ok_or_else(|| anyhow!("Documentaves form token missing"))?;
    let form = reqwest::blocking::multipart::Form::new()
        .text("csrf_token", token.to_owned())
        .text("url", video.to_owned());
    let result: Value = response(
        client
            .post("https://documentaves.com.co/ajax.php")
            .header("Referer", "https://documentaves.com.co/en")
            .header("X-Requested-With", "XMLHttpRequest")
            .multipart(form)
            .send(),
    )?
    .json()
    .map_err(|error| error.without_url())?;
    if result["success"] != true {
        bail!("Documentaves search did not return a video");
    }
    result["downloads"]["mp4_hd"]
        .as_str()
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("Documentaves HD media URL missing"))
}

fn download(client: &Client, url: &str) -> Result<Vec<u8>> {
    let url = reqwest::Url::parse(url)?;
    if url.scheme() != "https" {
        bail!("provider supplied a non-HTTPS media URL");
    }
    let mut response = response(
        client
            .get(url)
            .header("Referer", "https://ttsave.net/")
            .send(),
    )?;
    if response
        .content_length()
        .is_some_and(|size| size > MAX_FILE_BYTES)
    {
        bail!("provider file exceeds upgrade size limit");
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(
        &mut io::Read::take(&mut response, MAX_FILE_BYTES + 1),
        &mut bytes,
    )?;
    if bytes.len() as u64 > MAX_FILE_BYTES
        || bytes.len() < 1024
        || !bytes.windows(4).take(32).any(|bytes| bytes == b"ftyp")
    {
        bail!("provider did not return a valid MP4");
    }
    Ok(bytes)
}

/// Stage complete verified files beside every archive copy. On replacement
/// failure, restore all original files before returning an error.
fn replace_copies(paths: &[PathBuf], bytes: &[u8]) -> Result<()> {
    let stamp = Local::now().timestamp_nanos_opt().unwrap_or_default();
    let mut files = Vec::new();
    for path in paths {
        let stage = path.with_extension(format!("quality-{stamp}.tmp"));
        let backup = path.with_extension(format!("quality-{stamp}.bak"));
        if let Err(error) = fs::write(&stage, bytes).and_then(|_| {
            // FlushFileBuffers on Windows requires a writable handle.
            fs::OpenOptions::new().write(true).open(&stage)?.sync_all()
        }) {
            let _ = fs::remove_file(&stage);
            for (_, stage, _) in &files {
                let _ = fs::remove_file(stage);
            }
            return Err(error.into());
        }
        files.push((path.clone(), stage, backup));
    }
    for (index, (path, stage, backup)) in files.iter().enumerate() {
        if let Err(error) = fs::rename(path, backup).and_then(|_| fs::rename(stage, path)) {
            for (path, stage, backup) in &files[..=index] {
                if backup.exists() {
                    if path.exists() {
                        let _ = fs::remove_file(path);
                    }
                    fs::rename(backup, path)
                        .context("restore original video after failed upgrade")?;
                }
                let _ = fs::remove_file(stage);
            }
            for (_, stage, _) in &files[index + 1..] {
                let _ = fs::remove_file(stage);
            }
            return Err(error.into());
        }
    }
    for (_, _, backup) in files {
        let _ = fs::remove_file(backup);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "downloads from live public providers into an explicitly supplied sandbox"]
    fn live_provider_upgrade_does_not_touch_discord_queue() {
        let root =
            PathBuf::from(std::env::var_os("TTA_QUALITY_TEST_ROOT").expect("provide a sandbox"));
        assert_eq!(
            PathBuf::from(std::env::var_os("TTA_DATA_DIR").unwrap()),
            root
        );
        // Public live tests use caller-supplied sandbox media instead of personal accounts.
        let id: i64 = std::env::var("TTA_QUALITY_TEST_VIDEO_ID")
            .expect("provide a sandbox video ID")
            .parse()
            .expect("sandbox video ID must be numeric");
        let creator = std::env::var("TTA_QUALITY_TEST_CREATOR")
            .expect("provide a sandbox creator");
        let queue = root.join("state/discord_uploads.json");
        let before = crate::db::read_bytes(&queue).unwrap();
        check_selected(&[id]).unwrap();
        assert_eq!(crate::db::read_bytes(queue).unwrap(), before);
        for folder in ["favs", creator.as_str()] {
            assert_eq!(
                resolution(
                    &root
                        .join("archive")
                        .join(folder)
                        .join(format!("{id}.mp4"))
                )
                .unwrap(),
                VideoResolution {
                    width: 1080,
                    height: 1920
                }
            );
        }
        let seen = crate::db::video::load_all().unwrap();
        assert!(seen.values().flatten().all(|v| v.resolution
            == Some(VideoResolution {
                width: 1080,
                height: 1920
            })));
        let schedule: BTreeMap<String, Check> =
            serde_json::from_slice(&crate::db::read_bytes(root.join("state/quality_checks.json")).unwrap())
                .unwrap();
        assert_eq!(schedule[&id.to_string()].result, "upgraded");
        let log = fs::read_to_string(root.join("state/archiver.log")).unwrap();
        assert!(log.contains("576x1024 -> 1080x1920"));
    }
    fn dimensions(width: u16, height: u16) -> VideoResolution {
        VideoResolution { width, height }
    }
    #[test]
    fn measures_provider_mp4_with_metadata_at_end() {
        let path = std::env::temp_dir().join(format!(
            "tta-tail-metadata-{}.mp4",
            Local::now().timestamp_nanos_opt().unwrap()
        ));
        let mut bytes = vec![0u8; 3 * 1024 * 1024];
        let offset = bytes.len();
        bytes.extend_from_slice(&[0u8; 40]);
        bytes[offset..offset + 4].copy_from_slice(b"avc1");
        bytes[offset + 28..offset + 30].copy_from_slice(&1080u16.to_be_bytes());
        bytes[offset + 30..offset + 32].copy_from_slice(&1920u16.to_be_bytes());
        fs::write(&path, bytes).unwrap();
        assert_eq!(mp4_dimensions(&path).unwrap(), Some((1080, 1920)));
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn accepts_only_increased_resolution_without_downgrading_either_edge() {
        let current = dimensions(576, 1024);
        assert!(better(dimensions(1080, 1920), current));
        assert!(better(dimensions(1920, 1080), current));
        assert!(!better(current, current));
        assert!(!better(dimensions(720, 960), current));
        assert!(below_target(dimensions(720, 1280)));
        assert!(!below_target(dimensions(1920, 1080)));
    }
    #[test]
    fn hourly_schedule_survives_serialization() {
        let mut video = Video::new("url".into(), 123, "creator".into());
        video.download_date = Some(Local::now().naive_local());
        assert!(due_at(&video, None) >= Local::now().timestamp() + CHECK_INTERVAL - 1);
        let persisted = serde_json::to_string(&Check {
            checked_at: 10_000,
            result: "no higher resolution".into(),
            unchanged: 0,
        })
        .unwrap();
        let restored = serde_json::from_str(&persisted).unwrap();
        assert_eq!(due_at(&video, Some(&restored)), 13_600);
    }
    #[test]
    fn unchanged_videos_back_off_and_old_schedules_stay_hourly() {
        let video = Video::new("url".into(), 123, "creator".into());
        let old: Check =
            serde_json::from_str(r#"{"checked_at":0,"result":"no higher resolution"}"#).unwrap();
        assert_eq!(due_at(&video, Some(&old)), CHECK_INTERVAL);
        let mut previous = 0;
        for unchanged in 0..5 {
            let check = Check { checked_at: 0, result: String::new(), unchanged };
            let due = due_at(&video, Some(&check));
            assert!(due >= previous);
            previous = due;
        }
        assert_eq!(previous, 30 * 24 * 60 * 60);
    }
    #[test]
    fn metadata_upgrade_preserves_download_and_retry_fields_for_all_copies() {
        let mut video = Video::new("url".into(), 123, "creator".into());
        video.download_status = DownloadStatus::Downloaded;
        video.download_date = Some(Local::now().naive_local());
        video.browser_download_attempted = true;
        video.source_available = false;
        let original = video.clone();
        let mut favorite = video.clone();
        favorite.is_fav = true;
        let mut seen = HashMap::from([
            ("creator".into(), vec![video]),
            ("favs".into(), vec![favorite]),
        ]);
        update_resolution(&mut seen, 123, dimensions(1080, 1920));
        for row in seen.values().flatten() {
            assert_eq!(row.download_date, original.download_date);
            assert_eq!(row.download_status, original.download_status);
            assert_eq!(
                row.browser_download_attempted,
                original.browser_download_attempted
            );
            assert_eq!(row.source_available, original.source_available);
            assert_eq!(row.resolution, Some(dimensions(1080, 1920)));
        }
    }
    #[test]
    fn replaces_every_copy_and_rolls_back_if_one_original_cannot_be_moved() {
        let root = std::env::temp_dir().join(format!(
            "tta-quality-test-{}",
            Local::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir_all(&root).unwrap();
        let first = root.join("first.mp4");
        let second = root.join("second.mp4");
        fs::write(&first, b"original one").unwrap();
        fs::write(&second, b"original two").unwrap();
        replace_copies(&[first.clone(), second.clone()], b"higher resolution").unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"higher resolution");
        assert_eq!(fs::read(&second).unwrap(), b"higher resolution");
        let missing = root.join("missing.mp4");
        assert!(replace_copies(&[first.clone(), missing], b"bad transaction").is_err());
        assert_eq!(fs::read(&first).unwrap(), b"higher resolution");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_file(first).unwrap();
        fs::remove_file(second).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
