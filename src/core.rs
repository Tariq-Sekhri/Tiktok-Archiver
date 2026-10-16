use crate::browser::{launch_browser_with_cookies, navigate_to_profile_via_search};
use crate::db::config::load_tracked_accounts;
use crate::db::logger::LogLevel::Console;
use crate::discover::{fetch_new_fav, fetch_new_videos};
use crate::{
    browser::is_headless,
    db::{
        config::{load_config, Config},
        logger::{Log, LogLevel},
        poll_health::{
            handle_poll_cycle_errors, is_browser_failure, is_tiktok_slow_down_error, maybe_critical_fail_on_poll_error,
        },
        tray_state::polling_enabled,
        video::{load_all, save_all, Video},
    },
    download::{download_pending_for_source, download_selected, pending_profile_sources, record_pending_profile_failure},
};
use anyhow::Result;
use rand::seq::SliceRandom;
use std::{
    io::{self, IsTerminal, Write},
    time::{Duration, Instant},
};
use tokio::time::sleep;

async fn log_exit_country() {
    match reqwest::get("https://ipapi.co/json/").await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                let ip = body.get("ip").and_then(|v| v.as_str()).unwrap_or("?");
                let country = body
                    .get("country_code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let city = body.get("city").and_then(|v| v.as_str()).unwrap_or("?");
                Log::info(format!("exit IP: {ip} ({country}, {city})"));
            }
        }
        Ok(resp) => Log::dev(format!("exit IP check failed: http {}", resp.status())),
        Err(e) => Log::dev(format!("exit IP check failed: {e:#}")),
    }
}

fn is_browser_restart_error(detail: &str) -> bool {
    detail.contains("TikTok logged-out onboarding detected")
}

pub async fn timeout(wait_secs: u16, level: LogLevel) {
    // Desktop-only control: wake a scheduled check or finish a graceful stop.
    // The browser/discovery/download paths and the legacy wait remain unchanged.
    if let Some(root) = std::env::var_os("TTA_DESKTOP_CONTROL") {
        let root = std::path::PathBuf::from(root);
        for _ in 0..u32::from(wait_secs) * 2 {
            if root.join("stop").exists() {
                return;
            }
            if root.join("check-now").exists() {
                let _ = std::fs::remove_file(root.join("check-now"));
                return;
            }
            sleep(Duration::from_millis(500)).await;
        }
        return;
    }
    if !io::stdout().is_terminal() || level == LogLevel::Dev {
        sleep(Duration::from_secs(wait_secs as u64)).await;
        return;
    }

    for remaining in (1..=wait_secs).rev() {
        print!("\rwaiting {}s  ", remaining);
        let _ = io::stdout().flush();
        sleep(Duration::from_secs(1)).await;
    }
    print!("\rdone.        \n");
}

async fn main_loop(usernames: Vec<String>, config: Config) -> Result<(), Vec<String>> {
    // Desktop downloads drain independently; legacy polls keep their original queue.
    let independent_downloads = std::env::var_os("TTA_DESKTOP_CONTROL").is_some();
    let loop_start = Instant::now();
    let user_count = usernames.len();
    let mut errors = Vec::new();
    if config.poll_accounts {
        Log::console(format!("Checking {} account(s)", user_count));
    }
    Log::dev(format!(
        "[main_loop] start: {} account(s), download_fav={}, poll_accounts={}",
        user_count, config.download_fav, config.poll_accounts
    ));

    let t0 = Instant::now();
    Log::dev("[main_loop] loading video database".to_string());
    let mut seen = match load_all() {
        Ok(seen) => seen,
        Err(e) => return Err(vec![format!("failed to load video database: {:#}", e)]),
    };
    let tracked: usize = seen.values().map(|v| v.len()).sum();
    Log::dev(format!(
        "[main_loop] database loaded: {} users, {} videos ({}ms)",
        seen.len(),
        tracked,
        t0.elapsed().as_millis()
    ));

    let needs_browser = config.download_fav || config.poll_accounts;
    let headless = is_headless();
    Log::info(format!(
        "poll work starting: accounts={user_count} download_fav={} poll_accounts={} headless={headless}",
        config.download_fav, config.poll_accounts
    ));

    if needs_browser {
        let t0 = Instant::now();
        Log::dev(format!(
            "[main_loop] launching browser (headless={headless})"
        ));
        let session = match launch_browser_with_cookies("https://www.tiktok.com", headless) {
            Ok(session) => session,
            Err(e) => return Err(vec![format!("browser launch failed: {:#}", e)]),
        };
        Log::dev(format!(
            "[main_loop] browser ready ({}ms)",
            t0.elapsed().as_millis()
        ));

        if config.download_fav {
            let t0 = Instant::now();
            Log::console("Favorites".to_string());
            Log::dev("[main_loop] favorites fetch starting (first work item)".to_string());
            let favorites_ready = if let Err(e) = fetch_new_fav(&session, &mut seen) {
                let detail = format!("favorites fetch failed: {:#}", e);
                Log::error(detail.clone());
                Log::console(format!("Favorites — failed: {e:#}"));
                errors.push(detail.clone());
                if is_browser_failure(&detail) { return Err(errors); }
                if is_browser_restart_error(&detail) {
                    Log::console(
                        "TikTok login screen detected; restarting browser session".to_string(),
                    );
                    return Err(errors);
                }
                if is_tiktok_slow_down_error(&detail) {
                    Log::info(
                        "TikTok slow-down (HTTP response failure): ending poll immediately"
                            .to_string(),
                    );
                    Log::console("Poll stopped — TikTok rate limit signal".to_string());
                    return Err(errors);
                }
                false
            } else {
                true
            };
            Log::dev(format!(
                "[main_loop] favorites fetch finished ({}ms)",
                t0.elapsed().as_millis()
            ));
            if favorites_ready && !independent_downloads {
                Log::console("Downloading Favorites".to_string());
                if let Err(e) = download_pending_for_source(&mut seen, "favorite") {
                    let detail = format!("favorites browser download failed: {e:#}");
                    Log::error(detail.clone());
                    errors.push(detail.clone());
                    // Desktop infrastructure failures must reach recovery and
                    // critical escalation now, before other scans/HD upgrades.
                    if is_browser_failure(&detail) { return Err(errors); }
                }
            }
        } else {
            Log::dev("[main_loop] favorites fetch skipped (download_fav=false)".to_string());
        }

        if config.poll_accounts {
            for (index, username) in usernames.iter().enumerate() {
                let user_start = Instant::now();
                Log::console(format!("@{username}"));
                Log::dev(format!(
                    "[main_loop] user {}/{}: @{} — fetch starting",
                    index + 1,
                    user_count,
                    username
                ));
                let profile_ready = if let Err(e) =
                    fetch_new_videos(username, &session, &mut seen).await
                {
                    let detail = format!("@{username} fetch failed: {:#}", e);
                    Log::error(detail.clone());
                    Log::console(format!("@{username} — failed: {e:#}"));
                    errors.push(detail.clone());
                    if is_browser_failure(&detail) { return Err(errors); }
                    if is_browser_restart_error(&detail) {
                        Log::console(
                            "TikTok login screen detected; restarting browser session".to_string(),
                        );
                        return Err(errors);
                    }
                    if is_tiktok_slow_down_error(&detail) {
                        Log::info(format!(
                            "TikTok slow-down (HTTP response failure) at @{username}: ending poll immediately"
                        ));
                        Log::console(format!(
                            "@{username} — TikTok rate limit signal, stopping poll"
                        ));
                        return Err(errors);
                    }
                    // Independent desktop downloads do not depend on profile
                    // discovery succeeding; only actual download attempts count.
                    if !independent_downloads {
                        if let Err(save_error) = record_pending_profile_failure(&mut seen, username, &e) {
                            errors.push(format!("@{username} pending failures not saved: {save_error:#}"));
                        }
                    }
                    false
                } else {
                    true
                };
                Log::dev(format!(
                    "[main_loop] user {}/{}: @{} — fetch finished ({}ms)",
                    index + 1,
                    user_count,
                    username,
                    user_start.elapsed().as_millis()
                ));
                // Desktop Story archiving (opt-in per creator) reuses this
                // profile visit and signed-in session after regular discovery
                // succeeded. Creator-level Story failures are recorded in
                // story_checks.json and never fail the profile check; only
                // session- or browser-wide problems stop the cycle here.
                if profile_ready && config.stories_enabled_for(username) {
                    match crate::story::check::check_creator(&session, username, &config) {
                        Ok(Some(report)) => Log::console(format!(
                            "@{username} Stories — {:?}{}",
                            report.outcome,
                            report.message.map(|m| format!(": {m}")).unwrap_or_default()
                        )),
                        Ok(None) => {}
                        Err(e) => {
                            let detail = format!("@{username} Story check stopped: {e:#}");
                            Log::error(detail.clone());
                            errors.push(detail.clone());
                            if is_browser_failure(&detail)
                                || is_browser_restart_error(&detail)
                                || is_tiktok_slow_down_error(&detail)
                            {
                                return Err(errors);
                            }
                        }
                    }
                }
                // Desktop custom schedules measure from the last successful
                // check; failed checks are retried next run as before.
                if profile_ready && std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
                    if let Err(e) = crate::db::creator_checks::record_check(username) {
                        Log::error(format!("@{username} check time not saved: {e:#}"));
                    }
                }
                if profile_ready && !independent_downloads {
                    Log::console(format!("Downloading @{username}"));
                    if let Err(e) = download_pending_for_source(&mut seen, username) {
                        let detail = format!("@{username} browser download failed: {e:#}");
                        Log::error(detail.clone());
                        errors.push(detail.clone());
                        if is_browser_failure(&detail) { return Err(errors); }
                    }
                }
                Log::dev(format!(
                    "[main_loop] user {}/{}: @{} — waiting 20s before next",
                    index + 1,
                    user_count,
                    username
                ));
                timeout(20, Console).await;
            }

            // A video deliberately marked pending must not be skipped merely
            // because its creator is no longer in the regular polling list.
            // Visit each remaining creator once, download its whole pending
            // queue, then move on.  Multiple pending videos for a creator keep
            // using the same profile after each overlay is closed.
            for username in pending_profile_sources(&seen).into_iter().filter(|_| !independent_downloads) {
                if usernames.iter().any(|tracked| tracked == &username) {
                    continue;
                }
                Log::console(format!("Retrying pending videos from @{username}"));
                Log::dev(format!(
                    "[pending-download] @{username}: opening profile to drain pending queue"
                ));
                if let Err(e) = navigate_to_profile_via_search(&session, &username) {
                    let detail = format!(
                        "@{username} pending download skipped: could not open profile: {e:#}"
                    );
                    Log::error(detail.clone());
                    Log::console(format!("@{username} â€” profile open failed: {e:#}"));
                    errors.push(detail.clone());
                    if is_browser_failure(&detail) { return Err(errors); }
                    if is_browser_restart_error(&detail) {
                        Log::console(
                            "TikTok login screen detected; restarting browser session".to_string(),
                        );
                        return Err(errors);
                    }
                    if is_tiktok_slow_down_error(&detail) {
                        Log::info(format!(
                            "TikTok slow-down (HTTP response failure) at @{username}: ending poll immediately"
                        ));
                        Log::console(format!(
                            "@{username} â€” TikTok rate limit signal, stopping poll"
                        ));
                        return Err(errors);
                    }
                    // Profile lookup failures used to leave the videos pending
                    // forever because no downloader attempt was recorded.
                    if let Err(save_error) = record_pending_profile_failure(&mut seen, &username, &e) {
                        errors.push(format!("@{username} pending failures not saved: {save_error:#}"));
                    }
                    continue;
                }
                if let Err(e) = download_pending_for_source(&mut seen, &username) {
                    let detail = format!("@{username} pending browser download failed: {e:#}");
                    Log::error(detail.clone());
                    errors.push(detail.clone());
                    if is_browser_failure(&detail) { return Err(errors); }
                }
                timeout(20, Console).await;
            }
        } else {
            Log::dev("[main_loop] account fetch skipped (poll_accounts=false)".to_string());
        }
    } else {
        Log::dev(
            "[main_loop] browser skipped (poll_accounts=false, download_fav=false)".to_string(),
        );
    }

    // Desktop quality checks use a fresh snapshot on their blocking thread.
    // Field-level saves preserve concurrent discovery/download updates.
    if std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
        if let Err(error) =
            tokio::task::spawn_blocking(move || {
                let mut current = load_all()?;
                crate::quality::check_due(&mut current)
            })
                .await
                .unwrap_or_else(|error| Err(error.into()))
        {
            Log::error(format!("quality checks: {error:#}"));
        }
    }
    Log::console("Done".to_string());
    Log::info(format!(
        "poll work finished: accounts={user_count} elapsed_ms={} errors={}",
        loop_start.elapsed().as_millis(),
        errors.len()
    ));
    Log::dev(format!(
        "[main_loop] complete ({}ms total)",
        loop_start.elapsed().as_millis()
    ));
    Log::dev_timing("main_loop", loop_start);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

async fn poll_cooldown(wait_secs: u16, level: LogLevel) {
    // Desktop needs the actual scheduling deadline for its live runner countdown.
    // Report only between-cycle waits; discovery delays and legacy polling stay unchanged.
    if std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
        let deadline = chrono::Utc::now() + chrono::Duration::seconds(i64::from(wait_secs));
        Log::info(format!("poll cooldown until: {}", deadline.to_rfc3339()));
    }
    timeout(wait_secs, level).await;
}

pub async fn default_loop() {
    loop {
        // Finish the active cycle before yielding the browser to a GUI operation.
        if std::env::var_os("TTA_DESKTOP_CONTROL")
            .map(|root| std::path::PathBuf::from(root).join("stop").exists())
            .unwrap_or(false)
        {
            return;
        }
        if !polling_enabled() {
            timeout(1, LogLevel::Dev).await;
            continue;
        }
        let cycle_start = Instant::now();
        Log::console("Poll cycle".to_string());
        Log::info("poll cycle starting".to_string());
        log_exit_country().await;
        Log::dev("poll cycle start".to_string());
        let config = match load_config() {
            Ok(c) => c,
            Err(e) => {
                let detail = format!("config failed to load: {:#}", e);
                Log::error(detail.clone());
                maybe_critical_fail_on_poll_error(&detail);
                poll_cooldown(5u16, LogLevel::Error).await;
                continue;
            }
        };
        let accounts = if config.poll_accounts {
            let accounts = match load_tracked_accounts() {
                Ok(accounts) => accounts,
                Err(e) => {
                    let detail = format!("failed to load accounts: {:#}", e);
                    Log::error(detail.clone());
                    maybe_critical_fail_on_poll_error(&detail);
                    poll_cooldown(5, LogLevel::Error).await;
                    continue;
                }
            };
            let mut accounts = accounts;
            // Desktop custom schedules: skip creators checked more recently
            // than their schedule allows. Normal creators (and every legacy
            // config, which has no schedules) are still checked every run.
            if !config.tracking_schedules.is_empty() {
                let checks = crate::db::creator_checks::load_checks();
                let now = chrono::Utc::now();
                accounts.retain(|username| {
                    let due = config.creator_interval_minutes(username).is_none_or(|minutes| {
                        crate::db::creator_checks::is_due(&checks, username, minutes, now)
                    });
                    if !due {
                        Log::dev(format!("@{username} skipped: custom schedule not due"));
                    }
                    due
                });
            }
            accounts.shuffle(&mut rand::rng());
            Log::dev(format!(
                "poll account order: {}",
                accounts
                    .iter()
                    .map(|username| format!("@{username}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            accounts
        } else {
            Log::dev("account polling disabled (poll_accounts=false)".to_string());
            Vec::new()
        };
        let mut restart_browser_now = false;
        let wait_minutes = config.poll_interval_minutes;
        match main_loop(accounts, config).await {
            Ok(()) => {
                handle_poll_cycle_errors(&[]);
                Log::info(format!(
                    "poll cycle succeeded: elapsed_ms={}",
                    cycle_start.elapsed().as_millis()
                ));
            }
            Err(errors) => {
                restart_browser_now = errors.iter().any(|error| is_browser_restart_error(error));
                Log::info(format!(
                    "poll cycle finished with {} error(s): elapsed_ms={}",
                    errors.len(),
                    cycle_start.elapsed().as_millis()
                ));
                Log::console(format!(
                    "Poll cycle had {} error(s): {}",
                    errors.len(),
                    errors.first().map(String::as_str).unwrap_or("unknown")
                ));
                handle_poll_cycle_errors(&errors);
            }
        }
        Log::dev_timing("poll_cycle", cycle_start);
        // Desktop wait settings affect the next cooldown, including edits made
        // during this run. Preserve legacy waits and immediate browser recovery.
        let wait_seconds = if std::env::var_os("TTA_DESKTOP_CONTROL").is_some() {
            load_config().map(|config| config.poll_interval_minutes).unwrap_or(wait_minutes) * 60
        } else {
            5 * 60
        };
        poll_cooldown(
            if restart_browser_now { 0 } else { wait_seconds },
            LogLevel::Console,
        )
        .await;
    }
}

pub fn retry_videos(ids: &[i64]) -> Result<()> {
    let mut seen = load_all()?;
    Log::console(format!("Targeted SnapTik retry: {} video(s)", ids.len()));
    download_selected(&mut seen, ids)
}

/// Desktop single-video downloader: records a pasted link the archive has not
/// discovered yet under its creator, then reuses the targeted retry path so
/// downloads, providers, and file layout stay identical to discovered videos.
pub fn download_link(username: &str, id: i64) -> Result<()> {
    let mut seen = load_all()?;
    if !seen.values().flatten().any(|video| video.id == id) {
        seen.entry(username.to_string()).or_default().push(Video::new(
            format!("https://www.tiktok.com/@{}/video/{}", username, id),
            id,
            username.to_string(),
        ));
        save_all(&seen)?;
    }
    Log::console(format!("Single video download: @{username} {id}"));
    download_selected(&mut seen, &[id])
}
