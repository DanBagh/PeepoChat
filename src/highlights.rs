//! Highlight rules and ignores, like Chatterino's: messages that match a rule get a coloured row (and can count as mentions); ignored users and phrases are dropped before they reach the chat.

use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::model::{Author, ChatMessage, EmoteProvider, MessageKind, Segment};
use crate::sounds::Sound;

/// Colours offered for highlights, as RRGGBB.
pub const COLORS: [&str; 7] = ["F04747", "F0A030", "E8D44D", "43B581", "4A90E2", "9B59B6", "E91E8C"];

/// What a highlight looks at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Text,
    User,
    /// A badge the chatter has, by its name, its Twitch id, or the app it's from.
    Badge,
    /// An emote in the message, by name.
    Emote,
    /// One of `EVENTS`.
    Event,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Text, Kind::User, Kind::Badge, Kind::Emote, Kind::Event];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "Phrase",
            Kind::User => "Chatter",
            Kind::Badge => "Badge",
            Kind::Emote => "Emote",
            Kind::Event => "Event",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Kind::Text => "message-square",
            Kind::User => "user",
            Kind::Badge => "badge-check",
            Kind::Emote => "face-slightly-smiling",
            Kind::Event => "party-popper",
        }
    }

    /// Names to pick from, where there are usual ones.
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Kind::Badge => &["Broadcaster", "Moderator", "VIP", "Subscriber", "Founder", "Verified", "Staff"],
            Kind::Event => EVENTS,
            _ => &[],
        }
    }
}

pub const EVENTS: &[&str] = &["First message", "Sub", "Gift", "Raid", "Cheer", "Channel points", "Announcement"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightRule {
    /// For everything but phrases, several can be given with commas between them.
    pub pattern: String,
    pub kind: Kind,
    /// Older settings had only phrases and, with this on, chatters.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub user: bool,
    /// The pattern is a regular expression.
    pub regex: bool,
    pub case_sensitive: bool,
    /// RRGGBB; None uses the mention colours.
    pub color: Option<String>,
    /// Also counts as a mention (Mentions page, sidebar badge).
    pub mention: bool,
    /// Shows a desktop notification while the app isn't in front.
    pub notify: bool,
    pub enabled: bool,
    /// Its own sound when it notifies. None is the one for mentions.
    pub sound: Option<Sound>,
    /// Only in these chats (channel names); empty means every chat.
    pub channels: Vec<String>,
    /// In every chat but those.
    pub except: bool,
}

impl HighlightRule {
    pub fn new(kind: Kind) -> Self {
        Self { kind, ..Default::default() }
    }

    pub fn kind(&self) -> Kind {
        if self.user { Kind::User } else { self.kind }
    }

    /// The names given, for the kinds that take several.
    pub fn names(&self) -> Vec<String> {
        self.pattern.split(',').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect()
    }
}

impl Default for HighlightRule {
    fn default() -> Self {
        Self { pattern: String::new(), kind: Kind::Text, user: false, regex: false, case_sensitive: false, color: Some(COLORS[1].into()), mention: false, notify: false, sound: None, enabled: true, channels: Vec::new(), except: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// RGBA; None means the mention colours.
    pub color: Option<u32>,
    pub mention: bool,
    pub notify: bool,
    pub sound: Option<Sound>,
}

struct Compiled {
    version: u64,
    rules: Vec<Rule>,
    ignored_users: Vec<String>,
    ignored_phrases: Vec<String>,
    quiet_users: Vec<String>,
    blur: bool,
    blurred_emotes: Vec<String>,
}

struct Rule {
    re: Regex,
    kind: Kind,
    hit: Hit,
    /// Lower-case channel names; empty means every chat.
    channels: Vec<String>,
    except: bool,
}

static VERSION: AtomicU64 = AtomicU64::new(1);
static CACHE: RwLock<Option<Compiled>> = RwLock::new(None);

/// Call after editing the rules so they are compiled again.
pub fn changed() {
    VERSION.fetch_add(1, Ordering::Relaxed);
}

fn compile_rule(r: &HighlightRule) -> Option<Regex> {
    let p = r.pattern.trim();
    if !r.enabled || p.is_empty() {
        return None;
    }
    let body = if r.regex {
        p.to_string()
    } else if r.kind() != Kind::Text {
        let names: Vec<String> = r.names().iter().map(|n| regex::escape(if r.kind() == Kind::User { n.trim_start_matches('@') } else { n })).collect();
        if names.is_empty() {
            return None;
        }
        format!("^(?:{})$", names.join("|"))
    } else {
        // A plain phrase matches whole words where it starts or ends with one.
        let word = |ch: Option<char>| ch.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let start = if word(p.chars().next()) { r"\b" } else { "" };
        let end = if word(p.chars().last()) { r"\b" } else { "" };
        format!("{start}{}{end}", regex::escape(p))
    };
    let body = if r.case_sensitive { body } else { format!("(?i){body}") };
    Regex::new(&body).ok()
}

fn with<R>(f: impl FnOnce(&Compiled) -> R) -> R {
    let v = VERSION.load(Ordering::Relaxed);
    if let Some(c) = CACHE.read().as_ref().filter(|c| c.version == v) {
        return f(c);
    }
    let s = crate::config::config().read().settings.clone();
    let rules = s
        .highlights
        .iter()
        .filter_map(|r| {
            let color = r.color.as_deref().and_then(crate::ui::theme::hex::parse);
            let channels = r.channels.iter().map(|c| c.trim().trim_start_matches('#').to_lowercase()).filter(|c| !c.is_empty()).collect();
            let sound = r.sound.filter(|_| r.notify);
            compile_rule(r).map(|re| Rule { re, kind: r.kind(), hit: Hit { color, mention: r.mention, notify: r.notify, sound }, channels, except: r.except })
        })
        .collect();
    let names = |list: &[String]| -> Vec<String> { list.iter().map(|u| u.trim().trim_start_matches('@').to_lowercase()).filter(|u| !u.is_empty()).collect() };
    let compiled = Compiled {
        version: v,
        rules,
        ignored_users: names(&s.ignored_users),
        quiet_users: names(&s.quiet_users),
        blur: s.blur_ignored,
        blurred_emotes: s.blurred_emotes.clone(),
        ignored_phrases: s.ignored_phrases.iter().map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect(),
    };
    let r = f(&compiled);
    *CACHE.write() = Some(compiled);
    r
}

/// Whether a pattern is valid (for showing an error next to it).
pub fn is_valid(r: &HighlightRule) -> bool {
    !r.regex || r.pattern.trim().is_empty() || Regex::new(r.pattern.trim()).is_ok()
}

/// What the rules say about a message. The first one that matches gives the colour, though one for the user goes before one for a badge; the others can still add a mention, a notification or a sound.
pub fn check(msg: &ChatMessage) -> Option<Hit> {
    // Our own notes aren't from anyone. Raids and the like aren't always either.
    if (msg.author.is_none() && !matches!(msg.kind, MessageKind::Event { .. })) || is_quiet(msg) {
        return None;
    }
    with(|c| {
        // Looked up only when a rule asks for them.
        let mut names: Option<Vec<String>> = None;
        let mut badges: Option<Vec<String>> = None;
        let mut total: Option<Hit> = None;
        let mut by_badge = false;
        for r in &c.rules {
            if !r.channels.is_empty() {
                let names = names.get_or_insert_with(|| channel_names(&msg.channel));
                if r.channels.iter().any(|ch| names.contains(ch)) == r.except {
                    continue;
                }
            }
            let author = msg.author.as_ref();
            let hit = match r.kind {
                Kind::Text => author.is_some() && r.re.is_match(&msg.plain_text),
                Kind::User => author.is_some_and(|a| r.re.is_match(&a.login) || r.re.is_match(&a.display_name)),
                Kind::Badge => badges.get_or_insert_with(|| author.map(badge_names).unwrap_or_default()).iter().any(|b| r.re.is_match(b)),
                Kind::Emote => msg.segments.iter().any(|s| match s {
                    Segment::Emote { base, overlays } => base.iter().chain(overlays).any(|e| r.re.is_match(&e.name)),
                    _ => false,
                }),
                Kind::Event => event_name(msg).is_some_and(|e| r.re.is_match(e)),
            };
            if !hit {
                continue;
            }
            match &mut total {
                None => {
                    total = Some(r.hit);
                    by_badge = r.kind == Kind::Badge;
                }
                Some(t) => {
                    if by_badge && r.kind == Kind::User {
                        t.color = r.hit.color;
                        by_badge = false;
                    }
                    t.mention |= r.hit.mention;
                    t.notify |= r.hit.notify;
                    t.sound = t.sound.or(r.hit.sound);
                }
            }
        }
        total
    })
}

/// Everything a chatter's badges can be called in a rule.
fn badge_names(a: &Author) -> Vec<String> {
    let mut names = Vec::new();
    for b in crate::emotes::badges::of(a) {
        names.push(b.title.to_string());
        names.push(b.id.clone());
        match b.provider {
            EmoteProvider::Twitch | EmoteProvider::Kick | EmoteProvider::YouTube | EmoteProvider::TikTok => {
                // Twitch ids are `moderator/1`, the others `builtin:kick/moderator`.
                let role = if b.provider == EmoteProvider::Twitch { b.id.split('/').next() } else { b.id.rsplit('/').next() }.unwrap_or_default();
                names.push(role.to_string());
                // The name people know it by.
                let known = match role {
                    "owner" => "Broadcaster",
                    "lead_moderator" => "Moderator",
                    "member" => "Subscriber",
                    "partner" => "Verified",
                    "admin" | "global_mod" => "Staff",
                    _ => continue,
                };
                names.push(known.to_string());
            }
            other => names.push(other.label().to_string()),
        }
    }
    names
}

/// Which of `EVENTS` a message is.
pub(crate) fn event_name(msg: &ChatMessage) -> Option<&'static str> {
    match msg.kind {
        MessageKind::FirstMessage => return Some("First message"),
        MessageKind::Event { .. } => {}
        _ => return None,
    }
    let text = msg.system_text.as_ref()?.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    // Before the others, as a reward can be called anything.
    Some(if text.starts_with("redeemed ") || text.contains(" redeemed ") {
        "Channel points"
    } else if has(&["raid"]) {
        "Raid"
    } else if has(&["gift"]) {
        "Gift"
    } else if has(&["cheered", "hype chat", "super chat", "super sticker"]) {
        "Cheer"
    } else if has(&["channel points"]) {
        "Channel points"
    } else if has(&["announcement"]) {
        "Announcement"
    } else if has(&["subscri", "member"]) {
        "Sub"
    } else {
        return None;
    })
}

/// Whether a message is from someone who should never be highlighted or count as a mention.
pub fn is_quiet(msg: &ChatMessage) -> bool {
    let Some(a) = msg.author.as_ref() else { return false };
    with(|c| !c.quiet_users.is_empty() && c.quiet_users.iter().any(|u| u.eq_ignore_ascii_case(&a.login) || *u == a.display_name.to_lowercase()))
}

pub fn is_user_quiet(login: &str) -> bool {
    crate::config::config().read().settings.quiet_users.iter().any(|u| u.eq_ignore_ascii_case(login))
}

/// Stop (or start again) highlighting a chatter's messages.
pub fn set_user_quiet(login: &str, on: bool) {
    {
        let mut cfg = crate::config::config().write();
        let list = &mut cfg.settings.quiet_users;
        list.retain(|u| !u.eq_ignore_ascii_case(login));
        if on {
            list.push(login.to_string());
        }
    }
    crate::config::save();
    changed();
}

/// A channel's login and display name, lower-case, from the saved chats.
fn channel_names(key: &crate::model::ChannelKey) -> Vec<String> {
    let cfg = crate::config::config().read();
    cfg.rooms
        .iter()
        .flat_map(|r| r.channels.iter())
        .find(|ch| ch.platform == key.platform && ch.id == key.id)
        .map(|ch| vec![ch.login.trim_start_matches('@').to_lowercase(), ch.display_name.to_lowercase()])
        .unwrap_or_default()
}

/// Turn a comma separated list of chats into channel names.
pub fn split_channels(s: &str) -> Vec<String> {
    s.split([',', ' ']).map(|c| c.trim().trim_start_matches(['#', '@']).to_string()).filter(|c| !c.is_empty()).collect()
}

/// Whether a message never reaches the chat: it's from someone you blocked, or it's ignored and ignored messages aren't kept covered.
pub fn dropped(msg: &ChatMessage) -> bool {
    let Some(a) = msg.author.as_ref() else { return false };
    if a.platform == crate::model::Platform::Twitch && crate::platforms::blocks::is_blocked(&a.id) {
        return true;
    }
    !with(|c| c.blur) && ignored(msg)
}

/// Whether a message is shown covered.
pub fn blurred(msg: &ChatMessage) -> bool {
    with(|c| c.blur) && ignored(msg)
}

/// Whether an emote is shown covered.
pub fn is_emote_blurred(name: &str) -> bool {
    with(|c| c.blurred_emotes.iter().any(|e| e == name))
}

/// Cover an emote everywhere, or stop covering it.
pub fn set_emote_blurred(name: &str, on: bool) {
    {
        let mut cfg = crate::config::config().write();
        let list = &mut cfg.settings.blurred_emotes;
        list.retain(|e| e != name);
        if on {
            list.push(name.to_string());
        }
    }
    crate::config::save();
    changed();
}

/// Whether a message is from an ignored user or contains an ignored phrase.
pub fn ignored(msg: &ChatMessage) -> bool {
    let Some(a) = msg.author.as_ref() else { return false };
    with(|c| {
        if c.ignored_users.is_empty() && c.ignored_phrases.is_empty() {
            return false;
        }
        let login = a.login.to_lowercase();
        let name = a.display_name.to_lowercase();
        if c.ignored_users.iter().any(|u| *u == login || *u == name) {
            return true;
        }
        let text = msg.plain_text.to_lowercase();
        c.ignored_phrases.iter().any(|p| text.contains(p.as_str()))
    })
}

/// Ignore (or stop ignoring) a chatter by login.
pub fn set_user_ignored(login: &str, on: bool) {
    {
        let mut cfg = crate::config::config().write();
        let list = &mut cfg.settings.ignored_users;
        list.retain(|u| !u.eq_ignore_ascii_case(login));
        if on {
            list.push(login.to_string());
        }
    }
    crate::config::save();
    changed();
}

pub fn is_user_ignored(login: &str) -> bool {
    crate::config::config().read().settings.ignored_users.iter().any(|u| u.eq_ignore_ascii_case(login))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(p: &str) -> HighlightRule {
        HighlightRule { pattern: p.into(), ..Default::default() }
    }

    #[test]
    fn phrases_match_whole_words() {
        let re = compile_rule(&rule("gg")).unwrap();
        assert!(re.is_match("GG wp"));
        assert!(!re.is_match("eggs"));
        let re = compile_rule(&rule("!drop")).unwrap();
        assert!(re.is_match("type !drop now"));
    }

    #[test]
    fn users_match_exactly() {
        let re = compile_rule(&HighlightRule { kind: Kind::User, ..rule("@xQc, forsen") }).unwrap();
        assert!(re.is_match("xqc") && re.is_match("Forsen"));
        assert!(!re.is_match("xqcfan"));
    }

    #[test]
    fn rules_apply_to_messages() {
        use crate::model::{Author, ChannelKey, ChatMessage, Platform};
        let info = |id: &str, login: &str| serde_json::from_value::<crate::model::ChannelInfo>(serde_json::json!({"platform": "Twitch", "id": id, "login": login, "display_name": login, "avatar_url": null})).unwrap();
        {
            let mut cfg = crate::config::config().write();
            cfg.rooms.push(crate::config::SavedRoom { name: "test".into(), channels: vec![info("901", "hlscopea"), info("902", "hlscopeb")], pinned: false, folder: None, live_alert: true, translation: Default::default() });
            cfg.settings.highlights = vec![HighlightRule { mention: true, channels: split_channels("#HLScopeA"), ..rule("dan") }];
        }
        changed();
        let msg = |id: &str| {
            let mut m = ChatMessage::system(ChannelKey::new(Platform::Twitch, id), "");
            m.author = Some(Author { platform: Platform::Twitch, id: "1".into(), login: "someone".into(), display_name: "someone".into(), color: None, badges: Vec::new(), paint: None });
            m.plain_text = "hey dan".into();
            m
        };
        assert!(check(&msg("901")).is_some_and(|h| h.mention));
        assert!(check(&msg("902")).is_none());
        crate::config::config().write().settings.highlights[0].except = true;
        changed();
        assert!(check(&msg("901")).is_none());
        assert!(check(&msg("902")).is_some());

        // Several that match add up, and the first gives the colour.
        let emote = crate::emotes::twitch::native_emote("1", "Kappa");
        let badge = |provider, id: &str, title: &str| std::sync::Arc::new(crate::model::Badge { id: id.into(), title: title.to_string().into(), url: String::new(), preview_url: String::new(), provider });
        let mut m = msg("901");
        m.segments = vec![Segment::Emote { base: Some(emote), overlays: Vec::new() }];
        let a = m.author.as_mut().unwrap();
        a.badges = vec![badge(EmoteProvider::Twitch, "subscriber/12", "1-Year Subscriber"), badge(EmoteProvider::Kick, "builtin:kick/moderator", "Moderator")];
        let hit = |rules: Vec<HighlightRule>, m: &ChatMessage| {
            crate::config::config().write().settings.highlights = rules;
            changed();
            check(m)
        };
        let of = |kind, p: &str| HighlightRule { kind, ..rule(p) };
        let both = hit(vec![HighlightRule { color: Some("4A90E2".into()), ..of(Kind::Badge, "VIP, moderator") }, HighlightRule { notify: true, sound: Some(Sound::Pop), ..of(Kind::Emote, "kappa") }], &m);
        assert_eq!(both, Some(Hit { color: Some(0x4A90E2FF), mention: false, notify: true, sound: Some(Sound::Pop) }));
        // Someone's own colour goes before their badge's, in any order.
        let own = HighlightRule { color: Some("7733CC".into()), ..of(Kind::User, "someone") };
        let theirs = HighlightRule { color: Some("4A90E2".into()), ..of(Kind::Badge, "moderator") };
        assert!(hit(vec![theirs.clone(), own.clone()], &m).is_some_and(|h| h.color == Some(0x7733CCFF)));
        assert!(hit(vec![own, theirs], &m).is_some_and(|h| h.color == Some(0x7733CCFF)));
        assert!(hit(vec![of(Kind::Badge, "subscriber/12")], &m).is_some());
        assert!(hit(vec![of(Kind::Badge, "subscriber/1")], &m).is_none());
        assert!(hit(vec![HighlightRule { case_sensitive: true, ..of(Kind::Emote, "kappa") }], &m).is_none());
        m.kind = MessageKind::Event { accent: crate::model::rgba_u32(0xFF) };
        m.system_text = Some("someone gifted 5 subs".into());
        assert!(hit(vec![of(Kind::Event, "Raid, Gift")], &m).is_some());
        assert!(hit(vec![of(Kind::Event, "Sub")], &m).is_none());

        crate::config::config().write().settings.highlights.clear();
        changed();
    }

    #[test]
    fn older_rules_still_load() {
        let r: HighlightRule = serde_json::from_value(serde_json::json!({"pattern": "xqc", "user": true, "enabled": true})).unwrap();
        assert_eq!((r.kind(), r.except, r.sound), (Kind::User, false, None));
    }

    #[test]
    fn bad_regex_is_skipped() {
        assert!(compile_rule(&HighlightRule { regex: true, ..rule("(") }).is_none());
        assert!(!is_valid(&HighlightRule { regex: true, ..rule("(") }));
    }
}
