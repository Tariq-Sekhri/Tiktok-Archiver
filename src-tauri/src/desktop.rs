//! Tauri shell and GUI commands. Original engine work stays in a child process.
use anyhow::{anyhow, bail, Context, Result};
use archiver_engine::db::{
    atomic_write_text,
    config::Config,
    video::{DownloadStatus, Video},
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
    time::{Duration, Instant},
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State,
};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_opener::OpenerExt;

type GuiResult<T> = std::result::Result<T, String>;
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
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            setup_complete: false,
            watcher_enabled: false,
            close_to_tray: true,
            visible_browser: false,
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
    updating: bool,
    phase: String,
    login_ready: bool,
    last_success: Option<String>,
    last_error: Option<String>,
    failures: u32,
    restart_at: Option<Instant>,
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
            updating: false,
            phase: "Ready when you are".into(),
            login_ready: false,
            last_success: None,
            last_error: None,
            failures: 0,
            restart_at: None,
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
}
struct LibraryCache {
    stamp: String,
    built: Instant,
    videos: Vec<Value>,
    bytes: u64,
}

fn read_json(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    Ok(serde_json::from_reader(fs::File::open(path)?)?)
}
fn config(root: &Path) -> Result<Config> {
    Ok(serde_yaml::from_reader(fs::File::open(
        root.join("config.yaml"),
    )?)?)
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
    let root = Path::new(&value.download_dir);
    if !root.is_absolute() {
        bail!("Choose an absolute download folder using Browse");
    }
    if value.download_providers.is_empty()
        || value
            .download_providers
            .iter()
            .any(|p| !matches!(p.as_str(), "ttsave" | "documentaves" | "ssstik"))
    {
        bail!("Select TTSave and/or Documentaves as download providers");
    }
    for (source, upload) in &value.discord_uploads {
        if source != "favorite" {
            normalize_creator(source)?;
        }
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
    if value.discord_max_upload_bytes == 0 {
        bail!("Discord file size must be greater than zero");
    }
    Ok(value)
}
fn log_line(app: &AppHandle, line: String) {
    let state = app.state::<Desktop>();
    let mut runtime = state.runtime.lock().unwrap();
    if line.contains("poll cycle starting") {
        runtime.phase = "Checking for new videos".into();
    }
    if line.contains("poll cycle succeeded:") {
        runtime.phase = "Up to date · next check in about 5 minutes".into();
        runtime.last_success = Some(chrono::Local::now().to_rfc3339());
        runtime.failures = 0;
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
    for stream in streams {
        let handle = app.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream)
                .lines()
                .map_while(std::result::Result::ok)
            {
                log_line(&handle, line);
            }
        });
    }
    runtime.phase = match job.mode.as_str() {
        "login" => "Opening TikTok sign-in in Chrome",
        "retry" => "Retrying selected videos",
        "recheck-favorites" => "Resetting selected Favorites records",
        _ => "Starting the archiver",
    }
    .into();
    runtime.mode = job.mode;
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
fn queue_job(state: &Desktop, runtime: &mut Runtime, job: Job) -> Result<()> {
    if runtime.pending.is_some() {
        bail!("An operation is already queued. Wait for it to finish");
    }
    if runtime.child.is_some() && !matches!(runtime.mode.as_str(), "watch" | "dev") {
        bail!("Finish the current operation first");
    }
    runtime.pending = Some(job);
    request_stop(state, runtime)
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
        let prefs = state.prefs.lock().unwrap().clone();
        let metadata = fs::metadata(state.root.join("state/seen_videos.json")).ok();
        let stamp = format!(
            "{:?}:{}",
            metadata.map(|m| (m.modified().ok(), m.len())),
            cfg.download_dir
        );
        let mut cache = state.library.lock().unwrap();
        if cache
            .as_ref()
            .is_none_or(|c| c.stamp != stamp || c.built.elapsed() > Duration::from_secs(30))
        {
            let history = read_json(&state.root.join("state/seen_videos.json"))?;
            let mut videos = Vec::new();
            let map: HashMap<String, Vec<Video>> = serde_json::from_value(history)?;
            let mut total_bytes = 0u64;
            for (source, records) in map {
                for video in records {
                    let path = Path::new(&cfg.download_dir)
                        .join(if video.is_fav {
                            "favs"
                        } else {
                            &video.username
                        })
                        .join(format!("{}.mp4", video.id));
                    let metadata = fs::metadata(&path).ok();
                    let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
                    total_bytes += size;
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
                    videos.push(json!({ "id": video.id.to_string(), "creator": video.username, "source": source, "favorite": video.is_fav, "url": video.url, "status": status, "resolution": video.resolution, "downloaded_at": video.download_date.map(|d| d.to_string()), "path": path, "bytes": size, "available": video.source_available }));
                }
            }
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
        let videos = &cached.videos;
        let total_bytes = cached.bytes;
        let runtime = state.runtime.lock().unwrap();
        Ok(
            json!({ "config": cfg, "preferences": prefs, "autostart": app.autolaunch().is_enabled().map_err(|e| anyhow!(e.to_string()))?, "connected": has_session(&state.root), "chrome_available": chrome_available(), "data_dir": state.root, "videos": videos, "total_bytes": total_bytes,
        "worker_running": runtime.child.is_some(), "worker_mode": runtime.mode, "pending_mode": runtime.pending.as_ref().map(|j| &j.mode), "stopping": runtime.stopping, "phase": runtime.phase, "login_ready": runtime.login_ready, "last_success": runtime.last_success, "last_error": runtime.last_error,
        "paused": !archiver_engine::db::tray_state::polling_enabled(), "activity": runtime.activity, "uploads": read_json(&state.root.join("state/discord_uploads.json"))?, "health": read_json(&state.root.join("state/poll_health.json"))? }),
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
fn save_config(app: AppHandle, state: State<Desktop>, value: Value) -> GuiResult<()> {
    gui((|| {
        let _guard = state.write_lock.lock().unwrap();
        let parsed = validate_config(serde_json::from_value(value)?)?;
        fs::create_dir_all(&parsed.download_dir).context("Cannot write to that download folder")?;
        let old = config(&state.root)?;
        if old.download_dir != parsed.download_dir {
            let runtime = state.runtime.lock().unwrap();
            if runtime.child.is_some() {
                bail!("Stop the archiver before changing its download folder");
            }
            let history = read_json(&state.root.join("state/seen_videos.json"))?;
            let records: HashMap<String, Vec<Video>> = serde_json::from_value(history)?;
            if records
                .values()
                .flatten()
                .filter(|v| matches!(v.download_status, DownloadStatus::Downloaded))
                .any(|v| {
                    !Path::new(&parsed.download_dir)
                        .join(if v.is_fav { "favs" } else { &v.username })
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
        if autostart {
            app.autolaunch().enable()
        } else {
            app.autolaunch().disable()
        }
        .map_err(|e| anyhow!(e.to_string()))?;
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
            "start" | "resume" | "check" | "restart" | "stop"
        );
        let mut runtime = state.runtime.lock().unwrap();
        if runtime.updating {
            bail!("An update is installing. Please wait.");
        }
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
                runtime.phase = "Paused · current check can finish".into();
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
            "restart" => {
                if !has_session(&state.root) {
                    bail!("Connect TikTok first");
                }
                runtime.wanted_watch = true;
                runtime.failures = 0;
                request_stop(&state, &mut runtime)?;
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
                    serde_json::from_value(read_json(&state.root.join("state/seen_videos.json"))?)?;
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
            "quit" => {
                runtime.quitting = true;
                runtime.wanted_watch = false;
                runtime.pending = None;
                request_stop(&state, &mut runtime)?;
                show_main(&app);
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
    gui(fs::read_to_string(state.root.join("config.yaml")).map_err(anyhow::Error::from))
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
fn open_location(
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
            "config" => state.root.join("config.yaml"),
            "video" | "reveal" | "tiktok" => {
                let map: HashMap<String, Vec<Video>> =
                    serde_json::from_value(read_json(&state.root.join("state/seen_videos.json"))?)?;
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
                let path = PathBuf::from(&cfg.download_dir)
                    .join(if video.is_fav {
                        "favs"
                    } else {
                        &video.username
                    })
                    .join(format!("{}.mp4", video.id));
                if kind == "reveal" {
                    app.opener().reveal_item_in_dir(path)?;
                    return Ok(());
                }
                path
            }
            _ => bail!("Unknown location"),
        };
        app.opener()
            .open_path(path.to_string_lossy(), None::<&str>)?;
        Ok(())
    })())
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
#[tauri::command]
fn read_logs(state: State<Desktop>, level: String) -> GuiResult<String> {
    gui((|| {
        let file = match level.as_str() {
            "info" => "info.log",
            "errors" => "error.log",
            "critical" => "criticalfail.log",
            "diagnostic" => "diagnostic.log",
            _ => bail!("Unknown log type"),
        };
        tail(&state.root.join("state").join(file), 200_000)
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
        for name in [
            "info.log",
            "error.log",
            "criticalfail.log",
            "diagnostic.log",
        ] {
            let mut contents = tail(&state.root.join("state").join(name), 100_000)?;
            for upload in cfg.discord_uploads.values() {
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
    loop {
        thread::sleep(Duration::from_millis(500));
        let state = app.state::<Desktop>();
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
            runtime.mode.clear();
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
                runtime.last_error = Some(format!(
                    "{} stopped unexpectedly. Check Activity for details.",
                    mode
                ));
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
        if runtime.updating {
            continue;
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
                    runtime.phase = "Could not start · see Activity".into();
                    runtime.wanted_watch = false;
                }
            }
        }
    }
}

// Hold the worker at a safe boundary before Tauri replaces the desktop executable.
// Persisted watcher preferences are untouched, so the next launch resumes normally.
pub(crate) fn prepare_update(app: &AppHandle) -> GuiResult<()> {
    let state = app.state::<Desktop>();
    {
        let mut runtime = state.runtime.lock().unwrap();
        if runtime.quitting || runtime.pending.is_some() {
            return Err("Wait for the queued operation to finish before updating".into());
        }
        runtime.updating = true;
        if let Err(error) = request_stop(&state, &mut runtime) {
            runtime.updating = false;
            return Err(error.to_string());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if state.runtime.lock().unwrap().child.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            cancel_update(app);
            return Err(
                "The current operation is still running. Try updating when it finishes.".into(),
            );
        }
        thread::sleep(Duration::from_millis(250));
    }
}
pub(crate) fn cancel_update(app: &AppHandle) {
    app.state::<Desktop>().runtime.lock().unwrap().updating = false;
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_main(app)))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--background"])))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(crate::updates::Updates::default())
        .setup(|app| {
            let root = if cfg!(debug_assertions) { app.path().app_local_data_dir()?.join("development") } else { app.path().app_local_data_dir()? };
            fs::create_dir_all(root.join("state"))?; fs::create_dir_all(root.join("control"))?;
            // Only this desktop process and its children see the path overrides.
            std::env::set_var("TTA_DATA_DIR", &root);
            let path = root.join("config.yaml");
            if !path.exists() {
                let downloads = if cfg!(debug_assertions) { root.join("downloads") } else { app.path().video_dir()?.join("TikTok Archiver") };
                let cfg = json!({ "accounts": [], "download_dir": downloads, "download_fav": false, "poll_accounts": true, "download_providers": ["ttsave", "documentaves"], "discord_uploads": {}, "discord_max_upload_bytes": 10000000 });
                atomic_write_text(&path, &serde_yaml::to_string(&cfg)?)?;
            }
            let prefs: Preferences = if root.join("desktop.json").exists() { serde_json::from_reader(fs::File::open(root.join("desktop.json"))?)? } else { Preferences::default() };
            let mut runtime = Runtime::default(); runtime.wanted_watch = prefs.setup_complete && prefs.watcher_enabled && has_session(&root);
            app.asset_protocol_scope().allow_directory(config(&root)?.download_dir, true)?;
            let show = !std::env::args().any(|s| s == "--background") || !prefs.setup_complete;
            app.manage(Desktop { root, prefs: Mutex::new(prefs), runtime: Mutex::new(runtime), write_lock: Mutex::new(()), library: Mutex::new(None) });
            let open = MenuItem::with_id(app, "open", "Open TikTok Archiver", true, None::<&str>)?;
            let check = MenuItem::with_id(app, "check", "Check now", true, None::<&str>)?;
            let pause = MenuItem::with_id(app, "pause", "Pause", true, None::<&str>)?;
            let resume = MenuItem::with_id(app, "resume", "Resume", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit after current check", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &check, &pause, &resume, &quit])?;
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
        .invoke_handler(tauri::generate_handler![snapshot, save_config, save_preferences, engine_action, sign_out, get_config_yaml, save_config_yaml, open_location, read_logs, export_diagnostics, get_notes, save_notes, crate::updates::update_status, crate::updates::check_update, crate::updates::install_update]);
    builder
        .run(tauri::generate_context!())
        .expect("Could not launch TikTok Archiver");
}
