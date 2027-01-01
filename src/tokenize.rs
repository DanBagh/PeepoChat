//! Turns raw message text into renderable [`Segment`]s.
//!
//! Handles native emote ranges (Twitch tags / Kick `[emote:id:name]`, already
//! extracted by the platform layer), third-party emotes, zero-width stacking,
//! links and @mentions.

use std::sync::Arc;

use gpui_kit::SharedString;

use crate::channel::ChannelState;
use crate::model::{Emote, Platform, Segment};

/// A native emote occupying `start..end` (char indices, end exclusive) of the text.
#[derive(Clone, Debug)]
pub struct NativeEmote {
    pub start: usize,
    pub end: usize,
    pub emote: Arc<Emote>,
}

pub struct Tokenized {
    pub segments: Vec<Segment>,
    pub mentions_me: bool,
}

/// Half-width kana and full-width letters as their usual forms. The browser version can't draw them: our fonts don't have them, and the drawing code doesn't ask the browser for them.
#[cfg(any(target_family = "wasm", test))]
fn usual_width(ch: char) -> char {
    const KANA: &str = "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン\u{3099}\u{309a}";
    match ch {
        '\u{ff61}'..='\u{ff9f}' => KANA.chars().nth(ch as usize - 0xff61).unwrap_or(ch),
        '（' | '）' | '［' | '］' | '｛' | '｝' | '，' | '．' | '！' | '？' | '：' | '；' => ch,
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
        _ => ch,
    }
}

/// Tokenize `text` sent by `(platform, user_id)` in `channel`.
/// `my_logins` are the logged-in user's names (lower-case) for mention detection.
pub fn tokenize(
    text: &str,
    native: &[NativeEmote],
    channel: &ChannelState,
    platform: Platform,
    user_id: &str,
    my_logins: &[String],
) -> Tokenized {
    let chars: Vec<char> = text.chars().collect();
    #[cfg(target_family = "wasm")]
    let chars: Vec<char> = chars.into_iter().map(usual_width).collect();
    let mut segments: Vec<Segment> = Vec::new();
    let mut text_buf = String::new();
    let mut mentions_me = false;

    let flush = |buf: &mut String, segs: &mut Vec<Segment>| {
        if !buf.is_empty() {
            segs.push(Segment::Text(SharedString::from(std::mem::take(buf))));
        }
    };

    let mut i = 0usize;
    while i < chars.len() {
        // Skip whitespace (collapsed to single spaces between words).
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        // A native emote starting here wins, even if it contains spaces.
        if let Some(n) = native.iter().find(|n| n.start == start) {
            flush(&mut text_buf, &mut segments);
            push_emote(&mut segments, n.emote.clone());
            i = n.end.max(start + 1);
            continue;
        }
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();

        if let Some(emote) = crate::emotes::lookup(channel, platform, user_id, &word) {
            flush(&mut text_buf, &mut segments);
            push_emote(&mut segments, emote);
            continue;
        }

        if let Some(url) = as_link(&word) {
            flush(&mut text_buf, &mut segments);
            segments.push(Segment::Link(url.into()));
            continue;
        }

        if word.len() > 1 && word.starts_with('@') {
            let name = word.trim_start_matches('@').trim_end_matches([',', '.', ':', '!', '?']);
            if my_logins.iter().any(|m| m.eq_ignore_ascii_case(name)) {
                mentions_me = true;
            }
            flush(&mut text_buf, &mut segments);
            segments.push(Segment::Mention(word.into()));
            continue;
        }

        if !mentions_me {
            let bare = word.trim_end_matches([',', '.', ':', '!', '?']);
            if my_logins.iter().any(|m| m.eq_ignore_ascii_case(bare)) {
                mentions_me = true;
            }
        }
        if !text_buf.is_empty() {
            text_buf.push(' ');
        }
        text_buf.push_str(&word);
    }
    flush(&mut text_buf, &mut segments);

    Tokenized { segments, mentions_me }
}

/// Text known only as words, with its links and @mentions picked out.
pub fn plain(text: &str) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut buf: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        let special = match as_link(word) {
            Some(url) => Segment::Link(url.into()),
            None if word.len() > 1 && word.starts_with('@') => Segment::Mention(word.to_string().into()),
            None => {
                buf.push(word);
                continue;
            }
        };
        if !buf.is_empty() {
            out.push(Segment::Text(std::mem::take(&mut buf).join(" ").into()));
        }
        out.push(special);
    }
    if !buf.is_empty() {
        out.push(Segment::Text(buf.join(" ").into()));
    }
    out
}

/// Turn words that `find` now knows into emotes, for messages read before the emotes had loaded. `None` when nothing changes.
pub fn fill_emotes(segments: &[Segment], find: impl Fn(&str) -> Option<Arc<Emote>>) -> Option<Vec<Segment>> {
    let mut out = Vec::with_capacity(segments.len());
    let mut changed = false;
    for seg in segments {
        let Segment::Text(text) = seg else {
            out.push(seg.clone());
            continue;
        };
        let mut buf = String::new();
        for word in text.split_whitespace() {
            if let Some(emote) = find(word) {
                changed = true;
                if !buf.is_empty() {
                    out.push(Segment::Text(std::mem::take(&mut buf).into()));
                }
                push_emote(&mut out, emote);
                continue;
            }
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(word);
        }
        if !buf.is_empty() {
            out.push(Segment::Text(buf.into()));
        }
    }
    changed.then_some(out)
}

/// Zero-width emotes attach to the previous emote segment (Chatterino style).
fn push_emote(segments: &mut Vec<Segment>, emote: Arc<Emote>) {
    if emote.zero_width {
        if let Some(Segment::Emote { overlays, .. }) = segments.last_mut() {
            overlays.push(emote);
            return;
        }
        segments.push(Segment::Emote { base: None, overlays: vec![emote] });
    } else {
        segments.push(Segment::Emote { base: Some(emote), overlays: Vec::new() });
    }
}

/// Returns a normalized URL if `word` looks like a link.
/// Whether the word is a link.
pub fn is_link(word: &str) -> bool {
    as_link(word).is_some()
}

fn as_link(word: &str) -> Option<String> {
    let trimmed = word.trim_end_matches([',', '.', ')', '!', '?', ';']);
    let mut finder = linkify::LinkFinder::new();
    finder.kinds(&[linkify::LinkKind::Url]);
    finder.url_must_have_scheme(false);
    let link = finder.links(trimmed).next()?;
    // Only treat the word as a link when the whole word is the link.
    if link.start() != 0 || link.end() != trimmed.len() {
        return None;
    }
    let s = link.as_str();
    // Require a dot in the host for scheme-less links ("lol.wtf" yes, "a.b" maybe).
    let url = if s.starts_with("http://") || s.starts_with("https://") {
        s.to_string()
    } else {
        format!("https://{s}")
    };
    let parsed = url::Url::parse(&url).ok()?;
    let host = parsed.host_str()?;
    let tld = host.rsplit('.').next()?;
    if !host.contains('.') || tld.len() < 2 || tld.chars().any(|c| c.is_ascii_digit()) && !host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_width_kana() {
        let s = |t: &str| t.chars().map(super::usual_width).collect::<String>();
        assert_eq!(s("ｱｻﾙﾄ ﾃｨﾄﾞｩｽ ｡ﾝﾟ"), "アサルト ティト\u{3099}ゥス 。ン\u{309a}");
        assert_eq!(s("ＡＢｃ１～！ abc あ"), "ABc1~！ abc あ");
    }

    #[test]
    fn fills_in_emotes_that_loaded_late() {
        let emote = |name: &str, zero_width| {
            let mut e = (*crate::emotes::twitch::native_emote("25", name)).clone();
            e.zero_width = zero_width;
            Arc::new(e)
        };
        let find = |w: &str| match w {
            "Degloved" => Some(emote(w, false)),
            "RainTime" => Some(emote(w, true)),
            _ => None,
        };
        let shape = |segs: Vec<Segment>| {
            segs.iter()
                .map(|s| match s {
                    Segment::Text(t) => t.to_string(),
                    Segment::Emote { base, overlays } => format!("<{}+{}>", base.as_ref().map(|e| e.name.to_string()).unwrap_or_default(), overlays.len()),
                    Segment::Mention(m) => m.to_string(),
                    _ => "?".into(),
                })
                .collect::<Vec<_>>()
        };
        let segs = [Segment::Text("oh no Degloved RainTime what is".into()), Segment::Mention("@dan".into()), Segment::Text("Degloved".into())];
        assert_eq!(shape(fill_emotes(&segs, find).unwrap()), ["oh no", "<Degloved+1>", "what is", "@dan", "<Degloved+0>"]);
        assert!(fill_emotes(&[Segment::Text("just words".into())], find).is_none());
    }

    #[test]
    fn links() {
        assert_eq!(as_link("https://youtu.be/abc").as_deref(), Some("https://youtu.be/abc"));
        assert_eq!(as_link("google.com").as_deref(), Some("https://google.com"));
        assert_eq!(as_link("hello"), None);
        assert_eq!(as_link("e.g."), None);
    }
}
