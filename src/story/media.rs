//! Story media identification and validation. Media is only accepted from the
//! exact Story item (matched by ID) or from the verified current viewer card.
use super::identity::ObservedIdentity;
use super::model::{StoryErrorKind, StoryMediaType};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashSet;

/// One downloadable rendition. `urls` are mirrors of the same resource, tried in order.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaCandidate {
    pub urls: Vec<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemMedia {
    pub story_id: String,
    pub author: ObservedIdentity,
    pub published_at: Option<DateTime<Utc>>,
    pub media_type: StoryMediaType,
    /// Photo Stories: one entry per genuine image, in order. Video Stories:
    /// one entry holding every rendition, best first.
    pub assets: Vec<Vec<MediaCandidate>>,
    pub duration_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractError {
    pub kind: StoryErrorKind,
    pub message: String,
}

fn fail(kind: StoryErrorKind, message: impl Into<String>) -> ExtractError {
    ExtractError { kind, message: message.into() }
}

// TikTok item detail status codes meaning the item no longer exists or is not
// visible to this account. Other codes are treated as incomplete extraction.
const ITEM_GONE_CODES: &[i64] = &[10204, 10216, 10222];

fn id_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn find_item<'a>(value: &'a Value, story_id: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            let matches = id_text(map.get("id")).or_else(|| id_text(map.get("aweme_id"))).as_deref() == Some(story_id);
            if matches && (map.contains_key("video") || map.contains_key("imagePost") || map.contains_key("author")) {
                return Some(value);
            }
            map.values().find_map(|child| find_item(child, story_id))
        }
        Value::Array(items) => items.iter().find_map(|child| find_item(child, story_id)),
        _ => None,
    }
}

fn https_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|url| url.starts_with("https://"))
            .map(str::to_string)
            .collect(),
        Some(Value::String(url)) if url.starts_with("https://") => vec![url.clone()],
        _ => Vec::new(),
    }
}

fn dim(value: Option<&Value>) -> Option<u32> {
    value.and_then(Value::as_u64).filter(|v| *v > 0).and_then(|v| u32::try_from(v).ok())
}

/// Parse an `/api/item/detail/` response for exactly `story_id`.
pub fn parse_item_detail(root: &Value, story_id: &str) -> Result<ItemMedia, ExtractError> {
    if let Some(code) = root.get("statusCode").or_else(|| root.get("status_code")).and_then(Value::as_i64) {
        if ITEM_GONE_CODES.contains(&code) {
            return Err(fail(StoryErrorKind::Unavailable, format!("TikTok reports Story {story_id} unavailable (status {code})")));
        }
        if code != 0 {
            return Err(fail(StoryErrorKind::IncompleteExtraction, format!("item detail for {story_id} returned status {code}")));
        }
    }
    let item = find_item(root, story_id)
        .ok_or_else(|| fail(StoryErrorKind::IncompleteExtraction, format!("item detail did not contain Story {story_id}")))?;
    let author = item.get("author").map(|a| ObservedIdentity {
        username: a.get("uniqueId").and_then(Value::as_str).unwrap_or_default().to_string(),
        user_id: id_text(a.get("id")),
        sec_uid: a.get("secUid").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string),
    });
    let published_at = item
        .get("createTime")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
        .and_then(|secs| Utc.timestamp_opt(secs, 0).single());

    let images: Vec<Vec<MediaCandidate>> = item
        .pointer("/imagePost/images")
        .and_then(Value::as_array)
        .map(|images| {
            images
                .iter()
                .map(|image| {
                    let urls = https_list(image.pointer("/imageURL/urlList"));
                    vec![MediaCandidate { urls, width: dim(image.get("imageWidth")), height: dim(image.get("imageHeight")) }]
                })
                .filter(|asset| !asset[0].urls.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !images.is_empty() {
        return Ok(ItemMedia {
            story_id: story_id.to_string(),
            author: author.unwrap_or_default(),
            published_at,
            media_type: StoryMediaType::Photo,
            assets: images,
            duration_seconds: None,
        });
    }

    let video = item.get("video");
    let mut renditions: Vec<MediaCandidate> = video
        .and_then(|v| v.get("bitrateInfo"))
        .and_then(Value::as_array)
        .map(|rates| {
            let mut rates: Vec<(u64, MediaCandidate)> = rates
                .iter()
                .filter_map(|rate| {
                    let play = rate.get("PlayAddr")?;
                    let urls = https_list(play.get("UrlList"));
                    let width = dim(play.get("Width"));
                    let height = dim(play.get("Height"));
                    let bitrate = rate.get("Bitrate").and_then(Value::as_u64).unwrap_or(0);
                    (!urls.is_empty()).then_some((bitrate, MediaCandidate { urls, width, height }))
                })
                .collect();
            // Largest frame first, then highest bitrate; playback dimensions
            // alone do not establish the best available rendition.
            rates.sort_by_key(|(bitrate, c)| std::cmp::Reverse((u64::from(c.width.unwrap_or(0)) * u64::from(c.height.unwrap_or(0)), *bitrate)));
            rates.into_iter().map(|(_, c)| c).collect()
        })
        .unwrap_or_default();
    let (width, height) = (dim(video.and_then(|v| v.get("width"))), dim(video.and_then(|v| v.get("height"))));
    for key in ["downloadAddr", "playAddr"] {
        let urls = https_list(video.and_then(|v| v.get(key)));
        if !urls.is_empty() {
            renditions.push(MediaCandidate { urls, width, height });
        }
    }
    let mut seen = HashSet::new();
    renditions.retain_mut(|c| {
        c.urls.retain(|url| seen.insert(url.clone()));
        !c.urls.is_empty()
    });
    if renditions.is_empty() {
        return Err(fail(StoryErrorKind::IncompleteExtraction, format!("Story {story_id} item data had no photo or video URLs")));
    }
    Ok(ItemMedia {
        story_id: story_id.to_string(),
        author: author.unwrap_or_default(),
        published_at,
        media_type: StoryMediaType::Video,
        assets: vec![renditions],
        duration_seconds: video.and_then(|v| v.get("duration")).and_then(Value::as_f64).filter(|d| *d > 0.0),
    })
}

/// Media element read from the current viewer card.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct DomMedia {
    pub kind: String,
    pub src: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    /// Set when the element sits inside a Swiper clone slide.
    #[serde(default)]
    pub duplicate: bool,
}

/// Rendering-independent key: CDN hosts and `~tplv` transforms differ per
/// rendering of the same image, the object path does not.
pub fn media_identity(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path = without_query.splitn(4, '/').nth(3).unwrap_or(without_query);
    path.split('~').next().unwrap_or(path).to_string()
}

/// Card photos with clones and repeated renderings removed, preserving order
/// and distinct slides. `blob:`/`data:` sources are not downloadable.
pub fn card_photos(media: &[DomMedia]) -> Vec<MediaCandidate> {
    let mut seen = HashSet::new();
    media
        .iter()
        .filter(|m| m.kind == "img" && !m.duplicate && m.src.starts_with("https://"))
        .filter(|m| seen.insert(media_identity(&m.src)))
        .map(|m| MediaCandidate { urls: vec![m.src.clone()], width: m.width, height: m.height })
        .collect()
}

/// An HTTPS `<video>` source from the card. Blob sources need item data instead.
pub fn card_video(media: &[DomMedia]) -> Option<MediaCandidate> {
    media
        .iter()
        .find(|m| m.kind == "video" && !m.duplicate && m.src.starts_with("https://"))
        .map(|m| MediaCandidate { urls: vec![m.src.clone()], width: m.width, height: m.height })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
    Webp,
    Heic,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Heic => "heic",
        }
    }
}

/// Structural check of a complete image file, returning its pixel size.
/// Truncated or non-image responses (HTML error pages) return None.
pub fn image_info(bytes: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    let be16 = |i: usize| -> Option<u32> { Some(u32::from(u16::from_be_bytes(bytes.get(i..i + 2)?.try_into().ok()?))) };
    let le16 = |i: usize| -> Option<u32> { Some(u32::from(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?))) };
    let le24 = |i: usize| -> Option<u32> { let b = bytes.get(i..i + 3)?; Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16) };
    let be32 = |i: usize| -> Option<u32> { Some(u32::from_be_bytes(bytes.get(i..i + 4)?.try_into().ok()?)) };
    let valid = |w: u32, h: u32| (w > 0 && h > 0).then_some((w, h));

    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        // Require an end-of-image marker so truncated transfers are rejected.
        let tail = &bytes[bytes.len().saturating_sub(64)..];
        if !tail.windows(2).any(|w| w == [0xFF, 0xD9]) {
            return None;
        }
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                return None;
            }
            let marker = bytes[i + 1];
            if marker == 0xFF {
                i += 1;
                continue;
            }
            let length = be16(i + 2)? as usize;
            let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
            if is_sof {
                let (w, h) = valid(be16(i + 7)?, be16(i + 5)?)?;
                return Some((ImageFormat::Jpeg, w, h));
            }
            i += 2 + length;
        }
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR") {
        if !bytes[bytes.len().saturating_sub(12)..].starts_with(&[0, 0, 0, 0]) || !bytes.ends_with(&[0xAE, 0x42, 0x60, 0x82]) {
            return None;
        }
        let (w, h) = valid(be32(16)?, be32(20)?)?;
        return Some((ImageFormat::Png, w, h));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        let declared = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize + 8;
        if bytes.len() < declared {
            return None;
        }
        let (w, h) = match bytes.get(12..16)? {
            b"VP8X" => (le24(24)? + 1, le24(27)? + 1),
            b"VP8L" => {
                let b = bytes.get(21..25)?;
                let bits = u32::from_le_bytes(b.try_into().ok()?);
                ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
            }
            b"VP8 " => (le16(26)? & 0x3FFF, le16(28)? & 0x3FFF),
            _ => return None,
        };
        let (w, h) = valid(w, h)?;
        return Some((ImageFormat::Webp, w, h));
    }
    if bytes.get(4..8) == Some(b"ftyp") && matches!(bytes.get(8..12), Some(b"heic" | b"heix" | b"mif1" | b"msf1")) {
        let at = bytes.windows(4).position(|w| w == b"ispe")?;
        let (w, h) = valid(be32(at + 8)?, be32(at + 12)?)?;
        return Some((ImageFormat::Heic, w, h));
    }
    None
}

pub fn looks_like_mp4(header: &[u8]) -> bool {
    header.get(4..8) == Some(b"ftyp")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn photo_story_keeps_every_genuine_image_in_order() {
        let root = json!({"statusCode": 0, "itemInfo": {"itemStruct": {
            "id": "7000000000000000101", "createTime": 1760000000,
            "author": {"id": "11", "uniqueId": "example_creator", "secUid": "MS4w"},
            "imagePost": {"images": [
                {"imageURL": {"urlList": ["https://a.example/one.jpeg?sig=1", "https://b.example/one.jpeg?sig=1"]}, "imageWidth": 2160, "imageHeight": 3840},
                {"imageURL": {"urlList": ["https://a.example/two.jpeg?sig=2"]}, "imageWidth": 2160, "imageHeight": 3840}
            ]}
        }}});
        let media = parse_item_detail(&root, "7000000000000000101").unwrap();
        assert_eq!(media.media_type, StoryMediaType::Photo);
        assert_eq!(media.assets.len(), 2);
        assert_eq!(media.assets[0][0].urls.len(), 2);
        assert_eq!(media.author.username, "example_creator");
        assert_eq!(media.author.user_id.as_deref(), Some("11"));
        assert!(media.published_at.is_some());
    }

    #[test]
    fn video_story_prefers_the_largest_rendition_over_playback() {
        let root = json!({"itemInfo": {"itemStruct": {
            "id": "7000000000000000102", "author": {"uniqueId": "another_creator"},
            "video": {"width": 720, "height": 1280, "duration": 12,
                "playAddr": "https://cdn.example/play.mp4",
                "bitrateInfo": [
                    {"Bitrate": 900, "PlayAddr": {"UrlList": ["https://cdn.example/540.mp4"], "Width": 540, "Height": 960}},
                    {"Bitrate": 2000, "PlayAddr": {"UrlList": ["https://cdn.example/1080.mp4"], "Width": 1080, "Height": 1920}}
                ]}
        }}});
        let media = parse_item_detail(&root, "7000000000000000102").unwrap();
        assert_eq!(media.media_type, StoryMediaType::Video);
        let renditions = &media.assets[0];
        assert_eq!(renditions[0].urls[0], "https://cdn.example/1080.mp4");
        assert_eq!(renditions.last().unwrap().urls[0], "https://cdn.example/play.mp4");
        assert_eq!(media.duration_seconds, Some(12.0));
    }

    #[test]
    fn other_items_in_the_response_are_never_used() {
        let root = json!({"items": [{"id": "999", "video": {"playAddr": "https://cdn.example/other.mp4"}}]});
        let error = parse_item_detail(&root, "123").unwrap_err();
        assert_eq!(error.kind, StoryErrorKind::IncompleteExtraction);
    }

    #[test]
    fn removed_items_are_unavailable_not_failed() {
        let error = parse_item_detail(&json!({"statusCode": 10204}), "123").unwrap_err();
        assert_eq!(error.kind, StoryErrorKind::Unavailable);
    }

    #[test]
    fn swiper_clones_and_repeated_renderings_collapse_but_distinct_slides_remain() {
        let img = |src: &str, duplicate| DomMedia { kind: "img".into(), src: src.into(), width: None, height: None, duplicate };
        let photos = card_photos(&[
            img("https://p16.example/tos/abc~tplv-photomode.jpeg?x=1", false),
            img("https://p19.example/tos/abc~tplv-resize:1080.jpeg?x=2", false),
            img("https://p16.example/tos/abc~tplv-photomode.jpeg?x=1", true),
            img("https://p16.example/tos/def~tplv-photomode.jpeg?x=1", false),
            img("blob:https://www.tiktok.com/123", false),
        ]);
        assert_eq!(photos.len(), 2);
        assert!(photos[1].urls[0].contains("/def"));
    }

    #[test]
    fn blob_video_sources_are_not_download_urls() {
        let blob = DomMedia { kind: "video".into(), src: "blob:https://www.tiktok.com/x".into(), width: None, height: None, duplicate: false };
        assert!(card_video(&[blob]).is_none());
    }

    fn jpeg(width: u16, height: u16, complete: bool) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        bytes.extend([0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend(height.to_be_bytes());
        bytes.extend(width.to_be_bytes());
        bytes.extend([0u8; 12]);
        if complete {
            bytes.extend([0xFF, 0xD9]);
        }
        bytes
    }

    #[test]
    fn jpeg_dimensions_are_read_and_truncated_files_rejected() {
        assert_eq!(image_info(&jpeg(2160, 3840, true)), Some((ImageFormat::Jpeg, 2160, 3840)));
        assert_eq!(image_info(&jpeg(2160, 3840, false)), None);
        assert_eq!(image_info(b"<html>Access denied</html>"), None);
        assert_eq!(image_info(&jpeg(0, 3840, true)), None);
    }

    #[test]
    fn png_and_webp_headers_are_recognized() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend(1080u32.to_be_bytes());
        png.extend(1920u32.to_be_bytes());
        png.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png.extend([0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        assert_eq!(image_info(&png), Some((ImageFormat::Png, 1080, 1920)));

        let mut webp = b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00".to_vec();
        webp.extend([0x37, 0x04, 0x00, 0x7F, 0x07, 0x00]); // 1080 x 1920
        let size = (webp.len() - 8) as u32;
        webp[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(image_info(&webp), Some((ImageFormat::Webp, 1080, 1920)));
    }
}
