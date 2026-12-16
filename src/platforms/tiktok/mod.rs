//! TikTok LIVE chat, read-only.
//!
//! A channel is looked up on tiktok.com's live room endpoint. While it is live,
//! chat comes from TikTok's webcast socket as gzipped protobuf frames, which
//! [`proto`] decodes. Watching needs only an anonymous `ttwid` cookie, so there
//! is no sign-in, sending or moderation.

mod proto;

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{Local, TimeZone};
use futures::channel::mpsc::UnboundedSender;
use futures::{SinkExt, StreamExt};
use gpui_kit::SharedString;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;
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
use proto::{Common, Envelope, Frame, Payload, Response};

/// tiktok.com turns away clients that don't look like a current browser.
const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const SITE: &str = "https://www.tiktok.com";
/// TikTok's id for its website, which the endpoints below expect.
const WEB_APP_ID: &str = "1988";
/// Gifts, subs and stream notices.
const EVENT_ACCENT: u32 = 0xFE2C55FF;
const PING_EVERY: Duration = Duration::from_secs(10);
/// Silence (not even a ping reply) for this long means the socket is dead.
const SILENCE_LIMIT: Duration = Duration::from_secs(40);
const FRAME_LIMIT: usize = 2 * 1024 * 1024;
const INFLATED_LIMIT: u64 = 4 * 1024 * 1024;
/// Messages read from one frame.
const MESSAGES_PER_FRAME: usize = 1024;
/// How long to back off at least when TikTok rate-limits us.
const RATE_LIMIT_PAUSE: u64 = 300;
const READ_ONLY: &str = "TikTok chat is read-only in PeepoChat.";
const OFFLINE: &str = "Offline — waiting for a live broadcast";

// ---------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------

/// `@name`, `name`, `tiktok:name` or a tiktok.com/@name link → `name`.
pub fn parse_handle(query: &str) -> anyhow::Result<String> {
    let input = query.trim();
    let bare = input.strip_prefix("tiktok:").unwrap_or(input);
    let handle = match super::parse_channel_url(bare) {
        Some((Platform::TikTok, handle)) => handle,
        Some((other, _)) if bare.contains('/') => anyhow::bail!("That is a {} link, not a TikTok channel", other.label()),
        _ if bare.contains('/') => anyhow::bail!("\"{input}\" is not a TikTok link"),
        _ => bare.to_string(),
    };
    let handle = handle.trim_start_matches('@').to_lowercase();
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
    if handle.is_empty() || handle.len() > 24 || handle.ends_with('.') || !handle.chars().all(allowed) {
        anyhow::bail!("\"{input}\" is not a valid TikTok handle");
    }
    Ok(handle)
}

/// TikTok answered 403 or 429.
#[derive(Debug)]
struct RateLimited {
    secs: u64,
}

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TikTok is temporarily limiting connections; retrying in {} min", self.secs.div_ceil(60))
    }
}

impl std::error::Error for RateLimited {}

impl RateLimited {
    fn check(resp: &reqwest::Response) -> anyhow::Result<()> {
        if !matches!(resp.status().as_u16(), 403 | 429) {
            return Ok(());
        }
        let asked: u64 = resp.headers().get("Retry-After").and_then(|v| v.to_str().ok()?.trim().parse().ok()).unwrap_or(0);
        Err(RateLimited { secs: asked.clamp(RATE_LIMIT_PAUSE, 3600) }.into())
    }
}

/// What the live room endpoint says about a channel.
#[derive(Clone, Debug, Default, PartialEq)]
struct Room {
    user_id: String,
    handle: String,
    nickname: String,
    avatar: Option<String>,
    /// Only while live.
    room_id: Option<u64>,
    title: String,
    viewers: Option<u64>,
}

impl Room {
    fn live(&self) -> Option<LiveInfo> {
        self.room_id.map(|_| LiveInfo { title: self.title.clone(), viewers: self.viewers, ..LiveInfo::default() })
    }

    fn info(&self) -> ChannelInfo {
        ChannelInfo {
            platform: Platform::TikTok,
            id: self.user_id.clone(),
            login: self.handle.clone(),
            display_name: self.nickname.clone(),
            avatar_url: self.avatar.clone(),
            kick_chatroom_id: None,
            kick_channel_id: None,
            live: self.live(),
            last_title: Some(self.title.clone()).filter(|t| !t.is_empty()),
        }
    }

    /// Reads the endpoint's JSON. TikTok sends ids as strings or numbers.
    fn parse(json: &Value, handle: &str) -> anyhow::Result<Room> {
        let missing = || anyhow::anyhow!("TikTok user \"@{handle}\" not found");
        let string = |v: &Value| match v {
            Value::String(s) => Some(s.trim().to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        };
        let number = |v: &Value| string(v)?.parse::<u64>().ok();
        if json["statusCode"].as_i64() != Some(0) {
            return Err(missing());
        }
        let (user, room) = (&json["data"]["user"], &json["data"]["liveRoom"]);
        let user_id = string(&user["id"]).filter(|id| !id.is_empty()).ok_or_else(missing)?;
        let handle = string(&user["uniqueId"]).map(|h| h.to_lowercase()).filter(|h| !h.is_empty()).unwrap_or_else(|| handle.to_string());
        let live = room["status"].as_i64() == Some(2);
        Ok(Room {
            user_id,
            nickname: string(&user["nickname"]).filter(|n| !n.is_empty()).unwrap_or_else(|| handle.clone()),
            avatar: ["avatarThumb", "avatarMedium"].into_iter().filter_map(|k| string(&user[k])).find(|u| u.starts_with("https://")),
            room_id: number(&user["roomId"]).filter(|id| live && *id != 0),
            title: string(&room["title"]).unwrap_or_default(),
            viewers: number(&room["liveRoomStats"]["userCount"]),
            handle,
        })
    }
}

async fn fetch_room(handle: &str) -> anyhow::Result<Room> {
    let url = url::Url::parse_with_params(
        &format!("{SITE}/api-live/user/room"),
        [("aid", WEB_APP_ID), ("sourceType", "54"), ("uniqueId", handle)],
    )?;
    let resp = crate::rt::http()
        .get(url)
        .header("User-Agent", BROWSER)
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", format!("{SITE}/"))
        .send()
        .await?;
    RateLimited::check(&resp)?;
    if !resp.status().is_success() {
        anyhow::bail!("tiktok.com returned {} for \"@{handle}\"", resp.status());
    }
    let json: Value = serde_json::from_str(&resp.text().await?).map_err(|_| anyhow::anyhow!("tiktok.com returned an unexpected response (blocked?)"))?;
    Room::parse(&json, handle)
}

pub async fn lookup(query: &str) -> anyhow::Result<ChannelInfo> {
    Ok(fetch_room(&parse_handle(query)?).await?.info())
}

// ---------------------------------------------------------------------------
// Anonymous session
// ---------------------------------------------------------------------------

/// The `ttwid` cookie tiktok.com gives every visitor; the chat socket wants it.
/// One is shared by all TikTok channels.
static VISITOR_COOKIE: Mutex<Option<String>> = Mutex::new(None);

async fn visitor_cookie() -> anyhow::Result<String> {
    if let Some(cookie) = VISITOR_COOKIE.lock().unwrap().clone() {
        return Ok(cookie);
    }
    let resp = crate::rt::http()
        .get(format!("{SITE}/"))
        .header("User-Agent", BROWSER)
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await?;
    RateLimited::check(&resp)?;
    let cookie = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok()?.split(';').next()?.trim().strip_prefix("ttwid="))
        .find(|v| !v.is_empty() && v.len() <= 4096)
        .map(|v| format!("ttwid={v}"))
        .ok_or_else(|| anyhow::anyhow!("tiktok.com did not start a visitor session ({})", resp.status()))?;
    *VISITOR_COOKIE.lock().unwrap() = Some(cookie.clone());
    Ok(cookie)
}

// ---------------------------------------------------------------------------
// Socket
// ---------------------------------------------------------------------------

fn socket_url(room_id: u64) -> String {
    let room = room_id.to_string();
    let query = [
        ("aid", WEB_APP_ID),
        ("app_name", "tiktok_web"),
        ("version_code", "180800"),
        ("device_platform", "web"),
        ("browser_language", "en-US"),
        ("browser_platform", "Win32"),
        ("browser_name", "Mozilla"),
        ("browser_version", "5.0 (Windows)"),
        ("cookie_enabled", "true"),
        ("live_id", "12"),
        ("room_id", room.as_str()),
        ("identity", "audience"),
        ("compress", "gzip"),
        ("resp_content_type", "protobuf"),
        ("heartbeat_duration", "10000"),
        ("history_comment_count", "6"),
        ("screen_width", "1920"),
        ("screen_height", "1080"),
        ("browser_online", "true"),
        ("tz_name", "Europe/Berlin"),
        ("sup_ws_ds_opt", "1"),
        ("update_version_code", "2.0.0"),
        ("webcast_language", "en"),
        ("ws_direct", "1"),
        ("app_language", "en"),
        ("client_enter", "1"),
        ("last_rtt", "150.000"),
        ("did_rule", "3"),
    ];
    url::Url::parse_with_params("wss://webcast-ws.tiktok.com/webcast/im/ws_proxy/ws_reuse_supplement/", query)
        .map(String::from)
        .unwrap_or_default()
}

/// Keeps the socket open (`HeartbeatMessage`: 1 room id).
fn ping(room_id: u64) -> Vec<u8> {
    Frame::encode("hb", &proto::Writer::default().int(1, room_id).build(), 0)
}

/// Joins the room as a viewer, which also sends recent chat
/// (`WebcastImEnterRoomMessage`: 1 room id, 4 live id, 5 role, 9 cursor).
fn join(room_id: u64) -> Vec<u8> {
    let payload = proto::Writer::default().int(1, room_id).int(4, 12).bytes(5, b"audience").bytes(9, b"0").build();
    Frame::encode("im_enter_room", &payload, 0)
}

fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data).take(INFLATED_LIMIT + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= INFLATED_LIMIT).then_some(out)
}

#[derive(Clone, Debug, PartialEq)]
struct Event {
    id: String,
    room_id: Option<u64>,
    /// When TikTok sent it, in seconds since the epoch.
    sent_at: Option<i64>,
    backlog: bool,
    payload: Payload,
}

/// What one socket frame held.
#[derive(Debug, Default)]
struct Received {
    /// Send this back so TikTok keeps delivering.
    ack: Option<Vec<u8>>,
    events: Vec<Event>,
    /// The frame was room chat (not, say, a ping reply).
    from_room: bool,
}

fn read_event(raw: &[u8], backlog: bool) -> Option<Event> {
    let envelope = Envelope::decode(raw)?;
    let payload = Payload::decode(&envelope.method, envelope.payload)?;
    // Skip what isn't worth a line: unfinished gift streaks (the last frame
    // has the total), sub notices other than new and renewed subs, and
    // chatter events without a chatter.
    let user = match &payload {
        Payload::Gift { streakable: true, streak_over: false, .. } => return None,
        Payload::Sub { status, .. } if !matches!(status, 1 | 2) => return None,
        Payload::Chat { user, .. } | Payload::Gift { user, .. } | Payload::Sub { user, .. } => Some(user),
        _ => None,
    };
    if user.is_some_and(|u| u.id.is_empty()) {
        return None;
    }
    let common = Common::of_payload(envelope.payload);
    let id = if common.id != 0 { common.id } else { envelope.id };
    Some(Event {
        id: if id == 0 { String::new() } else { id.to_string() },
        room_id: Some(common.room_id).filter(|r| *r != 0),
        // Up to the year 2100; anything else is junk.
        sent_at: Some(common.sent_at).filter(|t| (1..4_102_444_800).contains(t)).map(|t| t as i64),
        backlog: backlog || envelope.backlog,
        payload,
    })
}

/// Decode one binary socket frame. `None` = not a frame we understand.
fn read_frame(data: &[u8]) -> Option<Received> {
    if data.is_empty() || data.len() > FRAME_LIMIT {
        return None;
    }
    let frame = Frame::decode(data)?;
    let joined = frame.kind == b"im_enter_room_resp";
    if frame.kind != b"msg" && !joined {
        return Some(Received::default());
    }
    let inflated;
    let body = if frame.payload.starts_with(&[0x1F, 0x8B]) {
        inflated = inflate(frame.payload)?;
        &inflated[..]
    } else {
        frame.payload
    };
    let response = Response::decode(body)?;
    let backlog = joined || response.backlog;
    Some(Received {
        ack: (response.wants_ack && response.ack_data.len() <= 16 * 1024).then(|| Frame::encode("ack", response.ack_data, frame.log_id)),
        events: response.messages.iter().take(MESSAGES_PER_FRAME).filter_map(|m| read_event(m, backlog)).collect(),
        from_room: true,
    })
}

// ---------------------------------------------------------------------------
// Chat lines
// ---------------------------------------------------------------------------

fn author(user: &proto::User) -> Author {
    let login = if user.handle.is_empty() { user.id.clone() } else { user.handle.clone() };
    let badge = |id: String, url: String, title: String| Arc::new(Badge { id, preview_url: url.clone(), url, title: title.into(), provider: EmoteProvider::TikTok });
    let builtin = |name: &str, title: &str| {
        let url = format!("builtin:tiktok/{name}");
        badge(url.clone(), url, title.to_string())
    };
    let mut badges = Vec::new();
    if user.host {
        badges.push(builtin("broadcaster", "Host"));
    }
    // TikTok usually sends its own moderator badge; draw ours only when it doesn't.
    if user.moderator && !user.badges.iter().any(|b| b.kind == 1) {
        badges.push(builtin("moderator", "Moderator"));
    }
    for b in &user.badges {
        let name = match b.kind {
            1 => "Moderator",
            4 | 7 => "Subscriber",
            8 => "Gifter level",
            10 => "Fan club",
            11 => "LIVE Pro",
            12 => "Host",
            _ => "TikTok badge",
        };
        let title = if b.text.is_empty() { name.to_string() } else { format!("{name} {}", b.text) };
        badges.push(badge(b.image.clone(), b.image.clone(), title));
    }
    Author {
        platform: Platform::TikTok,
        id: user.id.clone(),
        display_name: SharedString::from(if user.nickname.is_empty() { login.clone() } else { user.nickname.clone() }),
        color: Some(fallback_name_color(&login)),
        login,
        badges,
        paint: None,
    }
}

/// The text standing in for a TikTok emote, which has no name.
const EMOTE_TEXT: &str = "[emote]";

fn emote(e: &proto::Emote) -> Arc<Emote> {
    Arc::new(Emote {
        id: e.id.clone(),
        name: EMOTE_TEXT.into(),
        provider: EmoteProvider::TikTok,
        scope: EmoteScope::Native,
        url: e.image.clone(),
        preview_url: e.image.clone(),
        width: 28.0,
        height: 28.0,
        zero_width: false,
        animated: false,
        owner: None,
    })
}

/// TikTok sends emotes beside the text with a position each. Put an
/// [`EMOTE_TEXT`] into the text for each, and return where (in chars) they are.
fn with_emotes(text: &str, emotes: &[proto::Emote]) -> (String, Vec<NativeEmote>) {
    let chars: Vec<char> = text.chars().collect();
    // TikTok counts in UTF-16 units: the char each unit belongs to.
    let mut char_of_unit: Vec<usize> = chars.iter().enumerate().flat_map(|(i, c)| std::iter::repeat_n(i, c.len_utf16())).collect();
    char_of_unit.push(chars.len());

    let mut ordered: Vec<&proto::Emote> = emotes.iter().collect();
    ordered.sort_by_key(|e| e.at.unwrap_or(u64::MAX));
    let mut slots = Vec::with_capacity(ordered.len());
    let mut earliest = 0;
    for (earlier, e) in ordered.into_iter().enumerate() {
        // Positions count each earlier emote as one unit.
        let unit = e.at.and_then(|at| usize::try_from(at).ok()?.checked_sub(earlier));
        let at = unit.and_then(|u| char_of_unit.get(u).copied()).unwrap_or(chars.len()).max(earliest);
        earliest = at;
        slots.push((at, e));
    }

    let mut out = String::with_capacity(text.len() + slots.len() * (EMOTE_TEXT.len() + 2));
    let mut out_chars = 0;
    let mut push = |out: &mut String, s: &str| {
        out.push_str(s);
        out_chars += s.chars().count();
        out_chars
    };
    let mut placed = Vec::with_capacity(slots.len());
    let mut done = 0;
    for (at, e) in slots {
        push(&mut out, &chars[done..at].iter().collect::<String>());
        done = at;
        if !out.is_empty() && !out.ends_with(' ') {
            push(&mut out, " ");
        }
        let start = push(&mut out, "");
        let end = push(&mut out, EMOTE_TEXT);
        push(&mut out, " ");
        placed.push(NativeEmote { start, end, emote: emote(e) });
    }
    push(&mut out, &chars[done..].iter().collect::<String>());
    (out.trim_end().to_string(), placed)
}

fn line(channel: &ChannelState, ev: &Event, author: Author, text: String, kind: MessageKind, natives: &[NativeEmote], my_logins: &[String]) -> ChatEvent {
    let system = !matches!(kind, MessageKind::Chat);
    let (segments, mentions_me) = if system {
        (Vec::new(), false)
    } else {
        let is_me = my_logins.iter().any(|m| m.eq_ignore_ascii_case(&author.login));
        let tok = tokenize(&text, natives, channel, Platform::TikTok, &author.id, my_logins);
        (tok.segments, tok.mentions_me && !is_me)
    };
    // Backlog keeps TikTok's time; live lines use ours.
    let received_at = ev.sent_at.filter(|_| ev.backlog).and_then(|t| Local.timestamp_opt(t, 0).single()).unwrap_or_else(Local::now);
    ChatEvent::Message(Arc::new(ChatMessage {
        id: ev.id.clone(),
        channel: channel.key.clone(),
        received_at,
        author: Some(author),
        segments,
        kind,
        reply: None,
        system_text: system.then(|| text.clone().into()),
        plain_text: text,
        mentions_me,
        deleted: AtomicBool::new(false),
        historical: ev.backlog,
    }))
}

/// Chat lines and removals for an event. Viewer counts and stream notices are
/// handled by the connection.
fn chat_events(channel: &ChannelState, ev: &Event, my_logins: &[String]) -> Vec<ChatEvent> {
    let notice = |user: &proto::User, say: &dyn Fn(&str) -> String| {
        let who = author(user);
        let text = say(who.display_name.as_ref());
        vec![line(channel, ev, who, text, MessageKind::Event { accent: rgba_u32(EVENT_ACCENT) }, &[], my_logins)]
    };
    match &ev.payload {
        Payload::Chat { user, text, emotes } => {
            let (text, natives) = with_emotes(text, emotes);
            if text.is_empty() {
                return Vec::new();
            }
            vec![line(channel, ev, author(user), text, MessageKind::Chat, &natives, my_logins)]
        }
        Payload::Gift { user, name, count, .. } => {
            let gift = if name.trim().is_empty() { "a gift".to_string() } else { name.split_whitespace().collect::<Vec<_>>().join(" ") };
            let count = (*count).clamp(1, 1_000_000);
            notice(user, &|who| if count > 1 { format!("{who} sent {gift} ×{count}") } else { format!("{who} sent {gift}") })
        }
        Payload::Sub { user, months, .. } => {
            let months = (*months).min(1200);
            notice(user, &|who| if months > 1 { format!("{who} subscribed for {months} months") } else { format!("{who} subscribed") })
        }
        Payload::Deleted { messages, users } => {
            let key = &channel.key;
            let messages = messages.iter().map(|id| ChatEvent::DeleteMessage { channel: key.clone(), message_id: id.to_string() });
            let users = users.iter().map(|id| ChatEvent::ClearUser { channel: key.clone(), user_id: id.to_string() });
            messages.chain(users).collect()
        }
        Payload::Viewers(_) | Payload::Control(_) | Payload::Closed | Payload::Denied => Vec::new(),
    }
}

/// Ids of recent events: rejoining replays recent chat, which shouldn't show twice.
#[derive(Default)]
struct RecentIds {
    ids: HashSet<String>,
    oldest_first: VecDeque<String>,
}

impl RecentIds {
    const KEEP: usize = 4096;

    /// False if `id` was seen already. Events without an id always pass.
    fn first_time(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if !self.ids.insert(id.to_string()) {
            return false;
        }
        self.oldest_first.push_back(id.to_string());
        if self.oldest_first.len() > Self::KEEP {
            let old = self.oldest_first.pop_front().unwrap_or_default();
            self.ids.remove(&old);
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

/// Change the stored channel info and tell the room.
fn update_info(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, change: impl FnOnce(&mut ChannelInfo)) {
    let info = {
        let mut info = channel.info.write();
        change(&mut info);
        info.clone()
    };
    emit(tx, ChatEvent::ChannelUpdated(info));
    crate::rt::request_redraw();
}

/// How a visit to a live room ended.
enum Left {
    /// The room was closed in PeepoChat.
    Closed,
    Retry(String),
    StreamEnded(String),
    /// TikTok won't show this chat to anonymous viewers.
    Refused(String),
    RateLimited(u64),
}

/// Sleep for `delay`, answering attempts to send. False when the room was closed.
async fn pause(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, rx: &mut UnboundedReceiver<Outgoing>, delay: Duration) -> bool {
    let until = Instant::now() + delay;
    loop {
        match tokio::time::timeout_at(until, rx.recv()).await {
            Err(_) => return true,
            Ok(None) => return false,
            Ok(Some(_)) => {
                emit_system(tx, &channel.key, READ_ONLY);
            }
        }
    }
}

async fn run(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>, mut rx: UnboundedReceiver<Outgoing>) {
    let key = channel.key.clone();
    let mut failures: u32 = 0;
    // The room endpoint can still call a stream live after it ended.
    let mut ended: Option<u64> = None;
    let mut recent = RecentIds::default();
    let offline_pause = || Duration::from_secs(60 + rand::random::<u64>() % 10);
    let retry_pause = |failures: u32| backoff(failures).max(Duration::from_secs(5));

    loop {
        if !emit_status(&tx, &key, ConnStatus::Connecting) {
            return;
        }
        let login = channel.info.read().login.clone();
        let room = match fetch_room(&login).await {
            Ok(room) => room,
            Err(err) => {
                let (reason, delay) = match err.downcast_ref::<RateLimited>() {
                    Some(limit) => (limit.to_string(), Duration::from_secs(limit.secs)),
                    None => (format!("{err:#}"), retry_pause(failures)),
                };
                log::warn!("tiktok: looking up {login} failed: {reason}");
                failures = failures.saturating_add(1);
                if !emit_status(&tx, &key, ConnStatus::Disconnected(reason)) || !pause(&channel, &tx, &mut rx, delay).await {
                    return;
                }
                continue;
            }
        };
        let room_id = room.room_id.filter(|id| Some(*id) != ended);
        let fresh = Room { room_id, ..room }.info();
        update_info(&channel, &tx, |info| {
            info.display_name = fresh.display_name;
            info.avatar_url = fresh.avatar_url.or(info.avatar_url.take());
            info.last_title = fresh.last_title.or(info.last_title.take());
            info.live = fresh.live;
        });

        let Some(room_id) = room_id else {
            if !emit_status(&tx, &key, ConnStatus::Idle(OFFLINE.into())) || !pause(&channel, &tx, &mut rx, offline_pause()).await {
                return;
            }
            continue;
        };

        let left = match visitor_cookie().await {
            Err(err) => match err.downcast_ref::<RateLimited>() {
                Some(limit) => Left::RateLimited(limit.secs),
                None => Left::Retry(format!("{err:#}")),
            },
            Ok(cookie) => {
                let mut joined = false;
                let left = watch(&channel, &tx, &mut rx, room_id, &cookie, &mut joined, &mut recent).await;
                if joined {
                    failures = 0;
                }
                left.unwrap_or_else(|err| Left::Retry(format!("{err:#}")))
            }
        };

        let (status, delay) = match left {
            Left::Closed => return,
            Left::Retry(reason) => {
                log::debug!("tiktok {login}: {reason}");
                failures = failures.saturating_add(1);
                (ConnStatus::Disconnected(reason), retry_pause(failures))
            }
            Left::RateLimited(secs) => {
                let limit = RateLimited { secs };
                log::warn!("tiktok {login}: {limit}");
                (ConnStatus::Error(limit.to_string()), Duration::from_secs(secs))
            }
            Left::StreamEnded(text) => {
                ended = Some(room_id);
                update_info(&channel, &tx, |info| info.live = None);
                emit_system(&tx, &key, text);
                (ConnStatus::Idle(OFFLINE.into()), offline_pause())
            }
            Left::Refused(text) => {
                emit_system(&tx, &key, text.clone());
                (ConnStatus::Error(text), Duration::from_secs(600))
            }
        };
        if !emit_status(&tx, &key, status) || !pause(&channel, &tx, &mut rx, delay).await {
            return;
        }
    }
}

/// Read a live room's chat until the socket drops or the stream ends.
async fn watch(
    channel: &Arc<ChannelState>,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut UnboundedReceiver<Outgoing>,
    room_id: u64,
    cookie: &str,
    joined: &mut bool,
    recent: &mut RecentIds,
) -> anyhow::Result<Left> {
    use tokio_tungstenite::tungstenite::Error as WsError;
    let key = channel.key.clone();
    let mut request = socket_url(room_id).into_client_request()?;
    let headers = request.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(BROWSER));
    headers.insert("Cookie", HeaderValue::from_str(cookie)?);
    headers.insert("Origin", HeaderValue::from_static(SITE));
    headers.insert("Referer", HeaderValue::from_static("https://www.tiktok.com/"));
    let socket = match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _)) => socket,
        Err(WsError::Http(resp)) => {
            let status = resp.status().as_u16();
            if matches!(status, 401 | 403) {
                // Maybe the cookie went stale: get a new one next time.
                *VISITOR_COOKIE.lock().unwrap() = None;
            }
            if matches!(status, 403 | 429) {
                return Ok(Left::RateLimited(RATE_LIMIT_PAUSE));
            }
            anyhow::bail!("TikTok chat refused the connection ({status})");
        }
        Err(e) => return Err(e.into()),
    };
    let (mut send, mut receive) = socket.split();
    send.send(Message::Binary(ping(room_id).into())).await?;
    send.send(Message::Binary(join(room_id).into())).await?;
    let mut pings = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    let mut silent_until = Instant::now() + SILENCE_LIMIT;
    let mine = my_logins(Platform::TikTok);

    loop {
        let data = tokio::select! {
            next = tokio::time::timeout_at(silent_until, receive.next()) => match next {
                Err(_) => return Ok(Left::Retry("TikTok chat stopped responding".into())),
                Ok(None) => return Ok(Left::Retry("Connection closed".into())),
                Ok(Some(Err(e))) => return Err(e.into()),
                Ok(Some(Ok(Message::Binary(data)))) => data,
                Ok(Some(Ok(Message::Close(_)))) => return Ok(Left::Retry("Connection closed by server".into())),
                Ok(Some(Ok(_))) => {
                    silent_until = Instant::now() + SILENCE_LIMIT;
                    continue;
                }
            },
            _ = pings.tick() => {
                send.send(Message::Binary(ping(room_id).into())).await?;
                continue;
            }
            out = rx.recv() => {
                if out.is_none() {
                    return Ok(Left::Closed);
                }
                emit_system(tx, &key, READ_ONLY);
                continue;
            }
        };
        silent_until = Instant::now() + SILENCE_LIMIT;
        let Some(received) = read_frame(&data) else {
            log::debug!("tiktok {}: could not read a {} byte frame", key.id, data.len());
            return Ok(Left::Retry("TikTok sent an unsupported chat response".into()));
        };
        if let Some(ack) = received.ack {
            send.send(Message::Binary(ack.into())).await?;
        }
        if received.from_room && !*joined {
            *joined = true;
            if !emit_status(tx, &key, ConnStatus::Connected) {
                return Ok(Left::Closed);
            }
        }
        for ev in received.events.into_iter().filter(|ev| ev.room_id.is_none_or(|r| r == room_id)) {
            log::trace!("tiktok {}: {:?}", key.id, ev.payload);
            match ev.payload {
                Payload::Viewers(viewers) => {
                    let changed = channel.info.read().live.as_ref().is_some_and(|live| live.viewers != Some(viewers));
                    if changed {
                        update_info(channel, tx, |info| {
                            if let Some(live) = info.live.as_mut() {
                                live.viewers = Some(viewers);
                            }
                        });
                    }
                    continue;
                }
                Payload::Control(1) => {
                    emit_system(tx, &key, "The TikTok broadcast is paused.");
                    continue;
                }
                Payload::Control(2) => {
                    emit_system(tx, &key, "The TikTok broadcast resumed.");
                    continue;
                }
                Payload::Control(3) | Payload::Closed => return Ok(Left::StreamEnded("The TikTok broadcast ended.".into())),
                Payload::Control(4) => return Ok(Left::StreamEnded("The TikTok broadcast was suspended.".into())),
                Payload::Denied => return Ok(Left::Refused("TikTok is not allowing anonymous access to this live chat.".into())),
                _ => {}
            }
            if !recent.first_time(&ev.id) {
                continue;
            }
            for out in chat_events(channel, &ev, &mine) {
                if !emit(tx, out) {
                    return Ok(Left::Closed);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Writer;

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

    fn picture(url: &str) -> Vec<u8> {
        Writer::default().bytes(1, url.as_bytes()).build()
    }

    fn envelope(method: &str, payload: Vec<u8>) -> Vec<u8> {
        Writer::default().bytes(1, method.as_bytes()).bytes(2, &payload).build()
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, data).unwrap();
        gz.finish().unwrap()
    }

    /// A gzipped `msg` frame with a chat line, a viewer count and a message
    /// type PeepoChat ignores, asking for an ack.
    fn chat_frame() -> Vec<u8> {
        let common = Writer::default().int(2, 7001).int(3, 555).int(4, 1_700_000_000).build();
        let badge_image = Writer::default().bytes(2, &picture("https://p16.tiktokcdn.com/badge.png")).build();
        let user = Writer::default()
            .int(1, 123456789)
            .bytes(3, "Nick Name".as_bytes())
            .bytes(38, b"Some.User")
            .bytes(64, &Writer::default().int(3, 1).bytes(20, &badge_image).build())
            .bytes(64, &Writer::default().int(3, 8).int(11, 0).bytes(20, &badge_image).build())
            .build();
        let emote = Writer::default().bytes(1, b"e1").bytes(2, &picture("https://p16.tiktokcdn.com/e1.png")).build();
        let chat = Writer::default()
            .bytes(1, &common)
            .bytes(2, &user)
            .bytes(3, "hi @me ünï".as_bytes())
            .bytes(13, &Writer::default().int(1, 3).bytes(2, &emote).build())
            .bytes(18, &Writer::default().int(5, 1).build())
            .build();
        let viewers = Writer::default().bytes(1, &common).int(3, 4321).build();
        let response = Writer::default()
            .bytes(1, &envelope("WebcastChatMessage", chat))
            .bytes(1, &envelope("WebcastRoomUserSeqMessage", viewers))
            .bytes(1, &envelope("WebcastLikeMessage", Vec::new()))
            .bytes(5, b"ext-data")
            .int(9, 1)
            .build();
        Writer::default().int(1, 1).int(2, 99).bytes(6, b"pb").bytes(7, b"msg").bytes(8, &gzip(&response)).build()
    }

    #[test]
    fn reads_chat() {
        let received = read_frame(&chat_frame()).expect("a frame");
        assert!(received.from_room);
        let ack = Frame::decode(received.ack.as_ref().expect("an ack")).unwrap();
        assert_eq!((ack.log_id, ack.kind, ack.payload), (99, &b"ack"[..], &b"ext-data"[..]));
        assert_eq!(received.events.len(), 2, "the like message is skipped");

        let ev = &received.events[0];
        assert_eq!((ev.id.as_str(), ev.room_id, ev.sent_at, ev.backlog), ("7001", Some(555), Some(1_700_000_000), false));
        let Payload::Chat { user, text, emotes } = &ev.payload else { panic!("{:?}", ev.payload) };
        assert_eq!((user.id.as_str(), user.handle.as_str(), user.nickname.as_str()), ("123456789", "some.user", "Nick Name"));
        assert!(user.moderator && !user.host);
        assert_eq!(user.badges.len(), 1, "the hidden badge is dropped");
        assert_eq!(text, "hi @me ünï");
        assert_eq!(emotes[0].at, Some(3));
        assert_eq!(received.events[1].payload, Payload::Viewers(4321));

        let out = chat_events(&test_channel(), ev, &["me".to_string()]);
        let ChatEvent::Message(m) = &out[0] else { panic!() };
        assert_eq!(m.plain_text, "hi [emote] @me ünï");
        assert!(m.mentions_me);
        let a = m.author.as_ref().unwrap();
        assert_eq!((a.login.as_str(), a.display_name.as_ref(), a.platform), ("some.user", "Nick Name", Platform::TikTok));
        assert_eq!(a.badges.len(), 1, "TikTok's moderator badge replaces ours");
        assert!(m.segments.iter().any(|s| matches!(s, crate::model::Segment::Emote { base: Some(e), .. } if e.url.ends_with("e1.png"))));
    }

    #[test]
    fn reads_gifts_and_notices() {
        let user = Writer::default().int(1, 5).bytes(3, b"Gifter").build();
        let gift = |streak_over: u64| {
            let details = Writer::default().int(11, 1).bytes(16, b"Rose").build();
            Writer::default().int(5, 3).bytes(7, &user).int(9, streak_over).bytes(15, &details).build()
        };
        let response = Writer::default()
            .bytes(1, &envelope("WebcastGiftMessage", gift(0)))
            .bytes(1, &envelope("WebcastGiftMessage", gift(1)))
            .bytes(1, &envelope("WebcastControlMessage", Writer::default().int(2, 3).build()))
            .bytes(1, &envelope("WebcastImDeleteMessage", Writer::default().packed(2, &[11, 12]).build()))
            .build();
        let frame = Writer::default().bytes(7, b"im_enter_room_resp").bytes(8, &response).build();
        let received = read_frame(&frame).unwrap();
        assert!(received.ack.is_none());
        let payloads: Vec<_> = received.events.iter().map(|e| &e.payload).collect();
        assert!(matches!(payloads[0], Payload::Gift { count: 3, .. }), "only the finished streak");
        assert_eq!(payloads[1..], [&Payload::Control(3), &Payload::Deleted { messages: vec![11, 12], users: vec![] }]);
        assert!(received.events[0].backlog, "joining sends recent chat");
        let out = chat_events(&test_channel(), &received.events[0], &[]);
        let ChatEvent::Message(m) = &out[0] else { panic!() };
        assert_eq!(m.plain_text, "Gifter sent Rose ×3");

        // Ping replies are understood but carry nothing.
        let pong = read_frame(&ping(555)).unwrap();
        assert!(!pong.from_room && pong.events.is_empty());
        assert!(read_frame(b"\xff\xff").is_none());
    }

    #[test]
    fn places_emotes() {
        let e = |at| proto::Emote { id: "x".into(), image: "https://a/b.png".into(), at };
        assert_eq!(with_emotes("ab", &[e(Some(1))]).0, "a [emote] b");
        assert_eq!(with_emotes("ab", &[e(Some(0)), e(Some(1))]).0, "[emote] [emote] ab");
        assert_eq!(with_emotes("", &[e(None)]).0, "[emote]");
        // The emoji is two UTF-16 units.
        let (text, placed) = with_emotes("😀x", &[e(Some(2))]);
        assert_eq!(text, "😀 [emote] x");
        assert_eq!((placed[0].start, placed[0].end), (2, 9));
    }

    #[test]
    fn handles() {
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
    fn rooms() {
        let live = serde_json::json!({"statusCode": 0, "data": {
            "user": {"id": "77", "uniqueId": "Abc", "nickname": " A b c ", "roomId": "7717", "avatarThumb": "https://p16.tiktokcdn.com/a.webp"},
            "liveRoom": {"status": 2, "title": "hello", "liveRoomStats": {"userCount": 747}}}});
        let room = Room::parse(&live, "abc").unwrap();
        assert_eq!(room.room_id, Some(7717));
        let info = room.info();
        assert_eq!((info.id.as_str(), info.login.as_str(), info.display_name.as_str()), ("77", "abc", "A b c"));
        assert_eq!(info.live.as_ref().and_then(|l| l.viewers), Some(747));
        assert_eq!(info.url(), "https://www.tiktok.com/@abc/live");
        let offline = serde_json::json!({"statusCode": 0, "data": {"user": {"id": "77", "uniqueId": "abc", "roomId": "7717"}, "liveRoom": {"status": 4}}});
        assert!(Room::parse(&offline, "abc").unwrap().live().is_none());
        assert!(Room::parse(&serde_json::json!({"statusCode": 19881007}), "abc").is_err());
        assert!(socket_url(7717).contains("room_id=7717"));
    }

    /// Reads chat from a live room on tiktok.com for up to 30s.
    /// `TIKTOK_TEST_CHANNEL=name cargo test tiktok_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn tiktok_live() {
        let handle = std::env::var("TIKTOK_TEST_CHANNEL").unwrap_or_else(|_| "tv_asahi_news".into());
        crate::rt::runtime().block_on(async move {
            let room = fetch_room(&handle).await.expect("lookup");
            println!("room: {room:?}");
            let room_id = room.room_id.expect("channel is not live");
            let cookie = visitor_cookie().await.expect("cookie");
            let channel = ChannelState::new(room.info());
            let (tx, mut events) = futures::channel::mpsc::unbounded();
            let (_keep_open, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let task = tokio::spawn(async move {
                let (mut joined, mut recent) = (false, RecentIds::default());
                let left = watch(&channel, &tx, &mut rx, room_id, &cookie, &mut joined, &mut recent).await;
                if let Err(err) = left {
                    println!("socket error: {err:#}");
                }
            });
            let end = Instant::now() + Duration::from_secs(30);
            let mut lines = 0;
            while let Ok(Some(ev)) = tokio::time::timeout_at(end, events.next()).await {
                match ev {
                    ChatEvent::Message(m) => {
                        println!("{}: {}", m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default(), m.plain_text);
                        lines += 1;
                    }
                    other => println!("{other:?}"),
                }
            }
            task.abort();
            assert!(lines > 0, "no chat received");
        });
    }
}
