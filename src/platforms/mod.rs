//! Chat platform backends: connection, lookup and sending.
pub mod blocks;
pub mod eventsub;
pub mod followed;
pub mod kick;
pub mod moderation;
pub mod tiktok;
pub mod twitch;
pub mod users;
pub mod youtube;

use std::sync::Arc;

use futures::channel::mpsc::UnboundedSender;

use crate::channel::ChannelState;
use crate::model::{ChannelInfo, ChatEvent, Outgoing, Platform};

/// A live chat connection. Dropping it closes the connection.
pub struct Connection {
    pub outgoing: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    pub task: crate::rt::AbortHandle,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Connect to a channel's chat. Messages and status updates go to `tx`.
/// Whether chat on `platform` works in this build. YouTube and TikTok pages
/// send no CORS headers, so the browser build can't read them.
pub fn available(platform: Platform) -> bool {
    !(cfg!(target_family = "wasm") && matches!(platform, Platform::YouTube | Platform::TikTok))
}

pub fn connect(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>) -> Connection {
    match channel.key.platform {
        Platform::Twitch => {
            *channel.events.write() = Some(tx.clone());
            crate::banners::watch(&channel);
            twitch::connect(channel, tx)
        }
        Platform::Kick => kick::connect(channel, tx),
        Platform::YouTube => youtube::connect(channel, tx),
        Platform::TikTok => tiktok::connect(channel, tx),
    }
}

/// Recent messages to show when a channel is opened, oldest first.
/// YouTube needs none: its first poll already returns a backlog.
pub async fn history(channel: Arc<ChannelState>) -> Vec<Arc<crate::model::ChatMessage>> {
    if channel.key.platform == Platform::Kick && channel.info.read().kick_channel_id.is_none() {
        // The channel id arrives with the connection's channel refresh.
        crate::rt::sleep(std::time::Duration::from_secs(3)).await;
    }
    let res = match channel.key.platform {
        Platform::Twitch => twitch::history(&channel).await,
        Platform::Kick => kick::history(&channel).await,
        // TikTok replays a few recent messages when entering the room.
        Platform::YouTube | Platform::TikTok => Ok(Vec::new()),
    };
    res.unwrap_or_else(|err| {
        log::debug!("history for {:?} failed: {err:#}", channel.key);
        Vec::new()
    })
}

/// Resolve user input (name, @handle or URL) to a channel on `platform`.
pub async fn lookup(platform: Platform, query: &str) -> anyhow::Result<ChannelInfo> {
    match platform {
        Platform::Twitch => twitch::lookup(query).await,
        Platform::Kick => kick::lookup(query).await,
        Platform::YouTube => youtube::lookup(query).await,
        Platform::TikTok => tiktok::lookup(query).await,
    }
}

// ---------------------------------------------------------------------------
// Helpers shared by the backends
// ---------------------------------------------------------------------------

/// Lower-case words that mean "you" in a chat on `platform`: the names and
/// mention words of your accounts on that platform, plus the shared mention
/// words from Settings. Another platform's account names don't count.
pub(crate) fn my_logins(platform: crate::model::Platform) -> Vec<String> {
    let cfg = crate::config::config().read();
    let mut out = Vec::new();
    let names = cfg.accounts.list.iter().filter(|a| a.platform == platform).flat_map(|a| [a.login.as_str(), a.display_name.as_str()].into_iter().chain(a.mention_words.iter().map(|w| w.as_str())));
    for name in names.chain(cfg.settings.mention_words.iter().map(|w| w.as_str())) {
        let n = name.trim().trim_start_matches('@').to_lowercase();
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Whether a message replies to one of yours. `names` are what the platform calls the one replied to.
pub(crate) fn replies_to_me(my_logins: &[String], names: &[&str]) -> bool {
    // Kick's links write `_` as `-`.
    let plain = |n: &str| n.to_lowercase().replace('_', "-");
    names.iter().any(|n| !n.is_empty() && my_logins.iter().any(|m| plain(m) == plain(n)))
}

/// Reconnect delay: 1s, 2s, 4s … capped at 60s, plus a little jitter.
pub(crate) fn backoff(attempt: u32) -> std::time::Duration {
    let base = 1u64 << attempt.min(6);
    let jitter = rand::random::<u64>() % 750;
    std::time::Duration::from_millis(base.min(60) * 1000 + jitter)
}

/// Send an event; returns false when the receiver is gone (task should stop).
pub(crate) fn emit(tx: &UnboundedSender<ChatEvent>, ev: ChatEvent) -> bool {
    tx.unbounded_send(ev).is_ok()
}

pub(crate) fn emit_status(tx: &UnboundedSender<ChatEvent>, channel: &crate::model::ChannelKey, status: crate::model::ConnStatus) -> bool {
    emit(tx, ChatEvent::Status { channel: channel.clone(), status })
}

pub(crate) fn emit_system(tx: &UnboundedSender<ChatEvent>, channel: &crate::model::ChannelKey, text: impl Into<String>) -> bool {
    let text: String = text.into();
    emit(tx, ChatEvent::Message(Arc::new(crate::model::ChatMessage::system(channel.clone(), text))))
}

/// Parse a pasted URL into (platform, query) if it is a known channel URL.
pub fn parse_channel_url(input: &str) -> Option<(Platform, String)> {
    let s = input.trim();
    let url = url::Url::parse(s).or_else(|_| url::Url::parse(&format!("https://{s}"))).ok()?;
    let host = url.host_str()?.trim_start_matches("www.").trim_start_matches("m.");
    let first = url.path_segments()?.find(|p| !p.is_empty())?.to_string();
    match host {
        "twitch.tv" => Some((Platform::Twitch, first)),
        "kick.com" => Some((Platform::Kick, first)),
        "youtube.com" | "youtu.be" => Some((Platform::YouTube, s.to_string())),
        "tiktok.com" if first.starts_with('@') => Some((Platform::TikTok, first)),
        _ => None,
    }
}
