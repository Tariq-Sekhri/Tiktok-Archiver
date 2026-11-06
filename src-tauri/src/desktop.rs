//! Tauri shell and GUI commands. Original engine work stays in a child process.
use anyhow::{anyhow, bail, Context, Result};
use archiver_engine::db::{
    atomic_write_text, data_exists, read_bytes, read_text, storage,
    config::Config,
    video::{mp4_dimensions, DownloadStatus, Video, VideoResolution},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime},
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State,
};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_notification::NotificationExt;

type GuiResult<T> = std::result::Result<T, String>;

/// The opt-in browser bridge shares validation, locks, runtime, and persistence
/// with native commands instead of running a second archiver or copying state.
pub(crate) async fn browser_invoke(app: AppHandle, request: Value) -> GuiResult<Value> {
    use crate::browser_dev::arg;
    let args = &request["args"];
    let state = app.state::<Desktop>();
    match request["command"].as_str().unwrap_or_default() {
        "snapshot" => return snapshot(app.clone()).await,
        "save_config" => save_config(app.clone(), state, args["value"].clone())?,
        "save_preferences" => save_preferences(app.clone(), state, arg(args,"value")?, arg(args,"autostart")?)?,
        "engine_action" => engine_action(app.clone(), state, arg(args,"action")?, arg(args,"ids")?)?,
        "sign_out" => sign_out(state)?,
        "get_notes" => return get_notes(state).map(Value::String),
        "save_notes" => save_notes(state, arg(args,"text")?)?,
        "open_location" => open_location(app.clone(), arg(args,"kind")?, arg(args,"id")?, arg(args,"source")?).await?,
        "open_tiktok_url" => open_tiktok_url(app.clone(), arg(args,"url")?).await?,
        "export_diagnostics" => export_diagnostics(state, arg(args,"path")?)?,
        _ => return Err("Unknown browser command".into()),
    }
    Ok(Value::Null)
}
fn gui<T>(result: Result<T>) -> GuiResult<T> {
    result.map_err(|e| format!("{e:#}"))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    setup_complete: bool,
    watcher_enabled: bool,
    close_to_tray: bool,
    visible_browser: bool,
    download_notifications: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            setup_complete: false,
            watcher_enabled: false,
            close_to_tray: true,
            visible_browser: false,
            download_notifications: false,
        }
    }
}
#[derive(Clone, Serialize)]
struct Activity {
    time: String,
    level: String,
    message: String,
}
#[derive(Clone)]
struct Job {
    mode: String,
    ids: Vec<String>,
}
struct Runtime {
    child: Option<Child>,
    mode: String,
    pending: Option<Job>,
    wanted_watch: bool,
    stopping: bool,
    quitting: bool,
    phase: String,
    next_run_at: Option<String>,
    run_started_at: Option<String>,
    run_durations: VecDeque<u64>,
    login_ready: bool,
    last_success: Option<String>,
    last_error: Option<String>,
    failures: u32,
    restart_at: Option<Instant>,
    retry_ids: Vec<String>,
    activity: VecDeque<Activity>,
}
impl Default for Runtime {
    fn default() -> Self {
        Self {
            child: None,
            mode: String::new(),
            pending: None,
            wanted_watch: false,
            stopping: false,
            quitting: false,
            phase: "Ready when you are".into(),
            next_run_at: None,
            run_started_at: None,
            run_durations: VecDeque::new(),
            login_ready: false,
            last_success: None,
            last_error: None,
            failures: 0,
            restart_at: None,
            retry_ids: vec![],
            activity: VecDeque::new(),
        }
    }
}
pub struct Desktop {
    root: PathBuf,
    prefs: Mutex<Preferences>,
    runtime: Mutex<Runtime>,
    write_lock: Mutex<()>,
    library: Mutex<Option<LibraryCache>>,
    // MP4 durations keyed by path and (size, mtime), kept across library
    // rebuilds. Re-parsing ~17k cold files took over a minute after every
    // seen_videos.json change, so snapshots (and the web UI) never loaded.
    durations: Mutex<HashMap<PathBuf, (u64, Option<SystemTime>, Option<f64>)>>,
    resolution_scan: Mutex<ResolutionScan>,
}
struct ResolutionScan {
    last_scan: Option<Instant>,
    cursor: usize,
}
struct LibraryCache {
    stamp: String,
    built: Instant,
    videos: Vec<Value>,
    bytes: u64,
}

fn read_json(path: &Path) -> Result<Value> {
    if !data_exists(path)? {
        return Ok(json!({}));
    }
    // Never from_reader on a bare File: it issues one syscall per byte. That
    // made each snapshot of seen_videos.json take ~11s under the library lock,
    // so 3-second UI refreshes piled up and the window stopped updating.
    Ok(serde_json::from_slice(&read_bytes(path)?)?)
}
// Desktop snapshots also run with the watcher stopped, so repair old local
// records here in small batches instead of waiting for the next archive poll.
fn scan_unknown_resolutions(state: &Desktop, cfg: &Config) -> Result<()> {
    {
        let mut scan = state.resolution_scan.lock().unwrap();
        if scan.last_scan.is_some_and(|time| time.elapsed() < Duration::from_secs(30)) {
            return Ok(());
        }
        if state.runtime.lock().unwrap().child.is_some() {
            return Ok(());
        }
        let _write = state.write_lock.lock().unwrap();
        if state.runtime.lock().unwrap().child.is_some() {
            return Ok(());
        }

        let mut videos = archiver_engine::db::video::load_all()?;
        let mut targets: Vec<_> = videos
            .values()
            .flatten()
            .filter(|video| video.download_status == DownloadStatus::Downloaded && video.resolution.is_none())
            .map(|video| (video.id, video.username.clone(), video.is_fav))
            .collect();
        targets.sort_by_key(|(id, username, is_fav)| (*id, username.to_ascii_lowercase(), *is_fav));
        if targets.is_empty() {
            scan.cursor = 0;
            scan.last_scan = Some(Instant::now());
            return Ok(());
        }

        const BATCH_SIZE: usize = 16;
        let start = scan.cursor % targets.len();
        let mut changed = 0;
        for offset in 0..BATCH_SIZE.min(targets.len()) {
            let (id, username, is_fav) = &targets[(start + offset) % targets.len()];
            let path = Path::new(&cfg.download_dir)
                .join(cfg.video_folder(username, *is_fav))
                .join(format!("{id}.mp4"));
            let Ok(Some((width, height))) = mp4_dimensions(&path) else { continue };
            for video in videos.values_mut().flatten().filter(|video| video.id == *id && video.resolution.is_none()) {
                video.resolution = Some(VideoResolution { width, height });
                changed += 1;
            }
        }
        scan.cursor = (start + BATCH_SIZE.min(targets.len())) % targets.len();
        scan.last_scan = Some(Instant::now());
        if changed > 0 {
            archiver_engine::db::video::save_all(&videos)?;
            archiver_engine::db::logger::Log::info(format!(
                "Filled local resolution metadata for {changed} video record(s)"
            ));
        }
    }
    Ok(())
}
fn mp4_duration(path: &Path) -> Option<f64> {
    fn box_at(file: &mut fs::File, offset: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
        use std::io::Read;
        if offset.checked_add(8)? > end {
            return None;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header).ok()?;
        let size32 = u32::from_be_bytes(header[..4].try_into().ok()?);
        let mut header_size = 8u64;
        let size = if size32 == 1 {
            let mut extended = [0u8; 8];
            file.read_exact(&mut extended).ok()?;
            header_size = 16;
            u64::from_be_bytes(extended)
        } else if size32 == 0 {
            end - offset
        } else {
            u64::from(size32)
        };
        (size >= header_size && offset.checked_add(size)? <= end)
            .then_some((header[4..8].try_into().ok()?, offset + header_size, size - header_size))
    }

    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut offset = 0;
    while let Some((kind, payload, length)) = box_at(&mut file, offset, file_len) {
        if &kind == b"moov" {
            let moov_end = payload.checked_add(length)?;
            let mut child = payload;
            while let Some((child_kind, data, data_len)) = box_at(&mut file, child, moov_end) {
                if &child_kind == b"mvhd" && data_len >= 20 {
                    file.seek(SeekFrom::Start(data)).ok()?;
                    let mut header = [0u8; 32];
                    file.read_exact(&mut header[..data_len.min(32) as usize]).ok()?;
                    let (timescale, duration) = if header[0] == 1 && data_len >= 32 {
                        (u32::from_be_bytes(header[20..24].try_into().ok()?) as f64,
                         u64::from_be_bytes(header[24..32].try_into().ok()?) as f64)
                    } else if header[0] == 0 && data_len >= 20 {
                        (u32::from_be_bytes(header[12..16].try_into().ok()?) as f64,
                         u32::from_be_bytes(header[16..20].try_into().ok()?) as f64)
                    } else {
                        return None;
                    };
                    return (timescale > 0.0).then_some(duration / timescale);
                }
                child = data.checked_add(data_len)?;
            }
            return None;
        }
        offset = payload.checked_add(length)?;
    }
    None
}
fn config(root: &Path) -> Result<Config> {
    Ok(serde_yaml::from_str(&read_text(root.join("config.yaml"))?)?)
}
/// Refreshes the development copy from the installed app: settings, notes, and
/// top-level JSON state (seen videos, uploads, cookies). Logs, backups, browser
/// profiles, and diagnostics stay out; the videos folder is referenced, not copied.
fn clone_installed_data(installed: &Path, dev: &Path) -> Result<()> {
    if storage::clone_database(installed, dev)? { return Ok(()); }
    if !installed.join("config.yaml").exists() {
        return Ok(());
    }
    fs::create_dir_all(dev.join("state"))?;
    // Before the installed migration, refresh dev from the legacy snapshot.
    // Preserve any previous development database rather than mixing snapshots.
    for suffix in ["", "-wal", "-shm"] {
        let path = dev.join(format!("{}{}", storage::DATABASE, suffix));
        if path.exists() {
            fs::rename(&path, dev.join(format!("{}{}.before-refresh-{}", storage::DATABASE, suffix, chrono::Utc::now().timestamp_millis())))?;
        }
    }
    for name in ["config.yaml", "desktop.json", "todo-notes.txt"] {
        if installed.join(name).exists() {
            fs::copy(installed.join(name), dev.join(name)).with_context(|| format!("copy {name}"))?;
        }
    }
    for entry in fs::read_dir(installed.join("state"))? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "json") {
            fs::copy(&path, dev.join("state").join(path.file_name().unwrap()))
                .with_context(|| format!("copy {}", path.display()))?;
        }
    }
    Ok(())
}

fn has_session(root: &Path) -> bool {
    read_json(&root.join("state/saved_cookies.json"))
        .ok()
        .and_then(|v| v.get("cookies").and_then(Value::as_array).cloned())
        .map(|cookies| {
            cookies.iter().any(|c| {
                matches!(
                    c.get("name").and_then(Value::as_str),
                    Some("sessionid" | "sid_guard" | "sid_tt" | "uid_tt" | "tt_session_tlb_tag")
                ) && c
                    .get("value")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            })
        })
        .unwrap_or(false)
}
fn normalize_creator(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let name =
        if raw.starts_with("https://www.tiktok.com/@") || raw.starts_with("https://tiktok.com/@") {
            raw.split("/@")
                .nth(1)
                .unwrap_or("")
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("")
        } else {
            raw.trim_start_matches('@')
        };
    let (name, disabled) = name
        .strip_suffix(":false")
        .map(|s| (s, true))
        .unwrap_or((name, false));
    if name.is_empty()
        || name.len() > 64
        || name == "."
        || name == ".."
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        bail!("Enter a TikTok username or a full TikTok profile link");
    }
    Ok(format!("{}{}", name, if disabled { ":false" } else { "" }))
}
fn validate_config(mut value: Config) -> Result<Config> {
    let mut seen = std::collections::HashSet::new();
    value.accounts = value
        .accounts
        .iter()
        .map(|a| normalize_creator(a))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|a| seen.insert(a.trim_end_matches(":false").to_lowercase()))
        .collect();
    let mut schedule_names = std::collections::HashSet::new();
    for schedule in &mut value.tracking_schedules {
        schedule.name = schedule.name.trim().to_string();
        if schedule.id.is_empty() || schedule.id == "normal" {
            bail!("Schedule id is invalid");
        }
        if schedule.name.is_empty() || schedule.name.len() > 40 {
            bail!("Give each schedule a name up to 40 characters");
        }
        if schedule.name.eq_ignore_ascii_case("normal") || !schedule_names.insert(schedule.name.to_lowercase()) {
            bail!("Schedule \"{}\" already exists", schedule.name);
        }
        if !(1..=525_600).contains(&schedule.interval_minutes) {
            bail!("Schedule \"{}\" must check between every minute and once a year", schedule.name);
        }
    }
    // Removed creators, deleted schedules, and Normal need no assignment entry.
    let accounts = value.accounts.iter().map(|a| a.trim_end_matches(":false")).collect::<Vec<_>>();
    let schedules = &value.tracking_schedules;
    value.creator_schedules.retain(|creator, id| {
        accounts.contains(&creator.as_str()) && schedules.iter().any(|s| &s.id == id)
    });
    // Story choices are explicit per tracked creator; off needs no entry.
    value.story_creators.retain(|creator, enabled| *enabled && accounts.contains(&creator.as_str()));
    let root = Path::new(&value.download_dir);
    if !root.is_absolute() {
        bail!("Choose an absolute download folder using Browse");
    }
    if value.download_providers.is_empty()
        || value
            .download_providers
            .iter()
            .any(|p| !matches!(p.as_str(), "yt-dlp" | "ytdlp" | "ttsave" | "documentaves" | "ssstik"))
    {
        bail!("Select yt-dlp, TTSave, and/or Documentaves as download providers");
    }
    for (source, uploads) in &value.discord_uploads {
        if source != "favorite" {
            normalize_creator(source)?;
        }
        for upload in uploads {
            if upload.enabled || !upload.webhook_url.is_empty() {
                let url = &upload.webhook_url;
                if !(url.starts_with("https://discord.com/api/webhooks/")
                    || url.starts_with("https://discordapp.com/api/webhooks/"))
                    || url.contains(char::is_whitespace)
                {
                    bail!("Use a Discord incoming webhook URL for {source}");
                }
            }
        }
    }
    if value.discord_max_upload_bytes == 0 {
        bail!("Discord file size must be greater than zero");
    }
    Ok(value)
}
fn log_line(app: &AppHandle, worker_pid: u32, line: String) {
    let state = app.state::<Desktop>();
    let mut runtime = state.runtime.lock().unwrap();
    // Discard buffered output from an interrupted worker after Pause/Restart.
    if runtime.child.as_ref().is_none_or(|child| child.id() != worker_pid) {
        return;
    }
    if line.contains("poll cycle starting") {
        runtime.next_run_at = None;
        runtime.run_started_at = Some(chrono::Utc::now().to_rfc3339());
        runtime.phase = "Checking for new videos".into();
    }
    // Use measured cycle durations for the desktop estimate, excluding cooldowns.
    if let Some(duration) = cycle_duration_ms(&line) {
        runtime.run_durations.push_back(duration);
        if runtime.run_durations.len() > 20 {
            runtime.run_durations.pop_front();
        }
        runtime.run_started_at = None;
    }
    // The worker reports its real cooldown, including short error retry delays.
    if let Some((_, deadline)) = line.split_once("poll cooldown until: ") {
        if chrono::DateTime::parse_from_rfc3339(deadline.trim()).is_ok() {
            runtime.next_run_at = Some(deadline.trim().into());
            runtime.run_started_at = None;
            runtime.phase = "Waiting".into();
        }
    }
    if line.contains("poll cycle succeeded:") {
        runtime.phase = "Up to date".into();
        runtime.last_success = Some(chrono::Local::now().to_rfc3339());
        runtime.failures = 0;
        runtime.last_error = None;
    }
    if line.contains("browser recovery confirmed:") {
        runtime.last_error = None;
    }
    if line.contains("poll cycle finished with") {
        runtime.phase = "Check finished with some errors".into();
    }
    if line.contains("Press Enter here to save") {
        runtime.login_ready = true;
        runtime.phase = "Finish signing in, then save your session".into();
    }
    let level = if line.contains("[CriticalFail]") || line.contains("Worker failed:") {
        "error"
    } else if line.contains("[Error]") {
        "warning"
    } else {
        "info"
    };
    if level == "error" {
        runtime.last_error = Some(line.clone());
    }
    let item = Activity {
        time: chrono::Local::now().to_rfc3339(),
        level: level.into(),
        message: line,
    };
    runtime.activity.push_front(item.clone());
    runtime.activity.truncate(400);
    drop(runtime);
    let _ = app.emit("archiver-activity", item);
}
// Workers and everything they launch (Chrome, yt-dlp) join one kill-on-close job.
// The desktop holds the only job handle, so Windows terminates the whole worker
// tree whenever the desktop exits for any reason: close, crash, update or kill.
#[cfg(windows)]
fn bind_worker_to_desktop(child: &Child) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    // Stored as an address because raw handles are not Send; never closed.
    static WORKER_JOB: OnceLock<usize> = OnceLock::new();
    let job = *WORKER_JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return 0;
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if configured == 0 {
            return 0;
        }
        job as usize
    });
    if job == 0 {
        bail!("Could not create the archiver worker job");
    }
    let assigned =
        unsafe { AssignProcessToJobObject(job as _, child.as_raw_handle() as _) };
    if assigned == 0 {
        bail!(
            "Could not tie the archiver worker to this app: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}
fn start_child(app: &AppHandle, runtime: &mut Runtime, job: Job) -> Result<()> {
    let state = app.state::<Desktop>();
    let control = state.root.join("control");
    fs::create_dir_all(&control)?;
    for signal in ["stop", "check-now"] {
        let _ = fs::remove_file(control.join(signal));
    }
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--archiver-worker")
        .arg(&job.mode)
        .args(&job.ids)
        .env("TTA_DATA_DIR", &state.root)
        .env("TTA_DESKTOP_CONTROL", &control)
        .current_dir(&state.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().context("Could not start the archiver worker")?;
    #[cfg(windows)]
    if let Err(error) = bind_worker_to_desktop(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    if job.mode == "login"
        && read_json(&state.root.join("state/saved_cookies.json"))?
            .get("cookies")
            .and_then(Value::as_array)
            .is_some_and(|cookies| !cookies.is_empty())
    {
        // The GUI's reconnect action is the existing login flow's confirmation.
        if let Some(stdin) = child.stdin.as_mut() {
            stdin.write_all(b"\n")?;
            stdin.flush()?;
        }
    }
    let streams: Vec<Box<dyn Read + Send>> = vec![
        Box::new(child.stdout.take().unwrap()),
        Box::new(child.stderr.take().unwrap()),
    ];
    let worker_pid = child.id();
    for stream in streams {
        let handle = app.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream)
                .lines()
                .map_while(std::result::Result::ok)
            {
                log_line(&handle, worker_pid, line);
            }
        });
    }
    runtime.phase = match job.mode.as_str() {
        "login" => "Opening TikTok sign-in in Chrome",
        "retry" => "Retrying selected videos",
        "recheck-favorites" => "Resetting selected Favorites records",
        "download-link" => "Downloading video",
        _ => "Starting the archiver",
    }
    .into();
    runtime.mode = job.mode;
    if runtime.mode == "retry" { runtime.retry_ids = job.ids; }
    else { runtime.retry_ids.clear(); }
    runtime.next_run_at = None;
    runtime.run_started_at = None;
    runtime.child = Some(child);
    runtime.stopping = false;
    runtime.login_ready = false;
    Ok(())
}
fn request_stop(state: &Desktop, runtime: &mut Runtime) -> Result<()> {
    if runtime.mode == "login" {
        // EOF lets the original login browser drop normally instead of orphaning Chrome.
        if let Some(child) = runtime.child.as_mut() {
            child.stdin.take();
        }
    }
    if runtime.child.is_some() {
        fs::write(state.root.join("control/stop"), "stop")?;
        runtime.stopping = true;
        runtime.phase = "Finishing current check before continuing".into();
    }
    Ok(())
}
// User controls interrupt desktop work immediately. Terminate only this owned
// worker tree, including its Chrome/downloader children; personal browsers and
// the legacy PM2 app are outside that tree. Completed records stay persisted.
fn interrupt_worker(runtime: &mut Runtime) -> Result<()> {
    if let Some(child) = runtime.child.as_mut() {
        if child.try_wait()?.is_none() {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let output = Command::new("taskkill.exe")
                    .args(["/PID", &child.id().to_string(), "/T", "/F"])
                    .creation_flags(0x08000000)
                    .output()
                    .context("Could not interrupt the archiver worker")?;
                if !output.status.success() && child.try_wait()?.is_none() {
                    bail!("Could not interrupt the archiver worker: {}", String::from_utf8_lossy(&output.stderr).trim());
                }
            }
            #[cfg(not(windows))]
            child.kill().context("Could not interrupt the archiver worker")?;
            child.wait().context("Could not reap the interrupted worker")?;
        }
    }
    runtime.child = None;
    runtime.mode.clear();
    runtime.pending = None;
    runtime.retry_ids.clear();
    runtime.stopping = false;
    runtime.login_ready = false;
    runtime.next_run_at = None;
    runtime.run_started_at = None;
    runtime.restart_at = None;
    Ok(())
}
/// Accepts a bare video ID or a full `tiktok.com/@user/video/<id>` link.
/// The username is only known from a link.
fn parse_video_input(input: &str) -> Option<(Option<String>, i64)> {
    let input = input.trim();
    if let Ok(id) = input.parse::<i64>() {
        return (id > 0).then_some((None, id));
    }
    let path = input.split(['?', '#']).next()?;
    let (_, rest) = path.split_once("/@")?;
    let mut parts = rest.split('/');
    let username = parts.next().filter(|name| !name.is_empty())?.to_lowercase();
    if parts.next()? != "video" {
        return None;
    }
    let id = parts.next()?.parse::<i64>().ok().filter(|id| *id > 0)?;
    Some((Some(username), id))
}
fn queue_job(state: &Desktop, runtime: &mut Runtime, job: Job) -> Result<()> {
    // Active desktop downloads share one continuous queue; manual requests no
    // longer stop discovery or launch a competing downloader.
    if runtime.child.is_some() && matches!(runtime.mode.as_str(), "watch" | "dev")
        && matches!(job.mode.as_str(), "retry" | "download-link") {
        let ids = if job.mode == "download-link" {
            let username = &job.ids[0];
            let id: i64 = job.ids[1].parse()?;
            let mut seen = archiver_engine::db::video::load_all()?;
            if !seen.values().flatten().any(|v| v.id == id) {
                seen.entry(username.clone()).or_default().push(Video::new(
                    format!("https://www.tiktok.com/@{username}/video/{id}"), id, username.clone()));
                archiver_engine::db::video::save_all(&seen)?;
            }
            vec![id]
        } else { job.ids.iter().map(|id| id.parse()).collect::<Result<Vec<i64>, _>>()? };
        archiver_engine::download::queue_selected(&ids)?;
        return Ok(());
    }
    if runtime.pending.is_some() {
        bail!("An operation is already queued. Wait for it to finish");
    }
    if runtime.child.is_some() && !matches!(runtime.mode.as_str(), "watch" | "dev") {
        bail!("Finish the current operation first");
    }
    request_stop(state, runtime)?;
    if job.mode == "retry" { runtime.retry_ids = job.ids.clone(); }
    runtime.pending = Some(job);
    Ok(())
}
fn show_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[tauri::command]
async fn snapshot(app: AppHandle) -> GuiResult<Value> {
    // Scanning a large existing archive must not block the native window thread.
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        snapshot_data(&app, &state)
    })
    .await
    .map_err(|error| error.to_string())?
}
fn snapshot_data(app: &AppHandle, state: &Desktop) -> GuiResult<Value> {
    gui((|| {
        let cfg = config(&state.root)?;
        if let Err(error) = scan_unknown_resolutions(state, &cfg) {
            archiver_engine::db::logger::Log::error(format!(
                "local resolution scan failed: {error:#}"
            ));
        }
        let prefs = state.prefs.lock().unwrap().clone();
        // JSON mtimes freeze after migration. Revisions invalidate the library
        // immediately for commits from either the desktop or its worker.
        let metadata = storage::revision(&state.root.join("state/seen_videos.json"))?;
        let confirmed_metadata = storage::revision(&state.root.join("state/confirmed_unavailable.json"))?;
        let confirmed = archiver_engine::db::video::confirmed_unavailable()?;
        let stamp = format!(
            "{:?}:{}:{:?}",
            metadata,
            cfg.download_dir,
            confirmed_metadata
        );
        let mut cache = state.library.lock().unwrap();
        if cache
            .as_ref()
            .is_none_or(|c| c.stamp != stamp || c.built.elapsed() > Duration::from_secs(30))
        {
            let mut videos = Vec::new();
            let map = archiver_engine::db::video::read_snapshot()?;
            let mut total_bytes = 0u64;
            let mut durations = state.durations.lock().unwrap();
            let mut next_durations = HashMap::with_capacity(durations.len());
            for (source, records) in map {
                for video in records {
                    let path = Path::new(&cfg.download_dir)
                        .join(cfg.video_folder(&video.username, video.is_fav))
                        .join(format!("{}.mp4", video.id));
                    let metadata = fs::metadata(&path).ok();
                    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                    total_bytes += size;
                    let duration = metadata.as_ref().and_then(|m| {
                        let modified = m.modified().ok();
                        let duration = match durations.get(&path) {
                            Some(&(s, t, d)) if s == size && t == modified => d,
                            _ => mp4_duration(&path),
                        };
                        next_durations.insert(path.clone(), (size, modified, duration));
                        duration
                    });
                    let status = match video.download_status {
                        DownloadStatus::Downloaded => {
                            if metadata.is_some() {
                                "downloaded"
                            } else {
                                "missing"
                            }
                        }
                        DownloadStatus::NotDownloaded => "pending",
                        DownloadStatus::DownloadFailed(_) => "failed",
                    };
                    let failures = match video.download_status {
                        DownloadStatus::DownloadFailed(count) => count,
                        _ => 0,
                    };
                    videos.push(json!({ "id": video.id.to_string(), "creator": video.username, "source": source, "favorite": video.is_fav, "url": video.url, "status": status, "failures": failures, "resolution": video.resolution, "duration": duration, "downloaded_at": video.download_date.map(|d| d.to_string()), "path": path, "bytes": size, "available": video.source_available, "confirmed_unavailable": confirmed.contains(&video.id.to_string()) }));
                }
            }
            *durations = next_durations;
            drop(durations);
            let mut videos = crate::library::deduplicate_videos(videos);
            videos.sort_by(|a, b| {
                b["id"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(a["id"].as_str().unwrap_or(""))
            });
            *cache = Some(LibraryCache {
                stamp,
                built: Instant::now(),
                videos,
                bytes: total_bytes,
            });
        }
        let cached = cache.as_ref().unwrap();
        let mut videos = cached.videos.clone();
        let total_bytes = cached.bytes;
        let runtime = state.runtime.lock().unwrap();
        // Queueing a lost file changes its visible state before the retry worker
        // can start. Keep it out of Missing throughout the queued operation.
        for video in &mut videos {
            if runtime.retry_ids.iter().any(|id| video["id"].as_str() == Some(id.as_str()))
                && video["status"] != "downloaded" {
                video["status"] = json!("pending");
                video["confirmed_unavailable"] = json!(false);
                video["available"] = json!(true);
                video["failures"] = json!(0);
            }
        }
        Ok(
            json!({ "config": cfg, "preferences": prefs, "autostart": app.autolaunch().is_enabled().map_err(|e| anyhow!(e.to_string()))?, "connected": has_session(&state.root), "chrome_available": chrome_available(), "data_dir": state.root, "videos": videos, "total_bytes": total_bytes,
        "worker_running": runtime.child.is_some(), "worker_mode": runtime.mode, "pending_mode": runtime.pending.as_ref().map(|j| &j.mode), "stopping": runtime.stopping, "phase": runtime.phase, "login_ready": runtime.login_ready, "last_success": runtime.last_success, "last_error": runtime.last_error,
        "next_run_at": runtime.next_run_at, "quitting": runtime.quitting,
        "run_started_at": runtime.run_started_at,
        "last_run_seconds": runtime.run_durations.back().map(|ms| *ms as f64 / 1000.0),
        "avg_run_seconds": if runtime.run_durations.is_empty() { None } else { Some(runtime.run_durations.iter().map(|&ms| ms as f64).sum::<f64>() / runtime.run_durations.len() as f64 / 1000.0) },
        "paused": !archiver_engine::db::tray_state::polling_enabled(), "activity": runtime.activity, "uploads": read_json(&state.root.join("state/discord_uploads.json"))?, "health": read_json(&state.root.join("state/poll_health.json"))?, "creator_checks": read_json(&state.root.join("state/creator_checks.json"))?,
        // Stories come from their own store and stay out of video counts.
        "stories": crate::stories::rows(Path::new(&cfg.download_dir), &archiver_engine::story::model::load_stories()?),
        "story_checks": read_json(&state.root.join("state/story_checks.json"))? }),
        )
    })())
}

fn chrome_available() -> bool {
    [
        std::env::var_os("PROGRAMFILES"),
        std::env::var_os("PROGRAMFILES(X86)"),
        std::env::var_os("LOCALAPPDATA"),
    ]
    .into_iter()
    .flatten()
    .any(|root| {
        PathBuf::from(root)
            .join("Google/Chrome/Application/chrome.exe")
            .exists()
    })
}
#[tauri::command]
fn save_config(app: AppHandle, state: State<Desktop>, mut value: Value) -> GuiResult<()> {
    gui((|| {
        let _guard = state.write_lock.lock().unwrap();
        let old = config(&state.root)?;
        // Folder aliases are edited in config.yaml only; keep them when the UI omits them.
        if let Some(fields) = value.as_object_mut() {
            if !fields.contains_key("folder_aliases") {
                fields.insert(
                    "folder_aliases".into(),
                    serde_json::to_value(&old.folder_aliases)?,
                );
            }
        }
        let parsed = validate_config(serde_json::from_value(value)?)?;
        fs::create_dir_all(&parsed.download_dir).context("Cannot write to that download folder")?;
        if old.download_dir != parsed.download_dir {
            let runtime = state.runtime.lock().unwrap();
            if runtime.child.is_some() {
                bail!("Stop the archiver before changing its download folder");
            }
            let records = archiver_engine::db::video::read_snapshot()?;
            if records
                .values()
                .flatten()
                .filter(|v| matches!(v.download_status, DownloadStatus::Downloaded))
                .any(|v| {
                    !Path::new(&parsed.download_dir)
                        .join(parsed.video_folder(&v.username, v.is_fav))
                        .join(format!("{}.mp4", v.id))
                        .is_file()
                })
            {
                bail!("Move the complete saved archive to the new folder first, then update the folder while stopped");
            }
        }
        atomic_write_text(
            &state.root.join("config.yaml"),
            &serde_yaml::to_string(&parsed)?,
        )?;
        app.asset_protocol_scope()
            .allow_directory(&parsed.download_dir, true)?;
        Ok(())
    })())
}
#[tauri::command]
fn save_preferences(
    app: AppHandle,
    state: State<Desktop>,
    mut value: Preferences,
    autostart: bool,
) -> GuiResult<()> {
    gui((|| {
        let _guard = state.write_lock.lock().unwrap();
        // Start/stop owns this persisted flag; an older Settings form must not reset it.
        value.watcher_enabled = state.prefs.lock().unwrap().watcher_enabled;
        if value.setup_complete && !has_session(&state.root) {
            bail!("Save your TikTok session before finishing setup");
        }
        // Dev shares the installed app's startup entry name; never repoint it
        // at the development executable.
        if !cfg!(debug_assertions) {
            if autostart {
                app.autolaunch().enable()
            } else {
                app.autolaunch().disable()
            }
            .map_err(|e| anyhow!(e.to_string()))?;
        }
        let old_visible = state.prefs.lock().unwrap().visible_browser;
        atomic_write_text(
            &state.root.join("desktop.json"),
            &serde_json::to_string_pretty(&value)?,
        )?;
        *state.prefs.lock().unwrap() = value.clone();
        if old_visible != value.visible_browser {
            let mut runtime = state.runtime.lock().unwrap();
            if runtime.wanted_watch {
                request_stop(&state, &mut runtime)?;
            }
        }
        Ok(())
    })())
}
#[tauri::command]
fn engine_action(
    app: AppHandle,
    state: State<Desktop>,
    action: String,
    ids: Vec<String>,
) -> GuiResult<()> {
    gui((|| {
        let _guard = state.write_lock.lock().unwrap();
        let persist_watcher_state = matches!(
            action.as_str(),
            "start" | "resume" | "check" | "restart" | "stop" | "pause" | "acknowledge-error"
        );
        let mut runtime = state.runtime.lock().unwrap();
        match action.as_str() {
            "start" | "resume" => {
                if !has_session(&state.root) {
                    bail!("Connect your TikTok account first");
                }
                archiver_engine::db::tray_state::set_polling_enabled(true)?;
                runtime.wanted_watch = true;
                runtime.failures = 0;
                runtime.restart_at = None;
                fs::write(state.root.join("control/check-now"), "check")?;
            }
            "pause" => {
                archiver_engine::db::tray_state::set_polling_enabled(false)?;
                runtime.wanted_watch = false;
                interrupt_worker(&mut runtime)?;
                runtime.phase = "Paused".into();
            }
            "confirm-unavailable" => {
                if ids.is_empty() { bail!("Choose a failed video"); }
                let records: HashMap<String, Vec<Video>> =
                    archiver_engine::db::video::read_snapshot()?;
                if ids.iter().any(|id| !records.values().flatten().any(|video|
                    video.id.to_string() == *id && matches!(video.download_status, DownloadStatus::DownloadFailed(_)))) {
                    bail!("Only failed videos can be confirmed unavailable");
                }
                let mut confirmed = archiver_engine::db::video::confirmed_unavailable()?;
                confirmed.extend(ids);
                archiver_engine::db::video::save_unavailable_confirmations(&confirmed)?;
            }
            "retry-story" => {
                if ids.is_empty() {
                    bail!("Choose a Story to retry");
                }
                let creators = archiver_engine::story::model::update_stories(|store| {
                    crate::stories::reset_for_retry(store, &ids)
                })?;
                for creator in creators {
                    archiver_engine::story::check::clear_backoff(&creator)?;
                }
            }
            "stop" => {
                runtime.wanted_watch = false;
                runtime.pending = None;
                request_stop(&state, &mut runtime)?;
            }
            "check" => {
                if !has_session(&state.root) {
                    bail!("Connect your TikTok account first");
                }
                if runtime.stopping
                    || runtime.pending.is_some()
                    || (runtime.child.is_some()
                        && !matches!(runtime.mode.as_str(), "watch" | "dev"))
                {
                    bail!("Finish the current operation first");
                }
                archiver_engine::db::tray_state::set_polling_enabled(true)?;
                runtime.wanted_watch = true;
                runtime.failures = 0;
                fs::write(state.root.join("control/check-now"), "check")?;
            }
            "restart" | "acknowledge-error" => {
                if !has_session(&state.root) {
                    bail!("Connect TikTok first");
                }
                if runtime.quitting {
                    bail!("The app is exiting");
                }
                interrupt_worker(&mut runtime)?;
                if action == "acknowledge-error" {
                    archiver_engine::db::poll_health::acknowledge_failure()?;
                    runtime.last_error = None;
                }
                archiver_engine::db::tray_state::set_polling_enabled(true)?;
                runtime.wanted_watch = true;
                runtime.failures = 0;
                runtime.restart_at = None;
                let visible = state.prefs.lock().unwrap().visible_browser;
                start_child(&app, &mut runtime, Job {
                    mode: if visible { "dev" } else { "watch" }.into(),
                    ids: vec![],
                })?;
            }
            "login" => {
                queue_job(
                    &state,
                    &mut runtime,
                    Job {
                        mode: action,
                        ids: vec![],
                    },
                )?;
            }
            "finish-login" => {
                if runtime.mode != "login" || !runtime.login_ready {
                    bail!("Wait for the sign-in browser to open first");
                }
                let child = runtime
                    .child
                    .as_mut()
                    .ok_or_else(|| anyhow!("No sign-in is running"))?;
                let stdin = child
                    .stdin
                    .as_mut()
                    .ok_or_else(|| anyhow!("Sign-in input is unavailable"))?;
                stdin.write_all(b"\n")?;
                stdin.flush()?;
                runtime.login_ready = false;
                runtime.phase = "Validating and saving your TikTok session".into();
            }
            "cancel-login" => {
                if runtime.mode != "login" {
                    bail!("No sign-in is running");
                }
                request_stop(&state, &mut runtime)?;
                runtime.login_ready = false;
                runtime.phase = "Cancelling sign-in and closing its browser".into();
            }
            "retry" | "recheck-favorites" => {
                if ids.is_empty() || ids.iter().any(|id| id.parse::<i64>().is_err()) {
                    bail!("Enter one or more numeric video IDs");
                }
                if action == "retry" && !has_session(&state.root) {
                    bail!("Connect TikTok first");
                }
                let records: HashMap<String, Vec<Video>> =
                    archiver_engine::db::video::read_snapshot()?;
                if ids.iter().any(|id| {
                    !records.values().flatten().any(|video| {
                        video.id.to_string() == *id
                            && (action != "recheck-favorites" || video.is_fav)
                    })
                }) {
                    bail!("Choose videos already discovered by this archive");
                }
                queue_job(&state, &mut runtime, Job { mode: action, ids })?;
            }
            "download-video" => {
                let input = ids.first().map(String::as_str).unwrap_or_default();
                let (username, id) = parse_video_input(input)
                    .ok_or_else(|| anyhow!("Paste a TikTok video link or video ID"))?;
                let records: HashMap<String, Vec<Video>> =
                    archiver_engine::db::video::read_snapshot()?;
                let job = if records.values().flatten().any(|video| video.id == id) {
                    // Known videos take the existing targeted retry path.
                    Job { mode: "retry".into(), ids: vec![id.to_string()] }
                } else {
                    let username = username.ok_or_else(|| {
                        anyhow!("This video isn't in your archive yet. Paste its full TikTok link")
                    })?;
                    Job { mode: "download-link".into(), ids: vec![username, id.to_string()] }
                };
                queue_job(&state, &mut runtime, job)?;
            }
            "quit" => {
                interrupt_worker(&mut runtime)?;
                runtime.quitting = true;
                runtime.wanted_watch = false;
                runtime.pending = None;
            }
            _ => bail!("Unknown action"),
        }
        if persist_watcher_state {
            let mut prefs = state.prefs.lock().unwrap();
            prefs.watcher_enabled = runtime.wanted_watch;
            atomic_write_text(
                &state.root.join("desktop.json"),
                &serde_json::to_string_pretty(&*prefs)?,
            )?;
        }
        Ok(())
    })())
}

#[tauri::command]
fn sign_out(state: State<Desktop>) -> GuiResult<()> {
    gui((|| {
        let _guard = state.write_lock.lock().unwrap();
        let mut runtime = state.runtime.lock().unwrap();
        if runtime.child.is_some() || runtime.pending.is_some() {
            bail!(
                "Stop the archiver and wait for the current operation to finish before signing out"
            );
        }
        runtime.wanted_watch = false;
        let mut prefs = state.prefs.lock().unwrap();
        prefs.watcher_enabled = false;
        atomic_write_text(
            &state.root.join("desktop.json"),
            &serde_json::to_string_pretty(&*prefs)?,
        )?;
        atomic_write_text(
            &state.root.join("state/saved_cookies.json"),
            "{\"cookies\":[]}",
        )?;
        archiver_engine::browser::clear_tiktok_profile()?;
        runtime.phase = "Signed out · your saved videos are still here".into();
        Ok(())
    })())
}
#[tauri::command]
fn get_config_yaml(state: State<Desktop>) -> GuiResult<String> {
    gui(read_text(state.root.join("config.yaml")))
}
#[tauri::command]
fn get_notes(state: State<Desktop>) -> GuiResult<String> {
    let _guard = state.write_lock.lock().unwrap();
    gui(crate::notes::load(&state.root))
}
#[tauri::command]
fn save_notes(state: State<Desktop>, text: String) -> GuiResult<()> {
    let _guard = state.write_lock.lock().unwrap();
    gui(crate::notes::save(&state.root, &text))
}
#[tauri::command]
fn save_config_yaml(app: AppHandle, state: State<Desktop>, yaml: String) -> GuiResult<()> {
    let value: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
    let value = serde_json::to_value(value).map_err(|e| e.to_string())?;
    save_config(app, state, value)
}
#[tauri::command]
async fn open_tiktok_url(app: AppHandle, url: String) -> GuiResult<()> {
    let parsed = tauri::Url::parse(&url).map_err(|error| error.to_string())?;
    if parsed.scheme() != "https" || !matches!(parsed.host_str(), Some("www.tiktok.com" | "tiktok.com")) {
        return Err("Invalid TikTok source URL".into());
    }
    // Use the URL already displayed on the card, without loading archive JSON.
    // Shell browser launch must not block Tauri's UI thread.
    tauri::async_runtime::spawn_blocking(move || {
        app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn open_location(
    app: AppHandle,
    kind: String,
    id: Option<String>,
    source: Option<String>,
) -> GuiResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        open_location_blocking(app.clone(), state, kind, id, source)
    }).await.map_err(|error| error.to_string())?
}

fn open_location_blocking(
    app: AppHandle,
    state: State<Desktop>,
    kind: String,
    id: Option<String>,
    source: Option<String>,
) -> GuiResult<()> {
    gui((|| {
        let cfg = config(&state.root)?;
        let path = match kind.as_str() {
            "archive" => PathBuf::from(cfg.download_dir),
            "data" => state.root.clone(),
            "logs" => state.root.join("state"),
            "config" => state.root.join(storage::DATABASE),
            "video" | "reveal" | "tiktok" => {
                let map: HashMap<String, Vec<Video>> =
                    archiver_engine::db::video::read_snapshot()?;
                let video = map
                    .iter()
                    .filter(|(key, _)| source.as_ref().is_none_or(|s| s == *key))
                    .flat_map(|(_, list)| list)
                    .find(|v| Some(v.id.to_string()) == id)
                    .ok_or_else(|| anyhow!("Video not found"))?;
                if kind == "tiktok" {
                    if !video.url.starts_with("https://www.tiktok.com/")
                        && !video.url.starts_with("https://tiktok.com/")
                    {
                        bail!("Invalid TikTok source URL");
                    }
                    app.opener().open_url(&video.url, None::<&str>)?;
                    return Ok(());
                }
                let folder = cfg.video_folder(&video.username, video.is_fav);
                let path = PathBuf::from(&cfg.download_dir)
                    .join(folder)
                    .join(format!("{}.mp4", video.id));
                if kind == "reveal" {
                    app.opener().reveal_item_in_dir(path)?;
                    return Ok(());
                }
                if !path.is_file() {
                    bail!("This video is no longer available locally");
                }
                // Desktop playback opens the existing TMS library entry. The
                // built-in preview, archive files, and engine remain unchanged.
                let url = tms_video_url(Path::new(&cfg.download_dir), folder, video)?;
                app.opener().open_url(url.as_str(), None::<&str>)?;
                return Ok(());
            }
            _ => bail!("Unknown location"),
        };
        app.opener()
            .open_path(path.to_string_lossy(), None::<&str>)?;
        Ok(())
    })())
}

fn tms_video_url(download_dir: &Path, folder: &str, video: &Video) -> Result<tauri::Url> {
    let library = download_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| anyhow!("The archive folder needs a matching library in TMS"))?;
    let filename = format!("{}.mp4", video.id);
    let media_path = format!("{library}/{folder}/{filename}");
    let mut media = tauri::Url::parse("http://localhost:3000/media/")?;
    media
        .path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(library)
        .push(folder)
        .push(&filename);
    let mut url = tauri::Url::parse("http://localhost:3000/watch")?;
    url.query_pairs_mut()
        .append_pair("src", media.path())
        .append_pair("path", &media_path)
        .append_pair("name", &filename)
        .append_pair("folder", &format!("{library}/{folder}"))
        .append_pair("kind", "video")
        .append_pair("play", "1");
    Ok(url)
}

#[cfg(test)]
mod player_tests {
    use super::*;

    #[test]
    fn tms_links_target_the_exact_creator_and_favorites_library_entries() {
        let mut video = Video::new(
            "https://www.tiktok.com/@alice/video/123".into(),
            123,
            "alice".into(),
        );
        for (favorite, folder) in [(false, "alice"), (true, "favs"), (false, "shared")] {
            video.is_fav = favorite;
            let url = tms_video_url(Path::new("C:/MediaServer/Tiktok Archiver"), folder, &video)
                .unwrap();
            assert_eq!(url.origin().ascii_serialization(), "http://localhost:3000");
            assert_eq!(url.path(), "/watch");
            let params: HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(
                params["src"],
                format!("/media/Tiktok%20Archiver/{folder}/123.mp4")
            );
            assert_eq!(params["path"], format!("Tiktok Archiver/{folder}/123.mp4"));
            assert_eq!(params["play"], "1");
            assert_eq!(params["kind"], "video");
        }
    }
}

fn tail(path: &Path, limit: u64) -> Result<String> {
    if !path.exists() {
        return Ok(String::new());
    }
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(limit)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn cycle_duration_ms(line: &str) -> Option<u64> {
    if !line.contains("poll cycle succeeded:") && !line.contains("poll cycle finished with") {
        return None;
    }
    line.split_once("elapsed_ms=")?.1.split_whitespace().next()?.parse().ok()
}

fn recent_run_durations(root: &Path) -> VecDeque<u64> {
    // Reuse bounded support logs so Avg Run remains useful after restarting the desktop.
    let mut durations = VecDeque::new();
    // Oldest to newest across today's log and the two most recent daily files.
    let files = archiver_engine::db::logger::archiver_log_files(&root.join("state"));
    for path in files.iter().take(3).rev() {
        if let Ok(contents) = tail(path, 64 * 1024) {
            for duration in contents.lines().filter_map(cycle_duration_ms) {
                durations.push_back(duration);
                if durations.len() > 20 {
                    durations.pop_front();
                }
            }
        }
    }
    durations
}

fn last_successful_check(root: &Path) -> Option<String> {
    // Restore header status after a desktop restart from the bounded support
    // logs, so installing a build does not erase the last successful check.
    for path in archiver_engine::db::logger::archiver_log_files(&root.join("state")) {
        let Ok(contents) = tail(&path, 64 * 1024) else {
            continue;
        };
        for line in contents.lines().rev() {
            if !line.contains(" INFO poll cycle succeeded:") {
                continue;
            }
            let timestamp =
                chrono::NaiveDateTime::parse_from_str(line.get(..19)?, "%Y-%m-%d %H:%M:%S").ok()?;
            return timestamp
                .and_local_timezone(chrono::Local)
                .single()
                .map(|value| value.to_rfc3339());
        }
    }
    None
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[test]
    fn custom_schedules_save_and_stale_assignments_fall_back_to_normal() {
        let value = json!({
            "accounts": ["alice", "bob:false"], "download_dir": std::env::temp_dir(),
            "tracking_schedules": [{"id": "w", "name": " Weekly ", "interval_minutes": 10080}],
            "creator_schedules": {"alice": "w", "bob": "w", "gone": "w", "alice2": "deleted"}
        });
        let config = validate_config(serde_json::from_value(value).unwrap()).unwrap();
        let saved: Config = serde_yaml::from_str(&serde_yaml::to_string(&config).unwrap()).unwrap();
        assert_eq!(saved.tracking_schedules[0].name, "Weekly");
        assert_eq!(saved.creator_interval_minutes("alice"), Some(10080));
        assert_eq!(saved.creator_schedules.len(), 2);
    }

    #[test]
    fn normal_is_reserved() {
        let value = json!({
            "accounts": [], "download_dir": std::env::temp_dir(),
            "tracking_schedules": [{"id": "x", "name": "normal", "interval_minutes": 5}]
        });
        assert!(validate_config(serde_json::from_value(value).unwrap()).is_err());
    }
}
#[cfg(test)]
mod download_provider_tests {
    use super::*;

    #[test]
    fn ytdlp_can_be_the_only_provider_or_an_ordered_fallback() {
        for providers in [vec!["yt-dlp"], vec!["ttsave", "yt-dlp", "documentaves"]] {
            let value = json!({"accounts": [], "download_dir": std::env::temp_dir(), "download_providers": providers});
            let config = validate_config(serde_json::from_value(value).unwrap()).unwrap();
            let saved: Config = serde_yaml::from_str(&serde_yaml::to_string(&config).unwrap()).unwrap();
            assert_eq!(saved.download_providers, providers);
        }
    }

    #[test]
    fn still_requires_at_least_one_known_provider() {
        for providers in [vec![], vec!["unknown"]] {
            let value = json!({"accounts": [], "download_dir": std::env::temp_dir(), "download_providers": providers});
            assert!(validate_config(serde_json::from_value(value).unwrap()).is_err());
        }
    }
}
#[cfg(test)]
mod header_status_tests {
    use super::*;

    #[test]
    fn restores_success_from_current_or_rotated_log_without_using_failed_checks() {
        let root = std::env::temp_dir().join(format!(
            "tta-header-status-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let current = state.join("archiver.log");
        let previous = state.join("archiver.previous.log");
        fs::write(&current, "2026-10-04 22:31:00 INFO poll cycle succeeded: elapsed_ms=1000\n2026-10-04 22:36:00 INFO poll cycle finished with 1 error(s): elapsed_ms=1000\n").unwrap();
        assert!(last_successful_check(&root)
            .unwrap()
            .starts_with("2026-10-04T22:31:00"));
        fs::rename(&current, &previous).unwrap();
        fs::write(&current, "2026-10-04 22:36:00 ERROR temporary failure\n").unwrap();
        assert!(last_successful_check(&root)
            .unwrap()
            .starts_with("2026-10-04T22:31:00"));
        fs::remove_file(current).unwrap();
        fs::remove_file(previous).unwrap();
        fs::remove_dir(state).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
#[tauri::command]
fn read_logs(state: State<Desktop>, level: String) -> GuiResult<String> {
    gui((|| {
        let state_dir = state.root.join("state");
        match level.as_str() {
            // Yesterday's daily file plus today's, so the viewer is not empty
            // just after the midnight rotation.
            "info" | "errors" | "critical" => {
                let files = archiver_engine::db::logger::archiver_log_files(&state_dir);
                let mut contents = String::new();
                for path in files.iter().take(2).rev() {
                    contents.push_str(&tail(path, 256 * 1024).unwrap_or_default());
                }
                Ok(contents)
            }
            "diagnostic" => tail(&state_dir.join("diagnostic.log"), 64 * 1024),
            _ => bail!("Unknown log type"),
        }
    })())
}
#[tauri::command]
fn export_diagnostics(state: State<Desktop>, path: String) -> GuiResult<()> {
    gui((|| {
        let cfg = config(&state.root)?;
        let mut report = format!(
            "TikTok Archiver desktop 2.0.0\nExported: {}\n\n",
            chrono::Local::now().to_rfc3339()
        );
        let state_dir = state.root.join("state");
        let mut files = archiver_engine::db::logger::archiver_log_files(&state_dir);
        files.truncate(2);
        files.push(state_dir.join("diagnostic.log"));
        for path in files {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let mut contents = tail(&path, 256 * 1024)?;
            for upload in cfg.discord_uploads.values().flatten() {
                if !upload.webhook_url.is_empty() {
                    contents = contents.replace(&upload.webhook_url, "[webhook removed]");
                }
                if let Some(token) = upload
                    .webhook_url
                    .split("/webhooks/")
                    .nth(1)
                    .and_then(|s| s.split('/').nth(1))
                    .map(|s| s.split('?').next().unwrap_or(s))
                {
                    if !token.is_empty() {
                        contents = contents.replace(token, "[token removed]");
                    }
                }
            }
            report.push_str(&format!("\n--- {name} ---\n{contents}"));
        }
        fs::write(path, report)?;
        Ok(())
    })())
}

fn supervise(app: AppHandle) {
    // Existing download counters change only after completed downloads. Start
    // with their current values so opening the desktop never replays old alerts.
    let mut download_counts = archiver_engine::db::tray_state::snapshot().unread_by_username;
    let mut notification_check = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(500));
        let state = app.state::<Desktop>();
        if notification_check.elapsed() >= Duration::from_secs(2) {
            let current = archiver_engine::db::tray_state::snapshot().unread_by_username;
            let downloads: Vec<_> = current.iter().filter_map(|(username, count)| {
                let added = count.saturating_sub(*download_counts.get(username).unwrap_or(&0));
                (added > 0).then_some((username, added))
            }).collect();
            if state.prefs.lock().unwrap().download_notifications && !downloads.is_empty() {
                let body = downloads.iter().map(|(username, count)| {
                    let source = if username.as_str() == "fav" { "My Favorites".to_owned() } else { format!("@{username}") };
                    format!("{source}: {count} new video{}", if *count == 1 { "" } else { "s" })
                }).collect::<Vec<_>>().join("\n");
                if let Err(error) = app.notification().builder().title("Downloads complete").body(body).show() {
                    archiver_engine::db::logger::Log::error(format!("Download notification failed: {error}"));
                }
            }
            // Also advance the baseline while notifications are switched off.
            download_counts = current;
            notification_check = Instant::now();
        }
        let mut runtime = state.runtime.lock().unwrap();
        let finished = runtime
            .child
            .as_mut()
            .and_then(|child| match child.try_wait() {
                Ok(status) => status,
                Err(error) => {
                    eprintln!("Worker monitor: {error}");
                    None
                }
            });
        if let Some(status) = finished {
            let mode = runtime.mode.clone();
            let stopped = runtime.stopping;
            runtime.child = None;
            runtime.next_run_at = None;
            runtime.run_started_at = None;
            runtime.mode.clear();
            runtime.retry_ids.clear();
            runtime.stopping = false;
            runtime.login_ready = false;
            if status.success() {
                runtime.phase = if mode == "login" {
                    "TikTok session saved"
                } else {
                    "Operation complete"
                }
                .into();
            } else if !stopped {
                runtime.last_error = Some(format!("{} stopped unexpectedly.", mode));
                runtime.phase = "Needs attention".into();
                if matches!(mode.as_str(), "watch" | "dev") {
                    runtime.failures += 1;
                    runtime.restart_at = Some(
                        Instant::now() + Duration::from_secs(10 * u64::from(runtime.failures)),
                    );
                    if runtime.failures >= 3 {
                        runtime.wanted_watch = false;
                    }
                }
            }
            let _ = app.emit("archiver-refresh", ());
        }
        if runtime.child.is_none() {
            if runtime.quitting {
                drop(runtime);
                app.exit(0);
                return;
            }
            let job = runtime.pending.take().or_else(|| {
                if runtime.wanted_watch
                    && has_session(&state.root)
                    && runtime.restart_at.is_none_or(|time| Instant::now() >= time)
                {
                    let dev = state.prefs.lock().unwrap().visible_browser;
                    Some(Job {
                        mode: if dev { "dev" } else { "watch" }.into(),
                        ids: vec![],
                    })
                } else {
                    None
                }
            });
            if let Some(job) = job {
                if let Err(error) = start_child(&app, &mut runtime, job) {
                    runtime.last_error = Some(error.to_string());
                    runtime.phase = "Could not start the archiver".into();
                    runtime.wanted_watch = false;
                }
            }
        }
    }
}

// Desktop updates are deployed locally; no updater plugin or remote install commands.
pub fn run() {
    let builder = tauri::Builder::default();
    // Dev runs alongside the installed app (as in Time Tracker); with a shared
    // identifier the single-instance lock would hand dev launches to it.
    #[cfg(not(debug_assertions))]
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if args.iter().any(|arg| arg == "--browser-dev") {
                let _ = crate::browser_dev::start(app.clone(), &app.state::<Desktop>().root);
            }
            show_main(app);
        }));
    let builder = builder
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--background"])))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let installed = app.path().app_local_data_dir()?;
            let root = if cfg!(debug_assertions) { installed.join("development") } else { installed.clone() };
            // Like Time Tracker's app.db -> apptest.db, each dev launch starts from
            // a fresh copy of the installed app's settings and state. The copied
            // config keeps the real videos folder, so the library is the real one.
            if cfg!(debug_assertions) {
                if let Err(error) = clone_installed_data(&installed, &root) {
                    eprintln!("Could not copy installed data into development: {error:#}");
                }
            }
            fs::create_dir_all(root.join("state"))?; fs::create_dir_all(root.join("control"))?;
            // Only this desktop process and its children see the path overrides.
            std::env::set_var("TTA_DATA_DIR", &root);
            // Fail startup visibly on a failed migration. Never run against an
            // empty fallback store or write back to preserved legacy files.
            if let Err(error) = storage::initialize(&root) {
                fs::create_dir_all(root.join("diagnostics"))?;
                fs::write(root.join("diagnostics/sqlite-startup-error.log"), format!("{} SQLite startup failed: {error:#}\nLegacy stores were not modified.\n", chrono::Utc::now()))?;
                return Err(error.context("SQLite migration failed; legacy files are unchanged").into());
            }
            // The monitor relaunches its executable after a non-zero exit, which
            // would restart a stopped dev build. Dev crashes print to the terminal.
            #[cfg(windows)]
            if !cfg!(debug_assertions) {
                if let Err(error) = crate::monitor::start(&root) {
                    archiver_engine::db::logger::Log::error(format!("Diagnostics monitor unavailable: {error:#}"));
                }
            }
            let path = root.join("config.yaml");
            if !data_exists(&path)? {
                let downloads = if cfg!(debug_assertions) { root.join("downloads") } else { app.path().video_dir()?.join("TikTok Archiver") };
                let cfg = json!({ "accounts": [], "download_dir": downloads, "download_fav": false, "poll_accounts": true, "download_providers": ["ttsave", "documentaves"], "discord_uploads": {}, "discord_max_upload_bytes": 10000000 });
                atomic_write_text(&path, &serde_yaml::to_string(&cfg)?)?;
            }
            let prefs: Preferences = if data_exists(root.join("desktop.json"))? { serde_json::from_str(&read_text(root.join("desktop.json"))?)? } else { Preferences::default() };
            let mut runtime = Runtime::default(); runtime.last_success = last_successful_check(&root); runtime.run_durations = recent_run_durations(&root); runtime.wanted_watch = prefs.setup_complete && prefs.watcher_enabled && has_session(&root);
            // Dev shares the real videos folder and Discord webhooks with the
            // installed app, so it only runs when started from the UI.
            if cfg!(debug_assertions) { runtime.wanted_watch = false; }
            app.asset_protocol_scope().allow_directory(config(&root)?.download_dir, true)?;
            let show = !std::env::args().any(|s| s == "--background") || !prefs.setup_complete;
            app.manage(Desktop { root, prefs: Mutex::new(prefs), runtime: Mutex::new(runtime), write_lock: Mutex::new(()), library: Mutex::new(None), durations: Mutex::new(HashMap::new()), resolution_scan: Mutex::new(ResolutionScan { last_scan: None, cursor: 0 }) });
            // Installed desktops serve their embedded UI on loopback. Tailscale
            // Serve forwards remote HTTPS here without changing native startup.
            if !cfg!(debug_assertions) {
                if let Err(error) = crate::web::start(app.handle().clone()) {
                    archiver_engine::db::logger::Log::error(format!("Browser interface unavailable: {error:#}"));
                }
            }
            if std::env::args().any(|arg| arg == "--browser-dev") {
                crate::browser_dev::start(app.handle().clone(), &app.state::<Desktop>().root)?;
            }
            let open = MenuItem::with_id(app, "open", "Open TikTok Archiver", true, None::<&str>)?;
            let check = MenuItem::with_id(app, "check", "Check now", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause", "Pause", true, None::<&str>)?;
            let resume = MenuItem::with_id(app, "resume", "Resume", true, None::<&str>)?;
            let restart = MenuItem::with_id(app, "restart", "Restart", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Exit app", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &check, &pause, &resume, &restart, &quit])?;
            TrayIconBuilder::with_id("archiver").icon(app.default_window_icon().unwrap().clone()).tooltip("TikTok Archiver").menu(&menu).show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    if event.id.as_ref() == "open" { show_main(app); return; }
                    if event.id.as_ref() == "quit" { let _ = app.emit("archiver-request-quit", ()); return; }
                    if let Err(error) = engine_action(app.clone(), app.state::<Desktop>(), event.id.as_ref().to_string(), vec![]) { show_main(app); let _ = app.emit("archiver-error", error); }
                })
                .on_tray_icon_event(|tray, event| if matches!(event, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) { show_main(tray.app_handle()); })
                .build(app)?;
            if show { show_main(app.handle()); }
            let handle = app.handle().clone(); thread::spawn(move || supervise(handle));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close(); let state = window.state::<Desktop>();
                if state.prefs.lock().unwrap().close_to_tray { let _ = window.hide(); }
                else { let _ = window.app_handle().emit("archiver-request-quit", ()); }
            }
        })
        .invoke_handler(tauri::generate_handler![snapshot, save_config, save_preferences, engine_action, sign_out, get_config_yaml, save_config_yaml, open_location, open_tiktok_url, read_logs, export_diagnostics, get_notes, save_notes]);
    builder
        .run(tauri::generate_context!())
        .expect("Could not launch TikTok Archiver");
}

#[cfg(test)]
mod video_input_tests {
    use super::*;

    #[test]
    fn parses_links_and_bare_ids() {
        assert_eq!(parse_video_input(" 7000000000000000009 "), Some((None, 7000000000000000009)));
        assert_eq!(
            parse_video_input("https://www.tiktok.com/@Some.User/video/7000000000000000009?is_from_webapp=1"),
            Some((Some("some.user".into()), 7000000000000000009))
        );
        assert_eq!(parse_video_input("https://www.tiktok.com/@user/photo/123"), None);
        assert_eq!(parse_video_input("https://vm.tiktok.com/ZMabc/"), None);
        assert_eq!(parse_video_input(""), None);
    }
}
