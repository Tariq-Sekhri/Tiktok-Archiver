//! Every TikTok Story DOM selector lives here so live markup changes have one
//! place to update. Generated CSS class names are never matched exactly; the
//! inline-style arrow selectors are historical fallbacks only.
//!
//! These selectors come from earlier observation of the signed-in web viewer
//! and still need live re-verification (see the Story notes in the README).

pub const PLAYER: &str = "#stories-player";

/// Shared helpers injected into each script.
const PRELUDE: &str = r#"
const player = document.querySelector('main#stories-player') || document.querySelector('#stories-player');
const visible = (el) => {
  if (!el) return false;
  const r = el.getBoundingClientRect();
  return r.width > 1 && r.height > 1 && r.right > 0 && r.bottom > 0 && r.left < innerWidth && r.top < innerHeight;
};
const inClone = (el) => !!el.closest('.swiper-slide-duplicate');
const currentCard = () => {
  if (!player) return null;
  const cards = [...player.querySelectorAll('section[id^="media-card-"]')].filter((c) => !inClone(c) && visible(c));
  const active = cards.find((c) => c.closest('.swiper-slide-active'));
  if (active) return active;
  const cx = innerWidth / 2, cy = innerHeight / 2;
  const dist = (c) => { const r = c.getBoundingClientRect(); return Math.hypot(r.left + r.width / 2 - cx, r.top + r.height / 2 - cy); };
  return cards.sort((a, b) => dist(a) - dist(b))[0] || null;
};
const firstMatch = (selectors, root) => {
  for (const s of selectors) {
    const el = [...(root || document).querySelectorAll(s)].find((e) => visible(e) && !inClone(e));
    if (el) return el;
  }
  return null;
};
const NEXT = [
  '#stories-player button[aria-label*="next" i]',
  '#stories-player [data-e2e*="story-next"]',
  '#stories-player button[style*="inset-inline-end: -3rem"]',
];
const PREVIOUS = [
  '#stories-player button[aria-label*="previous" i]',
  '#stories-player [data-e2e*="story-prev"]',
  '#stories-player button[style*="inset-inline-start: -3rem"]',
];
"#;

/// Snapshot of the current card: identity and media captured in one read.
pub fn snapshot_script() -> String {
    format!(
        r#"(() => {{ {PRELUDE}
  if (!player || !visible(player)) return JSON.stringify({{ inViewer: false }});
  const card = currentCard();
  const idFrom = (text) => {{ const m = String(text || '').match(/(\d{{15,20}})/); return m ? m[1] : null; }};
  let storyId = card ? idFrom(card.id) : null;
  if (!storyId && card) {{
    const link = card.querySelector('a[href*="/video/"], a[href*="/story/"]');
    storyId = link ? idFrom(link.getAttribute('href')) : null;
  }}
  if (!storyId) {{
    const m = location.pathname.match(/\/(?:video|story|photo)\/(\d{{15,20}})/) || location.search.match(/item_id=(\d{{15,20}})/);
    storyId = m ? m[1] : null;
  }}
  const scope = card || player;
  const profileLink = [...scope.querySelectorAll('a[href^="/@"], a[href*="tiktok.com/@"]')].find((a) => !inClone(a));
  const creatorMatch = profileLink && (profileLink.getAttribute('href') || '').match(/@([\w.]+)/);
  const media = [];
  if (card) {{
    for (const img of card.querySelectorAll('img')) {{
      const r = img.getBoundingClientRect();
      // Avatars and icons are small; Story photos fill the card.
      if (r.width < 120 || r.height < 120) continue;
      media.push({{ kind: 'img', src: img.currentSrc || img.src || '', width: img.naturalWidth || null, height: img.naturalHeight || null, duplicate: inClone(img) }});
    }}
    for (const v of card.querySelectorAll('video')) {{
      media.push({{ kind: 'video', src: v.currentSrc || v.src || '', width: v.videoWidth || null, height: v.videoHeight || null, duplicate: inClone(v) }});
    }}
  }}
  const bar = [...player.querySelectorAll('[class*="SegmentedProgressBarContainer"]')].find(visible);
  const segments = bar ? bar.children.length : null;
  return JSON.stringify({{
    inViewer: true, storyId, creator: creatorMatch ? creatorMatch[1] : null,
    cardIndex: null, segmentCount: segments && segments > 0 ? segments : null,
    hasPrevious: !!firstMatch(PREVIOUS), hasNext: !!firstMatch(NEXT), media,
  }});
}})()"#
    )
}

pub fn click_next_script() -> String {
    format!("(() => {{ {PRELUDE} const el = firstMatch(NEXT); if (!el) return false; el.click(); return true; }})()")
}

pub fn click_previous_script() -> String {
    format!("(() => {{ {PRELUDE} const el = firstMatch(PREVIOUS); if (!el) return false; el.click(); return true; }})()")
}

/// Pause videos, and press a pause control only when it says the viewer is
/// playing (clicking a "Play" control would resume it).
pub fn pause_script() -> String {
    format!(
        r#"(() => {{ {PRELUDE}
  if (!player) return false;
  for (const v of player.querySelectorAll('video')) {{ try {{ v.pause(); }} catch (_) {{}} }}
  const pause = firstMatch(['#stories-player button[aria-label="Pause" i]', '#stories-player [data-e2e*="pause"]']);
  if (pause) pause.click();
  return !!pause;
}})()"#
    )
}

pub fn viewer_open_script() -> String {
    format!("(() => {{ {PRELUDE} return !!player && visible(player); }})()")
}

/// Click the profile avatar, the Story entry point. Returns whether it existed.
pub fn open_from_avatar_script() -> String {
    r#"(() => {
  window.scrollTo(0, 0);
  const avatar = document.querySelector('[data-e2e="user-avatar"]');
  if (!avatar) return JSON.stringify({ found: false });
  const target = avatar.closest('a, button, [role="button"]') || avatar;
  // Supporting signal only: a Story ring makes the avatar clickable.
  const pointer = getComputedStyle(target).cursor === 'pointer' || getComputedStyle(avatar).cursor === 'pointer';
  target.click();
  return JSON.stringify({ found: true, pointer });
})()"#
        .to_string()
}

pub fn close_viewer_script() -> String {
    format!(
        r#"(() => {{ {PRELUDE}
  if (!player) return false;
  const close = firstMatch(['#stories-player [data-e2e="browse-close"]', '#stories-player button[aria-label*="close" i]', '#stories-player [data-e2e*="close"]']);
  if (!close) return false;
  close.click();
  return true;
}})()"#
    )
}

/// Fetch the exact item from the signed-in page, so the request carries the
/// page's own session and signing.
pub fn item_detail_script(story_id: &str) -> String {
    let id = serde_json::to_string(story_id).expect("string serializes");
    format!(
        r#"(async () => {{
  try {{
    const r = await fetch('/api/item/detail/?itemId=' + encodeURIComponent({id}), {{ credentials: 'include' }});
    return JSON.stringify({{ status: r.status, body: await r.text() }});
  }} catch (e) {{
    return JSON.stringify({{ status: 0, error: String(e) }});
  }}
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_embed_the_shared_prelude_and_escape_ids() {
        assert!(snapshot_script().contains("section[id^=\"media-card-\"]"));
        assert!(click_next_script().contains("inset-inline-end"));
        assert!(item_detail_script("1\"); alert(1); (\"").contains(r#""1\"); alert(1); (\"""#));
    }
}
