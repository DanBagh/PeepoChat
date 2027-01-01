//! Translating a message when asked to, with the translator Microsoft's browser uses. The text goes to Microsoft, so it's never done unasked.

use std::collections::HashMap;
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
}

static DONE: LazyLock<Mutex<HashMap<String, Translation>>> = LazyLock::new(Default::default);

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
    if done.is_empty() {
        return None;
    }
    done.get(&key(msg)).cloned()
}

/// Translate `msg`, or take its translation away again.
pub fn toggle(msg: &Arc<ChatMessage>) {
    let id = key(msg);
    {
        let mut done = DONE.lock();
        if !matches!(done.remove(&id), None | Some(Translation::Failed)) {
            return;
        }
        if done.len() > 500 {
            done.clear();
        }
        done.insert(id.clone(), Translation::Working);
    }
    let text = words(msg);
    let to = crate::config::config().read().settings.translate_to.clone();
    crate::rt::spawn(async move {
        let result = microsoft(&text, &to).await.unwrap_or_else(|err| {
            log::warn!("translate: {err:#}");
            Translation::Failed
        });
        // Taken away again in the meantime?
        if let Some(slot) = DONE.lock().get_mut(&id) {
            *slot = result;
        }
        crate::rt::request_redraw();
    });
}

async fn microsoft(text: &str, to: &str) -> anyhow::Result<Translation> {
    let resp = crate::rt::http().post("https://edge.microsoft.com/translate/translatetext").query(&[("from", ""), ("to", to), ("isEnterpriseClient", "false")]).json(&[text]).send().await?;
    anyhow::ensure!(resp.status().is_success(), "Microsoft returned {}", resp.status());
    read(&serde_json::from_str(&resp.text().await?)?, text, to).ok_or_else(|| anyhow::anyhow!("no translation in the answer"))
}

fn read(v: &Value, text: &str, to: &str) -> Option<Translation> {
    let out = v.pointer("/0/translations/0/text")?.as_str()?.trim();
    let same = v.pointer("/0/detectedLanguage/language").and_then(Value::as_str) == Some(to) || out.eq_ignore_ascii_case(text.trim());
    Some(if same { Translation::Same } else { Translation::Done(out.to_string()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the network.
    #[tokio::test]
    #[ignore]
    async fn translate_live() {
        println!("{:?}", microsoft("cheers to another lousy year", "es").await);
        println!("{:?}", microsoft("hola amigo & amiga, ¿qué tal?", "en").await);
    }

    #[test]
    fn reads_the_answer() {
        let v = serde_json::json!([{"detectedLanguage": {"language": "es", "score": 0.9}, "translations": [{"text": "Hello friend. How are you", "to": "en"}]}]);
        assert_eq!(read(&v, "hola amigo. como estas", "en"), Some(Translation::Done("Hello friend. How are you".into())));
        assert_eq!(read(&v, "hola amigo. como estas", "es"), Some(Translation::Same));
        assert_eq!(read(&serde_json::json!({}), "x", "en"), None);
    }
}
