//! Twitch chat over IRC-over-WebSocket (`wss://irc-ws.chat.twitch.tv`), plus
//! channel lookup through the public ivr.fi API.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::rt::Instant;

use chrono::Local;
use futures::channel::mpsc::UnboundedSender;
use futures::{SinkExt, StreamExt};
use gpui_kit::SharedString;
use crate::rt::ws::tungstenite::Message;

use super::{Connection, backoff, emit, emit_status, emit_system, my_logins};
use crate::channel::ChannelState;
use crate::config::Account;
use crate::model::{
    Author, Badge, ChannelInfo, ChatEvent, ChatMessage, ConnStatus, LiveInfo, MessageKind, Outgoing, Platform,
    ReplyRef, fallback_name_color, parse_hex_color, readable_on_dark, rgba_u32,
};
use crate::tokenize::{NativeEmote, tokenize};

const IRC_URL: &str = "wss://irc-ws.chat.twitch.tv:443";
/// Twitch only PINGs about every 5 minutes, so after a quiet spell we ask if it's still there.
const PING_AFTER: Duration = Duration::from_secs(if cfg!(target_family = "wasm") { 120 } else { 45 });
/// With no answer either, the socket is dead.
const READ_TIMEOUT: Duration = Duration::from_secs(if cfg!(target_family = "wasm") { 300 } else { 60 });

// ---------------------------------------------------------------------------
// IRCv3 parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IrcMessage {
    pub tags: HashMap<String, String>,
    pub prefix: Option<String>,
    pub command: String,
    pub params: Vec<String>,
}

impl IrcMessage {
    /// Tag value, `None` when missing or empty.
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags.get(key).map(|s| s.as_str()).filter(|s| !s.is_empty())
    }

    /// Nick from a `nick!user@host` prefix.
    pub fn nick(&self) -> Option<&str> {
        let p = self.prefix.as_deref()?;
        Some(p.split('!').next().unwrap_or(p))
    }

    /// Last parameter (the trailing one for PRIVMSG etc.).
    pub fn trailing(&self) -> &str {
        self.params.last().map(|s| s.as_str()).unwrap_or("")
    }
}

/// Unescape an IRCv3 tag value.
pub fn unescape_tag(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some(':') => out.push(';'),
            Some('s') => out.push(' '),
            Some('\\') => out.push('\\'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Parse one IRC line (without the trailing CRLF).
pub fn parse_irc(line: &str) -> Option<IrcMessage> {
    let mut rest = line.trim_end_matches(['\r', '\n']);
    if rest.is_empty() {
        return None;
    }
    let mut msg = IrcMessage::default();
    if let Some(r) = rest.strip_prefix('@') {
        let (tags, r) = r.split_once(' ')?;
        for kv in tags.split(';') {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            if !k.is_empty() {
                msg.tags.insert(k.to_string(), unescape_tag(v));
            }
        }
        rest = r.trim_start_matches(' ');
    }
    if let Some(r) = rest.strip_prefix(':') {
        let (prefix, r) = r.split_once(' ').unwrap_or((r, ""));
        msg.prefix = Some(prefix.to_string());
        rest = r.trim_start_matches(' ');
    }
    let (cmd, mut r) = rest.split_once(' ').unwrap_or((rest, ""));
    if cmd.is_empty() {
        return None;
    }
    msg.command = cmd.to_ascii_uppercase();
    loop {
        r = r.trim_start_matches(' ');
        if r.is_empty() {
            break;
        }
        if let Some(t) = r.strip_prefix(':') {
            msg.params.push(t.to_string());
            break;
        }
        match r.split_once(' ') {
            Some((p, next)) => {
                msg.params.push(p.to_string());
                r = next;
            }
            None => {
                msg.params.push(r.to_string());
                break;
            }
        }
    }
    Some(msg)
}

/// Parse the `emotes` tag (`id:0-4,6-10/id2:12-15`) against `text`.
/// Positions are char indices with an inclusive end.
pub fn parse_emotes_tag(tag: &str, text: &str) -> Vec<NativeEmote> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    for entry in tag.split('/') {
        let Some((id, ranges)) = entry.split_once(':') else { continue };
        for range in ranges.split(',') {
            let Some((a, b)) = range.split_once('-') else { continue };
            let (Ok(start), Ok(end)) = (a.parse::<usize>(), b.parse::<usize>()) else { continue };
            if start > end || end >= chars.len() {
                continue;
            }
            let name: String = chars[start..=end].iter().collect();
            out.push(NativeEmote { start, end: end + 1, emote: crate::emotes::twitch::native_emote(id, &name) });
        }
    }
    out.sort_by_key(|e| e.start);
    out
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

pub fn connect(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>) -> Connection {
    let (outgoing, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = crate::rt::spawn(run(channel, tx, rx)).abort_handle();
    Connection { outgoing, task }
}

/// Badges / colour Twitch reports for us in USERSTATE, used for local echo.
#[derive(Default, Clone)]
struct SelfState {
    color: Option<String>,
    badges: Option<String>,
    display_name: Option<String>,
}

struct Pending {
    at: Instant,
    text: String,
    action: bool,
    /// The message this one replies to, so our copy shows it like the platform's would.
    reply: Option<ReplyRef>,
}

enum SessionEnd {
    /// Receiver gone or connection handle dropped — stop for good.
    Stop,
    /// Server asked us to reconnect / socket closed.
    Reconnect(String),
}

async fn run(
    channel: Arc<ChannelState>,
    tx: UnboundedSender<ChatEvent>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) {
    let key = channel.key.clone();
    let mut attempt: u32 = 0;
    let mut force_anonymous = false;
    let mut auth_retried = false;
    let mut banned = false;
    loop {
        if !emit_status(&tx, &key, ConnStatus::Connecting) {
            return;
        }
        let mut connected = false;
        let was_banned = banned;
        let end = session(&channel, &tx, &mut rx, &mut connected, &mut force_anonymous, &mut auth_retried, &mut banned).await;
        // A later connection tries as yourself again.
        banned = banned && !was_banned;
        let reason = match end {
            Ok(SessionEnd::Stop) => return,
            Ok(SessionEnd::Reconnect(r)) => r,
            Err(err) => format!("{err:#}"),
        };
        if connected {
            attempt = 0;
        }
        if !emit_status(&tx, &key, ConnStatus::Disconnected(reason)) {
            return;
        }
        // Wait before reconnecting, but keep answering the input box.
        let sleep = crate::rt::sleep(backoff(attempt));
        tokio::pin!(sleep);
        attempt = attempt.saturating_add(1);
        loop {
            tokio::select! {
                _ = &mut sleep => break,
                out = rx.recv() => match out {
                    None => return,
                    Some(Outgoing::Say { .. }) => {
                        if !emit_system(&tx, &key, "Not connected to Twitch chat — message not sent.") {
                            return;
                        }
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
    connected: &mut bool,
    force_anonymous: &mut bool,
    auth_retried: &mut bool,
    banned: &mut bool,
) -> anyhow::Result<SessionEnd> {
    let key = channel.key.clone();
    let login = channel.info.read().login.to_lowercase();
    let room = format!("#{login}");

    let mut account: Option<Account> = if *force_anonymous { None } else { crate::config::account(Platform::Twitch) };
    if let Some(acct) = account.take() {
        account = Some(crate::auth::ensure_fresh(acct).await);
        crate::rt::spawn(crate::emotes::load_user_emotes());
    }

    let ws = crate::rt::ws::connect(IRC_URL).await?;
    let (mut sink, mut stream) = ws.split();

    // Anonymous mode joins without an account and sends through the API instead. So does a chat you're banned from, which can still be read that way.
    let anonymous = anonymous_mode();
    let hidden = account.is_some() && (anonymous || *banned);
    let joined = account.as_ref().filter(|_| !hidden);
    let nick = match joined {
        Some(a) => a.login.to_lowercase(),
        None => format!("justinfan{}", 10000 + rand::random::<u32>() % 89999),
    };
    let mut hello = vec!["CAP REQ :twitch.tv/tags twitch.tv/commands".to_string()];
    match joined {
        Some(a) => hello.push(format!("PASS oauth:{}", a.access_token.trim_start_matches("oauth:"))),
        None => hello.push("PASS SCHMOOPIIE".to_string()),
    }
    hello.push(format!("NICK {nick}"));
    hello.push(format!("JOIN {room}"));
    for line in hello {
        sink.send(Message::Text(line.into())).await?;
    }

    *channel.my_role.write() = None;
    if let Some(a) = account.clone().filter(|_| hidden) {
        // Chat only says what you are there when you join as yourself.
        let channel = channel.clone();
        crate::rt::spawn(async move {
            match moderates(&a, &channel.key.id).await {
                Ok(true) => {
                    *channel.my_role.write() = Some(super::users::Role::Moderator);
                    crate::rt::request_redraw();
                }
                Ok(false) => {}
                Err(err) => log::info!("twitch: could not read the channels you moderate: {err:#}"),
            }
        });
    }
    let my_logins = my_logins(crate::model::Platform::Twitch);
    let mut me = SelfState::default();
    let mut pending: VecDeque<Pending> = VecDeque::new();
    let mut deadline = crate::rt::Instant::now() + READ_TIMEOUT;
    let mut asked = false;
    let mut last_sent = String::new();
    let mut tick = crate::rt::interval(Duration::from_secs(1));

    loop {
        tokio::select! {
            frame = crate::rt::timeout_at(deadline, stream.next()) => {
                let frame = match frame {
                    Err(_) => return Ok(SessionEnd::Reconnect("Connection timed out".into())),
                    Ok(None) => return Ok(SessionEnd::Reconnect("Connection closed".into())),
                    Ok(Some(Err(e))) => return Err(e.into()),
                    Ok(Some(Ok(f))) => f,
                };
                deadline = crate::rt::Instant::now() + READ_TIMEOUT;
                asked = false;
                let text = match frame {
                    Message::Text(t) => t.to_string(),
                    Message::Close(_) => return Ok(SessionEnd::Reconnect("Connection closed by server".into())),
                    _ => continue,
                };
                for line in text.split("\r\n") {
                    let Some(msg) = parse_irc(line) else { continue };
                    match msg.command.as_str() {
                        "PING" => {
                            sink.send(Message::Text(format!("PONG :{}", msg.trailing()).into())).await?;
                        }
                        "RECONNECT" => return Ok(SessionEnd::Reconnect("Server requested reconnect".into())),
                        "JOIN" => {
                            if msg.nick().is_some_and(|n| n.eq_ignore_ascii_case(&nick)) {
                                *connected = true;
                                if !emit_status(tx, &key, ConnStatus::Connected) {
                                    return Ok(SessionEnd::Stop);
                                }
                            }
                        }
                        // Twitch takes you out of a chat that bans you, and doesn't put you back after an unban.
                        "PART" if !hidden && msg.nick().is_some_and(|n| n.eq_ignore_ascii_case(&nick)) => {
                            *banned = account.is_some();
                            return Ok(SessionEnd::Reconnect("Removed from the chat".into()));
                        }
                        "USERSTATE" | "GLOBALUSERSTATE" => {
                            if let Some(c) = msg.tag("color") { me.color = Some(c.to_string()); }
                            if let Some(d) = msg.tag("display-name") { me.display_name = Some(d.to_string()); }
                            if msg.tags.contains_key("badges") { me.badges = msg.tag("badges").map(str::to_string); }
                            // Signed in fine, so a later failure gets its own retry.
                            if msg.command == "GLOBALUSERSTATE" { *auth_retried = false; }
                            if msg.command == "USERSTATE" {
                                *channel.my_role.write() = Some(my_role(&msg));
                                if let (Some(id), Some(acct)) = (msg.tag("id"), account.as_ref()) {
                                    if let Some(p) = pending.pop_front() {
                                        let m = echo_message(channel, acct, &me, &p, id.to_string(), &my_logins);
                                        if !emit(tx, ChatEvent::Message(Arc::new(m))) { return Ok(SessionEnd::Stop); }
                                    }
                                }
                            }
                        }
                        "NOTICE" => {
                            let text = msg.trailing();
                            if text.contains("Login authentication failed") || text.contains("Improperly formatted auth") {
                                // The token may have run out since it was last checked: check it again (refreshing it) and try once more before giving up on it.
                                if !*auth_retried {
                                    *auth_retried = true;
                                    if let Some(acct) = account.as_ref() {
                                        let mut cfg = crate::config::config().write();
                                        if let Some(a) = cfg.accounts.list.iter_mut().find(|a| a.platform == Platform::Twitch && a.user_id == acct.user_id) {
                                            a.expires_at = None;
                                        }
                                    }
                                    return Ok(SessionEnd::Reconnect("Login authentication failed, checking the sign-in".into()));
                                }
                                *force_anonymous = true;
                                emit_status(tx, &key, ConnStatus::Error("Twitch login failed — log in again. Reconnecting anonymously.".into()));
                                return Ok(SessionEnd::Reconnect("Login authentication failed".into()));
                            }
                            // A failed send (slow mode, banned, ...) yields a NOTICE instead of USERSTATE.
                            if msg.tag("msg-id").is_some_and(|id| id.starts_with("msg_")) {
                                pending.pop_front();
                            }
                            if !emit_system(tx, &key, text) { return Ok(SessionEnd::Stop); }
                            if !hidden && account.is_some() && msg.tag("msg-id") == Some("msg_banned") {
                                *banned = true;
                                return Ok(SessionEnd::Reconnect("Banned from the chat".into()));
                            }
                        }
                        _ => {
                            for ev in handle_message(channel, &msg, &my_logins) {
                                if !emit(tx, ev) { return Ok(SessionEnd::Stop); }
                            }
                        }
                    }
                }
            }
            out = rx.recv() => {
                let Some(Outgoing::Say { text, reply_to, reply }) = out else { return Ok(SessionEnd::Stop) };
                if account.is_none() {
                    if !emit_system(tx, &key, "Log in to Twitch to chat.") { return Ok(SessionEnd::Stop); }
                    continue;
                }
                let text = text.replace(['\r', '\n'], " ").trim().to_string();
                if text.is_empty() { continue; }
                let sent = if crate::config::config().read().settings.allow_repeats { unlike(&text, &last_sent) } else { text.clone() };
                last_sent.clone_from(&sent);
                if let Some(a) = account.clone().filter(|_| hidden) {
                    // The sent message comes back through chat like everyone else's.
                    let (tx, key) = (tx.clone(), key.clone());
                    crate::rt::spawn(async move {
                        if let Err(err) = send_by_api(&a, &key.id, &sent, reply_to.as_deref()).await {
                            emit_system(&tx, &key, format!("Message not sent: {err:#}"));
                        }
                    });
                    continue;
                }
                let (body, action) = match sent.strip_prefix("/me ") {
                    Some(rest) => (format!("\u{1}ACTION {rest}\u{1}"), true),
                    None => (sent.clone(), false),
                };
                let line = match reply_to.filter(|r| !r.is_empty()) {
                    Some(id) => format!("@reply-parent-msg-id={id} PRIVMSG {room} :{body}"),
                    None => format!("PRIVMSG {room} :{body}"),
                };
                sink.send(Message::Text(line.into())).await?;
                let shown = if action { text["/me ".len()..].to_string() } else { text };
                pending.push_back(Pending { at: Instant::now(), text: shown, action, reply });
            }
            _ = tick.tick() => {
                // No USERSTATE with an id within 3s: echo with a local id anyway.
                while pending.front().is_some_and(|p| p.at.elapsed() > Duration::from_secs(3)) {
                    let p = pending.pop_front().unwrap();
                    if let Some(acct) = account.as_ref() {
                        let id = format!("local-{}", rand::random::<u64>());
                        let m = echo_message(channel, acct, &me, &p, id, &my_logins);
                        if !emit(tx, ChatEvent::Message(Arc::new(m))) { return Ok(SessionEnd::Stop); }
                    }
                }
                if tx.is_closed() { return Ok(SessionEnd::Stop); }
                if !asked && deadline.saturating_duration_since(crate::rt::Instant::now()) < READ_TIMEOUT - PING_AFTER {
                    asked = true;
                    sink.send(Message::Text("PING :peepochat".into())).await?;
                }
                if account.is_some() && anonymous_mode() != anonymous {
                    return Ok(SessionEnd::Reconnect("Anonymous mode changed".into()));
                }
            }
        }
    }
}

fn anonymous_mode() -> bool {
    crate::config::config().read().settings.anonymous_mode
}

/// What other apps add too, to make a repeated message different without it showing.
const INVISIBLE: char = '\u{E0000}';

/// `text`, made different if it's what was sent last: Twitch doesn't take the same message twice within 30 seconds.
fn unlike(text: &str, last: &str) -> String {
    // Twitch takes 500 characters.
    if text == last && text.chars().count() <= 498 { format!("{text} {INVISIBLE}") } else { text.to_string() }
}

async fn send_by_api(account: &Account, channel: &str, text: &str, reply_to: Option<&str>) -> anyhow::Result<()> {
    let account = crate::auth::ensure_fresh(account.clone()).await;
    let mut body = serde_json::json!({ "broadcaster_id": channel, "sender_id": account.user_id, "message": text });
    if let Some(id) = reply_to.filter(|r| !r.is_empty()) {
        body["reply_parent_message_id"] = id.into();
    }
    let resp = crate::rt::http()
        .post("https://api.twitch.tv/helix/chat/messages")
        .bearer_auth(&account.access_token)
        .header("Client-Id", crate::config::credentials().twitch_client_id)
        .json(&body)
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!(super::users::error_text(resp).await);
    }
    match drop_reason(&resp.json().await?) {
        Some(why) => anyhow::bail!(why),
        None => Ok(()),
    }
}

/// Why Twitch took a message but didn't post it (AutoMod, slow mode and so on).
fn drop_reason(v: &serde_json::Value) -> Option<String> {
    let m = v.pointer("/data/0")?;
    if m.get("is_sent").and_then(|s| s.as_bool()) != Some(false) {
        return None;
    }
    Some(m.pointer("/drop_reason/message").and_then(|s| s.as_str()).unwrap_or("Twitch refused it").to_string())
}

/// Whether the account is a moderator in a channel.
async fn moderates(account: &Account, channel: &str) -> anyhow::Result<bool> {
    let mut after = String::new();
    loop {
        let v: serde_json::Value = crate::rt::http()
            .get("https://api.twitch.tv/helix/moderation/channels")
            .query(&[("user_id", account.user_id.as_str()), ("first", "100"), ("after", after.as_str())])
            .bearer_auth(&account.access_token)
            .header("Client-Id", crate::config::credentials().twitch_client_id)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if v.get("data").and_then(|d| d.as_array()).is_some_and(|d| d.iter().any(|c| c.get("broadcaster_id").and_then(|i| i.as_str()) == Some(channel))) {
            return Ok(true);
        }
        after = v.pointer("/pagination/cursor").and_then(|c| c.as_str()).unwrap_or_default().to_string();
        if after.is_empty() {
            return Ok(false);
        }
    }
}

/// Our role in a channel, from its USERSTATE.
fn my_role(msg: &IrcMessage) -> super::users::Role {
    use super::users::Role;
    let role = Role::from_badges(msg.tag("badges").unwrap_or_default().split(',').filter_map(|b| b.split('/').next()));
    if role == Role::Viewer && msg.tag("mod") == Some("1") { Role::Moderator } else { role }
}

/// Where our own Twitch emotes are in a message we sent. Others get this from Twitch, but our copy is built here.
fn own_emotes(user_id: &str, text: &str) -> Vec<NativeEmote> {
    let mut out = Vec::new();
    let mut start = 0;
    for word in text.split(char::is_whitespace) {
        let end = start + word.chars().count();
        if let Some(emote) = crate::emotes::user_emote(user_id, word) {
            out.push(NativeEmote { start, end, emote });
        }
        start = end + 1;
    }
    out
}

/// Twitch does not echo our own PRIVMSGs; build the message locally.
fn echo_message(
    channel: &ChannelState,
    acct: &Account,
    me: &SelfState,
    p: &Pending,
    id: String,
    my_logins: &[String],
) -> ChatMessage {
    let author = build_author(
        channel,
        &acct.user_id,
        &acct.login,
        me.display_name.as_deref().unwrap_or(&acct.display_name),
        me.color.as_deref(),
        me.badges.as_deref(),
    );
    let tok = tokenize(&p.text, &own_emotes(&acct.user_id, &p.text), channel, Platform::Twitch, &acct.user_id, my_logins);
    ChatMessage {
        id,
        channel: channel.key.clone(),
        received_at: Local::now(),
        author: Some(author),
        segments: tok.segments,
        kind: if p.action { MessageKind::Action } else { MessageKind::Chat },
        reply: p.reply.clone(),
        system_text: None,
        mentions_me: false,
        plain_text: p.text.clone(),
        deleted: AtomicBool::new(false),
        historical: false,
    }
}

pub(crate) fn build_author(
    channel: &ChannelState,
    user_id: &str,
    login: &str,
    display_name: &str,
    color: Option<&str>,
    badges: Option<&str>,
) -> Author {
    let color = color
        .and_then(parse_hex_color)
        .map(readable_on_dark)
        .unwrap_or_else(|| fallback_name_color(login));
    let mut out_badges: Vec<Arc<Badge>> = Vec::new();
    if let Some(b) = badges {
        for item in b.split(',') {
            let (set, ver) = item.split_once('/').unwrap_or((item, "1"));
            if let Some(badge) = crate::emotes::twitch::badge(channel, set, ver) {
                out_badges.push(badge);
            }
        }
    }
    crate::emotes::looks::ask(Platform::Twitch, user_id);
    let paint = if crate::config::config().read().settings.seventv_paints {
        crate::emotes::paint_for(Platform::Twitch, user_id)
    } else {
        None
    };
    let display = if display_name.is_empty() { login } else { display_name };
    Author {
        platform: Platform::Twitch,
        id: user_id.to_string(),
        login: login.to_string(),
        display_name: SharedString::from(display.to_string()),
        color: Some(color),
        badges: out_badges,
        paint,
    }
}

fn author_from(channel: &ChannelState, msg: &IrcMessage) -> Option<Author> {
    let login = msg.tag("login").or_else(|| msg.nick())?.to_string();
    let user_id = msg.tag("user-id").unwrap_or("").to_string();
    Some(build_author(
        channel,
        &user_id,
        &login,
        msg.tag("display-name").unwrap_or(&login),
        msg.tag("color"),
        msg.tag("badges"),
    ))
}

/// Remember native emotes for autocomplete.
fn remember_emotes(channel: &ChannelState, natives: &[NativeEmote]) {
    if natives.is_empty() {
        return;
    }
    let mut e = channel.emotes.write();
    for n in natives {
        e.native.entry(n.emote.name.to_string()).or_insert_with(|| n.emote.clone());
    }
}

/// Drop the first `n` chars from `text` and shift emote ranges accordingly.
fn strip_chars(text: &str, natives: Vec<NativeEmote>, n: usize) -> (String, Vec<NativeEmote>) {
    let stripped: String = text.chars().skip(n).collect();
    let natives = natives
        .into_iter()
        .filter(|e| e.start >= n)
        .map(|mut e| {
            e.start -= n;
            e.end -= n;
            e
        })
        .collect();
    (stripped, natives)
}

const SUB_ACCENT: u32 = 0x9146FFFF;
const RAID_ACCENT: u32 = 0xFF7F50FF;
const BITS_ACCENT: u32 = 0xF5A623FF;
const OTHER_ACCENT: u32 = 0x8E8E9AFF;

fn announcement_accent(color: Option<&str>) -> u32 {
    match color.unwrap_or("PRIMARY").to_ascii_uppercase().as_str() {
        "BLUE" => 0x00D6D6FF,
        "GREEN" => 0x00DB84FF,
        "ORANGE" => 0xFFB31AFF,
        "PURPLE" => 0x9146FFFF,
        _ => 0x9146FFFF,
    }
}

/// Map a parsed IRC message to chat events.
/// When Twitch says the message was sent, so times match the chat's own and survive lag; the arrival time if it doesn't say.
fn sent_at(msg: &IrcMessage) -> chrono::DateTime<Local> {
    msg.tag("tmi-sent-ts")
        .and_then(|t| t.parse::<i64>().ok())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t| t.with_timezone(&Local))
        .unwrap_or_else(Local::now)
}

pub fn handle_message(channel: &ChannelState, msg: &IrcMessage, my_logins: &[String]) -> Vec<ChatEvent> {
    let key = channel.key.clone();
    match msg.command.as_str() {
        "PRIVMSG" => {
            let Some(author) = author_from(channel, msg) else { return vec![] };
            let mut text = msg.trailing().to_string();
            let mut kind = MessageKind::Chat;
            if let Some(inner) = text.strip_prefix("\u{1}ACTION ") {
                text = inner.trim_end_matches('\u{1}').to_string();
                kind = MessageKind::Action;
            }
            if text.ends_with(INVISIBLE) {
                text.truncate(text.trim_end_matches([' ', INVISIBLE]).len());
            }
            let mut natives = msg.tag("emotes").map(|t| parse_emotes_tag(t, &text)).unwrap_or_default();

            let reply = msg.tag("reply-parent-msg-id").map(|pid| {
                let parent_login = msg.tag("reply-parent-user-login").unwrap_or("");
                let parent_display = msg.tag("reply-parent-display-name").unwrap_or(parent_login);
                // Twitch prepends "@parent " to the body of replies.
                let lower = text.to_lowercase();
                for name in [parent_login, parent_display] {
                    let prefix = format!("@{} ", name.to_lowercase());
                    if !name.is_empty() && lower.starts_with(&prefix) {
                        let n = prefix.chars().count();
                        let (t, e) = strip_chars(&text, std::mem::take(&mut natives), n);
                        text = t;
                        natives = e;
                        break;
                    }
                }
                ReplyRef {
                    author: SharedString::from(parent_display.to_string()),
                    text: SharedString::from(msg.tag("reply-parent-msg-body").unwrap_or("").to_string()),
                    parent_id: Some(pid.to_string()),
                    thread_id: msg.tag("reply-thread-parent-msg-id").map(str::to_string),
                }
            });

            if kind == MessageKind::Chat && msg.tag("first-msg") == Some("1") {
                kind = MessageKind::FirstMessage;
            }
            let mut system_text = None;
            if let Some(bits) = msg.tag("bits") {
                kind = MessageKind::Event { accent: rgba_u32(BITS_ACCENT) };
                system_text = Some(SharedString::from(format!("Cheered {bits} bits")));
            } else if let Some(amount) = msg.tag("pinned-chat-paid-amount").and_then(|a| a.parse::<f64>().ok()) {
                // Hype Chat: the amount comes in minor units with its exponent.
                let exp = msg.tag("pinned-chat-paid-exponent").and_then(|e| e.parse::<i32>().ok()).unwrap_or(2);
                let currency = msg.tag("pinned-chat-paid-currency").unwrap_or("");
                let value = amount / 10f64.powi(exp);
                kind = MessageKind::Event { accent: rgba_u32(0xF5A524FF) };
                system_text = Some(SharedString::from(format!("Hype Chat · {} {currency}", if exp == 0 { format!("{value:.0}") } else { format!("{value:.2}") })));
            } else {
                match msg.tag("msg-id") {
                    Some("highlighted-message") => {
                        kind = MessageKind::Event { accent: rgba_u32(0x755EBCFF) };
                        system_text = Some(SharedString::from("Highlighted with channel points"));
                    }
                    Some("gigantified-emote-message") => {
                        kind = MessageKind::Event { accent: rgba_u32(0x755EBCFF) };
                        system_text = Some(SharedString::from("Gigantified an emote"));
                    }
                    Some("animated-message") => {
                        kind = MessageKind::Event { accent: rgba_u32(0x755EBCFF) };
                        system_text = Some(SharedString::from("Sent an animated message"));
                    }
                    _ => {
                        if let Some(id) = msg.tag("custom-reward-id") {
                            kind = MessageKind::Event { accent: rgba_u32(crate::rewards::ACCENT) };
                            system_text = Some(crate::rewards::summary(channel, id).into());
                        }
                    }
                }
            }

            remember_emotes(channel, &natives);
            let is_me = my_logins.iter().any(|m| m.eq_ignore_ascii_case(&author.login));
            let to_me = super::replies_to_me(my_logins, &[msg.tag("reply-parent-user-login").unwrap_or("")]);
            let mut tok = tokenize(&text, &natives, channel, Platform::Twitch, &author.id, my_logins);
            if msg.tag("bits").is_some() {
                let room = msg.tag("source-room-id").or(msg.tag("room-id")).unwrap_or(&channel.key.id);
                tok.segments = crate::emotes::cheer::apply(room, tok.segments);
            }
            let msg = ChatMessage {
                id: msg.tag("id").unwrap_or("").to_string(),
                channel: key,
                received_at: sent_at(msg),
                author: Some(author),
                segments: tok.segments,
                kind,
                reply,
                system_text,
                mentions_me: (tok.mentions_me || to_me) && !is_me,
                plain_text: text,
                deleted: AtomicBool::new(false),
                historical: false,
            };
            vec![ChatEvent::Message(Arc::new(msg))]
        }
        "USERNOTICE" => {
            let msg_id = msg.tag("msg-id").unwrap_or("");
            let author = author_from(channel, msg);
            let accent = match msg_id {
                "sub" | "resub" | "subgift" | "submysterygift" | "anonsubgift" | "anonsubmysterygift"
                | "giftpaidupgrade" | "anongiftpaidupgrade" | "primepaidupgrade" | "communitypayforward"
                | "standardpayforward" | "sharedchatnotice" => SUB_ACCENT,
                "raid" | "unraid" => RAID_ACCENT,
                "bitsbadgetier" => BITS_ACCENT,
                "announcement" => announcement_accent(msg.tag("msg-param-color")),
                _ => OTHER_ACCENT,
            };
            let mut system = msg.tag("system-msg").map(|s| s.trim().to_string()).unwrap_or_default();
            if system.is_empty() {
                system = match msg_id {
                    "announcement" => "Announcement".to_string(),
                    "raid" => format!(
                        "{} is raiding with {} viewers",
                        msg.tag("msg-param-displayName").unwrap_or("Someone"),
                        msg.tag("msg-param-viewerCount").unwrap_or("?")
                    ),
                    other => other.to_string(),
                };
            }
            let text = if msg.params.len() >= 2 { msg.trailing().to_string() } else { String::new() };
            let natives = msg.tag("emotes").map(|t| parse_emotes_tag(t, &text)).unwrap_or_default();
            remember_emotes(channel, &natives);
            let user_id = author.as_ref().map(|a| a.id.clone()).unwrap_or_default();
            let (segments, mentions_me) = if text.is_empty() {
                (Vec::new(), false)
            } else {
                let t = tokenize(&text, &natives, channel, Platform::Twitch, &user_id, my_logins);
                (t.segments, t.mentions_me)
            };
            let plain = if text.is_empty() { system.clone() } else { format!("{system} {text}") };
            let m = ChatMessage {
                id: msg.tag("id").unwrap_or("").to_string(),
                channel: key,
                received_at: sent_at(msg),
                author,
                segments,
                kind: MessageKind::Event { accent: rgba_u32(accent) },
                reply: None,
                system_text: Some(SharedString::from(system)),
                mentions_me,
                plain_text: plain,
                deleted: AtomicBool::new(false),
                historical: false,
            };
            vec![ChatEvent::Message(Arc::new(m))]
        }
        "CLEARCHAT" => {
            if msg.params.len() >= 2 {
                let target = msg.trailing().to_string();
                let mut out = Vec::new();
                if let Some(uid) = msg.tag("target-user-id") {
                    out.push(ChatEvent::ClearUser { channel: key.clone(), user_id: uid.to_string() });
                }
                let text = match msg.tag("ban-duration").and_then(|d| d.parse::<u64>().ok()) {
                    Some(secs) => format!("{target} has been timed out for {}.", format_duration(secs)),
                    None => format!("{target} has been permanently banned."),
                };
                out.push(ChatEvent::Message(Arc::new(ChatMessage::system(key, text))));
                out
            } else {
                vec![
                    ChatEvent::ClearChat { channel: key.clone() },
                    ChatEvent::Message(Arc::new(ChatMessage::system(key, "Chat has been cleared by a moderator."))),
                ]
            }
        }
        "CLEARMSG" => match msg.tag("target-msg-id") {
            Some(id) => vec![ChatEvent::DeleteMessage { channel: key, message_id: id.to_string() }],
            None => vec![],
        },
        "ROOMSTATE" => {
            channel.modes.write().apply_roomstate(|k| msg.tag(k));
            crate::rt::request_redraw();
            vec![]
        }
        _ => vec![],
    }
}

fn format_duration(secs: u64) -> String {
    let unit = |n: u64, u: &str| if n == 1 { format!("1 {u}") } else { format!("{n} {u}s") };
    if secs < 60 {
        unit(secs, "second")
    } else if secs < 3600 && secs % 60 == 0 {
        unit(secs / 60, "minute")
    } else if secs < 86400 && secs % 3600 == 0 {
        unit(secs / 3600, "hour")
    } else if secs % 86400 == 0 {
        unit(secs / 86400, "day")
    } else {
        unit(secs, "second")
    }
}

// ---------------------------------------------------------------------------
// Lookup via ivr.fi
// ---------------------------------------------------------------------------

/// Normalize user input to a Twitch login.
fn parse_login(query: &str) -> anyhow::Result<String> {
    let q = query.trim();
    let login = match super::parse_channel_url(q) {
        Some((Platform::Twitch, l)) => l,
        Some((p, _)) if q.contains('/') => anyhow::bail!("That is a {} link, not a Twitch channel", p.label()),
        _ => q.to_string(),
    };
    let login = login.trim_start_matches(['@', '#']).to_lowercase();
    if login.is_empty() || !login.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        anyhow::bail!("\"{}\" is not a valid Twitch username", query.trim());
    }
    Ok(login)
}

fn live_from_ivr(user: &serde_json::Value) -> Option<LiveInfo> {
    let s = user.get("stream")?;
    if s.is_null() {
        return None;
    }
    Some(LiveInfo {
        title: s.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        viewers: s.get("viewersCount").and_then(|v| v.as_u64()),
        category: s
            .get("game")
            .and_then(|g| g.get("displayName").or_else(|| g.get("name")))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        video_id: None,
        started_at: s.get("createdAt").and_then(|v| v.as_str()).and_then(|v| v.parse().ok()),
        thumbnail: None,
    })
}

async fn ivr_user(param: &str, value: &str) -> anyhow::Result<Option<serde_json::Value>> {
    let resp = crate::rt::http()
        .get("https://api.ivr.fi/v2/twitch/user")
        .query(&[(param, value)])
        .send()
        .await?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        anyhow::bail!("ivr.fi returned {status}");
    }
    let v: serde_json::Value = resp.json().await?;
    Ok(match v {
        serde_json::Value::Array(mut a) if !a.is_empty() => Some(a.swap_remove(0)),
        serde_json::Value::Object(_) => Some(v),
        _ => None,
    })
}

/// Live status straight from Twitch, as `{"stream": ...}` in ivr.fi's shape (ivr.fi can keep reporting a stream for hours after it ends).
/// `None` if Twitch couldn't be asked or doesn't know the user.
async fn gql_stream(login: &str) -> Option<serde_json::Value> {
    let query = format!("{{user(login:{}){{stream{{type createdAt viewersCount title game{{displayName}}}}}}}}", serde_json::Value::from(login));
    let resp = crate::rt::http()
        .post("https://gql.twitch.tv/gql")
        .header("Client-Id", "kimne78kx3ncx6brgo4mv6wki5h1ko")
        .json(&serde_json::json!({ "query": query }))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: serde_json::Value = resp.json().await.ok()?;
    let user = v.pointer("/data/user").filter(|u| u.is_object())?;
    Some(serde_json::json!({ "stream": user.get("stream").cloned().unwrap_or_default() }))
}

/// Live status, from Twitch if it answers, else from ivr.fi.
pub(super) async fn live_status(login: &str, ivr: &serde_json::Value) -> Option<LiveInfo> {
    match gql_stream(login).await {
        Some(v) => live_from_ivr(&v),
        None => live_from_ivr(ivr),
    }
}

pub async fn lookup(query: &str) -> anyhow::Result<ChannelInfo> {
    let login = parse_login(query)?;
    let user = ivr_user("login", &login)
        .await?
        .ok_or_else(|| anyhow::anyhow!("Twitch user \"{login}\" not found"))?;
    let s = |k: &str| user.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let id = s("id");
    if id.is_empty() {
        anyhow::bail!("Twitch user \"{login}\" not found");
    }
    let login = if s("login").is_empty() { login } else { s("login") };
    let display = if s("displayName").is_empty() { login.clone() } else { s("displayName") };
    let live = live_status(&login, &user).await;
    Ok(ChannelInfo {
        platform: Platform::Twitch,
        id,
        login,
        display_name: display,
        avatar_url: Some(s("logo")).filter(|l| !l.is_empty()),
        kick_chatroom_id: None,
        kick_channel_id: None,
        live,
        last_title: user.pointer("/lastBroadcast/title").and_then(|v| v.as_str()).map(str::to_string).filter(|t| !t.is_empty()),
    })
}

/// Recent chat from the recent-messages service (Chatterino's history
/// source), oldest first, marked historical.
pub async fn history(channel: &ChannelState) -> anyhow::Result<Vec<Arc<ChatMessage>>> {
    let login = channel.info.read().login.to_lowercase();
    let url = format!(
        "https://recent-messages.robotty.de/api/v2/recent-messages/{login}?limit=300&hide_moderation_messages=true&hide_moderated_messages=true"
    );
    // The rewards first, as messages sent with one say which.
    let ask = async { crate::rt::http().get(url).send().await?.json::<serde_json::Value>().await };
    let points = async {
        if crate::points::connected()
            && let Err(err) = crate::points::refresh_balance(&channel.key.id).await
        {
            log::info!("points: {err:#}");
        }
    };
    let (v, _, _) = futures::join!(ask, crate::rewards::load(channel), points);
    let v = v?;
    let lines = v.get("messages").and_then(|m| m.as_array()).into_iter().flatten().filter_map(|l| l.as_str());
    Ok(parse_history(channel, lines))
}

/// Up to `limit` messages sent before `before`, oldest first, from logs.ivr.fi (for scrolling back past the loaded history). Empty when the channel isn't logged or nothing older is left.
pub async fn history_before(channel: &ChannelState, before: chrono::DateTime<Local>, limit: usize) -> anyhow::Result<Vec<Arc<ChatMessage>>> {
    let login = channel.info.read().login.to_lowercase();
    let to = before.with_timezone(&chrono::Utc) - chrono::Duration::milliseconds(1);
    // Look back up to 30 days; quiet channels can have long gaps.
    let from = to - chrono::Duration::days(30);
    let fmt = |t: chrono::DateTime<chrono::Utc>| t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let url = format!("https://logs.ivr.fi/channel/{login}?from={}&to={}&raw&limit={limit}&reverse", fmt(from), fmt(to));
    let resp = crate::rt::http().get(url).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status() == reqwest::StatusCode::FORBIDDEN {
        return Ok(Vec::new());
    }
    let text = resp.error_for_status()?.text().await?;
    // Newest first from the service; the chat wants oldest first.
    let mut out = parse_history(channel, text.lines());
    out.retain(|m| m.received_at < before);
    out.sort_by_key(|m| m.received_at);
    Ok(out)
}

/// Months of logs.ivr.fi logs for one chatter in a channel, newest first.
pub async fn user_log_months(channel: &ChannelState, user_login: &str) -> anyhow::Result<Vec<(u32, u32)>> {
    let login = channel.info.read().login.to_lowercase();
    let url = format!("https://logs.ivr.fi/list?channel={login}&user={}", user_login.to_lowercase());
    let resp = crate::rt::http().get(url).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("This channel isn't logged by logs.ivr.fi");
    }
    let v: serde_json::Value = resp.json().await?;
    let num = |x: &serde_json::Value| x.as_str().and_then(|s| s.parse().ok()).or_else(|| x.as_u64().map(|n| n as u32));
    Ok(v.get("availableLogs")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .filter_map(|m| Some((num(m.get("year")?)?, num(m.get("month")?)?)))
        .collect())
}

/// One month of a chatter's messages in a channel from logs.ivr.fi, oldest first.
pub async fn user_log_month(channel: &ChannelState, user_login: &str, year: u32, month: u32) -> anyhow::Result<Vec<Arc<ChatMessage>>> {
    let login = channel.info.read().login.to_lowercase();
    let url = format!("https://logs.ivr.fi/channel/{login}/user/{}/{year}/{month}?raw", user_login.to_lowercase());
    let text = crate::rt::http().get(url).send().await?.error_for_status()?.text().await?;
    Ok(with_bans(channel, &text))
}

/// A chatter's logged messages, with when they were timed out or banned.
fn with_bans(channel: &ChannelState, log: &str) -> Vec<Arc<ChatMessage>> {
    let mut out = parse_history(channel, log.lines());
    for msg in log.lines().filter_map(parse_irc).filter(|m| m.command == "CLEARCHAT") {
        let Some(at) = msg.tag("tmi-sent-ts").and_then(|t| t.parse().ok()).and_then(chrono::DateTime::from_timestamp_millis) else { continue };
        for ev in handle_message(channel, &msg, &[]) {
            if let ChatEvent::Message(mut m) = ev {
                if let Some(mm) = Arc::get_mut(&mut m) {
                    mm.received_at = at.with_timezone(&Local);
                }
                out.push(m);
            }
        }
    }
    out.sort_by_key(|m| m.received_at);
    out
}

/// Turn raw IRC lines from a history or log service into faded chat messages.
fn parse_history<'a>(channel: &ChannelState, lines: impl Iterator<Item = &'a str>) -> Vec<Arc<ChatMessage>> {
    let mine = super::my_logins(crate::model::Platform::Twitch);
    let mut out = Vec::new();
    for line in lines {
        let Some(msg) = parse_irc(line) else { continue };
        if msg.command != "PRIVMSG" && msg.command != "USERNOTICE" {
            continue;
        }
        let sent = msg
            .tag("tmi-sent-ts")
            .or_else(|| msg.tag("rm-received-ts"))
            .and_then(|t| t.parse::<i64>().ok())
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|t| t.with_timezone(&Local));
        for ev in handle_message(channel, &msg, &mine) {
            if let ChatEvent::Message(mut m) = ev {
                if let Some(mm) = Arc::get_mut(&mut m) {
                    mm.historical = true;
                    if let Some(t) = sent {
                        mm.received_at = t;
                    }
                }
                out.push(m);
            }
        }
    }
    out
}

/// Current live status of a Twitch channel (poll every ~60s).
pub async fn refresh_live(info: &ChannelInfo) -> anyhow::Result<Option<LiveInfo>> {
    let user = match ivr_user("id", &info.id).await? {
        Some(u) => Some(u),
        None => ivr_user("login", &info.login).await?,
    };
    match user {
        Some(u) => Ok(live_status(&info.login, &u).await),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_are_told_apart() {
        let first = unlike("yo", "");
        let second = unlike("yo", &first);
        let third = unlike("yo", &second);
        assert_eq!((first.as_str(), third.as_str()), ("yo", "yo"));
        assert_ne!(first, second);
        assert_eq!(second.trim_end_matches([' ', INVISIBLE]), "yo");
        let long = "a".repeat(500);
        assert_eq!(unlike(&long, &long), long);
    }

    #[test]
    fn finds_our_own_emotes() {
        let kappa = crate::emotes::twitch::native_emote("25", "Kappa");
        crate::emotes::user_emotes().write().insert("own-test".into(), Ok(vec![("Twitch global".into(), vec![kappa])]));
        let at = |text: &str| own_emotes("own-test", text).iter().map(|n| (n.start, n.end)).collect::<Vec<_>>();
        assert_eq!(at("Kappa"), [(0, 5)]);
        assert_eq!(at("ünï  Kappa kappa Kappa"), [(5, 10), (17, 22)]);
        assert!(own_emotes("someone-else", "Kappa").is_empty());
    }

    #[test]
    fn says_why_a_message_was_dropped() {
        let sent = serde_json::json!({"data": [{"message_id": "a", "is_sent": true}]});
        let held = serde_json::json!({"data": [{"message_id": "", "is_sent": false, "drop_reason": {"code": "msg_rejected", "message": "Held by AutoMod"}}]});
        assert_eq!(super::drop_reason(&sent), None);
        assert_eq!(super::drop_reason(&held).as_deref(), Some("Held by AutoMod"));
    }

    #[test]
    fn parses_privmsg_with_tags() {
        let line = "@badge-info=;badges=moderator/1;color=#FF0000;display-name=Foo\\sBar;emotes=25:0-4/1902:6-10;id=abc;user-id=123 :foo!foo@foo.tmi.twitch.tv PRIVMSG #chan :Kappa Keepo hi";
        let m = parse_irc(line).unwrap();
        assert_eq!(m.command, "PRIVMSG");
        assert_eq!(m.nick(), Some("foo"));
        assert_eq!(m.params, vec!["#chan".to_string(), "Kappa Keepo hi".to_string()]);
        assert_eq!(m.tag("display-name"), Some("Foo Bar"));
        assert_eq!(m.tag("badge-info"), None);
        let e = parse_emotes_tag(m.tag("emotes").unwrap(), m.trailing());
        assert_eq!(e.len(), 2);
        assert_eq!((e[0].start, e[0].end, e[0].emote.name.as_ref()), (0, 5, "Kappa"));
        assert_eq!((e[1].start, e[1].end, e[1].emote.name.as_ref()), (6, 11, "Keepo"));
    }

    #[test]
    fn own_role_from_userstate() {
        use super::super::users::Role;
        let role = |line: &str| my_role(&parse_irc(line).unwrap());
        assert_eq!(role("@badges=broadcaster/1,subscriber/0;mod=0 :tmi.twitch.tv USERSTATE #chan"), Role::Broadcaster);
        assert_eq!(role("@badges=moderator/1;mod=1 :tmi.twitch.tv USERSTATE #chan"), Role::Moderator);
        assert_eq!(role("@badges=;mod=1 :tmi.twitch.tv USERSTATE #chan"), Role::Moderator);
        assert_eq!(role("@badges=subscriber/3;mod=0 :tmi.twitch.tv USERSTATE #chan"), Role::Viewer);
    }

    #[test]
    fn parses_simple_and_escapes() {
        let m = parse_irc("PING :tmi.twitch.tv").unwrap();
        assert_eq!(m.command, "PING");
        assert_eq!(m.trailing(), "tmi.twitch.tv");
        assert_eq!(unescape_tag(r"a\sb\:c\\d\r\ne\"), "a b;c\\d\r\ne");
        let m = parse_irc(":tmi.twitch.tv CAP * ACK :twitch.tv/tags twitch.tv/commands").unwrap();
        assert_eq!(m.params, vec!["*", "ACK", "twitch.tv/tags twitch.tv/commands"]);
        let m = parse_irc("@ban-duration=600;target-user-id=1 :tmi.twitch.tv CLEARCHAT #chan :someone").unwrap();
        assert_eq!(m.params.len(), 2);
        assert_eq!(m.tag("ban-duration"), Some("600"));
    }

    #[test]
    fn emote_positions_are_char_indices() {
        // "é" is two bytes but one char.
        let e = parse_emotes_tag("25:2-6", "é Kappa");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].emote.name.as_ref(), "Kappa");
        // Out of range entries are ignored.
        assert!(parse_emotes_tag("25:10-14", "short").is_empty());
    }

    #[test]
    fn a_reply_to_you_is_a_mention() {
        let me = ["foo_bar".to_string()];
        assert!(super::super::replies_to_me(&me, &["Foo_Bar"]));
        assert!(super::super::replies_to_me(&me, &["foo-bar"]));
        assert!(!super::super::replies_to_me(&me, &["foo"]) && !super::super::replies_to_me(&me, &[""]));
    }

    #[test]
    fn strip_reply_prefix_shifts_emotes() {
        let text = "@bob Kappa";
        let e = parse_emotes_tag("25:5-9", text);
        let (t, e) = strip_chars(text, e, 5);
        assert_eq!(t, "Kappa");
        assert_eq!((e[0].start, e[0].end), (0, 5));
    }

    #[test]
    fn login_parsing() {
        assert_eq!(parse_login("https://www.twitch.tv/xQc").unwrap(), "xqc");
        assert_eq!(parse_login("#forsen").unwrap(), "forsen");
        assert!(parse_login("not valid!").is_err());
        assert_eq!(format_duration(600), "10 minutes");
        assert_eq!(format_duration(1), "1 second");
    }

    /// Live check: anonymous connect, expect Connected and some chat.
    /// `TWITCH_TEST_CHANNEL=summit1g cargo test twitch_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn twitch_live() {
        let login = std::env::var("TWITCH_TEST_CHANNEL").unwrap_or_else(|_| "summit1g".into());
        crate::rt::runtime().block_on(async move {
            let info = lookup(&login).await.expect("lookup");
            println!("info: {info:?}");
            let live = refresh_live(&info).await.expect("refresh_live");
            println!("live: {live:?}");
            let ch = ChannelState::new(info);
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            let conn = connect(ch, tx);
            let end = crate::rt::Instant::now() + Duration::from_secs(20);
            let (mut connected, mut chats) = (false, 0);
            while let Ok(Some(ev)) = crate::rt::timeout_at(end, rx.next()).await {
                match ev {
                    ChatEvent::Status { status, .. } => {
                        println!("status: {status:?}");
                        connected |= status == ConnStatus::Connected;
                    }
                    ChatEvent::Message(m) => {
                        chats += 1;
                        let a = m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default();
                        println!("[{:?}] {a}: {} ({} segs)", m.kind, m.plain_text, m.segments.len());
                    }
                    other => println!("{other:?}"),
                }
            }
            drop(conn);
            assert!(connected, "never connected");
            assert!(chats > 0, "no messages");
        });
    }
}
