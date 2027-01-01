//! Your own chat commands, like Chatterino's: a word you type, and what's sent in its place.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Command {
    /// What you type. It doesn't need a slash and may have spaces.
    pub trigger: String,
    /// What it becomes, with `{1}` and the like filled in. May be another command, such as /timeout.
    pub text: String,
    /// Offered when right-clicking a message.
    pub menu: bool,
}

/// What a command can know about where it's used. Names as in Chatterino.
#[derive(Clone, Debug, Default)]
pub struct Context {
    values: Vec<(&'static str, String)>,
}

impl Context {
    pub fn set(&mut self, name: &'static str, value: impl Into<String>) {
        let value = value.into();
        if !value.is_empty() {
            self.values.push((name, value));
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.values.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }
}

/// The names a command can use besides `{1}`.
pub const NAMES: &[&str] = &["my.name", "my.id", "channel.name", "channel.id", "stream.title", "stream.game", "user.name", "msg.id", "msg.text", "input.text"];

/// The command a message starts with, and what follows it. The longest trigger wins.
pub fn find<'a>(commands: &'a [Command], typed: &'a str) -> Option<(&'a Command, &'a str)> {
    commands
        .iter()
        .filter(|c| !c.trigger.trim().is_empty() && !c.text.trim().is_empty())
        .filter_map(|c| {
            let rest = typed.strip_prefix(c.trigger.trim())?;
            (rest.is_empty() || rest.starts_with(' ')).then(|| (c, rest.trim()))
        })
        .max_by_key(|(c, _)| c.trigger.trim().len())
}

/// Fill in a command: `{1}` is the first word after it, `{1+}` that and everything after, `{1;text}` the text if there is none, and `{{` a plain `{`. Anything else in braces stays as it is.
pub fn expand(text: &str, words: &str, context: &Context) -> String {
    let words: Vec<&str> = words.split_whitespace().collect();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("{{") {
            out.push('{');
            rest = after;
            continue;
        }
        let filled = rest[1..].find('}').and_then(|end| Some((fill(&rest[1..1 + end], &words, context)?, end + 2)));
        match filled {
            Some((value, len)) => {
                out.push_str(&value);
                rest = &rest[len..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// What goes in place of `{inside}`, if it's something we know.
fn fill(inside: &str, words: &[&str], context: &Context) -> Option<String> {
    let (name, fallback) = match inside.split_once(';') {
        Some((n, f)) => (n, Some(f.to_string())),
        None => (inside, None),
    };
    let (digits, onward) = name.strip_suffix('+').map_or((name, false), |n| (n, true));
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        let from = digits.parse::<usize>().ok()?.checked_sub(1)?;
        let found = match onward {
            true => words.get(from..).map(|w| w.join(" ")),
            false => words.get(from).map(|w| w.to_string()),
        };
        return Some(found.filter(|f| !f.is_empty()).or(fallback).unwrap_or_default());
    }
    if !NAMES.contains(&name) {
        return None;
    }
    context.get(name).map(str::to_string).or(fallback)
}

/// Whether another command has the same trigger.
pub fn is_duplicate(commands: &[Command], ix: usize) -> bool {
    let Some(t) = commands.get(ix).map(|c| c.trigger.trim()).filter(|t| !t.is_empty()) else { return false };
    commands.iter().enumerate().any(|(i, c)| i != ix && c.trigger.trim() == t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(trigger: &str, text: &str) -> Command {
        Command { trigger: trigger.into(), text: text.into(), menu: false }
    }

    #[test]
    fn fills_in_words_and_names() {
        let mut c = Context::default();
        c.set("channel.name", "xqc");
        let go = |text: &str, words: &str| expand(text, words, &c);
        assert_eq!(go("hi {1}, {2+}", "a b c d"), "hi a, b c d");
        assert_eq!(go("hi {1;you} in {channel.name}", ""), "hi you in xqc");
        assert_eq!(go("{stream.game;nothing} {3}", "a"), "nothing");
        assert_eq!(go("{{1} {nope} {user.name} {0} {", "a"), "{1} {nope} {user.name} {0} {");
        assert_eq!(go("ü{1}ü {", "ö"), "üöü {");
    }

    #[test]
    fn finds_the_longest_trigger() {
        let all = [cmd("/so", "one"), cmd("/so big", "two"), cmd("hey", "three"), cmd("", "never"), cmd("/empty", " ")];
        let found = |t: &str| find(&all, t).map(|(c, rest)| (c.text.clone(), rest.to_string()));
        assert_eq!(found("/so xqc now"), Some(("one".into(), "xqc now".into())));
        assert_eq!(found("/so big xqc"), Some(("two".into(), "xqc".into())));
        assert_eq!(found("hey"), Some(("three".into(), String::new())));
        assert_eq!((found("heya"), found("/song"), found("/empty"), found("x")), (None, None, None, None));
        assert!(is_duplicate(&[cmd("/a", ""), cmd("/a ", "")], 0) && !is_duplicate(&all, 0));
    }
}
