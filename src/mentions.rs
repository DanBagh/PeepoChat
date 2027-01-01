//! Every message that mentions you, from any open chat, kept in one list for
//! the Mentions page and saved to `mentions.json` so it survives a restart.
//!
//! Anything can feed it through [`record`]: today the live chat connections
//! do, and a future server-side listener (catching mentions while PeepoChat
//! is closed) can hand its records to the same function on start-up, tagged
//! with its own [`MentionSource`]. Duplicates are dropped by message id, so
//! the two can overlap safely.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Local};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::model::{ChannelKey, ChatMessage, Platform};

/// How many mentions are kept.
const MAX: usize = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MentionSource {
    /// Seen in a chat open in PeepoChat.
    #[default]
    Live,
    /// Delivered by a listener running elsewhere (not built yet).
    Server,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Mention {
    /// Platform message id; empty when the platform gave none.
    pub id: String,
    pub channel: ChannelKey,
    /// Channel name as shown when it happened.
    pub channel_name: String,
    pub author_login: String,
    pub author_name: String,
    /// Name colour as RGBA, when the chatter had one.
    pub author_color: Option<[f32; 4]>,
    pub text: String,
    pub at: DateTime<Local>,
    #[serde(default)]
    pub source: MentionSource,
    #[serde(default)]
    pub read: bool,
    /// A whisper: it isn't in any chat.
    #[serde(default)]
    pub whisper: bool,
    /// Which of your accounts was mentioned (platform user id and name).
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub account_name: Option<String>,
    /// The message itself (emotes, badges, replies). Missing from mentions saved by older versions.
    #[serde(default, deserialize_with = "or_none")]
    pub message: Option<Arc<ChatMessage>>,
}

/// A message that can't be read back shouldn't take the whole list with it.
fn or_none<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Arc<ChatMessage>>, D::Error> {
    Ok(serde_json::from_value(serde_json::Value::deserialize(d)?).ok())
}

impl Mention {
    /// The message to draw: the saved one, or one made from the text.
    pub fn to_message(&self) -> Arc<ChatMessage> {
        if let Some(m) = &self.message {
            return m.clone();
        }
        let mut author = crate::model::Author::named(self.channel.platform, &self.author_name);
        author.login = self.author_login.clone();
        author.color = self.author_color.map(|[r, g, b, a]| gpui_kit::Rgba { r, g, b, a });
        Arc::new(ChatMessage {
            id: self.id.clone(),
            channel: self.channel.clone(),
            received_at: self.at,
            author: Some(author),
            segments: crate::tokenize::plain(&self.text),
            kind: crate::model::MessageKind::Chat,
            reply: None,
            system_text: None,
            mentions_me: true,
            plain_text: self.text.clone(),
            deleted: Default::default(),
            historical: false,
        })
    }

    pub fn from_message(msg: &Arc<ChatMessage>, channel_name: &str) -> Option<Mention> {
        let a = msg.author.as_ref()?;
        Some(Mention {
            id: msg.id.clone(),
            channel: msg.channel.clone(),
            channel_name: channel_name.to_string(),
            author_login: a.login.clone(),
            author_name: a.display_name.to_string(),
            author_color: a.color.map(|c| [c.r, c.g, c.b, c.a]),
            text: msg.plain_text.clone(),
            at: msg.received_at,
            source: MentionSource::Live,
            read: false,
            // Whispers are drawn as an event with this heading (see `Workspace::handle_eventsub`).
            whisper: msg.id.is_empty() && msg.system_text.as_ref().is_some_and(|t| t.starts_with("Whisper")),
            account_id: None,
            account_name: None,
            message: Some(msg.clone()),
        }
        .credited())
    }

    /// Work out which account was mentioned: one whose name or own mention
    /// words appear, else (a shared mention word) the active account on that
    /// platform.
    pub fn credited(mut self) -> Self {
        let cfg = crate::config::config().read();
        let words: Vec<String> = self.text.split_whitespace().map(|w| w.trim_start_matches('@').trim_end_matches([',', '.', ':', '!', '?']).to_lowercase()).collect();
        let hit = |w: &str| {
            let w = w.trim().trim_start_matches('@').to_lowercase();
            !w.is_empty() && words.iter().any(|x| *x == w)
        };
        let on_platform = cfg.accounts.list.iter().filter(|a| a.platform == self.channel.platform);
        let found = on_platform.clone().find(|a| hit(&a.login) || hit(&a.display_name) || a.mention_words.iter().any(|w| hit(w)));
        let found = found.or_else(|| {
            let active = cfg.accounts.active.get(&self.channel.platform)?;
            cfg.accounts.list.iter().find(|a| a.platform == self.channel.platform && &a.user_id == active)
        });
        if let Some(a) = found {
            self.account_id = Some(a.user_id.clone());
            self.account_name = Some(a.display_name.clone());
        }
        self
    }

    pub fn platform(&self) -> Platform {
        self.channel.platform
    }

    fn same(&self, other: &Mention) -> bool {
        if !self.id.is_empty() && !other.id.is_empty() {
            return self.id == other.id && self.channel == other.channel;
        }
        self.channel == other.channel && self.at == other.at && self.author_login == other.author_login
    }
}

struct Store {
    /// Oldest first.
    list: Vec<Mention>,
    loaded: bool,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
/// Bumped on every change, so views can tell when to redraw.
static VERSION: AtomicU64 = AtomicU64::new(0);

fn path() -> PathBuf {
    crate::config::config_dir().join("mentions.json")
}

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| Mutex::new(Store { list: Vec::new(), loaded: false }))
}

fn with<R>(f: impl FnOnce(&mut Vec<Mention>) -> R) -> R {
    let mut s = store().lock();
    if !s.loaded {
        s.loaded = true;
        s.list = std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    }
    f(&mut s.list)
}

fn changed() {
    VERSION.fetch_add(1, Ordering::Relaxed);
    let list = with(|l| l.clone());
    // Written off the UI thread; the list is small.
    crate::rt::spawn(async move {
        let dir = crate::config::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(json) = serde_json::to_string(&list) {
            let tmp = dir.join("mentions.json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path());
            }
        }
    });
}

/// Changes whenever the list does.
pub fn version() -> u64 {
    VERSION.load(Ordering::Relaxed)
}

/// Add a mention, from a live chat or any other source. Returns false for a
/// duplicate.
pub fn record(m: Mention) -> bool {
    let added = with(|l| {
        if l.iter().rev().take(200).any(|o| o.same(&m)) {
            return false;
        }
        // Keep the list in time order even if a source delivers late.
        let at = l.iter().rposition(|o| o.at <= m.at).map(|i| i + 1).unwrap_or(0);
        l.insert(at, m);
        if l.len() > MAX {
            let n = l.len() - MAX;
            l.drain(..n);
        }
        true
    });
    if added {
        changed();
    }
    added
}

/// Newest first.
pub fn all() -> Vec<Mention> {
    with(|l| l.iter().rev().cloned().collect())
}

pub fn unread() -> usize {
    with(|l| l.iter().filter(|m| !m.read).count())
}

pub fn mark_all_read() {
    let any = with(|l| {
        let any = l.iter().any(|m| !m.read);
        l.iter_mut().for_each(|m| m.read = true);
        any
    });
    if any {
        changed();
    }
}

pub fn clear() {
    with(|l| l.clear());
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, secs: i64) -> Mention {
        Mention {
            id: id.into(),
            channel: ChannelKey { platform: Platform::Twitch, id: "1".into() },
            channel_name: "chan".into(),
            author_login: "a".into(),
            author_name: "A".into(),
            author_color: None,
            text: "hi @me".into(),
            at: DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap().with_timezone(&Local),
            source: MentionSource::Live,
            read: false,
            whisper: false,
            account_id: None,
            account_name: None,
            message: None,
        }
    }

    #[test]
    fn messages_are_saved_whole() {
        let mut a = m("a", 1);
        // Saved by an older version: only the text is there.
        let old = serde_json::to_string(&a).unwrap().replace(",\"message\":null", "");
        let mut old: Mention = serde_json::from_str(&old).unwrap();
        old.text = "look https://x.com/a @me ok".into();
        let segments = format!("{:?}", old.to_message().segments);
        assert!(segments.contains("Link(") && segments.contains("Mention("), "{segments}");
        // And now with its emotes and badges.
        let image = |id: &str| (id.to_string(), format!("https://x/{id}"));
        let (id, url) = image("e");
        let emote = crate::model::Emote { id, name: "Kappa".into(), provider: crate::model::EmoteProvider::SevenTv, scope: crate::model::EmoteScope::Channel, preview_url: url.clone(), url, width: 28., height: 28., zero_width: false, animated: true, owner: None };
        let mut msg = Arc::into_inner(old.to_message()).unwrap();
        msg.segments.push(crate::model::Segment::Emote { base: Some(Arc::new(emote)), overlays: vec![] });
        msg.kind = crate::model::MessageKind::Event { accent: crate::model::rgba_u32(0x11223344) };
        a.message = Some(Arc::new(msg));
        let text = serde_json::to_string(&a).unwrap();
        let back: Mention = serde_json::from_str(&text).unwrap();
        assert_eq!(format!("{:?}", back.message.unwrap()), format!("{:?}", a.message.unwrap()));
        // One that can't be read falls back to its text.
        let broken: Mention = serde_json::from_str(&text.replace("\"segments\"", "\"parts\"")).unwrap();
        assert!(broken.message.is_none());
    }

    #[test]
    fn keeps_order_and_drops_duplicates() {
        // SAFETY: tests run with their own config dir.
        unsafe { std::env::set_var("PEEPOCHAT_CONFIG_DIR", std::env::temp_dir().join("peepochat-mentions-test")) };
        clear();
        assert!(record(m("b", 2)));
        assert!(record(m("a", 1)));
        assert!(!record(m("b", 2)));
        let ids: Vec<String> = all().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!(unread(), 2);
        mark_all_read();
        assert_eq!(unread(), 0);
    }
}
