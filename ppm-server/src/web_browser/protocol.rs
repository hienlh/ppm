//! Protocol parser (`web-browser-protocol-parse.ts`), binary frame encoder
//! (`web-browser-binary-frames.ts`), address bar resolver (`address-bar.ts`), and idle calculation
//! (`browser-idle.ts`).
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;

pub const SEARCH_URL: &str = "https://duckduckgo.com/?q=";
pub const FRAME_HEADER_BYTES: usize = 12;
pub const FRAME_KIND_JPEG: u8 = 1;
/// H.264 access units, Annex-B (ppm/90 D); a key unit starts with SPS and PPS.
pub const FRAME_KIND_VIDEO_KEY: u8 = 3;
pub const FRAME_KIND_VIDEO_DELTA: u8 = 4;

pub const LIMIT_URL: usize = 8192;
pub const LIMIT_TEXT: usize = 64 * 1024;
pub const LIMIT_PASTE: usize = 1024 * 1024;
pub const LIMIT_KEY: usize = 64;
pub const LIMIT_ID: usize = 128;
pub const LIMIT_TOUCH_POINTS: usize = 10;
pub const LIMIT_UPLOADS: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeyModifiers {
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
}

#[derive(Debug, Clone)]
pub struct TouchPoint {
    pub id: f64,
    pub x_frac: f64,
    pub y_frac: f64,
}

#[derive(Debug, Clone)]
pub enum ClientMessage {
    Auth { nonce: String },
    Viewport { css_width: i64, css_height: i64, dpr: f64, mobile: bool },
    Visibility { visible: bool },
    Navigate { url: String },
    Back,
    Forward,
    Reload,
    Stop,
    TabOpen { url: Option<String> },
    TabClose { tab_id: String },
    TabActivate { tab_id: String },
    Pointer {
        x_frac: f64,
        y_frac: f64,
        button: String,
        down: Option<bool>,
        click_count: Option<i64>,
    },
    Wheel { x_frac: f64, y_frac: f64, dx: f64, dy: f64 },
    Key {
        down: bool,
        key: String,
        code: String,
        location: i64,
        modifiers: KeyModifiers,
        repeat: bool,
    },
    Text { text: String },
    Compose { text: String, sel_start: i64, sel_end: i64 },
    Touch { phase: String, points: Vec<TouchPoint> },
    ReleaseAll,
    FrameAck { #[allow(dead_code)] seq: u64 },
    ClipboardPaste { text: String },
    ClipboardCopyRequest,
    DialogAnswer { id: String, accept: bool, text: Option<String> },
    FileChoose { chooser_id: String, upload_ids: Vec<String> },
    FileCancel { chooser_id: String },
    Takeover,
    /// The viewer can decode H.264 (WebCodecs) and wants video, or no longer does.
    Video { h264: bool },
    /// The viewer's decoder lost its place: start again from a key picture.
    VideoKey,
    AiRelease,
    AiReturn,
}

fn str_cap(v: Option<&Value>, max: usize) -> Option<String> {
    let s = v?.as_str()?;
    (s.len() <= max).then(|| s.to_string())
}

fn num_range(v: Option<&Value>, min: f64, max: f64) -> Option<f64> {
    let n = v?.as_f64()?;
    (n.is_finite() && n >= min && n <= max).then_some(n)
}

fn frac(v: Option<&Value>) -> Option<f64> {
    num_range(v, 0.0, 1.0)
}

fn parse_modifiers(v: Option<&Value>) -> KeyModifiers {
    let Some(obj) = v.and_then(Value::as_object) else {
        return KeyModifiers::default();
    };
    KeyModifiers {
        alt: obj.get("alt").and_then(Value::as_bool).unwrap_or(false),
        ctrl: obj.get("ctrl").and_then(Value::as_bool).unwrap_or(false),
        meta: obj.get("meta").and_then(Value::as_bool).unwrap_or(false),
        shift: obj.get("shift").and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn parse_client_message(text: &str) -> Option<ClientMessage> {
    if text.len() > LIMIT_PASTE + 1024 {
        return None;
    }
    let val: Value = serde_json::from_str(text).ok()?;
    let obj = val.as_object()?;
    let kind = obj.get("type")?.as_str()?;
    match kind {
        "auth" => {
            let nonce = str_cap(obj.get("nonce"), LIMIT_ID)?;
            (!nonce.is_empty()).then_some(ClientMessage::Auth { nonce })
        }
        "viewport" => {
            let w = num_range(obj.get("cssWidth"), 100.0, 8192.0)?;
            let h = num_range(obj.get("cssHeight"), 100.0, 8192.0)?;
            let dpr = num_range(obj.get("dpr"), 0.5, 4.0)?;
            Some(ClientMessage::Viewport {
                css_width: w.round() as i64,
                css_height: h.round() as i64,
                dpr,
                mobile: obj.get("mobile") == Some(&Value::Bool(true)),
            })
        }
        "visibility" => Some(ClientMessage::Visibility {
            visible: obj.get("visible")?.as_bool()?,
        }),
        "navigate" => Some(ClientMessage::Navigate {
            url: str_cap(obj.get("url"), LIMIT_URL)?,
        }),
        "back" => Some(ClientMessage::Back),
        "forward" => Some(ClientMessage::Forward),
        "reload" => Some(ClientMessage::Reload),
        "stop" => Some(ClientMessage::Stop),
        "releaseAll" => Some(ClientMessage::ReleaseAll),
        "clipboard.copyRequest" => Some(ClientMessage::ClipboardCopyRequest),
        "takeover" => Some(ClientMessage::Takeover),
        "video" => Some(ClientMessage::Video {
            h264: obj.get("h264")?.as_bool()?,
        }),
        "video.key" => Some(ClientMessage::VideoKey),
        "ai.release" => Some(ClientMessage::AiRelease),
        "ai.return" => Some(ClientMessage::AiReturn),
        "tab.open" => match obj.get("url") {
            None => Some(ClientMessage::TabOpen { url: None }),
            Some(v) => Some(ClientMessage::TabOpen {
                url: Some(str_cap(Some(v), LIMIT_URL)?),
            }),
        },
        "tab.close" => {
            let tab_id = str_cap(obj.get("tabId"), LIMIT_ID)?;
            (!tab_id.is_empty()).then_some(ClientMessage::TabClose { tab_id })
        }
        "tab.activate" => {
            let tab_id = str_cap(obj.get("tabId"), LIMIT_ID)?;
            (!tab_id.is_empty()).then_some(ClientMessage::TabActivate { tab_id })
        }
        "pointer" => {
            let x_frac = frac(obj.get("xFrac"))?;
            let y_frac = frac(obj.get("yFrac"))?;
            let button = obj.get("button")?.as_str()?;
            if !matches!(button, "left" | "right" | "middle" | "none") {
                return None;
            }
            let down = match obj.get("down")? {
                Value::Null => None,
                Value::Bool(b) => Some(*b),
                _ => return None,
            };
            let click_count = num_range(obj.get("clickCount"), 1.0, 3.0).map(|n| n as i64);
            Some(ClientMessage::Pointer {
                x_frac,
                y_frac,
                button: button.to_string(),
                down,
                click_count,
            })
        }
        "wheel" => Some(ClientMessage::Wheel {
            x_frac: frac(obj.get("xFrac"))?,
            y_frac: frac(obj.get("yFrac"))?,
            dx: num_range(obj.get("dx"), -10_000.0, 10_000.0)?,
            dy: num_range(obj.get("dy"), -10_000.0, 10_000.0)?,
        }),
        "key" => Some(ClientMessage::Key {
            down: obj.get("down")?.as_bool()?,
            key: str_cap(obj.get("key"), LIMIT_KEY)?,
            code: str_cap(obj.get("code"), LIMIT_KEY)?,
            location: num_range(obj.get("location"), 0.0, 3.0)? as i64,
            modifiers: parse_modifiers(obj.get("modifiers")),
            repeat: obj.get("repeat") == Some(&Value::Bool(true)),
        }),
        "text" => {
            let text = str_cap(obj.get("text"), LIMIT_TEXT)?;
            (!text.is_empty()).then_some(ClientMessage::Text { text })
        }
        "compose" => Some(ClientMessage::Compose {
            text: str_cap(obj.get("text"), LIMIT_TEXT)?,
            sel_start: num_range(obj.get("selStart"), 0.0, LIMIT_TEXT as f64)? as i64,
            sel_end: num_range(obj.get("selEnd"), 0.0, LIMIT_TEXT as f64)? as i64,
        }),
        "touch" => {
            let phase = obj.get("phase")?.as_str()?;
            if !matches!(phase, "start" | "move" | "end" | "cancel") {
                return None;
            }
            let arr = obj.get("points")?.as_array()?;
            if arr.len() > LIMIT_TOUCH_POINTS {
                return None;
            }
            let mut points = Vec::with_capacity(arr.len());
            for p in arr {
                let po = p.as_object()?;
                points.push(TouchPoint {
                    id: num_range(po.get("id"), 0.0, 1_000_000.0)?,
                    x_frac: frac(po.get("xFrac"))?,
                    y_frac: frac(po.get("yFrac"))?,
                });
            }
            Some(ClientMessage::Touch {
                phase: phase.to_string(),
                points,
            })
        }
        "frame.ack" => Some(ClientMessage::FrameAck {
            seq: num_range(obj.get("seq"), 0.0, 4_294_967_296.0)? as u64,
        }),
        "clipboard.paste" => Some(ClientMessage::ClipboardPaste {
            text: str_cap(obj.get("text"), LIMIT_PASTE)?,
        }),
        "dialog.answer" => {
            let id = str_cap(obj.get("id"), LIMIT_ID)?;
            if id.is_empty() {
                return None;
            }
            let accept = obj.get("accept")?.as_bool()?;
            let text = match obj.get("text") {
                None => None,
                Some(v) => Some(str_cap(Some(v), LIMIT_TEXT)?),
            };
            Some(ClientMessage::DialogAnswer { id, accept, text })
        }
        "file.choose" => {
            let chooser_id = str_cap(obj.get("chooserId"), LIMIT_ID)?;
            if chooser_id.is_empty() {
                return None;
            }
            let arr = obj.get("uploadIds")?.as_array()?;
            if arr.len() > LIMIT_UPLOADS {
                return None;
            }
            let mut upload_ids = Vec::with_capacity(arr.len());
            for u in arr {
                let s = str_cap(Some(u), LIMIT_ID)?;
                if s.is_empty() {
                    return None;
                }
                upload_ids.push(s);
            }
            Some(ClientMessage::FileChoose {
                chooser_id,
                upload_ids,
            })
        }
        "file.cancel" => {
            let chooser_id = str_cap(obj.get("chooserId"), LIMIT_ID)?;
            (!chooser_id.is_empty()).then_some(ClientMessage::FileCancel { chooser_id })
        }
        _ => None,
    }
}

pub fn encode_picture_frame(seq: u32, css_width: u16, css_height: u16, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + jpeg.len());
    out.push(FRAME_KIND_JPEG);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&css_width.to_le_bytes());
    out.extend_from_slice(&css_height.to_le_bytes());
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(jpeg);
    out
}

/// An access unit with the picture header: the viewer acks it by `seq` like a JPEG.
pub fn encode_video_frame(seq: u32, css_width: u16, css_height: u16, is_key: bool, unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + unit.len());
    out.push(if is_key { FRAME_KIND_VIDEO_KEY } else { FRAME_KIND_VIDEO_DELTA });
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&css_width.to_le_bytes());
    out.extend_from_slice(&css_height.to_le_bytes());
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(unit);
    out
}

pub enum AddressResult {
    Ok(String),
    Scheme,
    Empty,
}

static HTTP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^https?://").unwrap());
static SCHEME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^([a-z][a-z0-9+.-]*):(.*)$").unwrap());
static HOSTLIKE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(localhost|\[[0-9a-f:.]+\]|[\w-]+(\.[\w-]+)+|\d{1,3}(\.\d{1,3}){3})(:\d{1,5})?([/?#]\S*)?$")
        .unwrap()
});
static PRIVATE_HOST_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(localhost|127\.|\[::1\]|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|169\.254\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.)")
        .unwrap()
});

fn encode_search(text: &str) -> String {
    let encoded = percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC);
    format!("{SEARCH_URL}{encoded}")
}

pub fn resolve_address(input: &str) -> AddressResult {
    let text = input.trim();
    if text.is_empty() {
        return AddressResult::Empty;
    }
    if text == "about:blank" {
        return AddressResult::Ok(text.to_string());
    }
    if HTTP_RE.is_match(text) {
        return match url::Url::parse(text) {
            Ok(u) => AddressResult::Ok(u.to_string()),
            Err(_) => AddressResult::Ok(encode_search(text)),
        };
    }
    if let Some(caps) = SCHEME_RE.captures(text) {
        let after = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if !after.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            return AddressResult::Scheme;
        }
    }
    if HOSTLIKE_RE.is_match(text) {
        let scheme = if PRIVATE_HOST_RE.is_match(text) {
            "http"
        } else {
            "https"
        };
        if let Ok(u) = url::Url::parse(&format!("{scheme}://{text}")) {
            return AddressResult::Ok(u.to_string());
        }
    }
    AddressResult::Ok(encode_search(text))
}

pub const VISIBLE_UNTOUCHED_FACTOR: i64 = 6;
pub const VISIBLE_UNTOUCHED_MIN_MS: i64 = 60 * 60_000;

pub fn idle_deadline(
    idle_stop_ms: i64,
    visible_viewers: usize,
    last_visible_at: i64,
    last_input_at: i64,
    last_ai_at: i64,
) -> i64 {
    if visible_viewers > 0 {
        let untouched = (idle_stop_ms * VISIBLE_UNTOUCHED_FACTOR).max(VISIBLE_UNTOUCHED_MIN_MS);
        last_input_at.max(last_ai_at) + untouched
    } else {
        last_visible_at.max(last_input_at).max(last_ai_at) + idle_stop_ms
    }
}
