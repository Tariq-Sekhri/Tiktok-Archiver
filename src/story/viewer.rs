//! Live Story viewer adapter over the existing signed-in browser session.
use super::selectors;
use super::traverse::{StoryViewer, ViewerSnapshot};
use crate::browser::{dump_html_if_dev, navigate_to_profile_via_search, BrowserSession};
use crate::db::logger::Log;
use anyhow::{anyhow, Context, Result};
use std::time::{Duration, Instant};

const OPEN_WAIT: Duration = Duration::from_secs(8);
const CLOSE_WAIT: Duration = Duration::from_secs(8);

pub struct BrowserViewer<'a> {
    session: &'a BrowserSession,
    started: Instant,
}

impl<'a> BrowserViewer<'a> {
    pub fn new(session: &'a BrowserSession) -> Self {
        Self { session, started: Instant::now() }
    }

    fn eval_bool(&self, script: &str) -> Result<bool> {
        Ok(self.session.tab()?.evaluate(script, false)?.value.and_then(|v| v.as_bool()).unwrap_or(false))
    }

    pub fn pause(&self) {
        if let Err(error) = self.eval_bool(&selectors::pause_script()) {
            Log::dev(format!("[stories] pause failed: {error:#}"));
        }
    }
}

impl StoryViewer for BrowserViewer<'_> {
    fn snapshot(&mut self) -> Result<ViewerSnapshot> {
        let raw = self
            .session
            .tab()?
            .evaluate(&selectors::snapshot_script(), false)
            .context("read Story viewer card")?
            .value
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| anyhow!("Story viewer snapshot returned nothing"))?;
        serde_json::from_str(&raw).context("parse Story viewer snapshot")
    }

    fn previous(&mut self) -> Result<bool> {
        if self.eval_bool(&selectors::click_previous_script())? {
            return Ok(true);
        }
        // Keyboard navigation is the viewer's accessible fallback.
        self.session.tab()?.press_key("ArrowLeft")?;
        Ok(true)
    }

    fn next(&mut self) -> Result<bool> {
        if self.eval_bool(&selectors::click_next_script())? {
            return Ok(true);
        }
        self.session.tab()?.press_key("ArrowRight")?;
        Ok(true)
    }

    fn wait(&mut self, duration: Duration) {
        std::thread::sleep(duration);
        // Re-pause after each transition; auto-advance resumes on new cards.
        self.pause();
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

pub enum OpenResult {
    Opened,
    /// The avatar exists but clicking it showed no viewer.
    NoStories,
}

fn wait_until(session: &BrowserSession, script: &str, expected: bool, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let value = session.tab()?.evaluate(script, false)?.value.and_then(|v| v.as_bool()).unwrap_or(false);
        if value == expected {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Open the Story viewer from the already-loaded creator profile.
pub fn open_viewer(session: &BrowserSession, username: &str) -> Result<OpenResult> {
    let tab = session.tab()?;
    // Profile hydration: the avatar renders with the profile header.
    tab.wait_for_element_with_custom_timeout("[data-e2e=\"user-avatar\"]", Duration::from_secs(15))
        .with_context(|| format!("wait for @{username} profile avatar"))?;
    let raw = tab
        .evaluate(&selectors::open_from_avatar_script(), false)?
        .value
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let clicked: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    if clicked["found"] != true {
        return Err(anyhow!("@{username} profile avatar was not found"));
    }
    Log::dev(format!("[stories] @{username}: avatar clicked (pointer cursor: {})", clicked["pointer"]));
    if wait_until(session, &selectors::viewer_open_script(), true, OPEN_WAIT)? {
        dump_html_if_dev(session, &format!("stories-{username}-viewer-open"));
        return Ok(OpenResult::Opened);
    }
    dump_html_if_dev(session, &format!("stories-{username}-no-viewer"));
    // An avatar without Stories may open an enlarged-photo dialog instead.
    let _ = tab.press_key("Escape");
    restore_profile(session, username)?;
    Ok(OpenResult::NoStories)
}

/// Close the viewer and make sure the creator profile is showing again.
/// Runs on success and error paths.
pub fn close_viewer(session: &BrowserSession, username: &str) -> Result<()> {
    let open = selectors::viewer_open_script();
    if wait_until(session, &open, true, Duration::ZERO)? {
        let clicked = session.tab()?.evaluate(&selectors::close_viewer_script(), false)?.value.and_then(|v| v.as_bool()).unwrap_or(false);
        if !clicked {
            session.tab()?.press_key("Escape")?;
        }
        if !wait_until(session, &open, false, CLOSE_WAIT)? {
            Log::dev(format!("[stories] @{username}: viewer did not close; leaving through history"));
            session.tab()?.evaluate("history.back()", false)?;
            wait_until(session, &open, false, CLOSE_WAIT)?;
        }
    }
    restore_profile(session, username)
}

fn restore_profile(session: &BrowserSession, username: &str) -> Result<()> {
    let wanted = serde_json::to_string(&format!("/@{username}").to_lowercase())?;
    let on_profile = format!("location.pathname.toLowerCase().replace(/\\/$/, '') === {wanted}");
    if wait_until(session, &on_profile, true, Duration::from_secs(3))? {
        return Ok(());
    }
    Log::dev(format!("[stories] @{username}: reopening the profile after the viewer"));
    navigate_to_profile_via_search(session, username).with_context(|| format!("restore @{username} profile after Stories"))
}

/// Fetch the exact item detail JSON through the page. Returns (HTTP status, body).
pub fn fetch_item_detail(session: &BrowserSession, story_id: &str) -> Result<(u16, String)> {
    let raw = session
        .tab()?
        .evaluate(&selectors::item_detail_script(story_id), true)
        .context("fetch Story item detail")?
        .value
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| anyhow!("Story item detail returned nothing"))?;
    let value: serde_json::Value = serde_json::from_str(&raw)?;
    let status = value["status"].as_u64().unwrap_or(0) as u16;
    if status == 0 {
        return Err(anyhow!("Story item detail request failed: {}", value["error"].as_str().unwrap_or("unknown")));
    }
    Ok((status, value["body"].as_str().unwrap_or_default().to_string()))
}

/// Cookie header for TikTok media hosts. Never logged.
pub fn media_cookie_header(session: &BrowserSession) -> Result<String> {
    Ok(session
        .tab()?
        .get_cookies()?
        .into_iter()
        .filter(|c| c.domain.trim_start_matches('.').ends_with("tiktok.com"))
        .map(|c| format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; "))
}
