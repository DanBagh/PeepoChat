//! Translating with the translator Microsoft's browser uses: one message when asked to, and, in the chats where it's turned on, every message or what you write. The text goes to Microsoft, so nothing is sent without one of those.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use serde_json::Value;

use crate::model::{ChatMessage, Segment};

/// Languages to translate into.
pub const LANGUAGES: [(&str, &str); 14] = [
    ("en", "English"),
    ("es", "Español"),
    ("pt", "Português"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("pl", "Polski"),
    ("tr", "Türkçe"),
    ("ru", "Русский"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh-Hans", "中文"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Translation {
    Working,
    Done(String),
    /// It's in that language already.
    Same,
    Failed,
    /// Looked at along with the whole chat, and there was nothing to translate.
    Nothing,
}

/// Translations kept, oldest dropped first.
const KEPT: usize = 2000;

#[derive(Default)]
struct Kept {
    by_message: HashMap<String, Translation>,
    order: VecDeque<String>,
}

impl Kept {
    fn set(&mut self, id: String, t: Translation) {
        if self.by_message.insert(id.clone(), t).is_none() {
            self.order.push_back(id);
            while self.order.len() > KEPT {
                if let Some(old) = self.order.pop_front() {
                    self.by_message.remove(&old);
                }
            }
        }
    }

    fn take(&mut self, id: &str) -> Option<Translation> {
        let t = self.by_message.remove(id)?;
        self.order.retain(|o| o != id);
        Some(t)
    }
}

static DONE: LazyLock<Mutex<Kept>> = LazyLock::new(Default::default);

pub fn name_of(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|l| l.0 == code).map(|l| l.1)
}

fn key(msg: &ChatMessage) -> String {
    if msg.id.is_empty() { msg.received_at.timestamp_micros().to_string() } else { msg.id.clone() }
}

/// A message's words, without its emotes and links.
pub fn words(msg: &ChatMessage) -> String {
    let parts: Vec<&str> = msg
        .segments
        .iter()
        .filter_map(|s| match s {
            Segment::Text(t) | Segment::Mention(t) => Some(t.as_ref()),
            _ => None,
        })
        .collect();
    if parts.iter().all(|t| !t.chars().any(char::is_alphabetic)) { String::new() } else { parts.join(" ") }
}

pub fn of(msg: &ChatMessage) -> Option<Translation> {
    let done = DONE.lock();
    if done.by_message.is_empty() {
        return None;
    }
    done.by_message.get(&key(msg)).filter(|t| **t != Translation::Nothing).cloned()
}

/// Translate `msg`, or take its translation away again.
pub fn toggle(msg: &Arc<ChatMessage>) {
    let id = key(msg);
    {
        let mut done = DONE.lock();
        let had = done.take(&id);
        if !matches!(had, None | Some(Translation::Failed | Translation::Nothing)) {
            // Turned away by hand: translating the whole chat leaves it alone too.
            done.set(id, Translation::Nothing);
            return;
        }
        done.set(id.clone(), Translation::Working);
    }
    let text = marked_message(msg);
    let to = target();
    crate::rt::spawn(async move {
        let result = microsoft(&[text], &to).await.map(|mut r| r.remove(0).0).unwrap_or_else(|err| {
            log::warn!("translate: {err:#}");
            Translation::Failed
        });
        // Taken away again in the meantime?
        if let Some(slot) = DONE.lock().by_message.get_mut(&id).filter(|t| **t == Translation::Working) {
            *slot = result;
        }
        crate::rt::request_redraw();
    });
}

fn target() -> String {
    crate::config::config().read().settings.translate_to.clone()
}

/// Whether translating the whole chat should look at this message.
pub fn is_new(msg: &ChatMessage) -> bool {
    let Some(author) = &msg.author else { return false };
    let mine = crate::config::account(author.platform).is_some_and(|a| a.user_id == author.id);
    !mine && !msg.plain_text.starts_with('!') && !words(msg).is_empty() && !DONE.lock().by_message.contains_key(&key(msg))
}

/// Translate these, in one request. Only the ones in another language get a translation.
pub async fn all(messages: Vec<Arc<ChatMessage>>) -> anyhow::Result<()> {
    let texts: Vec<String> = messages.iter().map(|m| marked_message(m)).collect();
    let results = microsoft(&texts, &target()).await?;
    let mut done = DONE.lock();
    for (msg, (result, sure)) in messages.iter().zip(results) {
        let id = key(msg);
        if !done.by_message.contains_key(&id) {
            done.set(id, if sure && matches!(result, Translation::Done(_)) { result } else { Translation::Nothing });
        }
    }
    Ok(())
}

/// What you wrote, in another language. Comes from `mark_yours`. None when it's in that language already.
pub async fn yours(text: String, to: String) -> anyhow::Result<Option<String>> {
    match microsoft(&[text], &to).await?.remove(0).0 {
        Translation::Done(t) => Ok(Some(t)),
        _ => Ok(None),
    }
}

/// Get a message you wrote ready for `yours`: emotes, names and links stay as they are. None when there's nothing in it to translate, or it's a command.
pub fn mark_yours(text: &str, is_emote: impl Fn(&str) -> bool) -> Option<String> {
    if text.starts_with(['/', '!']) {
        return None;
    }
    let keep = |w: &str| w.starts_with(['@', '#']) || is_emote(w) || crate::tokenize::is_link(w);
    let parts: Vec<(&str, bool)> = text.split_whitespace().map(|w| (w, keep(w))).collect();
    parts.iter().any(|(w, keep)| !keep && w.chars().any(char::is_alphabetic)).then(|| mark(parts))
}

fn marked_message(msg: &ChatMessage) -> String {
    mark(msg.segments.iter().filter_map(|s| match s {
        Segment::Text(t) => Some((t.as_ref(), false)),
        Segment::Mention(t) => Some((t.as_ref(), true)),
        _ => None,
    }))
}

const KEEP: &str = "<span class=\"notranslate\">";

/// The translator reads HTML, and leaves what's in a `notranslate` tag as it is.
fn mark<'a>(parts: impl IntoIterator<Item = (&'a str, bool)>) -> String {
    let parts: Vec<String> = parts
        .into_iter()
        .map(|(text, keep)| {
            // Escaped as HTML, one `<` makes it lose track of the tags too, so these stand in for them.
            let text = text.replace('<', "‹").replace('>', "›");
            if keep { format!("{KEEP}{text}</span>") } else { text }
        })
        .collect();
    parts.join(" ")
}

/// Back to plain text, with a space around each kept word so emotes still work.
fn unmark(html: &str) -> String {
    let text = html.replace(KEEP, " ").replace("</span>", " ").replace('‹', "<").replace('›', ">");
    let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ").replace("&amp;", "&");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Translate marked texts. With each comes whether the translator was sure what language it was in.
async fn microsoft(texts: &[String], to: &str) -> anyhow::Result<Vec<(Translation, bool)>> {
    let resp = crate::rt::http().post("https://edge.microsoft.com/translate/translatetext").query(&[("from", ""), ("to", to), ("isEnterpriseClient", "false")]).json(texts).send().await?;
    anyhow::ensure!(resp.status().is_success(), "Microsoft returned {}", resp.status());
    read(&serde_json::from_str(&resp.text().await?)?, texts, to).ok_or_else(|| anyhow::anyhow!("no translation in the answer"))
}

fn read(v: &Value, texts: &[String], to: &str) -> Option<Vec<(Translation, bool)>> {
    let answers = v.as_array().filter(|a| a.len() == texts.len())?;
    answers
        .iter()
        .zip(texts)
        .map(|(a, text)| {
            let out = unmark(a.pointer("/translations/0/text")?.as_str()?);
            let same = a.pointer("/detectedLanguage/language").and_then(Value::as_str) == Some(to) || out.to_lowercase() == unmark(text).to_lowercase();
            let sure = a.pointer("/detectedLanguage/score").and_then(Value::as_f64).is_some_and(|s| s >= 0.5);
            Some((if same { Translation::Same } else { Translation::Done(out) }, sure))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the network.
    #[tokio::test]
    #[ignore]
    async fn translate_live() {
        let back = microsoft(&["cheers to another lousy year".into(), "¿qué tal, 5 ‹ 6 & ya?".into()], "es").await.unwrap();
        assert!(matches!(&back[0], (Translation::Done(t), true) if !t.contains("cheers")), "{back:?}");
        assert_eq!(back[1].0, Translation::Same, "{back:?}");
        for to in ["es", "ja", "ru", "ar"] {
            let marked = mark_yours("hey @forsen, that was 5 < 6 great KEKW come back soon https://x.com/a", |w| w == "KEKW").unwrap();
            let out = yours(marked, to.into()).await.unwrap().unwrap();
            println!("{out}");
            let words: Vec<&str> = out.split(' ').collect();
            assert!(words.contains(&"KEKW") && words.contains(&"https://x.com/a") && out.contains("@forsen") && !out.contains("span") && !out.contains("&lt;"), "{out}");
        }
    }

    #[test]
    fn reads_the_answer() {
        let v = serde_json::json!([
            {"detectedLanguage": {"language": "es", "score": 0.9}, "translations": [{"text": "Hello <span class=\"notranslate\">@bob</span>. 1 ‹ 2 &amp;lt;", "to": "en"}]},
            {"detectedLanguage": {"language": "de", "score": 0.1}, "translations": [{"text": "kekw", "to": "en"}]},
        ]);
        let texts = ["hola".to_string(), "KEKW".to_string()];
        assert_eq!(read(&v, &texts, "en"), Some(vec![(Translation::Done("Hello @bob . 1 < 2 &lt;".into()), true), (Translation::Same, false)]));
        assert_eq!(read(&v, &texts, "es").unwrap()[0].0, Translation::Same);
        assert_eq!(read(&v, &texts[..1], "en"), None);
        assert_eq!(read(&serde_json::json!({}), &texts, "en"), None);
    }

    #[test]
    fn marks_what_you_write() {
        let mark = |t: &str| mark_yours(t, |w| w == "KEKW");
        assert_eq!(mark("hi @bob a<b KEKW").as_deref(), Some("hi <span class=\"notranslate\">@bob</span> a‹b <span class=\"notranslate\">KEKW</span>"));
        assert_eq!((mark("KEKW @bob 123"), mark("!song"), mark("/me hi"), mark("https://x.com/a")), (None, None, None, None));
    }

    #[test]
    fn keeps_only_so_many() {
        let mut k = Kept::default();
        (0..KEPT + 5).for_each(|i| k.set(i.to_string(), Translation::Same));
        assert_eq!((k.by_message.len(), k.order.len(), k.take("4"), k.take("5")), (KEPT, KEPT, None, Some(Translation::Same)));
        assert_eq!(k.order.len(), KEPT - 1);
    }
}
