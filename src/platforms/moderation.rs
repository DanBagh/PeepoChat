//! Moderator tools beyond one chatter: chat modes, unban requests, and finding everyone a "nuke" hits.
//!
//! What each platform allows other apps to do:
//! * Twitch: everything here.
//! * Kick: modes can be read but only changed on kick.com; bans, timeouts and deleting work.
//! * YouTube: bans and timeouts only.
//! * TikTok: nothing.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Local};
use reqwest::Method;
use serde_json::{Value, json};

use crate::config::Account;
use crate::model::{ChannelInfo, ChannelKey, ChatMessage, Platform};

/// Who may chat, and how.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatModes {
    /// Seconds between messages.
    pub slow: Option<u64>,
    /// Minutes someone must have followed for.
    pub followers: Option<u64>,
    pub subs: bool,
    pub emotes: bool,
    pub unique: bool,
    pub shield: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Slow,
    Followers,
    Subs,
    Emotes,
    Unique,
    Shield,
}

impl Mode {
    pub const ALL: [Mode; 6] = [Mode::Slow, Mode::Followers, Mode::Subs, Mode::Emotes, Mode::Unique, Mode::Shield];

    pub fn icon(self) -> &'static str {
        match self {
            Mode::Slow => "timer",
            Mode::Followers => "heart",
            Mode::Subs => "star",
            Mode::Emotes => "face-slightly-smiling",
            Mode::Unique => "copy-x",
            Mode::Shield => "shield-alert",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Slow => "Slow mode",
            Mode::Followers => "Followers only",
            Mode::Subs => "Subscribers only",
            Mode::Emotes => "Emotes only",
            Mode::Unique => "Unique messages",
            Mode::Shield => "Shield mode",
        }
    }

    /// What it does, for its tooltip.
    pub fn about(self) -> &'static str {
        match self {
            Mode::Slow => "Everyone waits between messages",
            Mode::Followers => "Only followers can chat",
            Mode::Subs => "Only subscribers can chat",
            Mode::Emotes => "Messages can only be emotes",
            Mode::Unique => "Nobody can repeat a message",
            Mode::Shield => "Your strictest settings, for raids and hate",
        }
    }

    /// Offered lengths: seconds for slow mode, minutes of following for followers only.
    pub fn lengths(self) -> &'static [u64] {
        match self {
            Mode::Slow => &[3, 5, 10, 30, 60, 120],
            Mode::Followers => &[0, 10, 60, 1440, 10_080, 43_200],
            _ => &[],
        }
    }

    /// How a length reads: `30s`, `10m`, or `any` for followers of any age.
    pub fn length(self, n: u64) -> String {
        match self {
            Mode::Followers if n == 0 => "any".into(),
            Mode::Followers => super::users::short_duration(n * 60),
            _ => super::users::short_duration(n),
        }
    }
}

impl ChatModes {
    /// The mode's length (0 for modes without one), or None while it's off.
    pub fn get(&self, mode: Mode) -> Option<u64> {
        let on = |b: bool| b.then_some(0);
        match mode {
            Mode::Slow => self.slow,
            Mode::Followers => self.followers,
            Mode::Subs => on(self.subs),
            Mode::Emotes => on(self.emotes),
            Mode::Unique => on(self.unique),
            Mode::Shield => on(self.shield),
        }
    }

    pub fn set(&mut self, mode: Mode, to: Option<u64>) {
        match mode {
            Mode::Slow => self.slow = to,
            Mode::Followers => self.followers = to,
            Mode::Subs => self.subs = to.is_some(),
            Mode::Emotes => self.emotes = to.is_some(),
            Mode::Unique => self.unique = to.is_some(),
            Mode::Shield => self.shield = to.is_some(),
        }
    }

    /// The modes that are on, as `Slow mode 30s`.
    pub fn on(&self) -> Vec<(Mode, String)> {
        Mode::ALL
            .into_iter()
            .filter_map(|m| {
                let n = self.get(m)?;
                Some((m, if m.lengths().is_empty() || (m == Mode::Followers && n == 0) { m.label().to_string() } else { format!("{} {}", m.label(), m.length(n)) }))
            })
            .collect()
    }

    /// Take in the tags of a Twitch `ROOMSTATE`, which after the first one only holds what changed.
    pub fn apply_roomstate<'a>(&mut self, tag: impl Fn(&str) -> Option<&'a str>) {
        let num = |k: &str| tag(k).and_then(|v| v.parse::<i64>().ok());
        if let Some(n) = num("slow") {
            self.slow = (n > 0).then_some(n as u64);
        }
        if let Some(n) = num("followers-only") {
            self.followers = (n >= 0).then_some(n as u64);
        }
        if let Some(n) = num("subs-only") {
            self.subs = n == 1;
        }
        if let Some(n) = num("emote-only") {
            self.emotes = n == 1;
        }
        if let Some(n) = num("r9k") {
            self.unique = n == 1;
        }
    }

    /// Kick's chatroom, as its endpoint and its update event give it.
    pub fn from_kick(v: &Value) -> Option<ChatModes> {
        let on = |k: &str| v.pointer(&format!("/{k}/enabled")).and_then(Value::as_bool);
        let num = |p: &str| v.pointer(p).and_then(Value::as_u64).unwrap_or(0);
        Some(ChatModes {
            slow: on("slow_mode")?.then(|| num("/slow_mode/message_interval")),
            followers: on("followers_mode")?.then(|| num("/followers_mode/min_duration")),
            subs: on("subscribers_mode")?,
            emotes: on("emotes_mode")?,
            ..Default::default()
        })
    }
}

/// Whether modes are known at all on a platform.
pub fn shows_modes(p: Platform) -> bool {
    matches!(p, Platform::Twitch | Platform::Kick)
}

/// Whether other apps may change them.
pub fn sets_modes(p: Platform) -> bool {
    p == Platform::Twitch
}

/// Where the channel is moderated on the platform's own site, for what its API leaves out.
pub fn dashboard(info: &ChannelInfo) -> String {
    let login = info.login.trim_start_matches('@');
    match info.platform {
        Platform::Twitch => format!("https://www.twitch.tv/moderator/{login}"),
        Platform::Kick => format!("https://dashboard.kick.com/moderator/{login}"),
        Platform::YouTube | Platform::TikTok => info.url(),
    }
}

async fn twitch(method: Method, path: &str, channel: &str, query: &[(&str, &str)], body: Option<Value>) -> anyhow::Result<Value> {
    let Some(account) = crate::config::account(Platform::Twitch) else { anyhow::bail!("Sign in to Twitch to moderate") };
    let account: Account = crate::auth::ensure_fresh(account).await;
    let mut req = crate::rt::http()
        .request(method, format!("https://api.twitch.tv/helix{path}"))
        .query(&[("broadcaster_id", channel), ("moderator_id", account.user_id.as_str())])
        .query(query)
        .bearer_auth(&account.access_token)
        .header("Client-Id", crate::config::credentials().twitch_client_id);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req.send().await?;
    if !resp.status().is_success() {
        anyhow::bail!(super::users::error_text(resp).await);
    }
    Ok(resp.json().await.unwrap_or(Value::Null))
}

/// Turn a chat mode on (with its length) or off.
pub async fn set_mode(channel: &ChannelKey, mode: Mode, to: Option<u64>) -> anyhow::Result<()> {
    if !sets_modes(channel.platform) {
        anyhow::bail!("{} only lets you change this on its own site", channel.platform.label());
    }
    let on = to.is_some();
    let n = to.unwrap_or(0);
    let body = match mode {
        Mode::Shield => {
            twitch(Method::PUT, "/moderation/shield_mode", &channel.id, &[], Some(json!({ "is_active": on }))).await?;
            return Ok(());
        }
        Mode::Slow if on => json!({ "slow_mode": true, "slow_mode_wait_time": n.clamp(3, 120) }),
        Mode::Slow => json!({ "slow_mode": false }),
        Mode::Followers if on => json!({ "follower_mode": true, "follower_mode_duration": n.min(129_600) }),
        Mode::Followers => json!({ "follower_mode": false }),
        Mode::Subs => json!({ "subscriber_mode": on }),
        Mode::Emotes => json!({ "emote_mode": on }),
        Mode::Unique => json!({ "unique_chat_mode": on }),
    };
    twitch(Method::PATCH, "/chat/settings", &channel.id, &[], Some(body)).await.map(|_| ())
}

/// Whether Twitch's shield mode is on; chat itself doesn't say.
pub async fn shield(channel: &ChannelKey) -> anyhow::Result<bool> {
    let v = twitch(Method::GET, "/moderation/shield_mode", &channel.id, &[], None).await?;
    Ok(v.pointer("/data/0/is_active").and_then(Value::as_bool).unwrap_or(false))
}

/// Delete every message in the channel's chat, for everyone.
pub async fn clear_chat(channel: &ChannelKey) -> anyhow::Result<()> {
    if channel.platform != Platform::Twitch {
        anyhow::bail!("{} only lets you clear chat on its own site", channel.platform.label());
    }
    twitch(Method::DELETE, "/moderation/chat", &channel.id, &[], None).await.map(|_| ())
}

/// Someone asking to be let back in.
#[derive(Clone, Debug, PartialEq)]
pub struct UnbanRequest {
    pub id: String,
    pub user_id: String,
    pub login: String,
    pub name: String,
    pub text: String,
    pub at: Option<DateTime<Local>>,
}

fn parse_unban(v: &Value) -> Option<UnbanRequest> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let id = s("id");
    (!id.is_empty()).then(|| UnbanRequest {
        id,
        user_id: s("user_id"),
        login: s("user_login"),
        name: s("user_name"),
        text: s("text"),
        at: DateTime::parse_from_rfc3339(&s("created_at")).ok().map(|d| d.with_timezone(&Local)),
    })
}

/// Requests nobody has answered yet.
pub async fn unban_requests(channel: &ChannelKey) -> anyhow::Result<Vec<UnbanRequest>> {
    let v = twitch(Method::GET, "/moderation/unban_requests", &channel.id, &[("status", "pending"), ("first", "50")], None).await?;
    Ok(v.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(parse_unban).collect())
}

pub async fn answer_unban(channel: &ChannelKey, id: &str, approve: bool) -> anyhow::Result<()> {
    let status = if approve { "approved" } else { "denied" };
    twitch(Method::PATCH, "/moderation/unban_requests", &channel.id, &[("unban_request_id", id), ("status", status)], None).await.map(|_| ())
}

/// What a nuke looks for.
#[derive(Clone, Debug, Default)]
pub struct Nuke {
    pub phrase: String,
    pub regex: bool,
    /// How far back, in seconds.
    pub back: u64,
}

impl Nuke {
    /// None while there is nothing to look for; Err for an invalid regex.
    pub fn matcher(&self) -> Option<Result<regex::Regex, regex::Error>> {
        let phrase = self.phrase.trim();
        if phrase.is_empty() {
            return None;
        }
        let body = if self.regex { phrase.to_string() } else { regex::escape(phrase) };
        Some(regex::RegexBuilder::new(&body).case_insensitive(true).build())
    }

    /// The messages it hits in `channel`, oldest first. `spared` says who can't be touched.
    pub fn hits<'a>(&self, messages: impl DoubleEndedIterator<Item = &'a Arc<ChatMessage>>, channel: &ChannelKey, now: DateTime<Local>, spared: impl Fn(&crate::model::Author) -> bool) -> Vec<Arc<ChatMessage>> {
        let Some(Ok(re)) = self.matcher() else { return Vec::new() };
        let since = now - chrono::Duration::seconds(self.back as i64);
        let mut out: Vec<Arc<ChatMessage>> = messages
            .rev()
            .take_while(|m| m.received_at >= since)
            .filter(|m| &m.channel == channel && !m.is_deleted() && !m.id.starts_with("automod:"))
            .filter(|m| m.author.as_ref().is_some_and(|a| !a.id.is_empty() && !spared(a)) && re.is_match(&m.plain_text))
            .cloned()
            .collect();
        out.reverse();
        out
    }
}

/// One message per person, so nobody is banned twice.
pub fn people(hits: &[Arc<ChatMessage>]) -> Vec<Arc<ChatMessage>> {
    let mut seen = HashSet::new();
    hits.iter().filter(|m| m.author.as_ref().is_some_and(|a| seen.insert(a.id.clone()))).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::{ChatModes, Mode, Nuke, people};
    use crate::model::{Author, ChannelKey, ChatMessage, Platform};
    use std::sync::Arc;

    fn said(who: &str, text: &str, ago: i64) -> Arc<ChatMessage> {
        let mut m = ChatMessage::system(ChannelKey::new(Platform::Twitch, "1"), "");
        m.author = Some(Author { platform: Platform::Twitch, id: who.into(), login: who.into(), display_name: who.to_string().into(), color: None, badges: Vec::new(), paint: None });
        m.id = format!("{who}-{ago}");
        m.plain_text = text.into();
        m.received_at = chrono::Local::now() - chrono::Duration::seconds(ago);
        Arc::new(m)
    }

    #[test]
    fn a_nuke_hits_recent_matches_once_each_and_spares_mods() {
        let chat = [said("old", "buy followers", 400), said("a", "Buy Followers now", 50), said("mod", "buy followers lol", 40), said("a", "buy followers!!", 30), said("b", "hello", 20), said("c", "BUY FOLLOWERS", 10)];
        let nuke = Nuke { phrase: "buy followers".into(), regex: false, back: 300 };
        let key = ChannelKey::new(Platform::Twitch, "1");
        let hits = nuke.hits(chat.iter(), &key, chrono::Local::now(), |a| a.login == "mod");
        assert_eq!(hits.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["a-50", "a-30", "c-10"]);
        assert_eq!(people(&hits).len(), 2);
        assert!(nuke.hits(chat.iter(), &ChannelKey::new(Platform::Kick, "1"), chrono::Local::now(), |_| false).is_empty());
        // Plain text isn't read as a pattern, an empty box matches nobody, and a broken pattern is caught.
        assert!(Nuke { phrase: ".*".into(), ..nuke.clone() }.hits(chat.iter(), &key, chrono::Local::now(), |_| false).is_empty());
        assert!(Nuke { phrase: " ".into(), regex: true, back: 300 }.matcher().is_none());
        assert!(Nuke { phrase: "(".into(), regex: true, back: 300 }.matcher().unwrap().is_err());
    }

    #[test]
    fn roomstate_updates_only_what_it_names() {
        let mut m = ChatModes::default();
        let first = [("slow", "30"), ("followers-only", "0"), ("subs-only", "0"), ("emote-only", "0"), ("r9k", "1")];
        m.apply_roomstate(|k| first.iter().find(|t| t.0 == k).map(|t| t.1));
        assert_eq!((m.slow, m.followers, m.subs, m.unique), (Some(30), Some(0), false, true));
        m.apply_roomstate(|k| (k == "followers-only").then_some("-1"));
        assert_eq!((m.slow, m.followers), (Some(30), None));
        assert_eq!(m.on(), [(Mode::Slow, "Slow mode 30s".to_string()), (Mode::Unique, "Unique messages".to_string())]);
    }

    #[test]
    fn kick_modes() {
        let v = serde_json::json!({"slow_mode": {"enabled": true, "message_interval": 5}, "subscribers_mode": {"enabled": false}, "followers_mode": {"enabled": true, "min_duration": 10}, "emotes_mode": {"enabled": false}});
        let m = ChatModes::from_kick(&v).unwrap();
        assert_eq!((m.slow, m.followers, m.subs), (Some(5), Some(10), false));
        assert!(ChatModes::from_kick(&serde_json::json!({"slow_mode": false})).is_none());
    }
}
