//! Highlight rules and ignores, like Chatterino's: messages that match a rule get a coloured row (and can count as mentions); ignored users and phrases are dropped before they reach the chat.

use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::model::ChatMessage;

/// Colours offered for highlights, as RRGGBB.
pub const COLORS: [&str; 7] = ["F04747", "F0A030", "E8D44D", "43B581", "4A90E2", "9B59B6", "E91E8C"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightRule {
    pub pattern: String,
    /// Match the chatter's name instead of the message text.
    pub user: bool,
    /// The pattern is a regular expression.
    pub regex: bool,
    pub case_sensitive: bool,
    /// RRGGBB; None uses the mention colours.
    pub color: Option<String>,
    /// Also counts as a mention (Mentions page, sidebar badge).
    pub mention: bool,
    pub enabled: bool,
}

impl Default for HighlightRule {
    fn default() -> Self {
        Self { pattern: String::new(), user: false, regex: false, case_sensitive: false, color: Some(COLORS[1].into()), mention: false, enabled: true }
    }
}

#[derive(Clone, Copy)]
pub struct Hit {
    /// RGBA; None means the mention colours.
    pub color: Option<u32>,
    pub mention: bool,
}

struct Compiled {
    version: u64,
    rules: Vec<(Regex, bool, Hit)>,
    ignored_users: Vec<String>,
    ignored_phrases: Vec<String>,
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
    } else if r.user {
        format!("^{}$", regex::escape(p.trim_start_matches('@')))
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
            compile_rule(r).map(|re| (re, r.user, Hit { color, mention: r.mention }))
        })
        .collect();
    let compiled = Compiled {
        version: v,
        rules,
        ignored_users: s.ignored_users.iter().map(|u| u.trim().trim_start_matches('@').to_lowercase()).filter(|u| !u.is_empty()).collect(),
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

/// The first rule that matches a chatter's message.
pub fn check(msg: &ChatMessage) -> Option<Hit> {
    let a = msg.author.as_ref()?;
    with(|c| {
        c.rules.iter().find_map(|(re, user, hit)| {
            let m = if *user { re.is_match(&a.login) || re.is_match(&a.display_name) } else { re.is_match(&msg.plain_text) };
            m.then_some(*hit)
        })
    })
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
        let re = compile_rule(&HighlightRule { user: true, ..rule("@xQc") }).unwrap();
        assert!(re.is_match("xqc"));
        assert!(!re.is_match("xqcfan"));
    }

    #[test]
    fn bad_regex_is_skipped() {
        assert!(compile_rule(&HighlightRule { regex: true, ..rule("(") }).is_none());
        assert!(!is_valid(&HighlightRule { regex: true, ..rule("(") }));
    }
}
