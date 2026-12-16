//! TikTok LIVE chat (read-only): channel lookup via tiktok.com's web API, live
//! chat via TikTok's webcast websocket (gzip-compressed protobuf frames, decoded
//! by the small hand-rolled reader below). No sending, login or moderation.
//!
//! The protocol details (guest `ttwid` cookie, socket URL, frame layout and
//! protobuf field numbers) are ported from the TikTok provider of Moltorino,
//! https://github.com/EEVA-inc/Moltorino (src/providers/tiktok), MIT licensed.
//! Thanks to its authors.

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Local, TimeZone};
use futures::channel::mpsc::UnboundedSender;
use futures::{SinkExt, StreamExt};
use gpui_kit::SharedString;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use super::{Connection, backoff, emit, emit_status, emit_system, my_logins};
use crate::channel::ChannelState;
use crate::model::{
    Author, Badge, ChannelInfo, ChatEvent, ChatMessage, ConnStatus, Emote, EmoteProvider, EmoteScope, LiveInfo,
    MessageKind, Outgoing, Platform, fallback_name_color, rgba_u32,
};
use crate::tokenize::{NativeEmote, tokenize};

/// TikTok only talks to (recent) browsers.
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const EVENT_ACCENT: u32 = 0xFE2C55FF;
const HEARTBEAT: Duration = Duration::from_secs(10);
/// No frame (not even a heartbeat reply) for this long: reconnect.
const READ_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_FRAME: usize = 2 * 1024 * 1024;
const MAX_INFLATED: u64 = 4 * 1024 * 1024;
/// Minimum wait after TikTok answers 403 / 429.
const BLOCKED_WAIT: u64 = 300;

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

/// `@name`, `name`, `tiktok:name` or a tiktok.com/@name(/live) link → `name`.
pub fn parse_handle(query: &str) -> anyhow::Result<String> {
    let q = query.trim();
    let q = q.strip_prefix("tiktok:").unwrap_or(q);
    let handle = match super::parse_channel_url(q) {
        Some((Platform::TikTok, s)) => s,
        Some((p, _)) if q.contains('/') => anyhow::bail!("That is a {} link, not a TikTok channel", p.label()),
        _ if q.contains('/') => anyhow::bail!("\"{}\" is not a TikTok link", query.trim()),
        _ => q.to_string(),
    };
    let handle = handle.trim_start_matches('@').to_lowercase();
    let valid = (1..=24).contains(&handle.len())
        && !handle.ends_with('.')
        && handle.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if !valid {
        anyhow::bail!("\"{}\" is not a valid TikTok handle", query.trim());
    }
    Ok(handle)
}

/// TikTok answered 403 / 429: wait at least `secs` before asking again.
#[derive(Debug)]
struct Blocked {
    secs: u64,
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TikTok is temporarily limiting connections; retrying in {} min", self.secs.div_ceil(60))
    }
}

impl std::error::Error for Blocked {}

fn blocked(resp: &reqwest::Response) -> Option<Blocked> {
    let status = resp.status().as_u16();
    if status != 403 && status != 429 {
        return None;
    }
    let retry_after = resp.headers().get("Retry-After").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    Some(Blocked { secs: retry_after.clamp(BLOCKED_WAIT, 3600) })
}

/// A channel as described by `api-live/user/room`.
#[derive(Clone, Debug, Default, PartialEq)]
struct Room {
    user_id: String,
    handle: String,
    nickname: String,
    avatar: Option<String>,
    /// Set only while live.
    room_id: Option<u64>,
    title: String,
    viewers: Option<u64>,
}

impl Room {
    fn live(&self) -> Option<LiveInfo> {
        self.room_id?;
        Some(LiveInfo { title: self.title.clone(), viewers: self.viewers, category: None, video_id: None, started_at: None, thumbnail: None })
    }
}

fn as_u64(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn as_string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn room_from(v: &Value, handle: &str) -> anyhow::Result<Room> {
    if v.get("statusCode").and_then(|c| c.as_i64()) != Some(0) {
        anyhow::bail!("TikTok user \"@{handle}\" not found");
    }
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    let user = data.get("user").cloned().unwrap_or(Value::Null);
    let live = data.get("liveRoom").cloned().unwrap_or(Value::Null);
    let user_id = as_string(user.get("id")).filter(|s| !s.is_empty()).ok_or_else(|| anyhow::anyhow!("TikTok user \"@{handle}\" not found"))?;
    let unique = as_string(user.get("uniqueId")).map(|s| s.to_lowercase()).filter(|s| !s.is_empty()).unwrap_or_else(|| handle.to_string());
    let is_live = live.get("status").and_then(|s| s.as_i64()) == Some(2);
    let room_id = as_u64(user.get("roomId")).filter(|id| *id != 0 && is_live);
    Ok(Room {
        user_id,
        nickname: as_string(user.get("nickname")).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| unique.clone()),
        handle: unique,
        avatar: ["avatarThumb", "avatarMedium"].iter().find_map(|k| as_string(user.get(*k)).filter(|u| u.starts_with("https://"))),
        room_id,
        title: as_string(live.get("title")).unwrap_or_default(),
        viewers: as_u64(live.get("liveRoomStats").and_then(|s| s.get("userCount"))),
    })
}

async fn fetch_room(handle: &str) -> anyhow::Result<Room> {
    let url = url::Url::parse_with_params(
        "https://www.tiktok.com/api-live/user/room",
        &[
            ("aid", "1988"),
            ("app_name", "tiktok_web"),
            ("device_platform", "web_pc"),
            ("app_language", "en"),
            ("browser_language", "en-US"),
            ("user_is_login", "false"),
            ("uniqueId", handle),
            ("sourceType", "54"),
            ("staleTime", "600000"),
        ],
    )?;
    let resp = crate::rt::http()
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", "https://www.tiktok.com/")
        .send()
        .await?;
    if let Some(b) = blocked(&resp) {
        return Err(b.into());
    }
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("tiktok.com returned {status} for \"@{handle}\"");
    }
    let body = resp.text().await?;
    let v: Value = serde_json::from_str(&body).map_err(|_| anyhow::anyhow!("tiktok.com returned an unexpected response (blocked?)"))?;
    room_from(&v, handle)
}

fn info_from(room: &Room) -> ChannelInfo {
    ChannelInfo {
        platform: Platform::TikTok,
        id: room.user_id.clone(),
        login: room.handle.clone(),
        display_name: room.nickname.clone(),
        avatar_url: room.avatar.clone(),
        kick_chatroom_id: None,
        kick_channel_id: None,
        live: room.live(),
        last_title: Some(room.title.clone()).filter(|t| !t.is_empty()),
    }
}

pub async fn lookup(query: &str) -> anyhow::Result<ChannelInfo> {
    let handle = parse_handle(query)?;
    Ok(info_from(&fetch_room(&handle).await?))
}

/// Current live status of a TikTok channel.
pub async fn refresh_live(info: &ChannelInfo) -> anyhow::Result<Option<LiveInfo>> {
    Ok(fetch_room(&info.login).await?.live())
}

// ---------------------------------------------------------------------------
// Guest cookie
// ---------------------------------------------------------------------------

/// The anonymous `ttwid=...` cookie the websocket requires, shared by all channels.
static TTWID: Mutex<Option<String>> = Mutex::new(None);

fn forget_cookie() {
    *TTWID.lock().unwrap() = None;
}

/// POST to a ttwid endpoint; returns the JSON body and any `ttwid` cookie set.
async fn ttwid_request(url: &str, body: &Value) -> anyhow::Result<(Value, Option<String>)> {
    let resp = crate::rt::http()
        .post(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", "https://www.tiktok.com/")
        .header("Origin", "https://www.tiktok.com")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await?;
    if let Some(b) = blocked(&resp) {
        return Err(b.into());
    }
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("TikTok session endpoint returned {status}");
    }
    let cookie = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next()?.trim().strip_prefix("ttwid="))
        .find(|v| !v.is_empty() && v.len() <= 4096)
        .map(|v| format!("ttwid={v}"));
    let json = serde_json::from_str(&resp.text().await?).unwrap_or(Value::Null);
    Ok((json, cookie))
}

/// Get (or register) an anonymous TikTok session cookie.
async fn guest_cookie() -> anyhow::Result<String> {
    if let Some(c) = TTWID.lock().unwrap().clone() {
        return Ok(c);
    }
    let opts = json!({"aid": 1988, "service": "www.tiktok.com", "union": false, "unionHost": "", "needFid": false, "fid": ""});
    let mut check = opts.clone();
    check["migrate_priority"] = json!(0);
    let (body, mut cookie) = ttwid_request("https://www.tiktok.com/ttwid/check/", &check).await?;
    if cookie.is_none() {
        let mut register = opts;
        if let Some(m) = body.get("migrate_info") {
            register["migrate_info"] = m.clone();
        }
        let (body, c) = ttwid_request("https://www.tiktok.com/ttwid/register/", &register).await?;
        if body.get("status_code").and_then(|c| c.as_i64()) != Some(0) {
            anyhow::bail!("TikTok could not start an anonymous session");
        }
        cookie = c;
    }
    let cookie = cookie.ok_or_else(|| anyhow::anyhow!("TikTok did not hand out a session cookie"))?;
    *TTWID.lock().unwrap() = Some(cookie.clone());
    Ok(cookie)
}

// ---------------------------------------------------------------------------
// Protobuf (just enough of the wire format to read webcast frames)
// ---------------------------------------------------------------------------

mod pb {
    #[derive(Clone, Copy, Debug)]
    pub struct Field<'a> {
        pub num: u32,
        pub wire: u8,
        pub int: u64,
        pub bytes: &'a [u8],
    }

    /// A parsed message: its fields in wire order.
    #[derive(Debug, Default)]
    pub struct Msg<'a> {
        pub fields: Vec<Field<'a>>,
    }

    pub fn varint(data: &[u8], pos: &mut usize) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..70).step_by(7) {
            let byte = *data.get(*pos)?;
            *pos += 1;
            if shift == 63 && byte > 1 {
                return None;
            }
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    impl<'a> Msg<'a> {
        pub fn parse(data: &'a [u8]) -> Option<Self> {
            let mut fields = Vec::new();
            let mut pos = 0;
            while pos < data.len() {
                let tag = varint(data, &mut pos)?;
                if tag < 8 || tag >> 3 > 0x1FFF_FFFF || fields.len() >= 8192 {
                    return None;
                }
                let (num, wire) = ((tag >> 3) as u32, (tag & 7) as u8);
                let mut field = Field { num, wire, int: 0, bytes: &[] };
                match wire {
                    0 => field.int = varint(data, &mut pos)?,
                    1 | 2 | 5 => {
                        let len = match wire {
                            2 => usize::try_from(varint(data, &mut pos)?).ok()?,
                            1 => 8,
                            _ => 4,
                        };
                        if len > data.len() - pos {
                            return None;
                        }
                        field.bytes = &data[pos..pos + len];
                        pos += len;
                    }
                    _ => return None,
                }
                fields.push(field);
            }
            Some(Self { fields })
        }

        /// Last length-delimited value of field `n` (empty if absent).
        pub fn bytes(&self, n: u32) -> &'a [u8] {
            self.fields.iter().rev().find(|f| f.num == n && f.wire == 2).map(|f| f.bytes).unwrap_or(&[])
        }

        /// Last varint value of field `n` (0 if absent).
        pub fn int(&self, n: u32) -> u64 {
            self.fields.iter().rev().find(|f| f.num == n && f.wire == 0).map(|f| f.int).unwrap_or(0)
        }

        pub fn has_int(&self, n: u32) -> bool {
            self.fields.iter().any(|f| f.num == n && f.wire == 0)
        }

        pub fn text(&self, n: u32) -> String {
            String::from_utf8_lossy(self.bytes(n)).into_owned()
        }

        /// Field `n` parsed as a sub-message (empty if absent or malformed).
        pub fn sub(&self, n: u32) -> Msg<'a> {
            Msg::parse(self.bytes(n)).unwrap_or_default()
        }

        /// Every length-delimited value of field `n`, in order.
        pub fn all(&self, n: u32) -> impl Iterator<Item = &'a [u8]> + '_ {
            self.fields.iter().filter(move |f| f.num == n && f.wire == 2).map(|f| f.bytes)
        }

        /// Repeated integer field `n`, packed or not.
        pub fn ints(&self, n: u32) -> Vec<u64> {
            let mut out = Vec::new();
            for f in self.fields.iter().filter(|f| f.num == n) {
                match f.wire {
                    0 => out.push(f.int),
                    2 => {
                        let mut pos = 0;
                        while pos < f.bytes.len() {
                            match varint(f.bytes, &mut pos) {
                                Some(v) => out.push(v),
                                None => break,
                            }
                        }
                    }
                    _ => {}
                }
            }
            out
        }
    }

    pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v as u8 & 0x7F) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    pub fn int(out: &mut Vec<u8>, n: u32, v: u64) {
        put_varint(out, u64::from(n) << 3);
        put_varint(out, v);
    }

    pub fn bytes(out: &mut Vec<u8>, n: u32, v: &[u8]) {
        put_varint(out, (u64::from(n) << 3) | 2);
        put_varint(out, v.len() as u64);
        out.extend_from_slice(v);
    }
}

/// A webcast push frame: `{2: log_id, 6: "pb", 7: kind, 8: payload}`.
fn frame(kind: &str, payload: &[u8], log_id: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    pb::int(&mut out, 2, log_id);
    pb::bytes(&mut out, 6, b"pb");
    pb::bytes(&mut out, 7, kind.as_bytes());
    pb::bytes(&mut out, 8, payload);
    out
}

fn heartbeat(room_id: u64) -> Vec<u8> {
    let mut p = Vec::new();
    pb::int(&mut p, 1, room_id);
    frame("hb", &p, 0)
}

fn enter_room(room_id: u64) -> Vec<u8> {
    let mut p = Vec::new();
    pb::int(&mut p, 1, room_id);
    pb::int(&mut p, 4, 12);
    pb::bytes(&mut p, 5, b"audience");
    pb::bytes(&mut p, 9, b"0");
    frame("im_enter_room", &p, 0)
}

fn socket_url(room_id: u64) -> String {
    let room = room_id.to_string();
    let params = [
        ("version_code", "180800"),
        ("device_platform", "web"),
        ("cookie_enabled", "true"),
        ("screen_width", "1920"),
        ("screen_height", "1080"),
        ("browser_language", "en-US"),
        ("browser_platform", "Win32"),
        ("browser_name", "Mozilla"),
        ("browser_version", "5.0 (Windows)"),
        ("browser_online", "true"),
        ("tz_name", "Europe/Berlin"),
        ("app_name", "tiktok_web"),
        ("sup_ws_ds_opt", "1"),
        ("update_version_code", "2.0.0"),
        ("compress", "gzip"),
        ("webcast_language", "en"),
        ("ws_direct", "1"),
        ("aid", "1988"),
        ("live_id", "12"),
        ("app_language", "en"),
        ("client_enter", "1"),
        ("room_id", room.as_str()),
        ("identity", "audience"),
        ("history_comment_count", "6"),
        ("last_rtt", "150.000"),
        ("heartbeat_duration", "10000"),
        ("resp_content_type", "protobuf"),
        ("did_rule", "3"),
    ];
    url::Url::parse_with_params("wss://webcast-ws.tiktok.com/webcast/im/ws_proxy/ws_reuse_supplement/", &params)
        .map(|u| u.to_string())
        .unwrap_or_default()
}

fn gunzip(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data).take(MAX_INFLATED + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= MAX_INFLATED).then_some(out)
}

// ---------------------------------------------------------------------------
// Frame decoding
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
struct TtBadge {
    label: String,
    url: String,
    /// TikTok's badge "scene": 1 moderator, 4/7 subscriber, 8 gifter level...
    scene: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct User {
    id: String,
    handle: String,
    nickname: String,
    moderator: bool,
    broadcaster: bool,
    badges: Vec<TtBadge>,
}

#[derive(Clone, Debug, PartialEq)]
struct TtEmote {
    id: String,
    url: String,
    /// Position in the text in UTF-16 units, counting each earlier emote as one; -1 = append.
    index: i64,
}

#[derive(Clone, Debug, PartialEq)]
enum EventKind {
    Chat { text: String, emotes: Vec<TtEmote> },
    Gift { name: String, count: u64 },
    Sub { months: u64 },
    Viewers(u64),
    /// 1 paused, 2 resumed, 3 ended, 4 suspended.
    Control(u64),
    Delete { messages: Vec<String>, users: Vec<String> },
    AccessDenied,
}

#[derive(Clone, Debug, PartialEq)]
struct Event {
    id: String,
    room_id: Option<u64>,
    /// Seconds since the epoch, when TikTok sent it.
    time: Option<i64>,
    historical: bool,
    user: User,
    kind: EventKind,
}

#[derive(Debug, Default)]
struct Batch {
    ack: Option<Vec<u8>>,
    events: Vec<Event>,
    /// A chat frame for the room (as opposed to e.g. a heartbeat reply).
    room_traffic: bool,
}

/// First https url of an image struct's url list.
fn image_url(bytes: &[u8]) -> Option<String> {
    let image = pb::Msg::parse(bytes)?;
    image.all(1).filter_map(|u| std::str::from_utf8(u).ok()).find(|u| u.starts_with("https://") && u.len() <= 4096).map(str::to_string)
}

fn nonzero_id(v: u64) -> String {
    if v == 0 { String::new() } else { v.to_string() }
}

fn user_from(bytes: &[u8], identity: &[u8]) -> User {
    let user = pb::Msg::parse(bytes).unwrap_or_default();
    let identity = pb::Msg::parse(identity).unwrap_or_default();
    let attributes = user.sub(32);
    let mut id = nonzero_id(user.int(1));
    if id.is_empty() {
        id = user.text(1028);
    }
    let mut badges = Vec::new();
    for raw in user.all(64) {
        if badges.len() >= 6 {
            break;
        }
        let Some(badge) = pb::Msg::parse(raw) else { continue };
        // Field 11 present but false: badge not displayed.
        if badge.has_int(11) && badge.int(11) == 0 {
            continue;
        }
        let scene = badge.int(3);
        let mut label = match scene {
            1 => "Moderator",
            4 | 7 => "Subscriber",
            8 => "Gifter level",
            10 => "Fan club",
            11 => "LIVE Pro",
            12 => "Host",
            _ => "TikTok badge",
        }
        .to_string();
        let combined = !badge.bytes(23).is_empty();
        let detail = badge.sub(if combined { 23 } else { 20 });
        let Some(url) = image_url(detail.bytes(2)) else { continue };
        if combined {
            let mut text = detail.text(4).split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                text = detail.sub(3).text(3).split_whitespace().collect::<Vec<_>>().join(" ");
            }
            if !text.is_empty() {
                label = format!("{label} {}", text.chars().take(32).collect::<String>());
            }
        }
        badges.push(TtBadge { label, url, scene });
    }
    User {
        id,
        handle: user.text(38).trim().to_lowercase(),
        nickname: user.text(3).trim().to_string(),
        moderator: identity.int(5) != 0 || attributes.int(2) != 0 || attributes.int(3) != 0,
        broadcaster: identity.int(6) != 0,
        badges,
    }
}

fn event_from(wrapper: &pb::Msg, initial: bool) -> Option<Event> {
    let method = wrapper.text(1);
    let payload = wrapper.sub(2);
    let common = payload.sub(1);
    let id = nonzero_id(if common.int(2) != 0 { common.int(2) } else { wrapper.int(3) });
    let room_id = Some(common.int(3)).filter(|r| *r != 0);
    let time = Some(common.int(4)).filter(|t| *t > 0 && *t < 4_102_444_800).map(|t| t as i64);
    let historical = initial || wrapper.int(6) != 0;
    let mut user = User::default();
    let kind = match method.as_str() {
        "WebcastChatMessage" => {
            user = user_from(payload.bytes(2), payload.bytes(18));
            let emotes = payload
                .all(13)
                .take(64)
                .filter_map(|raw| {
                    let indexed = pb::Msg::parse(raw)?;
                    let model = indexed.sub(2);
                    Some(TtEmote { id: model.text(1), url: image_url(model.bytes(2))?, index: indexed.int(1).min(1 << 20) as i64 })
                })
                .collect();
            EventKind::Chat { text: payload.text(3), emotes }
        }
        "WebcastEmoteChatMessage" => {
            user = user_from(payload.bytes(2), payload.bytes(5));
            let emotes = payload
                .all(3)
                .take(64)
                .filter_map(|raw| {
                    let model = pb::Msg::parse(raw)?;
                    Some(TtEmote { id: model.text(1), url: image_url(model.bytes(2))?, index: -1 })
                })
                .collect();
            EventKind::Chat { text: String::new(), emotes }
        }
        "WebcastGiftMessage" => {
            user = user_from(payload.bytes(7), payload.bytes(32));
            let details = payload.sub(15);
            // Streakable gift still in progress: wait for the final count.
            if details.int(11) == 1 && payload.int(9) == 0 {
                return None;
            }
            let name = details.text(16).split_whitespace().collect::<Vec<_>>().join(" ");
            EventKind::Gift { name, count: payload.int(5).clamp(1, 1_000_000) }
        }
        "WebcastSubNotifyMessage" => {
            user = user_from(payload.bytes(2), &[]);
            let status = payload.int(8);
            if status != 1 && status != 2 {
                return None;
            }
            EventKind::Sub { months: payload.int(4).min(1200) }
        }
        "WebcastRoomUserSeqMessage" => EventKind::Viewers(payload.int(3)),
        "WebcastControlMessage" => EventKind::Control(payload.int(2)),
        "WebcastRoomVerifyMessage" if payload.int(5) != 0 => EventKind::Control(3),
        "WebcastAccessControlMessage" if !payload.bytes(2).is_empty() => EventKind::AccessDenied,
        "WebcastImDeleteMessage" => EventKind::Delete {
            messages: payload.ints(2).into_iter().filter(|v| *v != 0).map(|v| v.to_string()).collect(),
            users: payload.ints(3).into_iter().filter(|v| *v != 0).map(|v| v.to_string()).collect(),
        },
        _ => return None,
    };
    let has_user = matches!(kind, EventKind::Chat { .. } | EventKind::Gift { .. } | EventKind::Sub { .. });
    if has_user && user.id.is_empty() {
        return None;
    }
    Some(Event { id, room_id, time, historical, user, kind })
}

/// Decode one binary websocket frame. `None` = malformed.
fn decode_frame(data: &[u8]) -> Option<Batch> {
    if data.is_empty() || data.len() > MAX_FRAME {
        return None;
    }
    let outer = pb::Msg::parse(data)?;
    let kind = outer.text(7);
    let mut batch = Batch::default();
    if kind != "msg" && kind != "im_enter_room_resp" {
        return Some(batch);
    }
    batch.room_traffic = true;
    let raw = outer.bytes(8);
    let inflated;
    let payload = if raw.starts_with(&[0x1F, 0x8B]) {
        inflated = gunzip(raw)?;
        &inflated[..]
    } else {
        raw
    };
    let response = pb::Msg::parse(payload)?;
    if response.int(9) != 0 {
        let ext = response.bytes(5);
        if ext.len() <= 16384 {
            batch.ack = Some(frame("ack", ext, outer.int(2)));
        }
    }
    let initial = response.int(11) != 0 || kind == "im_enter_room_resp";
    for raw in response.all(1).take(1024) {
        let Some(wrapper) = pb::Msg::parse(raw) else { continue };
        if let Some(ev) = event_from(&wrapper, initial) {
            batch.events.push(ev);
        }
    }
    Some(batch)
}

// ---------------------------------------------------------------------------
// Events → chat messages
// ---------------------------------------------------------------------------

fn author_from(u: &User) -> Author {
    let login = if u.handle.is_empty() { u.id.clone() } else { u.handle.clone() };
    let mut badges: Vec<Arc<Badge>> = Vec::new();
    let builtin = |kind: &str, title: &str| {
        let url = format!("builtin:tiktok/{kind}");
        Arc::new(Badge { id: url.clone(), title: title.to_string().into(), url: url.clone(), preview_url: url, provider: EmoteProvider::TikTok })
    };
    if u.broadcaster {
        badges.push(builtin("broadcaster", "Host"));
    }
    if u.moderator && !u.badges.iter().any(|b| b.scene == 1) {
        badges.push(builtin("moderator", "Moderator"));
    }
    for b in &u.badges {
        badges.push(Arc::new(Badge {
            id: b.url.clone(),
            title: b.label.clone().into(),
            url: b.url.clone(),
            preview_url: b.url.clone(),
            provider: EmoteProvider::TikTok,
        }));
    }
    Author {
        platform: Platform::TikTok,
        id: u.id.clone(),
        display_name: SharedString::from(if u.nickname.is_empty() { login.clone() } else { u.nickname.clone() }),
        color: Some(fallback_name_color(&login)),
        login,
        badges,
        paint: None,
    }
}

fn tiktok_emote(e: &TtEmote) -> Arc<Emote> {
    Arc::new(Emote {
        id: e.id.clone(),
        name: "[emote]".into(),
        provider: EmoteProvider::TikTok,
        scope: EmoteScope::Native,
        url: e.url.clone(),
        preview_url: e.url.clone(),
        width: 28.0,
        height: 28.0,
        zero_width: false,
        animated: false,
        owner: None,
    })
}

/// Insert TikTok's out-of-band emotes into `text` as `[emote]` placeholders,
/// returning the new text and the char ranges they occupy.
fn place_emotes(text: &str, emotes: &[TtEmote]) -> (String, Vec<NativeEmote>) {
    // UTF-16 offset -> char offset.
    let mut utf16_to_char = Vec::with_capacity(text.len() + 1);
    for (ci, ch) in text.chars().enumerate() {
        for _ in 0..ch.len_utf16() {
            utf16_to_char.push(ci);
        }
    }
    let n_chars = text.chars().count();
    utf16_to_char.push(n_chars);
    let mut placed: Vec<(usize, &TtEmote)> = Vec::new();
    let mut sorted: Vec<&TtEmote> = emotes.iter().collect();
    sorted.sort_by_key(|e| if e.index < 0 { i64::MAX } else { e.index });
    for (preceding, e) in sorted.into_iter().enumerate() {
        let at = if e.index < 0 {
            n_chars
        } else {
            let off = (e.index as usize).checked_sub(preceding).and_then(|o| utf16_to_char.get(o).copied()).unwrap_or(n_chars);
            off.max(placed.last().map(|p| p.0).unwrap_or(0))
        };
        placed.push((at, e));
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + placed.len() * 9);
    let mut out_chars = 0usize;
    let mut natives = Vec::new();
    let mut pos = 0usize;
    for (at, e) in placed {
        let chunk: String = chars[pos..at].iter().collect();
        out_chars += chunk.chars().count();
        out.push_str(&chunk);
        pos = at;
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
            out_chars += 1;
        }
        let emote = tiktok_emote(e);
        let len = emote.name.chars().count();
        natives.push(NativeEmote { start: out_chars, end: out_chars + len, emote });
        out.push_str("[emote] ");
        out_chars += len + 1;
    }
    out.push_str(&chars[pos..].iter().collect::<String>());
    (out.trim_end().to_string(), natives)
}

fn received_at(ev: &Event) -> chrono::DateTime<Local> {
    match ev.time.filter(|_| ev.historical).and_then(|t| Local.timestamp_opt(t, 0).single()) {
        Some(t) => t,
        None => Local::now(),
    }
}

fn event_message(channel: &ChannelState, ev: &Event, author: Author, system: String) -> ChatMessage {
    ChatMessage {
        id: ev.id.clone(),
        channel: channel.key.clone(),
        received_at: received_at(ev),
        author: Some(author),
        segments: Vec::new(),
        kind: MessageKind::Event { accent: rgba_u32(EVENT_ACCENT) },
        reply: None,
        plain_text: system.clone(),
        system_text: Some(system.into()),
        mentions_me: false,
        deleted: AtomicBool::new(false),
        historical: ev.historical,
    }
}

/// Map a decoded event to chat events. Viewer counts, control and access
/// messages are handled by the session.
fn translate(channel: &ChannelState, ev: &Event, my_logins: &[String]) -> Vec<ChatEvent> {
    let key = channel.key.clone();
    match &ev.kind {
        EventKind::Chat { text, emotes } => {
            let author = author_from(&ev.user);
            let (text, natives) = place_emotes(text, emotes);
            if text.is_empty() {
                return Vec::new();
            }
            let is_me = my_logins.iter().any(|m| m.eq_ignore_ascii_case(&author.login));
            let tok = tokenize(&text, &natives, channel, Platform::TikTok, &author.id, my_logins);
            vec![ChatEvent::Message(Arc::new(ChatMessage {
                id: ev.id.clone(),
                channel: key,
                received_at: received_at(ev),
                author: Some(author),
                segments: tok.segments,
                kind: MessageKind::Chat,
                reply: None,
                system_text: None,
                mentions_me: tok.mentions_me && !is_me,
                plain_text: text,
                deleted: AtomicBool::new(false),
                historical: ev.historical,
            }))]
        }
        EventKind::Gift { name, count } => {
            let author = author_from(&ev.user);
            let what = if name.is_empty() { "a gift".to_string() } else { name.clone() };
            let text = if *count > 1 { format!("{} sent {what} ×{count}", author.display_name) } else { format!("{} sent {what}", author.display_name) };
            vec![ChatEvent::Message(Arc::new(event_message(channel, ev, author, text)))]
        }
        EventKind::Sub { months } => {
            let author = author_from(&ev.user);
            let text = if *months > 1 { format!("{} subscribed for {months} months", author.display_name) } else { format!("{} subscribed", author.display_name) };
            vec![ChatEvent::Message(Arc::new(event_message(channel, ev, author, text)))]
        }
        EventKind::Delete { messages, users } => messages
            .iter()
            .map(|id| ChatEvent::DeleteMessage { channel: key.clone(), message_id: id.clone() })
            .chain(users.iter().map(|id| ChatEvent::ClearUser { channel: key.clone(), user_id: id.clone() }))
            .collect(),
        EventKind::Viewers(_) | EventKind::Control(_) | EventKind::AccessDenied => Vec::new(),
    }
}

/// Recently seen event ids, so reconnects (which replay recent chat) don't duplicate.
#[derive(Default)]
struct Seen {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    /// False if `id` was already seen.
    fn insert(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if !self.set.insert(id.to_string()) {
            return false;
        }
        self.order.push_back(id.to_string());
        while self.order.len() > 4096 {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

pub fn connect(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>) -> Connection {
    let (outgoing, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = crate::rt::spawn(run(channel, tx, rx)).abort_handle();
    Connection { outgoing, task }
}

/// Store fresh channel info and tell the room.
fn apply_room(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, room: &Room) {
    let fresh = info_from(room);
    let updated = {
        let mut info = channel.info.write();
        info.display_name = fresh.display_name;
        if fresh.avatar_url.is_some() {
            info.avatar_url = fresh.avatar_url;
        }
        if fresh.last_title.is_some() {
            info.last_title = fresh.last_title;
        }
        info.live = fresh.live;
        info.clone()
    };
    emit(tx, ChatEvent::ChannelUpdated(updated));
    crate::rt::request_redraw();
}

fn set_offline(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>) {
    let updated = {
        let mut info = channel.info.write();
        info.live = None;
        info.clone()
    };
    emit(tx, ChatEvent::ChannelUpdated(updated));
    crate::rt::request_redraw();
}

enum SessionEnd {
    Stop,
    Reconnect(String),
    /// The broadcast ended (or was suspended).
    Ended(String),
    /// TikTok won't let anonymous viewers read this chat.
    Denied(String),
    Blocked(u64),
}

/// Wait `delay`, answering sends meanwhile. False when the room is gone.
async fn wait(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>, delay: Duration) -> bool {
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return true,
            out = rx.recv() => match out {
                None => return false,
                Some(_) => { emit_system(tx, &channel.key, "TikTok chat is read-only in PeepoChat."); }
            },
        }
    }
}

async fn run(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>, mut rx: tokio::sync::mpsc::UnboundedReceiver<Outgoing>) {
    let key = channel.key.clone();
    let mut attempt: u32 = 0;
    let mut ended_room: Option<u64> = None;
    let mut seen = Seen::default();
    let offline_wait = || Duration::from_secs(60 + rand::random::<u64>() % 10);
    loop {
        if !emit_status(&tx, &key, ConnStatus::Connecting) {
            return;
        }
        let login = channel.info.read().login.clone();
        let delay = match fetch_room(&login).await {
            Err(err) => {
                let (msg, delay) = match err.downcast_ref::<Blocked>() {
                    Some(b) => (b.to_string(), Duration::from_secs(b.secs)),
                    None => (format!("{err:#}"), backoff(attempt).max(Duration::from_secs(5))),
                };
                log::warn!("tiktok: room lookup for {login} failed: {msg}");
                attempt = attempt.saturating_add(1);
                if !emit_status(&tx, &key, ConnStatus::Disconnected(msg)) {
                    return;
                }
                delay
            }
            Ok(mut room) => {
                // The room API can lag behind an end-of-stream message.
                if room.room_id.is_some() && room.room_id == ended_room {
                    room.room_id = None;
                }
                apply_room(&channel, &tx, &room);
                match room.room_id {
                    None => {
                        if !emit_status(&tx, &key, ConnStatus::Idle("Offline — waiting for a live broadcast".into())) {
                            return;
                        }
                        offline_wait()
                    }
                    Some(room_id) => {
                        let cookie = match guest_cookie().await {
                            Ok(c) => Ok(c),
                            Err(err) => Err(match err.downcast_ref::<Blocked>() {
                                Some(b) => SessionEnd::Blocked(b.secs),
                                None => SessionEnd::Reconnect(format!("{err:#}")),
                            }),
                        };
                        let end = match cookie {
                            Err(end) => end,
                            Ok(cookie) => {
                                let mut connected = false;
                                let res = session(&channel, &tx, &mut rx, room_id, &cookie, &mut connected, &mut seen).await;
                                if connected {
                                    attempt = 0;
                                }
                                match res {
                                    Ok(end) => end,
                                    Err(err) => SessionEnd::Reconnect(format!("{err:#}")),
                                }
                            }
                        };
                        match end {
                            SessionEnd::Stop => return,
                            SessionEnd::Reconnect(reason) => {
                                log::debug!("tiktok {login}: {reason}");
                                attempt = attempt.saturating_add(1);
                                if !emit_status(&tx, &key, ConnStatus::Disconnected(reason)) {
                                    return;
                                }
                                backoff(attempt).max(Duration::from_secs(5))
                            }
                            SessionEnd::Blocked(secs) => {
                                let b = Blocked { secs };
                                log::warn!("tiktok {login}: {b}");
                                if !emit_status(&tx, &key, ConnStatus::Error(b.to_string())) {
                                    return;
                                }
                                Duration::from_secs(secs)
                            }
                            SessionEnd::Ended(text) => {
                                ended_room = Some(room_id);
                                set_offline(&channel, &tx);
                                emit_system(&tx, &key, text);
                                if !emit_status(&tx, &key, ConnStatus::Idle("Offline — waiting for a live broadcast".into())) {
                                    return;
                                }
                                offline_wait()
                            }
                            SessionEnd::Denied(text) => {
                                emit_system(&tx, &key, text.clone());
                                if !emit_status(&tx, &key, ConnStatus::Error(text)) {
                                    return;
                                }
                                Duration::from_secs(600)
                            }
                        }
                    }
                }
            }
        };
        if !wait(&channel, &tx, &mut rx, delay).await {
            return;
        }
    }
}

async fn session(
    channel: &Arc<ChannelState>,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    room_id: u64,
    cookie: &str,
    connected: &mut bool,
    seen: &mut Seen,
) -> anyhow::Result<SessionEnd> {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let key = channel.key.clone();
    let mut req = socket_url(room_id).into_client_request()?;
    let headers = req.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(USER_AGENT));
    headers.insert("Cookie", HeaderValue::from_str(cookie)?);
    headers.insert("Origin", HeaderValue::from_static("https://www.tiktok.com"));
    headers.insert("Referer", HeaderValue::from_static("https://www.tiktok.com/"));
    let ws = match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => ws,
        Err(WsError::Http(resp)) => {
            let status = resp.status().as_u16();
            if matches!(status, 401 | 403) {
                forget_cookie();
            }
            if matches!(status, 403 | 429) {
                return Ok(SessionEnd::Blocked(BLOCKED_WAIT));
            }
            anyhow::bail!("TikTok chat refused the connection ({status})");
        }
        Err(e) => return Err(e.into()),
    };
    let (mut sink, mut stream) = ws.split();
    sink.send(Message::Binary(heartbeat(room_id).into())).await?;
    sink.send(Message::Binary(enter_room(room_id).into())).await?;
    let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    let mut deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    let mine = my_logins(Platform::TikTok);

    loop {
        tokio::select! {
            frame = tokio::time::timeout_at(deadline, stream.next()) => {
                let frame = match frame {
                    Err(_) => return Ok(SessionEnd::Reconnect("TikTok chat stopped responding".into())),
                    Ok(None) => return Ok(SessionEnd::Reconnect("Connection closed".into())),
                    Ok(Some(Err(e))) => return Err(e.into()),
                    Ok(Some(Ok(f))) => f,
                };
                deadline = tokio::time::Instant::now() + READ_TIMEOUT;
                let data = match frame {
                    Message::Binary(b) => b,
                    Message::Close(_) => return Ok(SessionEnd::Reconnect("Connection closed by server".into())),
                    _ => continue,
                };
                let Some(batch) = decode_frame(&data) else {
                    log::debug!("tiktok {}: undecodable frame ({} bytes)", key.id, data.len());
                    return Ok(SessionEnd::Reconnect("TikTok sent an unsupported chat response".into()));
                };
                if let Some(ack) = batch.ack {
                    sink.send(Message::Binary(ack.into())).await?;
                }
                if batch.room_traffic && !*connected {
                    *connected = true;
                    if !emit_status(tx, &key, ConnStatus::Connected) { return Ok(SessionEnd::Stop); }
                }
                for ev in batch.events {
                    if ev.room_id.is_some_and(|r| r != room_id) {
                        continue;
                    }
                    log::trace!("tiktok {}: {:?}", key.id, ev.kind);
                    match &ev.kind {
                        EventKind::Viewers(n) => {
                            let updated = {
                                let mut info = channel.info.write();
                                match info.live.as_mut() {
                                    Some(live) if live.viewers != Some(*n) => {
                                        live.viewers = Some(*n);
                                        Some(info.clone())
                                    }
                                    _ => None,
                                }
                            };
                            if let Some(info) = updated {
                                emit(tx, ChatEvent::ChannelUpdated(info));
                            }
                            continue;
                        }
                        EventKind::Control(3) => return Ok(SessionEnd::Ended("The TikTok broadcast ended.".into())),
                        EventKind::Control(4) => return Ok(SessionEnd::Ended("The TikTok broadcast was suspended.".into())),
                        EventKind::Control(1) => { emit_system(tx, &key, "The TikTok broadcast is paused."); continue; }
                        EventKind::Control(2) => { emit_system(tx, &key, "The TikTok broadcast resumed."); continue; }
                        EventKind::AccessDenied => return Ok(SessionEnd::Denied("TikTok is not allowing anonymous access to this live chat.".into())),
                        _ => {}
                    }
                    if !seen.insert(&ev.id) {
                        continue;
                    }
                    for out in translate(channel, &ev, &mine) {
                        if !emit(tx, out) { return Ok(SessionEnd::Stop); }
                    }
                }
            }
            _ = beat.tick() => {
                sink.send(Message::Binary(heartbeat(room_id).into())).await?;
            }
            out = rx.recv() => {
                if out.is_none() { return Ok(SessionEnd::Stop); }
                emit_system(tx, &key, "TikTok chat is read-only in PeepoChat.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_channel() -> Arc<ChannelState> {
        ChannelState::new(ChannelInfo {
            platform: Platform::TikTok,
            id: "42".into(),
            login: "host".into(),
            display_name: "Host".into(),
            avatar_url: None,
            kick_chatroom_id: None,
            kick_channel_id: None,
            live: Some(LiveInfo::default()),
            last_title: None,
        })
    }

    fn msg(fields: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        fields(&mut out);
        out
    }

    fn image(url: &str) -> Vec<u8> {
        msg(|m| pb::bytes(m, 1, url.as_bytes()))
    }

    fn wrapper(method: &str, payload: &[u8]) -> Vec<u8> {
        msg(|m| {
            pb::bytes(m, 1, method.as_bytes());
            pb::bytes(m, 2, payload);
        })
    }

    /// A gzip'd `msg` frame holding a chat message, a viewer count and an
    /// unknown message type, asking for an ack.
    fn chat_frame() -> Vec<u8> {
        let common = msg(|m| {
            pb::int(m, 2, 7001);
            pb::int(m, 3, 555);
            pb::int(m, 4, 1_700_000_000);
        });
        let badge_detail = msg(|m| pb::bytes(m, 2, &image("https://p16.tiktokcdn.com/badge.png")));
        let badge = msg(|m| {
            pb::int(m, 3, 1);
            pb::bytes(m, 20, &badge_detail);
        });
        let hidden_badge = msg(|m| {
            pb::int(m, 3, 8);
            pb::int(m, 11, 0);
            pb::bytes(m, 20, &badge_detail);
        });
        let user = msg(|m| {
            pb::int(m, 1, 123456789);
            pb::bytes(m, 3, "Nick Name".as_bytes());
            pb::bytes(m, 38, b"Some.User");
            pb::bytes(m, 64, &badge);
            pb::bytes(m, 64, &hidden_badge);
        });
        let identity = msg(|m| pb::int(m, 5, 1));
        let emote = msg(|m| {
            pb::int(m, 1, 3);
            pb::bytes(m, 2, &msg(|e| {
                pb::bytes(e, 1, b"e1");
                pb::bytes(e, 2, &image("https://p16.tiktokcdn.com/e1.png"));
            }));
        });
        let chat = msg(|m| {
            pb::bytes(m, 1, &common);
            pb::bytes(m, 2, &user);
            pb::bytes(m, 3, "hi @me ünï".as_bytes());
            pb::bytes(m, 13, &emote);
            pb::bytes(m, 18, &identity);
        });
        let seq = msg(|m| {
            pb::bytes(m, 1, &common);
            pb::int(m, 3, 4321);
        });
        let response = msg(|m| {
            pb::bytes(m, 1, &wrapper("WebcastChatMessage", &chat));
            pb::bytes(m, 1, &wrapper("WebcastRoomUserSeqMessage", &seq));
            pb::bytes(m, 1, &wrapper("WebcastLikeMessage", b""));
            pb::bytes(m, 5, b"ext-data");
            pb::int(m, 9, 1);
        });
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &response).unwrap();
        let payload = gz.finish().unwrap();
        msg(|m| {
            pb::int(m, 1, 1);
            pb::int(m, 2, 99);
            pb::bytes(m, 6, b"pb");
            pb::bytes(m, 7, b"msg");
            pb::bytes(m, 8, &payload);
        })
    }

    #[test]
    fn varints() {
        for v in [0u64, 1, 127, 128, 300, 1 << 35, u64::MAX] {
            let mut b = Vec::new();
            pb::put_varint(&mut b, v);
            let mut pos = 0;
            assert_eq!(pb::varint(&b, &mut pos), Some(v));
            assert_eq!(pos, b.len());
        }
        assert_eq!(pb::varint(&[0x80], &mut 0), None);
        assert!(pb::Msg::parse(&[0x0A, 0x05, 0x01]).is_none(), "truncated length-delimited field");
        assert!(pb::Msg::parse(&[0x0F]).is_none(), "bad wire type");
    }

    #[test]
    fn decodes_chat_frame() {
        let batch = decode_frame(&chat_frame()).expect("decodes");
        assert!(batch.room_traffic);
        let ack = pb::Msg::parse(batch.ack.as_ref().expect("ack")).unwrap();
        assert_eq!((ack.int(2), ack.text(7).as_str(), ack.bytes(8)), (99, "ack", &b"ext-data"[..]));
        assert_eq!(batch.events.len(), 2);

        let ev = &batch.events[0];
        assert_eq!((ev.id.as_str(), ev.room_id, ev.time, ev.historical), ("7001", Some(555), Some(1_700_000_000), false));
        assert_eq!(ev.user.id, "123456789");
        assert_eq!(ev.user.handle, "some.user");
        assert_eq!(ev.user.nickname, "Nick Name");
        assert!(ev.user.moderator && !ev.user.broadcaster);
        assert_eq!(ev.user.badges, vec![TtBadge { label: "Moderator".into(), url: "https://p16.tiktokcdn.com/badge.png".into(), scene: 1 }]);
        let EventKind::Chat { text, emotes } = &ev.kind else { panic!("{:?}", ev.kind) };
        assert_eq!(text, "hi @me ünï");
        assert_eq!(emotes, &vec![TtEmote { id: "e1".into(), url: "https://p16.tiktokcdn.com/e1.png".into(), index: 3 }]);
        assert_eq!(batch.events[1].kind, EventKind::Viewers(4321));

        let ch = test_channel();
        let out = translate(&ch, ev, &["me".to_string()]);
        let ChatEvent::Message(m) = &out[0] else { panic!() };
        assert_eq!(m.plain_text, "hi [emote] @me ünï");
        assert!(m.mentions_me);
        let a = m.author.as_ref().unwrap();
        assert_eq!((a.login.as_str(), a.display_name.as_ref(), a.platform), ("some.user", "Nick Name", Platform::TikTok));
        assert_eq!(a.badges.len(), 1, "image moderator badge replaces the built-in one");
        assert!(m.segments.iter().any(|s| matches!(s, crate::model::Segment::Emote { base: Some(e), .. } if e.url.ends_with("e1.png"))));
    }

    #[test]
    fn decodes_events() {
        let user = msg(|m| {
            pb::int(m, 1, 5);
            pb::bytes(m, 3, b"Gifter");
        });
        let details = msg(|m| {
            pb::int(m, 11, 1);
            pb::bytes(m, 16, b"Rose");
        });
        let gift = |end: u64| {
            msg(|m| {
                pb::int(m, 5, 3);
                pb::bytes(m, 7, &user);
                pb::int(m, 9, end);
                pb::bytes(m, 15, &details);
            })
        };
        let control = msg(|m| pb::int(m, 2, 3));
        let delete = msg(|m| pb::bytes(m, 2, &msg(|p| { pb::put_varint(p, 11); pb::put_varint(p, 12); })));
        let response = msg(|m| {
            pb::bytes(m, 1, &wrapper("WebcastGiftMessage", &gift(0)));
            pb::bytes(m, 1, &wrapper("WebcastGiftMessage", &gift(1)));
            pb::bytes(m, 1, &wrapper("WebcastControlMessage", &control));
            pb::bytes(m, 1, &wrapper("WebcastImDeleteMessage", &delete));
        });
        let frame = msg(|m| {
            pb::bytes(m, 7, b"im_enter_room_resp");
            pb::bytes(m, 8, &response);
        });
        let batch = decode_frame(&frame).unwrap();
        assert!(batch.ack.is_none());
        let kinds: Vec<_> = batch.events.iter().map(|e| e.kind.clone()).collect();
        assert_eq!(kinds, vec![
            EventKind::Gift { name: "Rose".into(), count: 3 },
            EventKind::Control(3),
            EventKind::Delete { messages: vec!["11".into(), "12".into()], users: vec![] },
        ]);
        assert!(batch.events[0].historical, "enter-room responses carry backlog");
        let out = translate(&test_channel(), &batch.events[0], &[]);
        let ChatEvent::Message(m) = &out[0] else { panic!() };
        assert_eq!(m.plain_text, "Gifter sent Rose ×3");

        // Heartbeat replies and other frame kinds are fine but carry nothing.
        let hb = decode_frame(&heartbeat(555)).unwrap();
        assert!(!hb.room_traffic && hb.events.is_empty());
        assert!(decode_frame(b"\xff\xff").is_none());
    }

    #[test]
    fn emote_placement() {
        let e = |index| TtEmote { id: "x".into(), url: "https://a/b.png".into(), index };
        assert_eq!(place_emotes("ab", &[e(1)]).0, "a [emote] b");
        assert_eq!(place_emotes("ab", &[e(0), e(1)]).0, "[emote] [emote] ab");
        assert_eq!(place_emotes("", &[e(-1)]).0, "[emote]");
        // UTF-16: the emoji is two units.
        let (t, n) = place_emotes("😀x", &[e(2)]);
        assert_eq!(t, "😀 [emote] x");
        assert_eq!((n[0].start, n[0].end), (2, 9));
    }

    #[test]
    fn handle_parsing() {
        assert_eq!(parse_handle("@Some.User").unwrap(), "some.user");
        assert_eq!(parse_handle("name_1").unwrap(), "name_1");
        assert_eq!(parse_handle("tiktok:abc").unwrap(), "abc");
        assert_eq!(parse_handle("https://www.tiktok.com/@abc/live").unwrap(), "abc");
        assert_eq!(parse_handle("tiktok.com/@abc?lang=en").unwrap(), "abc");
        assert!(parse_handle("https://kick.com/xqc").is_err());
        assert!(parse_handle("a b").is_err());
        assert!(parse_handle("trailing.").is_err());
        assert!(parse_handle("waytoolonghandlewaytoolong").is_err());
        assert_eq!(crate::platforms::parse_channel_url("https://www.tiktok.com/@abc/live"), Some((Platform::TikTok, "@abc".into())));
    }

    #[test]
    fn room_parsing() {
        let v = json!({"statusCode": 0, "data": {
            "user": {"id": "77", "uniqueId": "Abc", "nickname": " A b c ", "roomId": "7717", "avatarThumb": "https://p16.tiktokcdn.com/a.webp"},
            "liveRoom": {"status": 2, "title": "hello", "liveRoomStats": {"userCount": 747}}}});
        let room = room_from(&v, "abc").unwrap();
        assert_eq!(room.room_id, Some(7717));
        let info = info_from(&room);
        assert_eq!((info.id.as_str(), info.login.as_str(), info.display_name.as_str()), ("77", "abc", "A b c"));
        assert_eq!(info.live.as_ref().and_then(|l| l.viewers), Some(747));
        assert_eq!(info.url(), "https://www.tiktok.com/@abc/live");
        let offline = json!({"statusCode": 0, "data": {"user": {"id": "77", "uniqueId": "abc", "roomId": "7717"}, "liveRoom": {"status": 4}}});
        assert!(room_from(&offline, "abc").unwrap().live().is_none());
        assert!(room_from(&json!({"statusCode": 19881007}), "abc").is_err());
        assert!(socket_url(7717).contains("room_id=7717"));
    }

    /// Live check against tiktok.com: a live room must yield chat within 30s.
    /// `TIKTOK_TEST_CHANNEL=name cargo test tiktok_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn tiktok_live() {
        let handle = std::env::var("TIKTOK_TEST_CHANNEL").unwrap_or_else(|_| "tv_asahi_news".into());
        crate::rt::runtime().block_on(async move {
            let room = fetch_room(&handle).await.expect("lookup");
            println!("room: {room:?}");
            let room_id = room.room_id.expect("channel is not live");
            let cookie = guest_cookie().await.expect("cookie");
            let ch = ChannelState::new(info_from(&room));
            let (tx, mut events) = futures::channel::mpsc::unbounded();
            let (_out, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                let mut connected = false;
                let mut seen = Seen::default();
                let _ = session(&ch, &tx, &mut rx, room_id, &cookie, &mut connected, &mut seen).await;
            });
            let end = tokio::time::Instant::now() + Duration::from_secs(30);
            let mut chats = 0;
            while let Ok(Some(ev)) = tokio::time::timeout_at(end, events.next()).await {
                match ev {
                    ChatEvent::Message(m) => {
                        println!("{}: {}", m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default(), m.plain_text);
                        chats += 1;
                    }
                    other => println!("{other:?}"),
                }
            }
            task.abort();
            assert!(chats > 0, "no chat received");
        });
    }
}
