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
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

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
        let browser = match Browser::new(opts.clone()) {
            Ok(browser) => browser,
            Err(e) => {
                let err_str = format!("{e:#}");
                Log::info(format!(
                    "browser launch failed: reason={reason} headless={headless} profile={profile} url={url} ({summary}): {err_str}"
                ));
                if err_str.contains("no available ports between") {
                    match critical_recovery::kill_archiver_chrome() {
                        Ok(killed) => Log::info(format!(
                            "port exhaustion on launch: killed {killed} stale Chrome process(es), retrying"
                        )),
                        Err(kill_err) => Log::error(format!(
                            "port exhaustion on launch: failed to kill stale Chrome: {kill_err:#}"
                        )),
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    Browser::new(opts).map_err(|retry_e| {
                        anyhow!(
                            "headless_chrome Browser::new failed after Chrome cleanup ({summary}): {retry_e:#}"
                        )
                    })?
                } else {
                    return Err(anyhow!(
                        "headless_chrome Browser::new failed ({summary}): {err_str}"
                    ));
                }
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
                let _ = cmd.output();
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

    pub fn video_candidates(&self, video_url: &str, video_id: i64) -> Result<Vec<VideoCandidate>> {
        const HANDLER_NAME: &str = "tta-browser-video-candidates";
        const PLAYBACK_WAIT: Duration = Duration::from_secs(6);

        let tab = self.tab()?;
        let observed = Arc::new(Mutex::new(Vec::<VideoCandidate>::new()));
        let observed_for_handler = Arc::clone(&observed);
        let _ = tab.deregister_response_handling(HANDLER_NAME);
        tab.register_response_handling(
            HANDLER_NAME,
            Box::new(move |event, _fetch_body| {
                let response = event.response;
                let mime = response.mime_type.to_ascii_lowercase();
                let url = response.url;
                let looks_like_video = mime.starts_with("video/")
                    || url.contains("/video/tos/")
                    || url.contains("video_id=")
                    || url.contains("mime_type=video");
                if response.status >= 200 && response.status < 400 && looks_like_video {
                    if let Ok(mut candidates) = observed_for_handler.lock() {
                        candidates.push(VideoCandidate {
                            url,
                            mime_type: mime,
                            source: "network",
                        });
                    }
                }
            }),
        )?;

        let capture_result = (|| -> Result<()> {
            Log::info(format!(
                "browser download: opening video {video_id} in authenticated tab"
            ));
            tab.navigate_to(video_url)
                .with_context(|| format!("navigate to video {video_id}"))?;
            tab.wait_until_navigated()
                .with_context(|| format!("wait for video {video_id} navigation"))?;
            tab.wait_for_element_with_custom_timeout("video", Duration::from_secs(20))
                .with_context(|| format!("wait for playable video element {video_id}"))?;
            tab.evaluate(
                r#"
                (async function() {
                    const videos = Array.from(document.querySelectorAll('video'));
                    for (const video of videos) {
                        video.muted = true;
                        try { await video.play(); } catch (_) {}
                    }
                    return videos.length;
                })()
                "#,
                true,
            )
            .with_context(|| format!("start video {video_id} playback"))?;
            std::thread::sleep(PLAYBACK_WAIT);

            let dom_urls = tab
                .evaluate(
                    r#"
                    (function() {
                        const urls = [];
                        for (const video of document.querySelectorAll('video')) {
                            for (const value of [video.currentSrc, video.src]) {
                                if (typeof value === 'string' && value.startsWith('https://')) urls.push(value);
                            }
                            for (const source of video.querySelectorAll('source')) {
                                if (typeof source.src === 'string' && source.src.startsWith('https://')) urls.push(source.src);
                            }
                        }
                        return Array.from(new Set(urls));
                    })()
                    "#,
                    true,
                )
                .with_context(|| format!("read video element sources for {video_id}"))?
                .value
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();

            if let Ok(mut candidates) = observed.lock() {
                for value in dom_urls {
                    if let Some(url) = value.as_str() {
                        candidates.push(VideoCandidate {
                            url: url.to_string(),
                            mime_type: "video/mp4".to_string(),
                            source: "video-element",
                        });
                    }
                }
            }
            Ok(())
        })();
        let _ = tab.deregister_response_handling(HANDLER_NAME);
        capture_result?;

        let mut candidates = observed
            .lock()
            .map_err(|_| anyhow!("video candidate collector was poisoned"))?
            .clone();
        candidates.retain(|candidate| candidate.url.starts_with("https://"));
        candidates.sort_by_key(|candidate| {
            if candidate.source == "video-element" {
                0
            } else {
                1
            }
        });
        let mut seen = HashSet::new();
        candidates.retain(|candidate| seen.insert(candidate.url.clone()));
        if candidates.is_empty() {
            return Err(anyhow!(
                "video {video_id} played but no downloadable HTTPS media source was observed"
            ));
        }
        Log::dev(format!(
            "[browser-download] video {video_id}: collected {} media candidate(s)",
            candidates.len()
        ));
        Ok(candidates)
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
    let t0 = Instant::now();
    Log::dev("[fav] opening profile".to_string());
    session
        .tab()?
        .wait_for_element(r#"[data-e2e="nav-profile"]"#)
        .context("wait for nav-profile")?
        .click()
        .context("click nav-profile")?;
    std::thread::sleep(Duration::from_secs(1));
    Log::dev("[fav] opening favorites tab".to_string());
    session
        .tab()?
        .wait_for_xpath(r#"//span[text()="Favorites"]/ancestor::p[@role="tab"]"#)
        .context("wait for Favorites tab")?
        .click()
        .context("click Favorites tab")?;
    std::thread::sleep(Duration::from_secs(1));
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
    let content = fs::read_to_string(&path)?;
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

    if let Ok(meta) = fs::metadata(&cookies_path) {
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
    let content = match fs::read_to_string(path) {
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
        tab.navigate_to(url)
            .with_context(|| format!("Failed to navigate to {} after cookie injection", url))?;
        tab.wait_until_navigated()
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

        if reached_end {
            std::thread::sleep(Duration::from_millis(500));
            break;
        }
        loop_count += 1;
    }
    Ok(())
}
