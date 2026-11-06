use crate::browser::{launch_browser_without_cookies, navigate_to_fav};
use crate::db::video::{append_videos, load_all, save_all};
use crate::{
    browser::{
        clear_tiktok_profile, click_refresh_if_present, cookie_params_have_session,
        cookie_to_param, load_cookie_params, navigate_to_profile_via_search, save_cookies,
        scroll_x_times, BrowserSession,
    },
    db::{logger::Log, video::Video},
};
use anyhow::{anyhow, Context, Result};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    io,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub async fn login() -> Result<()> {
    let cookies = load_cookie_params()?;
    if !cookies.is_empty() {
        println!("We Already have Cookies");
        println!("continuing will wipe current cookies");
        println!("Press Enter To Continue:");
        let mut asd = String::new();
        // The desktop cancels by closing stdin so this browser can drop cleanly.
        // Interactive terminal Enter still follows the original login flow.
        if io::stdin().read_line(&mut asd)? == 0 {
            return Err(anyhow!("Sign-in cancelled"));
        }
        clear_tiktok_profile()?;
    }

    let session = launch_browser_without_cookies("https://www.tiktok.com/login/qrcode", false)?;
    println!("Log in in the browser window, then wait until you see your feed.");
    println!("Press Enter here to save your cookies.");
    let mut asd = String::new();
    // EOF is cancellation, not permission to save an unfinished desktop login.
    if io::stdin().read_line(&mut asd)? == 0 {
        return Err(anyhow!("Sign-in cancelled"));
    }

    session
        .tab()?
        .navigate_to("https://www.tiktok.com")
        .context("navigate to tiktok.com before saving cookies")?;
    session
        .tab()?
        .wait_until_navigated()
        .context("timed out waiting for tiktok.com after login")?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let cookies = cookie_to_param(session.tab()?.get_cookies().context("get_cookies")?);
    if cookies.is_empty() {
        return Err(anyhow::anyhow!(
            "no tiktok cookies found in browser — finish logging in and try again"
        ));
    }
    if !cookie_params_have_session(&cookies) {
        return Err(anyhow::anyhow!(
            "session cookies missing — make sure you are fully logged in before pressing Enter"
        ));
    }
    save_cookies(&cookies)?;
    let path = crate::browser::cookies_path()?;
    println!("Saved {} TikTok cookies to {}", cookies.len(), path);
    println!("You can now run `cargo run` to start the default watcher.");
    Ok(())
}

pub fn scrolls_per_pass(pass: u32) -> u32 {
    const CAP: u32 = 800;
    match pass {
        1 => 3,
        2 => 12,
        p => {
            let exp = (p - 3) as i32;
            let v = 30.0 * 3.0_f64.powi(exp);
            (v.round() as u32).clamp(30, CAP)
        }
    }
}

/// Removes selected IDs from the Favorites cache without touching downloaded
/// media.  The next normal poll must see those cards on TikTok again, allowing
/// the ordinary download/hardlink flow to handle them.
pub fn reset_favorite_cache(ids: &[i64]) -> Result<usize> {
    let mut seen = load_all()?;
    let requested: HashSet<i64> = ids.iter().copied().collect();
    let favorites = seen.entry("favorite".to_string()).or_default();
    let before = favorites.len();
    favorites.retain(|video| !requested.contains(&video.id));
    let removed = before - favorites.len();
    save_all(&seen)?;
    Log::info(format!(
        "Favorites cache reset for {} requested ID(s); removed {removed} cached favorite record(s)",
        requested.len()
    ));
    Ok(removed)
}

pub fn fetch_new_fav(
    session: &BrowserSession,
    seen: &mut HashMap<String, Vec<Video>>,
) -> Result<()> {
    let t0 = Instant::now();
    Log::dev("[fav] navigating to favorites".to_string());
    navigate_to_fav(&session)?;
    Log::dev(format!(
        "[fav] navigation done ({}ms)",
        t0.elapsed().as_millis()
    ));
    let mut existing_fav_ids: HashSet<i64> = seen
        .get("favorite")
        .map(|v| v.iter().map(|x| x.id).collect())
        .unwrap_or_default();
    Log::dev(format!(
        "[fav] scrolling ({} known favorites)",
        existing_fav_ids.len()
    ));
    let scroll_start = Instant::now();
    let scan = scroll_while_new_video(session, &mut existing_fav_ids, true, None, 0)?;
    if let Some(reason) = &scan.partial {
        Log::console(format!("Favorites — partial scan: {reason}"));
    }
    let new_vids = scan.videos;
    Log::dev(format!(
        "[fav] scroll done ({}ms)",
        scroll_start.elapsed().as_millis()
    ));
    if !new_vids.is_empty() {
        Log::info(format!("{} new favorite(s)", new_vids.len()));
    }
    let should_save = !new_vids.is_empty();
    let fav = seen.entry("favorite".to_string()).or_default();
    for vid in new_vids {
        fav.push(vid.to_owned());
    }
    if should_save {
        Log::dev("[fav] saving database".to_string());
        save_all(seen)?;
        Log::dev("[fav] database saved".to_string());
    }
    Ok(())
}

pub async fn fetch_new_videos(
    username: &str,
    session: &BrowserSession,
    seen: &mut HashMap<String, Vec<Video>>,
) -> Result<()> {
    Log::dev(format!(
        "[@{username}] starting search-first profile navigation"
    ));
    let t0 = Instant::now();
    navigate_to_profile_via_search(session, username)?;
    Log::dev(format!(
        "[@{username}] profile videos ready ({}ms)",
        t0.elapsed().as_millis()
    ));
    Log::dev(format!("[@{username}] checking for refresh button"));
    click_refresh_if_present(&session)?;
    let known = seen.get(username).map(|vids| vids.len()).unwrap_or(0);
    Log::dev(format!(
        "[@{username}] scrolling profile ({} known videos)",
        known
    ));
    let mut existing_ids = seen
        .get(username)
        .map(|vids| vids.iter().map(|vid| vid.id).collect())
        .unwrap_or_default();
    let scroll_start = Instant::now();
    // Ordinary polls stop at the first viewport of known posts. Once a day,
    // and right after a partial scan, look a few viewports deeper so posts a
    // previous scan missed are reconciled. IDs dedupe the overlap.
    let deep = reconcile_due(username, chrono::Utc::now());
    let deep_passes = if deep { PROFILE_RECONCILE_PASSES } else { 0 };
    let scan = scroll_while_new_video(&session, &mut existing_ids, false, Some(username), deep_passes)?;
    if let Some(reason) = &scan.partial {
        Log::console(format!("@{username} — partial scan: {reason}"));
    }
    if deep || scan.partial.is_some() {
        if let Err(error) = record_reconcile(username, scan.partial.is_none().then(chrono::Utc::now)) {
            Log::error(format!("@{username} reconciliation time not saved: {error:#}"));
        }
    }
    let new_vids = scan.videos;
    Log::dev(format!(
        "[@{username}] scroll done ({}ms)",
        scroll_start.elapsed().as_millis()
    ));
    if !new_vids.is_empty() {
        Log::info(format!("@{username}: {} new video(s)", new_vids.len()));
    }
    let should_save = !new_vids.is_empty();
    append_videos(seen, username, &new_vids);
    if should_save {
        Log::dev(format!(
            "[@{username}] saving {} new to database",
            new_vids.len()
        ));
        save_all(seen)?;
        Log::dev(format!("[@{username}] database saved"));
    }
    Ok(())
}

const PROFILE_RECONCILE_PASSES: u32 = 3;
const PROFILE_RECONCILE_SCROLLS: u32 = 12;
const PROFILE_RECONCILE_HOURS: i64 = 24;

fn reconcile_file() -> std::path::PathBuf {
    crate::db::state_dir().join("profile_reconcile.json")
}

fn load_reconcile() -> HashMap<String, Option<chrono::DateTime<chrono::Utc>>> {
    crate::db::read_bytes(reconcile_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn is_reconcile_due(last: Option<&Option<chrono::DateTime<chrono::Utc>>>, now: chrono::DateTime<chrono::Utc>) -> bool {
    match last {
        // Never reconciled: start with ordinary polls and schedule a deep pass.
        None => false,
        // A partial scan cleared the time: reconcile on the next visit.
        Some(None) => true,
        Some(Some(at)) => now - *at >= chrono::Duration::hours(PROFILE_RECONCILE_HOURS),
    }
}

fn reconcile_due(username: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    let records = load_reconcile();
    if !records.contains_key(username) {
        // Count from the first ordinary scan instead of deep-scanning every
        // creator at once after an update.
        let _ = record_reconcile(username, Some(now));
        return false;
    }
    is_reconcile_due(records.get(username), now)
}

/// `None` marks a reconciliation as owed (after a partial scan).
fn record_reconcile(username: &str, at: Option<chrono::DateTime<chrono::Utc>>) -> Result<()> {
    let mut records = load_reconcile();
    records.insert(username.to_string(), at);
    crate::db::atomic_write_text(&reconcile_file(), &serde_json::to_string_pretty(&records)?)
}

/// Discovery result. `partial` explains why older posts may not have been
/// reached; the videos found are still kept and queued.
pub struct ScanResult {
    pub videos: Vec<Video>,
    pub partial: Option<String>,
}

pub fn scroll_while_new_video(
    session: &BrowserSession,
    existing_ids: &mut HashSet<i64>,
    is_fav: bool,
    creator: Option<&str>,
    profile_deep_passes: u32,
) -> Result<ScanResult> {
    // Favorites are not reliably ordered newest-first.  Once the first viewport
    // consists entirely of cached cards, continue through a few more viewport
    // loads before deciding there is nothing new.  Profiles retain their
    // ordered-grid early exit so ordinary account polls stay lightweight.
    const FAVORITE_KNOWN_ONLY_PASS_LIMIT: u32 = 5;
    // Never let a Favorites poll inherit the exponentially growing profile
    // scroll budget. TikTok's favorites grid is intentionally sampled across
    // polls so one recheck cannot turn into hundreds of rapid scrolls.
    const FAVORITE_PASS_LIMIT: u32 = 12;
    const FAVORITE_SCROLLS_PER_PASS: u32 = 12;
    let label = if is_fav { "fav" } else { "profile" };
    let mut pass = 0u32;
    let mut known_only_passes = 0u32;
    let mut new_vids: Vec<Video> = vec![];
    let mut partial = None;
    loop {
        if is_fav && pass >= FAVORITE_PASS_LIMIT {
            Log::dev(format!(
                "[scroll/fav] reached bounded {FAVORITE_PASS_LIMIT}-pass scan limit ({} total new)",
                new_vids.len()
            ));
            partial = Some(format!("stopped at the {FAVORITE_PASS_LIMIT}-pass Favorites limit"));
            break;
        }
        pass += 1;
        let pass_start = Instant::now();
        Log::dev(format!("[scroll/{label}] pass {pass}: reading page HTML"));
        // A profile's first viewport is enough to safely queue newly posted
        // videos. TikTok occasionally leaves the DevTools `get_content` call
        // hanging immediately after a scroll even though that first viewport
        // was parsed successfully. Do not throw away those already-discovered
        // videos just because the optional deeper scan cannot continue.
        let html = match get_content_with_timeout(session, Duration::from_secs(12)) {
            Ok(html) => html,
            // Desktop reconciliation also scrolls past known posts. A later
            // timeout must preserve that valid first viewport even with no new
            // IDs; otherwise the same optional deep scan fails every poll.
            Err(error) if pass > 1 => {
                Log::info(format!(
                    "[scroll/{label}] pass {pass}: partial scan after finding {} new video(s); preserving the completed viewport(s): {error:#}",
                    new_vids.len()
                ));
                partial = Some(format!(
                    "page stopped responding after {} new video(s); older posts were not checked",
                    new_vids.len()
                ));
                break;
            }
            Err(error) => return Err(error).context("get_content with timeout"),
        };
        let mut page_vids = videos_from_html(&html)?;
        if let Some(creator) = creator {
            let dropped = retain_creator_posts(&mut page_vids, creator);
            if dropped > 0 {
                Log::dev(format!(
                    "[scroll/{label}] pass {pass}: ignored {dropped} link(s) to other creators' posts"
                ));
            }
        }
        let found_vids: Vec<Video> = page_vids
            .into_iter()
            .filter(|vid| !existing_ids.contains(&vid.id))
            .collect();
        let mut new_count = 0u32;
        for vid in &found_vids {
            if existing_ids.contains(&vid.id) {
                continue;
            }
            new_count += 1;
            let mut vid = vid.clone();
            vid.is_fav = is_fav;
            existing_ids.insert(vid.id);
            new_vids.push(vid.to_owned());
        }
        if new_count == 0 {
            if is_fav && known_only_passes < FAVORITE_KNOWN_ONLY_PASS_LIMIT {
                known_only_passes += 1;
                Log::dev(format!(
                    "[scroll/fav] pass {pass}: only known cards; continuing {known_only_passes}/{FAVORITE_KNOWN_ONLY_PASS_LIMIT} before stopping"
                ));
                scroll_x_times(1, session)?;
                continue;
            }
            if !is_fav && known_only_passes < profile_deep_passes {
                known_only_passes += 1;
                Log::dev(format!(
                    "[scroll/profile] pass {pass}: reconciliation; continuing past known posts {known_only_passes}/{profile_deep_passes}"
                ));
                scroll_x_times(PROFILE_RECONCILE_SCROLLS, session)?;
                continue;
            }
            Log::dev(format!(
                "[scroll/{label}] pass {pass}: no new items, done ({}ms, {} total new)",
                pass_start.elapsed().as_millis(),
                new_vids.len()
            ));
            break;
        }
        let scroll_amount = if is_fav {
            FAVORITE_SCROLLS_PER_PASS
        } else {
            scrolls_per_pass(pass)
        };
        Log::dev(format!(
            "[scroll/{label}] pass {pass}: {new_count} new, scrolling {scroll_amount}x ({}ms parse)",
            pass_start.elapsed().as_millis()
        ));
        let scroll_start = Instant::now();
        scroll_x_times(scroll_amount, session)?;
        Log::dev(format!(
            "[scroll/{label}] pass {pass}: scroll finished ({}ms)",
            scroll_start.elapsed().as_millis()
        ));
    }
    Ok(ScanResult { videos: new_vids, partial })
}

fn get_content_with_timeout(session: &BrowserSession, timeout: Duration) -> Result<String> {
    let tab = session.tab()?.clone();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = crate::browser::page_html(&tab).context("get_content");
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(anyhow!(
            "timed out after {}s waiting for page HTML",
            timeout.as_secs()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(anyhow!("content worker thread disconnected"))
        }
    }
}

/// Profile pages also link other creators' posts (suggestions, reposts).
/// Keep only posts whose URL author is the creator being scanned, so they are
/// never archived under the wrong creator. Returns how many were dropped.
fn retain_creator_posts(videos: &mut Vec<Video>, creator: &str) -> usize {
    let before = videos.len();
    videos.retain(|video| video.username.eq_ignore_ascii_case(creator));
    before - videos.len()
}

//v1
pub fn videos_from_html(html: &str) -> Result<Vec<Video>> {
    let re = Regex::new(r#"/@([\w.]+)/video/(\d+)"#)?;
    let mut for_ret: Vec<Video> = Vec::new();
    let junk_ids: [i64; 4] = [
        7000000000000000001,
        7000000000000000002,
        7000000000000000003,
        7000000000000000004,
    ];
    for cap in re.captures_iter(html) {
        let username = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let id: i64 = cap
            .get(2)
            .ok_or_else(|| anyhow!("missing video id"))?
            .as_str()
            .parse()
            .context("parse video id")?;
        if junk_ids.contains(&id) {
            continue;
        }
        for_ret.push(Video::new(
            format!("https://www.tiktok.com/@{}/video/{}", username, id),
            id,
            username.to_string(),
        ));
    }

    Ok(for_ret)
}

#[cfg(test)]
mod creator_scope_tests {
    use super::*;

    #[test]
    fn profile_scans_keep_only_the_scanned_creators_posts() {
        let html = r#"<a href="/@Creator/video/7000000000000000001"></a>
            <a href="/@someone_else/video/7000000000000000002"></a>
            <a href="/@creator/video/7000000000000000003"></a>"#;
        let mut videos = videos_from_html(html).unwrap();
        assert_eq!(retain_creator_posts(&mut videos, "creator"), 1);
        let ids: Vec<i64> = videos.iter().map(|v| v.id).collect();
        assert_eq!(ids, [7000000000000000001, 7000000000000000003]);
    }
}

#[cfg(test)]
mod reconcile_tests {
    use super::*;
    use chrono::{Duration, Utc};

    #[test]
    fn deeper_reconciliation_runs_daily_and_after_partial_scans() {
        let now = Utc::now();
        assert!(!is_reconcile_due(None, now));
        assert!(is_reconcile_due(Some(&None), now));
        assert!(!is_reconcile_due(Some(&Some(now - Duration::hours(2))), now));
        assert!(is_reconcile_due(Some(&Some(now - Duration::hours(25))), now));
    }
}
