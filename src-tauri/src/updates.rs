//! Signed desktop updates, isolated from the legacy PM2 executable and data.
use serde::Serialize;
use std::{sync::Mutex, time::Duration};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Clone, Default, Serialize)]
pub struct Status {
    phase: String,
    version: Option<String>,
    notes: Option<String>,
    downloaded: u64,
    total: Option<u64>,
    error: Option<String>,
}
#[derive(Default)]
struct Inner {
    status: Status,
    update: Option<Update>,
    busy: bool,
}
#[derive(Default)]
pub struct Updates(Mutex<Inner>);

#[tauri::command]
pub fn update_status(app: AppHandle) -> Status {
    app.state::<Updates>().0.lock().unwrap().status.clone()
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<Status, String> {
    {
        let state = app.state::<Updates>();
        let mut inner = state.0.lock().unwrap();
        if inner.busy {
            return Ok(inner.status.clone());
        }
        inner.busy = true;
        inner.status.phase = "checking".into();
        inner.status.error = None;
    }
    let result = async {
        app.updater_builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?
            .check()
            .await
            .map_err(|e| e.to_string())
    }
    .await;
    let state = app.state::<Updates>();
    let mut inner = state.0.lock().unwrap();
    inner.busy = false;
    match result {
        Ok(update) => {
            inner.status = Status {
                phase: if update.is_some() {
                    "available"
                } else {
                    "current"
                }
                .into(),
                version: update.as_ref().map(|u| u.version.clone()),
                notes: update.as_ref().and_then(|u| u.body.clone()),
                ..Default::default()
            };
            inner.update = update;
        }
        Err(error) => {
            inner.status.phase = "error".into();
            inner.status.error = Some(format!(
                "Could not check for updates. Check your connection or try again later. {error}"
            ));
        }
    }
    Ok(inner.status.clone())
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    // The installer replaces the installed app, not this dev build.
    if cfg!(debug_assertions) {
        return Err("Updates install from the installed app, not from npm start".into());
    }
    let update = {
        let state = app.state::<Updates>();
        let mut inner = state.0.lock().unwrap();
        if inner.busy {
            return Err("An update operation is already running".into());
        }
        let update = inner.update.clone().ok_or("Check for an update first")?;
        inner.busy = true;
        inner.status.phase = "downloading".into();
        inner.status.downloaded = 0;
        inner.status.total = None;
        inner.status.error = None;
        update
    };
    let result = async {
        // Tauri verifies the signature during download before any worker is stopped.
        let bytes = update
            .download(
                |chunk, total| {
                    let state = app.state::<Updates>();
                    let mut inner = state.0.lock().unwrap();
                    inner.status.downloaded += chunk as u64;
                    inner.status.total = total;
                },
                || {},
            )
            .await
            .map_err(|e| e.to_string())?;
        app.state::<Updates>().0.lock().unwrap().status.phase = "waiting".into();
        let handle = app.clone();
        tauri::async_runtime::spawn_blocking(move || crate::desktop::prepare_update(&handle))
            .await
            .map_err(|e| e.to_string())??;
        app.state::<Updates>().0.lock().unwrap().status.phase = "installing".into();
        update.install(bytes).map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    }
    .await;
    if let Err(error) = &result {
        crate::desktop::cancel_update(&app);
        let state = app.state::<Updates>();
        let mut inner = state.0.lock().unwrap();
        inner.busy = false;
        inner.status.phase = "error".into();
        inner.status.error = Some(format!(
            "Update was not installed. You can try again. {error}"
        ));
    } else {
        app.restart();
    }
    result
}
