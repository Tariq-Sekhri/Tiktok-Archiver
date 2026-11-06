//v0
use crate::db::{
    atomic_write_text, critical_recovery, ensure_file,
    logger::{dev_mode_enabled, Log},
    state_dir,
};
use anyhow::{anyhow, Context, Result};
use headless_chrome::{
    browser,
    protocol::cdp::Network::{Cookie, CookieParam, CookieSameSite, SetCookies},
    Browser,
};
use regex::Regex;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

static HTML_DUMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

const SESSION_COOKIE_NAMES: &[&str] = &[
    "sid_tt",
    "sessionid",
    "sid_guard",
    "uid_tt",
    "tt_session_tlb_tag",
];

struct LoggedBrowser {
    browser: Browser,
    pid: Option<u32>,
    profile: String,
    headless: bool,
    reason: String,
    url: String,
}

impl LoggedBrowser {
    fn launch(
        opts: browser::LaunchOptions<'static>,
        headless: bool,
        profile: String,
        reason: &str,
        url: &str,
    ) -> Result<Self> {
        let summary = launch_opts_summary(&opts);
        // A crashed desktop worker can leave either browser profile locked.
        // Sweep only this profile before launch; discovery may still be active.
        let cleanup = || critical_recovery::kill_chrome_for_profile(Path::new(&profile));
        let killed = cleanup().map_err(|error| {
            crate::db::poll_health::browser_blocked(&format!("Chrome cleanup failed: {error:#}"));
            error
        })?;
        if killed > 0 {
            Log::info(format!("browser recovery: removed {killed} leftover Chrome process(es) for {reason}"));
        }
        let browser = match Browser::new(opts.clone()) {
            Ok(browser) => browser,
            Err(e) => {
                let err_str = format!("{e:#}");
                Log::info(format!(
                    "browser launch failed: reason={reason} headless={headless} profile={profile} url={url} ({summary}): {err_str}"
                ));
                // All startup failures get one cleanup/retry, including profile
                // locks and debugging timeouts previously mislabeled as ports.
                crate::db::poll_health::browser_recovering(&err_str);
                let killed = cleanup().map_err(|error| {
                    crate::db::poll_health::browser_blocked(&format!("Chrome cleanup failed: {error:#}"));
                    error
                })?;
                Log::info(format!("browser recovery: removed {killed} Chrome process(es) for {reason}; retrying launch once"));
                Browser::new(opts).map_err(|retry_e| {
                    let detail = format!("browser launch failed after Chrome cleanup ({summary}): {retry_e:#}");
                    crate::db::poll_health::browser_blocked(&detail);
                    if let Err(error) = cleanup() {
                        Log::error(format!("browser recovery cleanup failed: {error:#}"));
                    }
                    anyhow!(detail)
                })?
            }
        };
        let pid = browser.get_process_id();
        let ws = browser.get_ws_url();
        Log::info(format!(
            "browser launched: pid={pid:?} headless={headless} profile={profile} reason={reason} url={url} ws={ws}"
        ));
        Ok(Self {
            browser,
            pid,
            profile,
            headless,
            reason: reason.to_string(),
            url: url.to_string(),
        })
    }

    fn inner(&self) -> &Browser {
        &self.browser
    }
}

impl Drop for LoggedBrowser {
    fn drop(&mut self) {
        let ws = self.browser.get_ws_url();
        Log::info(format!(
            "browser shutdown: pid={:?} headless={} profile={} reason={} url={} ws={}",
            self.pid, self.headless, self.profile, self.reason, self.url, ws
        ));
        if let Some(pid) = self.pid {
            #[cfg(windows)]
            {
                let mut cmd = Command::new("taskkill");
                cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
                cmd.creation_flags(0x08000000);
                if let Err(error) = cmd.output() {
                    Log::error(format!("browser shutdown: failed to terminate Chrome tree {pid}: {error}"));
                }
            }
        }
    }
}

pub struct BrowserSession {
    tab: Option<Arc<headless_chrome::Tab>>,
    #[allow(dead_code)]
    browser: Option<LoggedBrowser>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoCandidate {
    pub url: String,
    pub mime_type: String,
    pub source: &'static str,
}

impl BrowserSession {
    pub fn tab(&self) -> Result<&Arc<headless_chrome::Tab>> {
        self.tab
            .as_ref()
            .ok_or_else(|| anyhow!("browser session closed"))
    }

    pub fn ensure_tiktok_authenticated(&self, action: &str) -> Result<()> {
        let tab = self.tab()?;
        let logged_out = tab
            .evaluate(
                r#"(() => {
                    const text = document.body?.innerText || '';
                    return text.includes('What would you like to watch on TikTok?')
                        && /\bLog in\b/.test(text);
                })()"#,
                true,
            )?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if logged_out {
            dump_html_if_dev(self, &format!("logged-out-{action}"));
            return Err(anyhow!(
                "TikTok logged-out onboarding detected during {action}; restart the browser session"
            ));
        }
        Ok(())
    }

    pub fn video_candidates(
        &self,
        video_url: &str,
        video_id: i64,
        stay_on_current_grid: bool,
    ) -> Result<(Vec<VideoCandidate>, Option<u64>)> {
        const HANDLER_NAME: &str = "tta-exact-click-video-candidates";
        const PLAYBACK_WAIT: Duration = Duration::from_secs(6);
        let tab = self.tab()?;
        let username = video_url
            .strip_prefix("https://www.tiktok.com/@")
            .and_then(|url| url.split("/video/").next())
            .filter(|username| !username.is_empty() && !username.contains('/'))
            .ok_or_else(|| anyhow!("video {video_id} has an invalid TikTok profile URL"))?;
        if stay_on_current_grid {
            Log::info(format!(
                "browser download: keeping Favorites open before clicking video {video_id}"
            ));
        } else {
            Log::info(format!(
                "browser download: opening or reusing @{username} before clicking video {video_id}"
            ));
            navigate_to_profile_via_search(self, username)
                .with_context(|| format!("open @{username} through search for video {video_id}"))?;
        }
        dump_html_if_dev(self, &format!("video-{video_id}-profile-ready"));
        let id_text = serde_json::to_string(&video_id.to_string())?;
        let find_script = format!(
            r#"Array.from(document.querySelectorAll('[data-e2e="user-post-item"] a[href*="/video/"]')).some(a => a.href.includes('/video/' + {id_text}))"#
        );
        let mut pass = 0u32;
        loop {
            pass += 1;
            self.ensure_tiktok_authenticated(&format!("video-{video_id}-scroll-{pass}"))?;
            let found = tab
                .evaluate(&find_script, true)?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if found {
                dump_html_if_dev(self, &format!("video-{video_id}-card-found"));
                break;
            }
            let oldest_loaded_id = oldest_loaded_profile_video_id(tab)?;
            if !stay_on_current_grid {
                if let Some(oldest_loaded_id) = oldest_loaded_id {
                    if oldest_loaded_id <= video_id {
                        return Err(anyhow!(
                            "video {video_id} was not found on its creator profile after the loaded cards reached older ID {oldest_loaded_id}"
                        ));
                    }
                }
            }
            let scroll_before = profile_scroll_position(tab)?;
            tab.evaluate(
                "window.scrollBy(0, Math.max(window.innerHeight * 0.85, 700))",
                false,
            )?;
            let current_id = oldest_loaded_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "no-video-id-yet".to_string());
            Log::dev(format!(
                "[browser-download] video {video_id}: scroll {pass} - {current_id}"
            ));
            dump_html_if_dev(self, &format!("video-{video_id}-scroll-{pass}"));
            std::thread::sleep(Duration::from_secs(2));
            let scroll_after = profile_scroll_position(tab)?;
            if scroll_after <= scroll_before {
                return Err(anyhow!(
                    "video {video_id} was not found on its creator profile after reaching the end of the loaded profile"
                ));
            }
        }

        let observed = Arc::new(Mutex::new(Vec::<VideoCandidate>::new()));
        let observed_for_handler = Arc::clone(&observed);
        let _ = tab.deregister_response_handling(HANDLER_NAME);
        tab.register_response_handling(
            HANDLER_NAME,
            Box::new(move |event, _fetch_body| {
                let response = event.response;
                let mime = response.mime_type.to_ascii_lowercase();
                let url = response.url;
                if response.status >= 200
                    && response.status < 400
                    && (mime.starts_with("video/")
                        || url.contains("/video/tos/")
                        || url.contains("mime_type=video"))
                {
                    if let Ok(mut candidates) = observed_for_handler.lock() {
                        candidates.push(VideoCandidate {
                            url,
                            mime_type: mime,
                            source: "exact-card-click-network",
                        });
                    }
                }
            }),
        )?;

        let capture_result = (|| -> Result<(Vec<VideoCandidate>, Option<u64>)> {
            let click_script = format!(
                r#"(() => {{ const a = Array.from(document.querySelectorAll('[data-e2e="user-post-item"] a[href*="/video/"]')).find(a => a.href.includes('/video/' + {id_text})); if (!a) return false; a.click(); return true; }})()"#
            );
            let clicked = tab
                .evaluate(&click_script, true)?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if !clicked {
                return Err(anyhow!("video {video_id} card disappeared before click"));
            }
            let expected_path = format!("/video/{video_id}");
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline && !tab.get_url().contains(&expected_path) {
                std::thread::sleep(Duration::from_millis(250));
            }
            if !tab.get_url().contains(&expected_path) {
                return Err(anyhow!(
                    "clicked video {video_id}, but browser URL did not reach the exact post"
                ));
            }
            dump_html_if_dev(self, &format!("video-{video_id}-card-clicked"));
            tab.wait_for_element_with_custom_timeout("video", Duration::from_secs(20))
                .with_context(|| format!("wait for playable video element {video_id}"))?;
            tab.evaluate(
                r#"
                (async function() {
                    for (const video of document.querySelectorAll('video')) {
                        video.muted = true;
                        try { await video.play(); } catch (_) {}
                    }
                })()
                "#,
                true,
            )?;
            dump_html_if_dev(self, &format!("video-{video_id}-playback-started"));
            std::thread::sleep(PLAYBACK_WAIT);

            // TikTok often withholds post rendition data from page HTML. Probe
            // the post-detail endpoint from the live authenticated page so a
            // quality-aware downloader can discover alternate streams when the
            // browser's normal playback request is capped.
            let detail_url = format!("/api/item/detail/?itemId={video_id}");
            let detail_probe = tab.evaluate(
                &format!(
                    r#"(async () => {{ const response = await fetch({detail_url:?}); const text = await response.text(); return {{ status: response.status, bytes: text.length, bitrate: text.includes('bitrateInfo'), play: text.includes('playAddr'), download: text.includes('downloadAddr') }}; }})()"#
                ),
                true,
            );
            match detail_probe {
                Ok(result) => Log::dev(format!(
                    "[browser-download] video {video_id}: in-page detail probe={:?}",
                    result.value
                )),
                Err(error) => Log::dev(format!(
                    "[browser-download] video {video_id}: in-page detail probe failed: {error:#}"
                )),
            }

            let expected_duration_ms = tab
                .evaluate(
                    "(() => { const video = document.querySelector('video'); return Number.isFinite(video?.duration) ? Math.round(video.duration * 1000) : null; })()",
                    true,
                )?
                .value
                .and_then(|value| value.as_u64());

            let html = page_html(&tab)?;
            let mut candidates = exact_video_candidates_from_html(&html, video_id)?;
            let current_sources = tab
                .evaluate(
                    "Array.from(document.querySelectorAll('video')).map(v => v.currentSrc || v.src).filter(v => typeof v === 'string' && v.startsWith('https://'))",
                    true,
                )?
                .value
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();
            candidates.extend(current_sources.into_iter().filter_map(|value| {
                value.as_str().map(|url| VideoCandidate {
                    url: url.to_string(),
                    mime_type: "video/mp4".to_string(),
                    source: "exact-card-click-current-src",
                })
            }));
            if let Ok(network) = observed.lock() {
                candidates.extend(network.iter().cloned());
            }
            Ok((candidates, expected_duration_ms))
        })();
        let _ = tab.deregister_response_handling(HANDLER_NAME);
        // Keep the creator's grid open for the next queued video.  This avoids a
        // second search for the same creator after every successful card click.
        let close_result = close_video_to_grid(self, username, stay_on_current_grid);
        let (mut candidates, expected_duration_ms) = capture_result?;
        close_result.with_context(|| {
            format!("close video {video_id} and return to @{username}'s profile")
        })?;
        candidates.sort_by_key(|candidate| match candidate.source {
            "exact-item-data" => 0,
            "exact-card-click-current-src" => 1,
            _ => 2,
        });
        let mut seen = HashSet::new();
        candidates.retain(|candidate| seen.insert(candidate.url.clone()));
        if candidates.is_empty() {
            return Err(anyhow!(
                "video {video_id} loaded, but its exact embedded item data contained no downloadable media URL"
            ));
        }
        Log::dev(format!(
            "[browser-download] video {video_id}: collected {} media candidate(s)",
            candidates.len()
        ));
        Ok((candidates, expected_duration_ms))
    }
}

/// Full page HTML, like `Tab::get_content`, but with lone UTF-16 surrogates
/// replaced in the page. TikTok truncates emoji in SEO descriptions (seen on
/// @upnori: "Thank you for 100k \ud83e..."); Chrome sends the lone half as a
/// `\ud83e` JSON escape, serde_json rejects it, and headless_chrome silently
/// drops the whole reply, so `get_content` hangs until its timeout.
pub fn page_html(tab: &headless_chrome::Tab) -> Result<String> {
    let html = tab
        .evaluate(
            r#"(() => {
                let html = '';
                if (document.doctype) html = new XMLSerializer().serializeToString(document.doctype);
                if (document.documentElement) html += document.documentElement.outerHTML;
                return typeof html.toWellFormed === 'function'
                    ? html.toWellFormed()
                    : html.replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g, '�');
            })()"#,
            false,
        )?
        .value
        .ok_or_else(|| anyhow!("page HTML evaluation returned nothing"))?;
    html.as_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("page HTML evaluation did not return a string"))
}

pub fn dump_html_if_dev(session: &BrowserSession, action: &str) {
    if !dev_mode_enabled() {
        return;
    }
    let tab = match session.tab() {
        Ok(tab) => tab,
        Err(error) => {
            Log::dev(format!("[html-dump] skipped {action}: {error:#}"));
            return;
        }
    };
    let html = match page_html(tab) {
        Ok(html) => html,
        Err(error) => {
            Log::dev(format!(
                "[html-dump] failed {action}: get_content: {error:#}"
            ));
            return;
        }
    };
    let safe_action = action
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let sequence = HTML_DUMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    let directory = state_dir().join("html_dumps");
    let path = directory.join(format!("{timestamp}-{sequence:05}-{safe_action}.html"));
    let url = tab.get_url();
    let content = format!("<!-- action={action} url={url} -->\n{html}");
    match fs::create_dir_all(&directory).and_then(|_| fs::write(&path, content)) {
        Ok(()) => Log::dev(format!(
            "[html-dump] action={action} bytes={} path={}",
            html.len(),
            path.display()
        )),
        Err(error) => Log::dev(format!(
            "[html-dump] failed {action}: write {}: {error}",
            path.display()
        )),
    }
}

fn normalized_tiktok_username(username: &str) -> Result<&str> {
    let username = username.trim().trim_start_matches('@');
    if username.is_empty()
        || !username
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '.'))
    {
        return Err(anyhow!("invalid TikTok username: {username:?}"));
    }
    Ok(username)
}

fn oldest_loaded_profile_video_id(tab: &Arc<headless_chrome::Tab>) -> Result<Option<i64>> {
    // Restrict to creator-grid cards and omit pinned posts. A pinned older
    // post is not scroll progress and must never make us conclude the target
    // has been passed before lazy loading reaches it.
    let value = tab
        .evaluate(
            r#"Array.from(document.querySelectorAll('[data-e2e="user-post-item"]')).map(item => {
                const href = item.querySelector('a[href*="/video/"]')?.href || '';
                const match = href.match(/\/video\/(\d+)/);
                return match ? { id: match[1], pinned: !!item.querySelector('[data-e2e="video-card-badge"]') } : null;
            }).filter(Boolean)"#,
            true,
        )?
        .value
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    let mut normal_ids = Vec::new();
    let mut all_ids = Vec::new();
    for item in value {
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(id) = object
            .get("id")
            .and_then(|value| value.as_str())
            .and_then(|id| id.parse::<i64>().ok())
        else {
            continue;
        };
        if !object
            .get("pinned")
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
        {
            normal_ids.push(id);
        }
        all_ids.push(id);
    }
    Ok(normal_ids
        .into_iter()
        .min()
        .or_else(|| all_ids.into_iter().min()))
}

fn profile_scroll_position(tab: &Arc<headless_chrome::Tab>) -> Result<i64> {
    Ok(tab
        .evaluate("Math.floor(window.scrollY)", true)?
        .value
        .and_then(|value| value.as_i64())
        .unwrap_or_default())
}

fn close_video_to_grid(
    session: &BrowserSession,
    username: &str,
    is_favorites_grid: bool,
) -> Result<()> {
    const CLOSE_WAIT: Duration = Duration::from_secs(20);

    let tab = session.tab()?;

    session.ensure_tiktok_authenticated(&format!("profile-{username}-start"))?;
    let wanted_path = format!("/@{username}");
    let wanted_path_json = serde_json::to_string(&wanted_path)?;
    let grid_is_ready = if is_favorites_grid {
        r#"!location.pathname.includes('/video/')
            && Array.from(document.querySelectorAll('a[href*="/video/"]')).some(link => link.getClientRects().length > 0)"#
            .to_string()
    } else {
        format!(
            r#"location.pathname.toLowerCase() === {wanted_path_json}.toLowerCase()
                && Array.from(document.querySelectorAll('a[href*="/video/"]')).some(link => link.getClientRects().length > 0)"#
        )
    };
    let already_closed = tab
        .evaluate(&grid_is_ready, true)?
        .value
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if already_closed {
        return Ok(());
    }

    let grid_label = if is_favorites_grid {
        "favorites"
    } else {
        username
    };
    Log::dev(format!("[{grid_label}] closing video with the top-left X"));
    dump_html_if_dev(session, &format!("grid-{grid_label}-before-video-close"));
    let clicked_close = tab
        .evaluate(
            r#"
            (() => {
                const close = document.querySelector(
                    '[data-e2e="browse-close"], [data-e2e="close-button"], button[aria-label="Close"], button[aria-label*="Close"]'
                );
                if (!close || close.getClientRects().length === 0) return false;
                close.click();
                return true;
            })()
            "#,
            true,
        )?
        .value
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if !clicked_close {
        return Err(anyhow!("top-left video close button was not available"));
    }
    dump_html_if_dev(
        session,
        &format!("grid-{grid_label}-after-video-close-click"),
    );

    let deadline = Instant::now() + CLOSE_WAIT;
    while Instant::now() < deadline {
        let returned_to_profile = tab
            .evaluate(&grid_is_ready, true)?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if returned_to_profile {
            dump_html_if_dev(session, &format!("grid-{grid_label}-video-closed"));
            Log::dev(format!(
                "[@{username}] returned to profile after video close"
            ));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(anyhow!(
        "top-left video close button was clicked, but the {grid_label} grid did not become ready within {}s",
        CLOSE_WAIT.as_secs()
    ))
}

pub fn navigate_to_profile_via_search(session: &BrowserSession, username: &str) -> Result<()> {
    const RESULT_WAIT: Duration = Duration::from_secs(30);
    const PROFILE_WAIT: Duration = Duration::from_secs(30);
    const VIDEOS_WAIT: Duration = Duration::from_secs(30);

    let username = normalized_tiktok_username(username)?;
    let search_url = format!("https://www.tiktok.com/search?q={username}");
    let wanted_path = format!("/@{username}");
    let wanted_path_json = serde_json::to_string(&wanted_path)?;
    let video_path = format!("/@{username}/video/");
    let video_path_json = serde_json::to_string(&video_path)?;
    let videos_ready_script = format!(
        r#"Array.from(document.querySelectorAll('a[href*="/video/"]')).some(link => {{
            try {{
                return new URL(link.href, location.origin).pathname.toLowerCase().startsWith({video_path_json}.toLowerCase());
            }} catch (_) {{
                return false;
            }}
        }})"#
    );
    let tab = session.tab()?;

    let already_on_ready_profile = tab
        .evaluate(
            &format!(
                "location.pathname.toLowerCase() === {}.toLowerCase() && ({videos_ready_script})",
                wanted_path_json
            ),
            true,
        )
        .with_context(|| format!("check whether @{username} profile is already ready"))?
        .value
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if already_on_ready_profile {
        Log::dev(format!(
            "[@{username}] reusing the profile opened through search; videos are ready"
        ));
        dump_html_if_dev(session, &format!("profile-{username}-reused"));
        return Ok(());
    }

    Log::dev(format!(
        "[@{username}] opening exact-username search: {search_url}"
    ));
    tab.navigate_to(&search_url)
        .with_context(|| format!("navigate to search for @{username}"))?;
    tab.wait_until_navigated()
        .with_context(|| format!("wait for @{username} search page"))?;
    tab.wait_for_element_with_custom_timeout("body", Duration::from_secs(20))
        .with_context(|| format!("wait for @{username} search body"))?;
    session.ensure_tiktok_authenticated(&format!("profile-{username}-search"))?;
    dump_html_if_dev(session, &format!("profile-{username}-search-loaded"));
    std::thread::sleep(Duration::from_secs(2));
    if click_refresh_if_present(session)? {
        Log::dev(format!("[@{username}] refreshed the search results page"));
        dump_html_if_dev(session, &format!("profile-{username}-search-refreshed"));
        std::thread::sleep(Duration::from_secs(3));
    }

    let click_exact_result = format!(
        r#"
        (() => {{
            const wanted = {wanted_path_json}.toLowerCase();
            const links = Array.from(document.querySelectorAll('a[href]'));
            const result = links.find(link => {{
                try {{
                    return new URL(link.href, location.origin).pathname.toLowerCase() === wanted
                        && link.getClientRects().length > 0;
                }} catch (_) {{
                    return false;
                }}
            }});
            if (!result) return false;
            result.scrollIntoView({{ block: 'center', inline: 'nearest' }});
            result.click();
            return true;
        }})()
        "#
    );
    let result_deadline = Instant::now() + RESULT_WAIT;
    let mut clicked = false;
    while Instant::now() < result_deadline {
        clicked = tab
            .evaluate(&click_exact_result, true)
            .with_context(|| format!("find exact @{username} search result"))?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if clicked {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !clicked {
        return Err(anyhow!(
            "exact @{username} user result did not appear on {search_url} within {}s",
            RESULT_WAIT.as_secs()
        ));
    }
    Log::dev(format!("[@{username}] clicked the first exact user result"));
    dump_html_if_dev(
        session,
        &format!("profile-{username}-search-result-clicked"),
    );

    let profile_ready_script = format!(
        "location.pathname.toLowerCase() === {}.toLowerCase()",
        wanted_path_json
    );
    let profile_deadline = Instant::now() + PROFILE_WAIT;
    let mut profile_ready = false;
    while Instant::now() < profile_deadline {
        profile_ready = tab
            .evaluate(&profile_ready_script, true)
            .with_context(|| format!("check @{username} profile navigation"))?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if profile_ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if !profile_ready {
        return Err(anyhow!(
            "clicked @{username}, but the browser did not reach the exact profile within {}s (current URL: {})",
            PROFILE_WAIT.as_secs(),
            tab.get_url()
        ));
    }
    session.ensure_tiktok_authenticated(&format!("profile-{username}-opened"))?;

    let videos_deadline = Instant::now() + VIDEOS_WAIT;
    let mut videos_ready = false;
    while Instant::now() < videos_deadline {
        videos_ready = tab
            .evaluate(&videos_ready_script, true)
            .with_context(|| format!("wait for @{username} profile videos"))?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if videos_ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !videos_ready {
        return Err(anyhow!(
            "@{username} profile opened through search, but its videos did not load within {}s",
            VIDEOS_WAIT.as_secs()
        ));
    }

    Log::dev(format!(
        "[@{username}] search-first profile navigation complete; videos are ready"
    ));
    dump_html_if_dev(session, &format!("profile-{username}-videos-ready"));
    Ok(())
}

fn exact_video_candidates_from_html(html: &str, video_id: i64) -> Result<Vec<VideoCandidate>> {
    let script_re = Regex::new(
        r#"(?s)<script[^>]*id=["'](?:__UNIVERSAL_DATA_FOR_REHYDRATION__|SIGI_STATE)["'][^>]*>(.*?)</script>"#,
    )?;
    let mut urls = Vec::new();
    for capture in script_re.captures_iter(html) {
        let Some(json) = capture.get(1).map(|value| value.as_str()) else {
            continue;
        };
        let Ok(root) = serde_json::from_str::<serde_json::Value>(json) else {
            continue;
        };
        collect_exact_item_media(&root, video_id, &mut urls);
    }
    Ok(urls
        .into_iter()
        .filter(|url| url.starts_with("https://"))
        .map(|url| VideoCandidate {
            url,
            mime_type: "video/mp4".to_string(),
            source: "exact-item-data",
        })
        .collect())
}

fn collect_exact_item_media(value: &serde_json::Value, video_id: i64, urls: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            let matches_id = object
                .get("id")
                .or_else(|| object.get("aweme_id"))
                .map(|value| match value {
                    serde_json::Value::String(id) => id == &video_id.to_string(),
                    serde_json::Value::Number(id) => id.as_i64() == Some(video_id),
                    _ => false,
                })
                .unwrap_or(false);
            if matches_id {
                if let Some(video) = object.get("video") {
                    collect_media_urls(video, "video", urls);
                }
            }
            for child in object.values() {
                collect_exact_item_media(child, video_id, urls);
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                collect_exact_item_media(child, video_id, urls);
            }
        }
        _ => {}
    }
}

fn collect_media_urls(value: &serde_json::Value, path: &str, urls: &mut Vec<String>) {
    match value {
        serde_json::Value::String(url) => {
            let path = path.to_ascii_lowercase();
            let is_media_path = path.contains("playaddr")
                || path.contains("downloadaddr")
                || path.contains("bitrateinfo")
                || path.contains("url_list")
                || path.contains("urllist");
            let is_image_path = path.contains("cover")
                || path.contains("poster")
                || path.contains("image")
                || path.contains("music");
            if is_media_path && !is_image_path {
                urls.push(url.clone());
            }
        }
        serde_json::Value::Object(object) => {
            for (key, child) in object {
                collect_media_urls(child, &format!("{path}.{key}"), urls);
            }
        }
        serde_json::Value::Array(values) => {
            for child in values {
                collect_media_urls(child, path, urls);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod browser_download_tests {
    use super::*;

    #[test]
    fn exact_item_extraction_rejects_other_video_urls() {
        let html = r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__">{"items":[{"id":"123","video":{"playAddr":"https://cdn.example/123.mp4"}},{"id":"999","video":{"playAddr":"https://cdn.example/999.mp4"}}]}</script>"#;
        let candidates = exact_video_candidates_from_html(html, 123).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].url, "https://cdn.example/123.mp4");
    }

    #[test]
    fn search_navigation_accepts_tiktok_username_characters() {
        assert_eq!(
            normalized_tiktok_username(" @example_creator ").unwrap(),
            "example_creator"
        );
        assert!(normalized_tiktok_username("not/a/profile").is_err());
        assert!(normalized_tiktok_username("").is_err());
    }
}
//v1
pub fn is_headless() -> bool {
    if cfg!(debug_assertions) || dev_mode_enabled() {
        false
    } else {
        true
    }
}

//v1
pub fn navigate_to_fav(session: &BrowserSession) -> Result<()> {
    // TikTok can leave the Home feed painted for several seconds after the Profile
    // link accepts the click.  Do not treat the presence of the link as proof that
    // the profile route (and consequently the Favorites tab) is ready.
    const PROFILE_CONTROL_SETTLE: Duration = Duration::from_secs(10);
    const PROFILE_ROUTE_WAIT: Duration = Duration::from_secs(75);
    const PROFILE_CLICK_RETRY: Duration = Duration::from_secs(5);
    const FAVORITES_TAB_WAIT: Duration = Duration::from_secs(75);
    const FAVORITES_VIDEOS_WAIT: Duration = Duration::from_secs(45);
    const FAVORITES_TAB_RETRY: Duration = Duration::from_secs(3);

    let t0 = Instant::now();
    let tab = session.tab()?;
    // A ready browser session does not mean TikTok's navigation has hydrated.
    // Settle before waiting for the Profile control and reading its href.
    std::thread::sleep(PROFILE_CONTROL_SETTLE);
    tab.wait_for_element_with_custom_timeout(r#"[data-e2e="nav-profile"]"#, PROFILE_ROUTE_WAIT)
        .context("wait for nav-profile")?;
    let profile_path = tab
        .evaluate(
            r#"(() => {
                const link = document.querySelector('[data-e2e="nav-profile"]');
                return link ? new URL(link.href, location.origin).pathname : null;
            })()"#,
            true,
        )?
        .value
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| anyhow!("Favorites navigation could not find the Profile link"))?;
    if !profile_path.starts_with("/@") || profile_path.len() <= 2 {
        return Err(anyhow!(
            "Favorites navigation found an invalid signed-in profile path {profile_path:?}; refusing to navigate to a blank profile"
        ));
    }
    let profile_path_json = serde_json::to_string(&profile_path)?;
    let profile_url = format!("https://www.tiktok.com{profile_path}");
    let profile_name = profile_path.strip_prefix("/@").unwrap_or(&profile_path);

    Log::info(format!(
        "[fav] signed-in profile: name=@{profile_name} url={profile_url}"
    ));

    let click_profile_script = r#"(() => {
        const link = document.querySelector('[data-e2e="nav-profile"]');
        if (!link || link.getClientRects().length === 0) return false;
        link.click();
        return true;
    })()"#;
    Log::dev(format!(
        "[fav] opening profile: @{profile_name} ({profile_url})"
    ));
    let mut profile_clicks = 0_u32;
    let mut last_profile_click = Instant::now() - PROFILE_CLICK_RETRY;

    let profile_deadline = Instant::now() + PROFILE_ROUTE_WAIT;
    let mut profile_opened = false;
    while Instant::now() < profile_deadline {
        profile_opened = tab
            .evaluate(
                &format!(
                    "location.pathname.toLowerCase() === {}.toLowerCase()",
                    profile_path_json
                ),
                true,
            )?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if profile_opened {
            break;
        }
        // TikTok often accepts the first click without changing route while the
        // navigation shell is still hydrating. Re-query and click the live control
        // instead of retaining a potentially stale element handle.
        if last_profile_click.elapsed() >= PROFILE_CLICK_RETRY {
            let clicked = tab
                .evaluate(click_profile_script, true)
                .context("re-click nav-profile while waiting for profile route")?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if clicked {
                profile_clicks += 1;
                Log::dev(format!(
                    "[fav] profile route unchanged; clicked nav-profile again (attempt {profile_clicks})"
                ));
                if profile_clicks == 1 {
                    dump_html_if_dev(session, "favorites-profile-clicked");
                }
            }
            last_profile_click = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if !profile_opened {
        let current_url = tab.get_url();
        Log::info(format!(
            "[fav] Profile click did not navigate within {}s; directly opening @{profile_name} at {profile_url} (current URL: {current_url})",
            PROFILE_ROUTE_WAIT.as_secs()
        ));
        tab.navigate_to(&profile_url).with_context(|| {
            format!("directly open signed-in Favorites profile @{profile_name}")
        })?;

        let direct_deadline = Instant::now() + PROFILE_ROUTE_WAIT;
        while Instant::now() < direct_deadline {
            profile_opened = tab
                .evaluate(
                    &format!(
                        "location.pathname.toLowerCase() === {}.toLowerCase()",
                        profile_path_json
                    ),
                    true,
                )?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if profile_opened {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if !profile_opened {
            return Err(anyhow!(
                "Profile click and direct navigation for Favorites did not open @{profile_name} within {}s each (expected {profile_path}, current URL: {})",
                PROFILE_ROUTE_WAIT.as_secs(),
                tab.get_url()
            ));
        }
    }

    Log::dev("[fav] opening favorites tab".to_string());
    let favorites_tab_script = r#"(() => {
        const tab = Array.from(document.querySelectorAll('p[role="tab"]')).find(tab =>
            tab.textContent && tab.textContent.trim() === 'Favorites' && tab.getClientRects().length > 0
        );
        if (!tab) return false;
        tab.click();
        return true;
    })()"#;
    let favorites_deadline = Instant::now() + FAVORITES_TAB_WAIT;
    let mut favorites_clicked = false;
    let mut favorites_clicks = 0_u32;
    let mut last_favorites_click = Instant::now() - FAVORITES_TAB_RETRY;
    while Instant::now() < favorites_deadline {
        if last_favorites_click.elapsed() >= FAVORITES_TAB_RETRY {
            favorites_clicked = tab
                .evaluate(favorites_tab_script, true)
                .context("find and click Favorites tab")?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if favorites_clicked {
                favorites_clicks += 1;
                Log::dev(format!(
                    "[fav] clicked Favorites tab (attempt {favorites_clicks}); waiting for video grid"
                ));
                last_favorites_click = Instant::now();
                break;
            }
            last_favorites_click = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if !favorites_clicked {
        return Err(anyhow!(
            "profile opened for Favorites, but the Favorites tab did not become available within {}s",
            FAVORITES_TAB_WAIT.as_secs()
        ));
    }
    dump_html_if_dev(session, "favorites-tab-clicked");
    let videos_deadline = Instant::now() + FAVORITES_VIDEOS_WAIT;
    let mut videos_ready = false;
    while Instant::now() < videos_deadline {
        videos_ready = tab
            .evaluate(
                r#"document.querySelector('a[href*="/video/"]') !== null"#,
                true,
            )?
            .value
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if videos_ready {
            break;
        }
        // The Favorites route does not reliably change the URL. If its grid has
        // not appeared, click its still-visible tab again rather than waiting on
        // an inert first click.
        if last_favorites_click.elapsed() >= FAVORITES_TAB_RETRY {
            let clicked = tab
                .evaluate(favorites_tab_script, true)
                .context("re-click Favorites tab while waiting for video grid")?
                .value
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if clicked {
                favorites_clicks += 1;
                Log::dev(format!(
                    "[fav] Favorites grid not ready; clicked Favorites tab again (attempt {favorites_clicks})"
                ));
            }
            last_favorites_click = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if !videos_ready {
        return Err(anyhow!(
            "Favorites tab was clicked {favorites_clicks} time(s), but no video cards appeared within {}s",
            FAVORITES_VIDEOS_WAIT.as_secs()
        ));
    }
    dump_html_if_dev(session, "favorites-videos-ready");
    Log::dev("[fav] favorites page ready".to_string());
    Log::dev_timing("fav_open", t0);
    Ok(())
}
//v1
pub fn click_refresh_if_present(session: &BrowserSession) -> Result<bool> {
    let clicked = session
        .tab()?
        .evaluate(
            r#"
            (function() {
                for (const btn of document.querySelectorAll('button')) {
                    if (btn.textContent.trim() === 'Refresh') {
                        btn.click();
                        return true;
                    }
                }
                return false;
            })()
            "#,
            false,
        )
        .context("evaluate refresh button click")?
        .value
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if clicked {
        dump_html_if_dev(session, "refresh-clicked");
    }
    Ok(clicked)
}
//v0
pub fn cookies_path() -> Result<String> {
    let path = state_dir().join("saved_cookies.json");
    ensure_file(&path, "{\n  \"cookies\": []\n}\n")?;
    Ok(path.to_string_lossy().into_owned())
}
//v0
fn normalize_cookie_domain(raw: &str) -> Option<String> {
    let d = raw.trim();
    if d.is_empty() {
        return None;
    }
    if d.starts_with('.') {
        Some(d.to_string())
    } else {
        Some(format!(".{}", d))
    }
}
//v0
fn is_tiktok_cookie_entry(c: &serde_json::Value) -> bool {
    if c.get("domain")
        .and_then(|v| v.as_str())
        .is_some_and(|d| d.contains("tiktok.com"))
    {
        return true;
    }
    c.get("url")
        .and_then(|v| v.as_str())
        .is_some_and(|u| u.contains("tiktok.com"))
}
//v0
fn parse_same_site(c: &serde_json::Value) -> Option<CookieSameSite> {
    let s = c
        .get("sameSite")
        .or_else(|| c.get("same_site"))
        .and_then(|v| v.as_str())?;
    match s {
        "Strict" => Some(CookieSameSite::Strict),
        "Lax" => Some(CookieSameSite::Lax),
        "None" => Some(CookieSameSite::None),
        _ => None,
    }
}
//v0
fn parse_expires(c: &serde_json::Value) -> Option<f64> {
    let v = c.get("expires")?;
    let t = v.as_i64().map(|i| i as f64).or_else(|| v.as_f64())?;
    if t > 0.0 {
        Some(t)
    } else {
        None
    }
}
//v0
fn build_cookie_param(
    name: String,
    value: String,
    domain: Option<String>,
    path: Option<String>,
    secure: Option<bool>,
    http_only: Option<bool>,
    same_site: Option<CookieSameSite>,
    expires: Option<f64>,
) -> CookieParam {
    CookieParam {
        name,
        value,
        url: None,
        domain,
        path: path.or(Some("/".to_string())),
        secure,
        http_only,
        same_site,
        expires,
        priority: None,
        same_party: None,
        source_scheme: None,
        source_port: None,
        partition_key: None,
    }
}
//v0
fn to_injection_param(p: CookieParam, cookie_url: &str) -> CookieParam {
    let same_site = p.same_site.clone();
    let mut secure = p.secure;
    if same_site == Some(CookieSameSite::None) {
        secure = Some(true);
    }
    CookieParam {
        name: p.name,
        value: p.value,
        url: Some(cookie_url.to_string()),
        domain: None,
        path: p.path.or(Some("/".to_string())),
        secure,
        http_only: p.http_only,
        same_site,
        expires: p.expires,
        priority: None,
        same_party: None,
        source_scheme: None,
        source_port: None,
        partition_key: None,
    }
}
//v0
fn has_session_cookie(cookies: &[Cookie]) -> bool {
    cookies
        .iter()
        .any(|c| SESSION_COOKIE_NAMES.contains(&c.name.as_str()))
}
//v0
pub fn cookie_params_have_session(params: &[CookieParam]) -> bool {
    params
        .iter()
        .any(|p| SESSION_COOKIE_NAMES.contains(&p.name.as_str()))
}
//v0
pub fn clear_tiktok_profile() -> Result<()> {
    let p = tiktok_profile_path();
    if p.exists() {
        fs::remove_dir_all(&p).context("failed to clear tiktok_profile")?;
    }
    Ok(())
}
//v0
fn inject_cookies(
    tab: &headless_chrome::Tab,
    params: Vec<CookieParam>,
    cookie_url: &str,
) -> Result<()> {
    if params.is_empty() {
        return Ok(());
    }
    let cookies: Vec<CookieParam> = params
        .into_iter()
        .map(|p| to_injection_param(p, cookie_url))
        .collect();
    let expected: HashSet<String> = cookies.iter().map(|c| c.name.clone()).collect();
    for chunk in cookies.chunks(40) {
        tab.call_method(SetCookies {
            cookies: chunk.to_vec(),
        })
        .context("Network.setCookies failed")?;
    }
    std::thread::sleep(Duration::from_millis(300));
    let applied = tab.get_cookies().context("get_cookies after inject")?;
    let matched = applied
        .iter()
        .filter(|c| expected.contains(&c.name))
        .count();
    if matched == 0 {
        return Err(anyhow!(
            "cookie injection applied 0 of {} saved cookies",
            expected.len()
        ));
    }
    if !has_session_cookie(&applied) {
        return Err(anyhow!(
            "cookie injection missing session cookies (matched {}/{} names)",
            matched,
            expected.len()
        ));
    }
    Log::dev(format!(
        "[Browser] injected cookies: {}/{} names present in browser",
        matched,
        expected.len()
    ));
    Ok(())
}
//v0
pub fn load_cookie_params() -> Result<Vec<CookieParam>> {
    let path = cookies_path()?;
    let content = crate::db::read_text(&path)?;
    let data: serde_json::Value = serde_json::from_str(&content)?;
    let cookies = data
        .get("cookies")
        .and_then(|c| c.as_array())
        .ok_or(anyhow!("error getting cookies"))?;
    let mut params = Vec::new();
    for c in cookies {
        if !is_tiktok_cookie_entry(c) {
            continue;
        }
        let name = match c.get("name").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        let value = match c.get("value").and_then(|v| v.as_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        let path = c.get("path").and_then(|v| v.as_str()).map(String::from);
        let domain = c
            .get("domain")
            .and_then(|v| v.as_str())
            .and_then(normalize_cookie_domain);
        let secure = c.get("secure").and_then(|v| v.as_bool());
        let http_only = c
            .get("httpOnly")
            .or(c.get("http_only"))
            .and_then(|v| v.as_bool());
        let same_site = parse_same_site(c);
        let expires = parse_expires(c);
        params.push(build_cookie_param(
            name, value, domain, path, secure, http_only, same_site, expires,
        ));
    }
    if params.is_empty() {
        Log::dev(format!(
            "  [Load Cookies] No tiktok.com cookies in {}",
            path
        ));
        Log::dev(format!(
            "  [Load Cookies] run `cargo run` once to save your cookies (or `cargo run login` to swap accounts): {}",
            path
        ));
    }
    Ok(params)
}
//v0
pub fn save_cookies(cookies: &[CookieParam]) -> Result<()> {
    let path = cookies_path()?;

    let cookies_json: Vec<serde_json::Value> = cookies
        .iter()
        .map(|c| {
            // Playwright uses -1 for session cookies; integer expires
            let expires = match c.expires {
                None => -1,
                Some(t) if t <= 0.0 => -1,
                Some(t) => t as i64,
            };
            let mut obj = serde_json::json!({
                "name": c.name,
                "value": c.value,
                "domain": c.domain,
                "path": c.path,
                "expires": expires,
                "httpOnly": c.http_only,
                "secure": c.secure,
            });
            // sameSite only if set (Playwright: "Strict" | "Lax" | "None"); omit when null
            if let Some(ref s) = c.same_site {
                let label = match s {
                    CookieSameSite::Strict => "Strict",
                    CookieSameSite::Lax => "Lax",
                    CookieSameSite::None => "None",
                };
                obj["sameSite"] = serde_json::json!(label);
            }
            obj
        })
        .collect();

    let root = serde_json::json!({ "cookies": cookies_json });

    let json_str = serde_json::to_string_pretty(&root)?;
    atomic_write_text(std::path::Path::new(&path), &json_str)?;
    Ok(())
}
//v0
pub fn log_auth_storage_status() {
    let dir = state_dir();
    let cookies_path = dir.join("saved_cookies.json");
    let profile_path = tiktok_profile_path();

    Log::dev(format!("[auth] state directory: {}", dir.display()));
    Log::dev(format!("[auth] cookies file: {}", cookies_path.display()));

    if crate::db::storage::managed(&cookies_path) {
        Log::dev("[auth] saved cookies are read from SQLite; legacy cookie file is preserved".into());
    } else if let Ok(meta) = fs::metadata(&cookies_path) {
        if let Ok(modified) = meta.modified() {
            if let Ok(duration) = modified.elapsed() {
                Log::dev(format!(
                    "[auth] cookies file age: {}h {}m ago",
                    duration.as_secs() / 3600,
                    (duration.as_secs() % 3600) / 60
                ));
            }
        }
    }

    match load_cookie_params() {
        Ok(params) => {
            Log::dev(format!("[auth] cookies in file: {}", params.len()));
            Log::dev(format!(
                "[auth] session cookies in file: {}",
                if cookie_params_have_session(&params) {
                    "yes"
                } else {
                    "no — run `cargo run login`"
                }
            ));
        }
        Err(e) => Log::dev(format!("[auth] could not read cookies file: {}", e)),
    }

    Log::dev(format!(
        "[auth] chrome profile: {} ({})",
        profile_path.display(),
        if profile_path.exists() {
            "present"
        } else {
            "missing — run `cargo run login`"
        }
    ));

    let alt = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target")
        .join("release")
        .join("../state");
    if alt.exists() && alt != dir {
        Log::dev(format!(
            "[auth] WARNING: ignored duplicate state at {} (release build leftover)",
            alt.display()
        ));
    }
}
//v0
pub fn cookie_to_param(
    cookies: Vec<headless_chrome::protocol::cdp::Network::Cookie>,
) -> Vec<CookieParam> {
    cookies
        .into_iter()
        .filter(|cookie| cookie.domain.contains("tiktok.com"))
        .map(|cookie| {
            let domain = if cookie.domain.starts_with('.') {
                cookie.domain
            } else {
                format!(".{}", cookie.domain)
            };
            let expires = if cookie.expires > 0.0 {
                Some(cookie.expires)
            } else {
                None
            };
            build_cookie_param(
                cookie.name,
                cookie.value,
                Some(domain),
                Some(cookie.path),
                Some(cookie.secure),
                Some(cookie.http_only),
                cookie.same_site,
                expires,
            )
        })
        .collect()
}

//v0
pub fn cookies_have_any(path: &PathBuf) -> bool {
    let content = match crate::db::read_text(path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    let v: serde_json::Value = match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(_) => return false,
    };
    v.get("cookies")
        .and_then(|c| c.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false)
}
//v0
fn tiktok_profile_path() -> PathBuf {
    state_dir().join("tiktok_profile")
}

fn snaptik_profile_path() -> PathBuf {
    state_dir().join("snaptik_downloader_profile")
}

fn public_downloader_profile_path() -> PathBuf {
    state_dir().join("public_downloader_profile")
}

fn resolve_chrome_path() -> Result<PathBuf> {
    headless_chrome::browser::default_executable()
        .map_err(|e| anyhow!("Chrome binary not found: {e}"))
}

fn launch_opts_summary(opts: &browser::LaunchOptions) -> String {
    let chrome = opts
        .path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "unset".to_string());
    let profile = opts
        .user_data_dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "temp".to_string());
    format!(
        "chrome={chrome}, headless={}, profile={profile}",
        opts.headless
    )
}

fn build_launch_options(
    headless: bool,
    profile_dir: Option<PathBuf>,
) -> Result<browser::LaunchOptions<'static>> {
    let chrome_path = resolve_chrome_path()?;
    Log::dev(format!(
        "[Browser] chrome binary: {}",
        chrome_path.display()
    ));
    let mut builder = browser::LaunchOptionsBuilder::default();
    builder.headless(headless);
    // Desktop workers launch many browser sessions. Chrome/Windows chooses a
    // free ephemeral port and the library makes one bounded startup attempt,
    // instead of spawning 11 processes against a locked profile (8000..9000).
    builder.port(Some(0));
    builder.path(Some(chrome_path));
    builder.window_size(Some((1920, 1080)));
    builder.idle_browser_timeout(Duration::from_secs(3600));
    builder.user_data_dir(profile_dir);
    let mut chrome_args = vec![
        OsStr::new("--disable-blink-features=AutomationControlled"),
        OsStr::new("--disable-infobars"),
        OsStr::new("--no-sandbox"),
        OsStr::new("--disable-background-networking"),
        OsStr::new("--disable-preconnect"),
        OsStr::new("--dns-prefetch-disable"),
        OsStr::new("--disable-features=PrefetchPrivacyProxy,IpProtectionProxyOverride,IpProtectionIncognito,IpProtectionAuth"),
        OsStr::new("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"),
    ];
    if headless {
        #[cfg(windows)]
        chrome_args.push(OsStr::new("--window-position=-10000,-10000"));
    }
    builder.args(chrome_args);
    builder.ignore_default_args(vec![OsStr::new("--enable-automation")]);
    builder.build().context("invalid browser launch options")
}

pub fn launch_browser_with_cookies(url: &str, headless: bool) -> Result<BrowserSession> {
    let cookie_params = load_cookie_params()?;
    let profile_path = tiktok_profile_path();
    Log::dev("browser: launch".to_string());
    fs::create_dir_all(&profile_path)?;
    let profile_dir = Some(profile_path.clone());
    Log::dev(format!(
        "[Browser] state={} profile={} cookies_to_inject={}",
        state_dir().display(),
        profile_path.display(),
        cookie_params.len()
    ));

    let launch_opts = build_launch_options(headless, profile_dir)?;

    let logged_browser = LoggedBrowser::launch(
        launch_opts,
        headless,
        profile_path.display().to_string(),
        "poll",
        url,
    )?;
    Log::info(format!(
        "browser session starting: reason=poll cookies_to_inject={}",
        cookie_params.len()
    ));
    let tab = logged_browser
        .inner()
        .new_tab()
        .context("Failed to open new browser tab for TikTok session")?;
    tab.set_user_agent(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        Some("en-US,en;q=0.9"),
        None,
    )
    .context("Failed to set TikTok user agent on tab")?;

    // WARNING: Do not change cookie injection logic without extensive testing.
    // TikTok auth is fragile; saved_cookies.json reinjection on every poll session
    // is the known-good path. Preferring the Chrome profile alone has caused missed
    // detections and stale sessions in production.
    let inject_from_file = !cookie_params.is_empty();
    if inject_from_file {
        tab.navigate_to(url)
            .with_context(|| format!("Failed to navigate to {} before cookie injection", url))?;
        tab.wait_until_navigated()
            .with_context(|| format!("Timed out waiting for {} before cookie injection", url))?;
        std::thread::sleep(Duration::from_millis(500));
        inject_cookies(&tab, cookie_params, url)?;
        // Reload the existing page after injection instead of navigating to the
        // identical URL. TikTok's SPA can suppress the navigation event for a
        // same-URL navigate, leaving a healthy page stuck in our wait.
        tab.reload(false, None)
            .with_context(|| format!("Failed to reload {} after cookie injection", url))?;
        tab.wait_for_element_with_custom_timeout("body", Duration::from_secs(20))
            .with_context(|| format!("Timed out waiting for {} after cookie injection", url))?;
    } else {
        tab.navigate_to(url)
            .with_context(|| format!("Failed to navigate TikTok tab to URL: {}", url))
            .map_err(|e| {
                Log::dev(format!("[Browser] navigate_to error for {}: {:#}", url, e));
                e
            })?;
        tab.wait_until_navigated()
            .with_context(|| format!("Timed out waiting for navigation to {}", url))?;
    }

    std::thread::sleep(Duration::from_secs(2));

    if inject_from_file {
        let applied = tab.get_cookies().context("get_cookies after launch")?;
        if !has_session_cookie(&applied) {
            return Err(anyhow!(
                "session cookies not present after launch — run `cargo run login` to refresh login (state: {})",
                state_dir().display()
            ));
        }
    }

    Log::info("browser session ready: reason=poll".to_string());
    Ok(BrowserSession {
        tab: Some(tab),
        browser: Some(logged_browser),
    })
}

/// A deliberately separate, cookie-free headless browser for SnapTik.  The
/// authenticated TikTok browser remains open for discovery while this one
/// follows SnapTik's public HD download flow.
pub fn launch_snaptik_downloader(headless: bool) -> Result<BrowserSession> {
    const SNAPTIK_URL: &str = "https://snaptik.app/en3";
    let profile_path = snaptik_profile_path();
    fs::create_dir_all(&profile_path)?;
    let launch_opts = build_launch_options(headless, Some(profile_path.clone()))?;
    let logged_browser = LoggedBrowser::launch(
        launch_opts,
        headless,
        profile_path.display().to_string(),
        "snaptik-downloader",
        SNAPTIK_URL,
    )?;
    let tab = logged_browser
        .inner()
        .new_tab()
        .context("open SnapTik downloader tab")?;
    tab.set_user_agent(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        Some("en-US,en;q=0.9"),
        None,
    )?;
    tab.navigate_to(SNAPTIK_URL).context("open SnapTik")?;
    tab.wait_for_element_with_custom_timeout("body", Duration::from_secs(30))
        .context("wait for SnapTik")?;
    Log::info(format!(
        "browser session ready: reason=snaptik-downloader headless={headless}"
    ));
    Ok(BrowserSession {
        tab: Some(tab),
        browser: Some(logged_browser),
    })
}

/// Launches a cookie-free provider browser without competing for the live
/// authenticated TikTok profile. Discovery keeps that profile open while it
/// drains its newly found queue, so reusing it here can leave Chrome waiting on
/// the profile lock indefinitely.
pub fn launch_public_downloader(url: &str, headless: bool) -> Result<BrowserSession> {
    let profile_path = public_downloader_profile_path();
    fs::create_dir_all(&profile_path)?;
    let launch_opts = build_launch_options(headless, Some(profile_path.clone()))?;
    let logged_browser = LoggedBrowser::launch(
        launch_opts,
        headless,
        profile_path.display().to_string(),
        "public-downloader",
        url,
    )?;
    let tab = logged_browser
        .inner()
        .new_tab()
        .context("open public downloader tab")?;
    tab.set_user_agent(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        Some("en-US,en;q=0.9"),
        None,
    )?;
    tab.navigate_to(url).context("open public downloader")?;
    tab.wait_for_element_with_custom_timeout("body", Duration::from_secs(30))
        .context("wait for public downloader")?;
    Log::info(format!(
        "browser session ready: reason=public-downloader headless={headless}"
    ));
    Ok(BrowserSession {
        tab: Some(tab),
        browser: Some(logged_browser),
    })
}

pub fn launch_browser_without_cookies(url: &str, headless: bool) -> Result<BrowserSession> {
    Log::dev("browser: launch".to_string());
    Log::dev(format!(
        "[Browser] state={} profile={}",
        state_dir().display(),
        tiktok_profile_path().display(),
    ));

    let profile_path = tiktok_profile_path();
    fs::create_dir_all(&profile_path)?;
    let launch_opts = build_launch_options(headless, Some(profile_path.clone()))?;

    let logged_browser = LoggedBrowser::launch(
        launch_opts,
        headless,
        profile_path.display().to_string(),
        "login",
        url,
    )?;
    Log::info("browser session starting: reason=login".to_string());
    let tab = logged_browser
        .inner()
        .new_tab()
        .context("Failed to open new browser tab for TikTok session")?;
    tab.set_user_agent(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        Some("en-US,en;q=0.9"),
        None,
    )
    .context("Failed to set TikTok user agent on tab")?;
    tab.navigate_to(url)
        .with_context(|| format!("Failed to navigate TikTok tab to URL: {}", url))
        .map_err(|e| {
            Log::dev(format!("[Browser] navigate_to error for {}: {:#}", url, e));
            e
        })?;
    tab.wait_until_navigated()
        .with_context(|| format!("Timed out waiting for navigation to {}", url))?;

    std::thread::sleep(Duration::from_secs(2));

    Log::info("browser session ready: reason=login".to_string());
    Ok(BrowserSession {
        tab: Some(tab),
        browser: Some(logged_browser),
    })
}
pub fn scroll_to_bottom(session: &BrowserSession) -> Result<()> {
    loop {
        let reached_end: bool = session
            .tab()?
            .evaluate(
                r#"
                (function() {
                    const oldHeight = document.body.scrollHeight;
                    window.scrollTo(0, oldHeight);

                    return new Promise((resolve) => {
                        setTimeout(() => {
                            const newHeight = document.body.scrollHeight;
                            const isAtBottom = window.innerHeight + window.scrollY >= newHeight - 10;
                            resolve(newHeight === oldHeight || isAtBottom);
                        }, 1500);
                    });
                })()
                "#,
                true,
            )
            .context("Failed to evaluate scroll script")?
            .value
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        dump_html_if_dev(session, "scroll-to-bottom");

        if reached_end {
            std::thread::sleep(Duration::from_millis(500));
            break;
        }
    }
    Ok(())
}
pub fn scroll_x_times(x: u32, session: &BrowserSession) -> Result<()> {
    let mut loop_count = 0;
    loop {
        if loop_count > x {
            return Ok(());
        }
        let reached_end: bool = session
            .tab()?
            .evaluate(
                r#"
                (function() {
                    const oldHeight = document.body.scrollHeight;
                    window.scrollTo(0, oldHeight);

                    return new Promise((resolve) => {
                        // Wait for potential network/DOM update
                        setTimeout(() => {
                            const newHeight = document.body.scrollHeight;
                            const isAtBottom = window.innerHeight + window.scrollY >= newHeight - 10;

                            // Done if height didn't change OR we are physically at the bottom
                            resolve(newHeight === oldHeight || isAtBottom);
                        }, 1500); // Increased to 1.5s for TikTok's slow loading
                    });
                })()
                "#,
                true,
            )
            .context("Failed to evaluate scroll script")?
            .value
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        dump_html_if_dev(session, &format!("scroll-pass-{loop_count}"));

        if reached_end {
            std::thread::sleep(Duration::from_millis(500));
            break;
        }
        loop_count += 1;
    }
    Ok(())
}
