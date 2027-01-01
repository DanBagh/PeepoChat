//! Kick chat: channel lookup via kick.com's web API, live chat via Kick's
//! Pusher websocket, sending via the official public API.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use chrono::Local;
use futures::channel::mpsc::UnboundedSender;
use futures::{SinkExt, StreamExt};
use gpui_kit::SharedString;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use super::{Connection, backoff, emit, emit_status, emit_system, my_logins};
use super::moderation::ChatModes;
use crate::channel::ChannelState;
use crate::model::{
    Author, Badge, ChannelInfo, ChatEvent, ChatMessage, ConnStatus, Emote, EmoteProvider, EmoteScope, LiveInfo,
    MessageKind, Outgoing, Platform, ReplyRef, fallback_name_color, parse_hex_color, readable_on_dark, rgba_u32,
};
use crate::tokenize::{NativeEmote, tokenize};

/// Fallback Pusher credentials (as served by Kick's realtime endpoint, Dec 2026).
const PUSHER_FALLBACK_KEY: &str = "34bf7a0ff419a2a775b9";
const PUSHER_FALLBACK_CLUSTER: &str = "us2";
/// Pusher's activity timeout is 120s; give it some slack.
const READ_TIMEOUT: Duration = Duration::from_secs(75);
const PING_EVERY: Duration = Duration::from_secs(30);
const EVENT_ACCENT: u32 = 0x53FC18FF;

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

fn parse_slug(query: &str) -> anyhow::Result<String> {
    let q = query.trim();
    let slug = match super::parse_channel_url(q) {
        Some((Platform::Kick, s)) => s,
        Some((p, _)) if q.contains('/') => anyhow::bail!("That is a {} link, not a Kick channel", p.label()),
        _ => q.to_string(),
    };
    let slug = slug.trim_start_matches('@').to_lowercase();
    if slug.is_empty() || !slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        anyhow::bail!("\"{}\" is not a valid Kick channel name", query.trim());
    }
    Ok(slug)
}

async fn fetch_channel(slug: &str) -> anyhow::Result<Value> {
    let resp = crate::rt::http()
        .get(format!("https://kick.com/api/v2/channels/{slug}"))
        .header("User-Agent", crate::rt::BROWSER_USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        anyhow::bail!("Kick channel \"{slug}\" not found");
    }
    if !status.is_success() {
        anyhow::bail!("kick.com returned {status} for \"{slug}\"");
    }
    let body = resp.text().await?;
    serde_json::from_str(&body).map_err(|_| anyhow::anyhow!("kick.com returned an unexpected response (blocked?)"))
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

fn live_from(ls: Option<&Value>) -> Option<LiveInfo> {
    let ls = ls.filter(|v| v.is_object())?;
    if ls.get("is_live").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }
    Some(LiveInfo {
        title: as_string(ls.get("session_title")).unwrap_or_default(),
        viewers: as_u64(ls.get("viewer_count")).or_else(|| as_u64(ls.get("viewers"))),
        category: ls
            .get("categories")
            .and_then(|c| c.get(0))
            .and_then(|c| as_string(c.get("name"))),
        video_id: None,
        // "2026-12-16 06:13:29", UTC.
        started_at: as_string(ls.get("start_time"))
            .or_else(|| as_string(ls.get("created_at")))
            .and_then(|s| chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S").ok().map(|t| t.and_utc()).or_else(|| s.parse().ok())),
        thumbnail: ls.get("thumbnail").and_then(|t| as_string(t.get("url")).or_else(|| as_string(Some(t)))).filter(|u| u.starts_with("http")),
    })
}

fn info_from(v: &Value, fallback_slug: &str) -> anyhow::Result<ChannelInfo> {
    let user = v.get("user").cloned().unwrap_or(Value::Null);
    let user_id = as_string(v.get("user_id"))
        .or_else(|| as_string(user.get("id")))
        .ok_or_else(|| anyhow::anyhow!("Kick channel \"{fallback_slug}\" not found"))?;
    let slug = as_string(v.get("slug")).unwrap_or_else(|| fallback_slug.to_string());
    Ok(ChannelInfo {
        last_title: None,
        platform: Platform::Kick,
        id: user_id,
        display_name: as_string(user.get("username")).unwrap_or_else(|| slug.clone()),
        login: slug,
        avatar_url: as_string(user.get("profile_pic")).filter(|s| !s.is_empty()),
        kick_chatroom_id: as_u64(v.get("chatroom").and_then(|c| c.get("id"))),
        kick_channel_id: as_u64(v.get("id")),
        live: live_from(v.get("livestream")),
    })
}

/// Subscriber badges keyed `"subscriber/{months}"`.
fn subscriber_badges(v: &Value) -> HashMap<String, Arc<Badge>> {
    let mut out = HashMap::new();
    for b in v.get("subscriber_badges").and_then(|b| b.as_array()).into_iter().flatten() {
        let Some(months) = as_u64(b.get("months")) else { continue };
        let Some(src) = b.get("badge_image").and_then(|i| as_string(i.get("src"))) else { continue };
        let title = if months == 1 { "1-Month Subscriber".to_string() } else { format!("{months}-Month Subscriber") };
        out.insert(
            format!("subscriber/{months}"),
            Arc::new(Badge {
                id: format!("subscriber/{months}"),
                title: title.into(),
                url: src.clone(),
                preview_url: src,
                provider: EmoteProvider::Kick,
            }),
        );
    }
    out
}

pub async fn lookup(query: &str) -> anyhow::Result<ChannelInfo> {
    let slug = parse_slug(query)?;
    let v = fetch_channel(&slug).await?;
    let mut info = info_from(&v, &slug)?;
    if let Some(lv) = &info.live {
        info.last_title = Some(lv.title.clone());
    } else {
        info.last_title = last_title(&info.login).await;
    }
    Ok(info)
}

/// Title of the most recent past stream (shown while offline).
async fn last_title(slug: &str) -> Option<String> {
    let resp = crate::rt::http()
        .get(format!("https://kick.com/api/v2/channels/{slug}/videos"))
        .header("User-Agent", crate::rt::BROWSER_USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    let v: Value = serde_json::from_str(&resp.text().await.ok()?).ok()?;
    as_string(v.get(0)?.get("session_title")).filter(|t| !t.is_empty())
}

/// Recent chat (about the last 25 messages), oldest first, marked historical.
pub async fn history(channel: &ChannelState) -> anyhow::Result<Vec<Arc<ChatMessage>>> {
    // Keyed by the *channel* id; the chatroom id returns nothing.
    let Some(id) = channel.info.read().kick_channel_id else { return Ok(Vec::new()) };
    let resp = crate::rt::http()
        .get(format!("https://kick.com/api/v2/channels/{id}/messages"))
        .header("User-Agent", crate::rt::BROWSER_USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await?;
    let v: Value = serde_json::from_str(&resp.text().await?)?;
    let mine = my_logins(crate::model::Platform::Kick);
    let mut out = Vec::new();
    for raw in v.pointer("/data/messages").and_then(|m| m.as_array()).into_iter().flatten() {
        let mut data = raw.clone();
        // History gives metadata as a JSON string; live events give an object.
        if let Some(meta) = data.get("metadata").and_then(|m| m.as_str()).and_then(|s| serde_json::from_str::<Value>(s).ok()) {
            data["metadata"] = meta;
        }
        let Some(mut msg) = chat_message(channel, &data, &mine) else { continue };
        msg.historical = true;
        if let Some(t) = as_string(data.get("created_at")).and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok()) {
            msg.received_at = t.with_timezone(&Local);
        }
        out.push(Arc::new(msg));
    }
    out.reverse();
    Ok(out)
}

/// Current live status of a Kick channel (poll every ~60s).
pub async fn refresh_live(info: &ChannelInfo) -> anyhow::Result<Option<LiveInfo>> {
    let v = fetch_channel(&info.login).await?;
    Ok(live_from(v.get("livestream")))
}

// ---------------------------------------------------------------------------
// Message parsing
// ---------------------------------------------------------------------------

fn kick_emote(id: &str, name: &str) -> Arc<Emote> {
    let url = format!("https://files.kick.com/emotes/{id}/fullsize");
    Arc::new(Emote {
        id: id.to_string(),
        name: name.to_string().into(),
        provider: EmoteProvider::Kick,
        scope: EmoteScope::Native,
        url: url.clone(),
        preview_url: url,
        width: 28.0,
        height: 28.0,
        zero_width: false,
        animated: false,
        owner: None,
    })
}

/// Kick's emote sets for a channel (its own, Global, Emojis), for the picker,
/// autocomplete and turning typed names into Kick emote tokens when sending.
pub async fn load_emotes(channel: Arc<ChannelState>, from: crate::cache::From) -> anyhow::Result<()> {
    let slug = channel.info.read().login.clone();
    let url = format!("https://kick.com/emotes/{slug}");
    let request = crate::rt::http().get(&url).header("User-Agent", crate::rt::BROWSER_USER_AGENT).header("Accept", "application/json");
    let v = crate::cache::json_of(request, &url, from).await?.unwrap_or_default();
    let display = channel.info.read().display_name.clone();
    let mut sets = Vec::new();
    for set in v.as_array().into_iter().flatten() {
        let label = match as_string(set.get("name")) {
            Some(n) => n,
            None => display.clone(),
        };
        let emotes: Vec<Arc<Emote>> = set
            .get("emotes")
            .and_then(|e| e.as_array())
            .into_iter()
            .flatten()
            .filter_map(|e| Some(kick_emote(&as_string(e.get("id"))?, &as_string(e.get("name"))?)))
            .collect();
        if !emotes.is_empty() {
            sets.push((label, emotes));
        }
    }
    let mut e = channel.emotes.write();
    for (_, list) in &sets {
        for em in list {
            e.native.entry(em.name.to_string()).or_insert_with(|| em.clone());
        }
    }
    e.kick_sets = sets;
    Ok(())
}

/// Turn typed Kick emote names into `[emote:id:name]` tokens, as Kick expects.
fn encode_emotes(channel: &ChannelState, text: &str) -> String {
    let e = channel.emotes.read();
    text.split(' ')
        .map(|w| match e.native.get(w) {
            Some(em) if em.provider == EmoteProvider::Kick => format!("[emote:{}:{}]", em.id, em.name),
            _ => w.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replace `[emote:12345:name]` tokens with `name`, returning the new text and
/// the char ranges of the emotes in it.
pub fn parse_kick_emotes(content: &str) -> (String, Vec<NativeEmote>) {
    const TAG: &str = "[emote:";
    let mut out = String::with_capacity(content.len());
    let mut out_chars = 0usize;
    let mut emotes = Vec::new();
    let mut rest = content;
    while let Some(pos) = rest.find(TAG) {
        let before = &rest[..pos];
        out.push_str(before);
        out_chars += before.chars().count();
        let after = &rest[pos + TAG.len()..];
        let parsed = after.find(']').and_then(|end| {
            let inner = &after[..end];
            let (id, name) = inner.split_once(':')?;
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) || name.is_empty() {
                return None;
            }
            Some((id, name, end))
        });
        match parsed {
            Some((id, name, end)) => {
                let len = name.chars().count();
                emotes.push(NativeEmote { start: out_chars, end: out_chars + len, emote: kick_emote(id, name) });
                out.push_str(name);
                out_chars += len;
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(TAG);
                out_chars += TAG.chars().count();
                rest = after;
            }
        }
    }
    out.push_str(rest);
    (out, emotes)
}

fn builtin_badge(kind: &str, text: Option<&str>) -> Arc<Badge> {
    let title = text.filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| {
        match kind {
            "broadcaster" => "Broadcaster",
            "moderator" => "Moderator",
            "vip" => "VIP",
            "og" => "OG",
            "founder" => "Founder",
            "verified" => "Verified",
            "staff" => "Staff",
            "sub_gifter" => "Sub Gifter",
            "subscriber" => "Subscriber",
            other => other,
        }
        .to_string()
    });
    let url = format!("builtin:kick/{kind}");
    Arc::new(Badge { id: url.clone(), title: title.into(), url: url.clone(), preview_url: url, provider: EmoteProvider::Kick })
}

fn author_from(channel: &ChannelState, sender: &Value) -> Option<Author> {
    let id = as_string(sender.get("id"))?;
    let username = as_string(sender.get("username")).unwrap_or_default();
    let login = as_string(sender.get("slug")).unwrap_or_else(|| username.to_lowercase());
    let identity = sender.get("identity").cloned().unwrap_or(Value::Null);
    let color = identity
        .get("color")
        .and_then(|c| c.as_str())
        .and_then(parse_hex_color)
        .map(readable_on_dark)
        .unwrap_or_else(|| fallback_name_color(&login));

    let mut badges = Vec::new();
    for b in identity.get("badges").and_then(|b| b.as_array()).into_iter().flatten() {
        let Some(kind) = b.get("type").and_then(|t| t.as_str()) else { continue };
        let text = b.get("text").and_then(|t| t.as_str());
        if kind == "subscriber" {
            let months = as_u64(b.get("count")).unwrap_or(1);
            let chan = channel.badges.read();
            let best = chan
                .iter()
                .filter_map(|(k, badge)| {
                    let m: u64 = k.strip_prefix("subscriber/")?.parse().ok()?;
                    (m <= months).then_some((m, badge.clone()))
                })
                .max_by_key(|(m, _)| *m)
                .map(|(_, b)| b);
            badges.push(best.unwrap_or_else(|| builtin_badge(kind, text)));
        } else {
            badges.push(builtin_badge(kind, text));
        }
    }
    crate::emotes::looks::ask(Platform::Kick, &id);
    let paint = if crate::config::config().read().settings.seventv_paints {
        crate::emotes::paint_for(Platform::Kick, &id)
    } else {
        None
    };
    Some(Author {
        platform: Platform::Kick,
        display_name: SharedString::from(if username.is_empty() { login.clone() } else { username }),
        id,
        login,
        color: Some(color),
        badges,
        paint,
    })
}

/// Build a chat message from a `ChatMessageEvent` payload.
pub fn chat_message(channel: &ChannelState, data: &Value, my_logins: &[String]) -> Option<ChatMessage> {
    let author = author_from(channel, data.get("sender")?)?;
    let content = as_string(data.get("content")).unwrap_or_default();
    let (text, natives) = parse_kick_emotes(&content);
    if !natives.is_empty() {
        let mut e = channel.emotes.write();
        for n in &natives {
            e.native.entry(n.emote.name.to_string()).or_insert_with(|| n.emote.clone());
        }
    }
    let meta = data.get("metadata").filter(|m| m.is_object());
    let reply = meta.and_then(|m| {
        let orig_sender = m.get("original_sender")?;
        let orig_msg = m.get("original_message");
        let body = orig_msg.and_then(|o| as_string(o.get("content"))).unwrap_or_default();
        Some(ReplyRef {
            author: SharedString::from(as_string(orig_sender.get("username")).unwrap_or_default()),
            text: SharedString::from(parse_kick_emotes(&body).0),
            parent_id: orig_msg.and_then(|o| as_string(o.get("id"))),
            thread_id: None,
        })
    });
    let is_me = my_logins.iter().any(|m| m.eq_ignore_ascii_case(&author.login));
    let to_me = reply.as_ref().is_some_and(|r| super::replies_to_me(my_logins, &[r.author.as_ref()]));
    let tok = tokenize(&text, &natives, channel, Platform::Kick, &author.id, my_logins);
    Some(ChatMessage {
        id: as_string(data.get("id")).unwrap_or_default(),
        channel: channel.key.clone(),
        // When Kick says it was sent, so times survive lag.
        received_at: as_string(data.get("created_at")).and_then(|t| chrono::DateTime::parse_from_rfc3339(&t).ok()).map(|t| t.with_timezone(&Local)).unwrap_or_else(Local::now),
        author: Some(author),
        segments: tok.segments,
        kind: MessageKind::Chat,
        reply,
        system_text: None,
        mentions_me: (tok.mentions_me || to_me) && !is_me,
        plain_text: text,
        deleted: AtomicBool::new(false),
        historical: false,
    })
}

fn event_message(channel: &ChannelState, system: String) -> ChatMessage {
    ChatMessage {
        id: String::new(),
        channel: channel.key.clone(),
        received_at: Local::now(),
        author: None,
        segments: Vec::new(),
        kind: MessageKind::Event { accent: rgba_u32(EVENT_ACCENT) },
        reply: None,
        plain_text: system.clone(),
        system_text: Some(system.into()),
        mentions_me: false,
        deleted: AtomicBool::new(false),
        historical: false,
    }
}

/// Map a Pusher event (name + decoded data) to chat events.
pub fn handle_event(channel: &ChannelState, event: &str, data: &Value, my_logins: &[String]) -> Vec<ChatEvent> {
    let key = channel.key.clone();
    let name = event.rsplit('\\').next().unwrap_or(event);
    if crate::banners::kick_event(channel, name, data) {
        return vec![];
    }
    match name {
        "ChatMessageEvent" | "ChatMessageSentEvent" => {
            let data = data.get("message").filter(|m| m.get("sender").is_some()).unwrap_or(data);
            chat_message(channel, data, my_logins)
                .map(|m| vec![ChatEvent::Message(Arc::new(m))])
                .unwrap_or_default()
        }
        "MessageDeletedEvent" => match data.get("message").and_then(|m| as_string(m.get("id"))) {
            Some(id) => vec![ChatEvent::DeleteMessage { channel: key, message_id: id }],
            None => vec![],
        },
        "UserBannedEvent" => {
            let user = data.get("user").cloned().unwrap_or(Value::Null);
            let mut out = Vec::new();
            if let Some(uid) = as_string(user.get("id")) {
                out.push(ChatEvent::ClearUser { channel: key.clone(), user_id: uid });
            }
            let who = as_string(user.get("username")).unwrap_or_else(|| "A user".into());
            let permanent = data.get("permanent").and_then(|p| p.as_bool()).unwrap_or(false);
            let text = match as_u64(data.get("duration")) {
                Some(mins) if !permanent && mins > 0 => {
                    format!("{who} has been timed out for {mins} minute{}.", if mins == 1 { "" } else { "s" })
                }
                _ if !permanent && data.get("expires_at").is_some_and(|e| !e.is_null()) => {
                    format!("{who} has been timed out.")
                }
                _ => format!("{who} has been permanently banned."),
            };
            out.push(ChatEvent::Message(Arc::new(ChatMessage::system(key, text))));
            out
        }
        "ChatroomUpdatedEvent" => {
            if let Some(modes) = ChatModes::from_kick(data) {
                *channel.modes.write() = modes;
                crate::rt::request_redraw();
            }
            vec![]
        }
        "ChatroomClearEvent" => vec![
            ChatEvent::ClearChat { channel: key.clone() },
            ChatEvent::Message(Arc::new(ChatMessage::system(key, "Chat has been cleared by a moderator."))),
        ],
        "SubscriptionEvent" => {
            let who = as_string(data.get("username")).unwrap_or_else(|| "Someone".into());
            let months = as_u64(data.get("months")).unwrap_or(1);
            let text = if months > 1 {
                format!("{who} subscribed for {months} months")
            } else {
                format!("{who} subscribed")
            };
            vec![ChatEvent::Message(Arc::new(event_message(channel, text)))]
        }
        "GiftedSubscriptionsEvent" => {
            let who = as_string(data.get("gifter_username")).unwrap_or_else(|| "Anonymous".into());
            let n = data.get("gifted_usernames").and_then(|g| g.as_array()).map(|a| a.len()).unwrap_or(1);
            let text = format!("{who} gifted {n} sub{}", if n == 1 { "" } else { "s" });
            vec![ChatEvent::Message(Arc::new(event_message(channel, text)))]
        }
        "RewardRedeemedEvent" if crate::config::config().read().settings.show_redeems => {
            let Some(title) = as_string(data.get("reward_title")) else { return vec![] };
            let who = as_string(data.get("username")).unwrap_or_else(|| "Someone".into());
            let mut msg = event_message(channel, format!("{who} redeemed {title}"));
            if let Some(input) = as_string(data.get("user_input")).filter(|i| !i.trim().is_empty()) {
                let (text, natives) = parse_kick_emotes(&input);
                msg.segments = tokenize(&text, &natives, channel, Platform::Kick, "", my_logins).segments;
                msg.plain_text = text;
            }
            vec![ChatEvent::Message(Arc::new(msg))]
        }
        "StreamHostEvent" => {
            let who = as_string(data.get("host_username")).unwrap_or_else(|| "Someone".into());
            let n = as_u64(data.get("number_viewers")).unwrap_or(0);
            vec![ChatEvent::Message(Arc::new(event_message(channel, format!("{who} is hosting with {n} viewers"))))]
        }
        _ => {
            log::debug!("kick: unhandled event {event}");
            vec![]
        }
    }
}

// ---------------------------------------------------------------------------
// Pusher credentials
// ---------------------------------------------------------------------------

/// Pusher app key + cluster for a channel. Kick hands these out from its
/// realtime endpoint (it also offers Centrifugo; we only accept Pusher).
#[derive(Clone, Debug, PartialEq)]
pub struct PusherCreds {
    pub app_key: String,
    pub cluster: String,
}

impl PusherCreds {
    fn fallback() -> Self {
        Self { app_key: PUSHER_FALLBACK_KEY.into(), cluster: PUSHER_FALLBACK_CLUSTER.into() }
    }

    pub fn url(&self) -> String {
        format!(
            "wss://ws-{}.pusher.com/app/{}?protocol=7&client=js&version=8.4.0&flash=false",
            self.cluster, self.app_key
        )
    }
}

fn random_uuid() -> String {
    let b: [u8; 16] = rand::random();
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-4{}-a{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// Ask Kick which Pusher app/cluster serves this channel's chat.
pub async fn fetch_pusher_creds(channel_id: Option<u64>) -> anyhow::Result<PusherCreds> {
    let body = json!({
        "client": {"id": random_uuid(), "type": "web"},
        "capabilities": {"accepted_providers": [{"provider": "pusher"}]}
    });
    let url = match channel_id {
        Some(id) => format!("https://web.kick.com/api/v1/realtime/channels/{id}/chat/connection"),
        None => "https://web.kick.com/api/v1/realtime/connection".to_string(),
    };
    let resp = crate::rt::http()
        .post(url)
        .header("User-Agent", crate::rt::BROWSER_USER_AGENT)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        anyhow::bail!("kick realtime endpoint returned {status}");
    }
    let conns = v.get("data").and_then(|d| d.get("connections")).and_then(|c| c.as_array());
    for c in conns.into_iter().flatten() {
        if c.get("provider").and_then(|p| p.as_str()) != Some("pusher") {
            continue;
        }
        let cred = c.get("credentials").cloned().unwrap_or(Value::Null);
        if let (Some(k), Some(cl)) = (as_string(cred.get("app_key")), as_string(cred.get("cluster"))) {
            return Ok(PusherCreds { app_key: k, cluster: cl });
        }
    }
    anyhow::bail!("kick realtime endpoint offered no Pusher credentials")
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

pub fn connect(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>) -> Connection {
    let (outgoing, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = crate::rt::spawn(run(channel, tx, rx)).abort_handle();
    Connection { outgoing, task }
}

/// Refresh channel info (chatroom id, live status) and subscriber badges.
async fn refresh_channel(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>) -> anyhow::Result<()> {
    let login = channel.info.read().login.clone();
    let v = fetch_channel(&login).await?;
    let fresh = info_from(&v, &login)?;
    let badges = subscriber_badges(&v);
    {
        let mut b = channel.badges.write();
        b.retain(|k, _| !k.starts_with("subscriber/"));
        b.extend(badges);
    }
    let updated = {
        let mut info = channel.info.write();
        info.kick_chatroom_id = fresh.kick_chatroom_id.or(info.kick_chatroom_id);
        info.kick_channel_id = fresh.kick_channel_id.or(info.kick_channel_id);
        info.display_name = fresh.display_name;
        if fresh.avatar_url.is_some() {
            info.avatar_url = fresh.avatar_url;
        }
        info.live = fresh.live;
        info.clone()
    };
    emit(tx, ChatEvent::ChannelUpdated(updated));
    let modes = fetch_channel(&format!("{login}/chatroom")).await;
    let chatroom = modes.ok();
    if let Some(modes) = chatroom.as_ref().and_then(ChatModes::from_kick) {
        *channel.modes.write() = modes;
    }
    crate::banners::kick_now(channel, &login, chatroom.as_ref()).await;
    super::users::refresh_kick_role(channel).await;
    crate::rt::request_redraw();
    Ok(())
}

enum SessionEnd {
    Stop,
    Reconnect(String),
    /// Pusher 4000-4099: don't retry with the same parameters soon.
    ConfigError(String),
}

async fn run(
    channel: Arc<ChannelState>,
    tx: UnboundedSender<ChatEvent>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) {
    let key = channel.key.clone();
    let mut attempt: u32 = 0;
    let mut refreshed = false;
    let mut creds: Option<PusherCreds> = None;
    loop {
        if !emit_status(&tx, &key, ConnStatus::Connecting) {
            return;
        }
        if !refreshed {
            match refresh_channel(&channel, &tx).await {
                Ok(()) => refreshed = true,
                Err(err) => log::warn!("kick: could not refresh {}: {err:#}", key.id),
            }
        }
        if creds.is_none() {
            let channel_id = channel.info.read().kick_channel_id;
            creds = Some(match fetch_pusher_creds(channel_id).await {
                Ok(c) => c,
                Err(err) => {
                    log::warn!("kick: could not fetch pusher credentials: {err:#}; using fallback");
                    PusherCreds::fallback()
                }
            });
        }
        let pusher_url = creds.as_ref().map(PusherCreds::url).unwrap_or_else(|| PusherCreds::fallback().url());
        let mut connected = false;
        let mut long_wait = false;
        let reason = match channel.info.read().kick_chatroom_id {
            None => Err(anyhow::anyhow!("Kick chatroom id unknown (kick.com unreachable?)")),
            Some(id) => Ok(id),
        };
        let reason = match reason {
            Ok(chatroom) => match session(&channel, &tx, &mut rx, &pusher_url, chatroom, &mut connected).await {
                Ok(SessionEnd::Stop) => return,
                Ok(SessionEnd::Reconnect(r)) => r,
                Ok(SessionEnd::ConfigError(r)) => {
                    // Wrong app key / cluster: refetch credentials and back off.
                    creds = None;
                    long_wait = true;
                    if !emit_status(&tx, &key, ConnStatus::Error(r.clone())) {
                        return;
                    }
                    r
                }
                Err(err) => format!("{err:#}"),
            },
            Err(err) => {
                if !emit_status(&tx, &key, ConnStatus::Error(err.to_string())) {
                    return;
                }
                err.to_string()
            }
        };
        if connected {
            attempt = 0;
        }
        if !emit_status(&tx, &key, ConnStatus::Disconnected(reason)) {
            return;
        }
        let delay = if long_wait { Duration::from_secs(60) } else { backoff(attempt) };
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        attempt = attempt.saturating_add(1);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                out = rx.recv() => match out {
                    None => return,
                    Some(Outgoing::Say { text, reply_to, .. }) => {
                        // Sending goes through the HTTP API, so it works while reconnecting.
                        send(&channel, &tx, text, reply_to).await;
                    }
                },
            }
        }
    }
}

async fn session(
    channel: &Arc<ChannelState>,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    pusher_url: &str,
    chatroom: u64,
    connected: &mut bool,
) -> anyhow::Result<SessionEnd> {
    let key = channel.key.clone();
    let (ws, _) = crate::rt::connect_ws(pusher_url).await?;
    let (mut sink, mut stream) = ws.split();
    let my_logins = my_logins(crate::model::Platform::Kick);
    let room = format!("chatrooms.{chatroom}.v2");
    let rewards = format!("chatroom_{chatroom}");
    let mut deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    // A quiet chat says nothing for minutes, so ask whether it's still there.
    let mut pings = tokio::time::interval(PING_EVERY);

    loop {
        tokio::select! {
            frame = tokio::time::timeout_at(deadline, stream.next()) => {
                let frame = match frame {
                    Err(_) => return Ok(SessionEnd::Reconnect("Connection timed out".into())),
                    Ok(None) => return Ok(SessionEnd::Reconnect("Connection closed".into())),
                    Ok(Some(Err(e))) => return Err(e.into()),
                    Ok(Some(Ok(f))) => f,
                };
                deadline = tokio::time::Instant::now() + READ_TIMEOUT;
                let text = match frame {
                    Message::Text(t) => t.to_string(),
                    Message::Close(_) => return Ok(SessionEnd::Reconnect("Connection closed by server".into())),
                    _ => continue,
                };
                let Ok(env) = serde_json::from_str::<Value>(&text) else {
                    log::debug!("kick: bad frame {text}");
                    continue;
                };
                let event = env.get("event").and_then(|e| e.as_str()).unwrap_or("");
                log::trace!("kick {}: event {event}", key.id);
                // `data` is usually a JSON-encoded string.
                let data = match env.get("data") {
                    Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
                    Some(v) => v.clone(),
                    None => Value::Null,
                };
                match event {
                    "pusher:connection_established" => {
                        let sub = json!({"event": "pusher:subscribe", "data": {"auth": "", "channel": room}});
                        sink.send(Message::Text(sub.to_string().into())).await?;
                        let sub = json!({"event": "pusher:subscribe", "data": {"auth": "", "channel": rewards}});
                        sink.send(Message::Text(sub.to_string().into())).await?;
                        let id = channel.info.read().kick_channel_id;
                        if let Some(id) = id {
                            let sub = json!({"event": "pusher:subscribe", "data": {"auth": "", "channel": format!("predictions-channel-{id}")}});
                            sink.send(Message::Text(sub.to_string().into())).await?;
                        }
                    }
                    "pusher_internal:subscription_succeeded" => {
                        *connected = true;
                        if !emit_status(tx, &key, ConnStatus::Connected) { return Ok(SessionEnd::Stop); }
                    }
                    "pusher:ping" => {
                        sink.send(Message::Text(json!({"event": "pusher:pong", "data": {}}).to_string().into())).await?;
                    }
                    "pusher:error" => {
                        let msg = data.get("message").and_then(|m| m.as_str()).unwrap_or("unknown error").to_string();
                        let code = data.get("code").and_then(|c| c.as_u64()).unwrap_or(0);
                        // 4000-4099: don't reconnect with same params; 4100-4199: retry later; 4200+: reconnect.
                        log::warn!("kick pusher error {code}: {msg}");
                        let text = format!("Kick realtime error {code}: {msg}");
                        if (4000..4100).contains(&code) {
                            return Ok(SessionEnd::ConfigError(text));
                        }
                        return Ok(SessionEnd::Reconnect(text));
                    }
                    e if e.starts_with("pusher") => {}
                    // Subs and the like come there too, a second time.
                    e if env.get("channel").and_then(Value::as_str) == Some(rewards.as_str()) && !e.ends_with("RewardRedeemedEvent") => {}
                    e => {
                        for ev in handle_event(channel, e, &data, &my_logins) {
                            if !emit(tx, ev) { return Ok(SessionEnd::Stop); }
                        }
                    }
                }
            }
            _ = pings.tick() => sink.send(Message::Text(json!({"event": "pusher:ping", "data": {}}).to_string().into())).await?,
            out = rx.recv() => {
                let Some(Outgoing::Say { text, reply_to, .. }) = out else { return Ok(SessionEnd::Stop) };
                send(channel, tx, text, reply_to).await;
            }
        }
    }
}

/// Send a chat message through Kick's public API. Kick echoes it back over
/// Pusher, so there is no local echo.
async fn send(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, text: String, reply_to: Option<String>) {
    let key = channel.key.clone();
    let Some(account) = crate::config::account(Platform::Kick) else {
        emit_system(tx, &key, "Log in to Kick to chat.");
        return;
    };
    let text = text.replace(['\r', '\n'], " ").trim().to_string();
    if text.is_empty() {
        return;
    }
    let text = encode_emotes(channel, &text);
    let account = crate::auth::ensure_fresh(account).await;
    let broadcaster: Value = match channel.info.read().id.parse::<u64>() {
        Ok(n) => json!(n),
        Err(_) => {
            emit_system(tx, &key, "Cannot send: unknown Kick broadcaster id.");
            return;
        }
    };
    let mut body = json!({"broadcaster_user_id": broadcaster, "content": text, "type": "user"});
    if let Some(r) = reply_to.filter(|r| !r.is_empty()) {
        body["reply_to_message_id"] = json!(r);
    }
    let res = crate::rt::http()
        .post("https://api.kick.com/public/v1/chat")
        .bearer_auth(&account.access_token)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await;
    match res {
        Ok(resp) if resp.status().is_success() => {}
        Ok(resp) => {
            let status = resp.status();
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            let msg = v.get("message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| status.to_string());
            let hint = if status == reqwest::StatusCode::UNAUTHORIZED { " — try logging in to Kick again" } else { "" };
            emit_system(tx, &key, format!("Kick: message not sent ({msg}){hint}"));
        }
        Err(err) => {
            emit_system(tx, &key, format!("Kick: message not sent ({err})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_channel() -> Arc<ChannelState> {
        ChannelState::new(ChannelInfo {
            platform: Platform::Kick,
            id: "676".into(),
            login: "xqc".into(),
            display_name: "xQc".into(),
            avatar_url: None,
            kick_chatroom_id: Some(668),
            kick_channel_id: Some(668),
            live: None, last_title: None,
        })
    }

    #[test]
    fn emote_tokens() {
        let (t, e) = parse_kick_emotes("hi [emote:37226:KEKW] ünï [emote:1:a b]!");
        assert_eq!(t, "hi KEKW ünï a b!");
        assert_eq!(e.len(), 2);
        assert_eq!((e[0].start, e[0].end, e[0].emote.id.as_str()), (3, 7, "37226"));
        assert_eq!(e[0].emote.url, "https://files.kick.com/emotes/37226/fullsize");
        assert_eq!((e[1].start, e[1].end), (12, 15));
        let (t, e) = parse_kick_emotes("[emote:x:y] [emote:5");
        assert_eq!(t, "[emote:x:y] [emote:5");
        assert!(e.is_empty());
    }

    #[test]
    fn chat_event_parsing() {
        let ch = test_channel();
        ch.badges.write().extend(subscriber_badges(&json!({"subscriber_badges": [
            {"months": 1, "badge_image": {"src": "a"}}, {"months": 6, "badge_image": {"src": "b"}}
        ]})));
        let data = json!({
            "id": "abc", "chatroom_id": 668, "content": "@me hello [emote:1:KEKW]", "type": "reply",
            "created_at": "2024-01-01T00:00:00Z",
            "sender": {"id": 5, "username": "Foo_Bar", "slug": "foo-bar",
                "identity": {"color": "#FF0000", "badges": [
                    {"type": "moderator", "text": "Moderator"}, {"type": "subscriber", "text": "Subscriber", "count": 8}]}},
            "metadata": {"original_sender": {"id": 9, "username": "Bob"},
                "original_message": {"id": "parent", "content": "yo"}}
        });
        let evs = handle_event(&ch, "App\\Events\\ChatMessageEvent", &data, &["me".to_string()]);
        let ChatEvent::Message(m) = &evs[0] else { panic!() };
        assert_eq!(m.id, "abc");
        assert!(m.mentions_me);
        assert_eq!(m.plain_text, "@me hello KEKW");
        let a = m.author.as_ref().unwrap();
        assert_eq!(a.id, "5");
        assert_eq!(a.badges.len(), 2);
        assert_eq!(a.badges[0].url, "builtin:kick/moderator");
        assert_eq!(a.badges[1].url, "b");
        assert_eq!(m.reply.as_ref().unwrap().parent_id.as_deref(), Some("parent"));

        // A reply counts as a mention without the name in it.
        let mut to_bob = data.clone();
        to_bob["content"] = json!("hello");
        assert!(chat_message(&ch, &to_bob, &["bob".into()]).unwrap().mentions_me);
        assert!(!chat_message(&ch, &to_bob, &["me".into()]).unwrap().mentions_me);

        let evs = handle_event(&ch, "App\\Events\\MessageDeletedEvent", &json!({"message": {"id": "abc"}}), &[]);
        assert!(matches!(&evs[0], ChatEvent::DeleteMessage { message_id, .. } if message_id == "abc"));

        let evs = handle_event(&ch, "RewardRedeemedEvent", &json!({"reward_title": "Hydrate", "user_id": 1, "username": "bob", "user_input": "drink up", "reward_background_color": "#00F1FF"}), &[]);
        let ChatEvent::Message(m) = &evs[0] else { panic!() };
        assert_eq!((m.system_text.as_deref(), m.plain_text.as_str(), m.segments.is_empty()), (Some("bob redeemed Hydrate"), "drink up", false));
        let evs = handle_event(
            &ch,
            "App\\Events\\UserBannedEvent",
            &json!({"user": {"id": 5, "username": "Foo"}, "permanent": false, "duration": 10}),
            &[],
        );
        assert!(matches!(&evs[0], ChatEvent::ClearUser { user_id, .. } if user_id == "5"));
        let ChatEvent::Message(m) = &evs[1] else { panic!() };
        assert_eq!(m.plain_text, "Foo has been timed out for 10 minutes.");
    }

    #[test]
    fn slug_parsing() {
        assert_eq!(parse_slug("https://kick.com/xQc").unwrap(), "xqc");
        assert_eq!(parse_slug("some-name").unwrap(), "some-name");
        assert!(parse_slug("a b").is_err());
    }

    /// Live check against kick.com and Pusher: a live chatroom must yield a
    /// ChatMessageEvent within 20s.
    /// `KICK_TEST_CHANNEL=n3on cargo test kick_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn kick_live() {
        let slug = std::env::var("KICK_TEST_CHANNEL").unwrap_or_else(|_| "xqc".into());
        crate::rt::runtime().block_on(async move {
            let v = fetch_channel(&slug).await.expect("lookup");
            let info = info_from(&v, &slug).unwrap();
            println!("info: {info:?}");
            let creds = fetch_pusher_creds(info.kick_channel_id).await.expect("pusher creds");
            println!("creds: {creds:?}");
            let ch = ChannelState::new(info.clone());
            let (ws, _) = tokio_tungstenite::connect_async(creds.url()).await.unwrap();
            let (mut sink, mut stream) = ws.split();
            let end = tokio::time::Instant::now() + Duration::from_secs(20);
            let mut got_chat = false;
            while let Ok(Some(Ok(f))) = tokio::time::timeout_at(end, stream.next()).await {
                let Message::Text(t) = f else { continue };
                let env: Value = serde_json::from_str(t.as_str()).unwrap();
                let event = env["event"].as_str().unwrap_or("").to_string();
                let data: Value = env["data"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(Value::Null);
                if event == "pusher:connection_established" {
                    let sub = json!({"event":"pusher:subscribe","data":{"auth":"","channel":format!("chatrooms.{}.v2", info.kick_chatroom_id.unwrap())}});
                    sink.send(Message::Text(sub.to_string().into())).await.unwrap();
                } else if event.ends_with("ChatMessageEvent") {
                    if !got_chat {
                        println!("raw: {}", t.as_str());
                    }
                    let evs = handle_event(&ch, &event, &data, &[]);
                    if let Some(ChatEvent::Message(m)) = evs.first() {
                        println!("{}: {}", m.author.as_ref().unwrap().display_name, m.plain_text);
                        got_chat = true;
                    }
                } else {
                    println!("{event}: {}", &t.as_str()[..t.as_str().len().min(300)]);
                    assert!(event != "pusher:error", "pusher error");
                }
            }
            assert!(got_chat, "no ChatMessageEvent received (is the channel live?)");
        });
    }
}
