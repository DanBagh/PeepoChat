//! Twitch cheermotes: the animated bits images shown for words like `Cheer100` in a message that cheered.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use gpui_kit::{Rgba, SharedString};
use parking_lot::RwLock;
use serde_json::Value;

use crate::model::{Emote, EmoteProvider, EmoteScope, Segment, rgba_u32};

struct Tier {
    min: u32,
    color: u32,
    url: String,
    preview: String,
}

struct Cheermote {
    /// Lowercased, like `cheer` or `kappa`.
    prefix: String,
    /// Smallest amount first.
    tiers: Vec<Tier>,
}

/// Twitch channel id -> its cheermotes (Twitch's own ones plus the channel's custom ones).
fn store() -> &'static RwLock<HashMap<String, Arc<Vec<Cheermote>>>> {
    static S: OnceLock<RwLock<HashMap<String, Arc<Vec<Cheermote>>>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Load the cheermotes usable in a Twitch channel. Twitch only hands these out to a signed-in account; without one, plain `Cheer` still shows.
pub async fn load(channel_id: &str) -> anyhow::Result<()> {
    if channel_id.is_empty() || store().read().contains_key(channel_id) {
        return Ok(());
    }
    let Some(account) = crate::config::account(crate::model::Platform::Twitch) else { return Ok(()) };
    let account = crate::auth::ensure_fresh(account).await;
    let client_id = crate::config::credentials().twitch_client_id;
    let v: Value = crate::rt::http()
        .get(format!("https://api.twitch.tv/helix/bits/cheermotes?broadcaster_id={channel_id}"))
        .bearer_auth(&account.access_token)
        .header("Client-Id", &client_id)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    store().write().insert(channel_id.to_string(), Arc::new(parse(&v)));
    crate::rt::request_redraw();
    Ok(())
}

fn parse(v: &Value) -> Vec<Cheermote> {
    let mut out = Vec::new();
    for c in v.get("data").and_then(Value::as_array).into_iter().flatten() {
        let Some(prefix) = c.get("prefix").and_then(Value::as_str) else { continue };
        let mut tiers: Vec<Tier> = c
            .get("tiers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                let min = t.get("min_bits").and_then(Value::as_u64)? as u32;
                let images = t.pointer("/images/dark/animated").or_else(|| t.pointer("/images/dark/static"))?;
                let img = |k: &str| images.get(k).and_then(Value::as_str).map(str::to_string);
                let url = img("2").or_else(|| img("1"))?;
                let color = t.get("color").and_then(Value::as_str).and_then(crate::ui::theme::hex::parse).unwrap_or(0x979797FF);
                Some(Tier { min, color, preview: img("4").unwrap_or_else(|| url.clone()), url })
            })
            .collect();
        tiers.sort_by_key(|t| t.min);
        if !tiers.is_empty() {
            out.push(Cheermote { prefix: prefix.to_ascii_lowercase(), tiers });
        }
    }
    out
}

/// Plain `Cheer`, which works everywhere, for when the channel's list isn't loaded.
fn fallback_cheer(min: u32) -> Option<Tier> {
    let (tier, color) = match min {
        10000.. => (10000, 0xF43021FF),
        5000.. => (5000, 0x0099FEFF),
        1000.. => (1000, 0x1DB2A5FF),
        100.. => (100, 0x9C3EE8FF),
        1.. => (1, 0x979797FF),
        0 => return None,
    };
    let base = format!("https://d3aqoihi2n8ty8.cloudfront.net/actions/cheer/dark/animated/{tier}");
    Some(Tier { min: tier, color, url: format!("{base}/2.gif"), preview: format!("{base}/4.gif") })
}

/// `Cheer100` -> the emote for its tier, the amount and the tier's colour.
fn find(list: Option<&[Cheermote]>, word: &str) -> Option<(Arc<Emote>, u32, Rgba)> {
    let digits = word.len() - word.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || digits == word.len() {
        return None;
    }
    let (prefix, amount) = word.split_at(word.len() - digits);
    let bits: u32 = amount.parse().ok().filter(|b| *b > 0)?;
    let prefix = prefix.to_ascii_lowercase();
    let tier = match list {
        Some(list) => {
            let c = list.iter().find(|c| c.prefix == prefix)?;
            let t = c.tiers.iter().rev().find(|t| t.min <= bits).or(c.tiers.first())?;
            Tier { min: t.min, color: t.color, url: t.url.clone(), preview: t.preview.clone() }
        }
        None if prefix == "cheer" => fallback_cheer(bits)?,
        None => return None,
    };
    let emote = Emote {
        id: format!("cheer:{prefix}:{}", tier.min),
        name: SharedString::from(word.to_string()),
        provider: EmoteProvider::Twitch,
        scope: EmoteScope::Native,
        url: tier.url,
        preview_url: tier.preview,
        width: 28.,
        height: 28.,
        zero_width: false,
        animated: true,
        owner: None,
    };
    Some((Arc::new(emote), bits, rgba_u32(tier.color)))
}

/// Turn the cheer words of a message that cheered into cheermotes.
pub fn apply(channel_id: &str, segments: Vec<Segment>) -> Vec<Segment> {
    let list = store().read().get(channel_id).cloned();
    let mut out = Vec::with_capacity(segments.len());
    for seg in segments {
        let Segment::Text(text) = &seg else {
            out.push(seg);
            continue;
        };
        let mut buf = String::new();
        for word in text.split(' ').filter(|w| !w.is_empty()) {
            match find(list.as_deref().map(|l| l.as_slice()), word) {
                Some((emote, bits, color)) => {
                    if !buf.is_empty() {
                        out.push(Segment::Text(std::mem::take(&mut buf).into()));
                    }
                    out.push(Segment::Cheer { emote, bits, color });
                }
                None => {
                    if !buf.is_empty() {
                        buf.push(' ');
                    }
                    buf.push_str(word);
                }
            }
        }
        if !buf.is_empty() {
            out.push(Segment::Text(buf.into()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cheer_words_become_cheermotes() {
        let segs = apply("no-such-channel", vec![Segment::Text("get off the air Cheer100 cheer5000 Cheer abc12".into())]);
        let kinds: Vec<String> = segs
            .iter()
            .map(|s| match s {
                Segment::Text(t) => format!("text:{t}"),
                Segment::Cheer { bits, emote, .. } => format!("cheer:{bits}:{}", emote.id),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(kinds, ["text:get off the air", "cheer:100:cheer:cheer:100", "cheer:5000:cheer:cheer:5000", "text:Cheer abc12"]);

        let v: Value = serde_json::json!({"data": [{"prefix": "Kappa", "tiers": [
            {"min_bits": 1, "color": "#979797", "images": {"dark": {"animated": {"2": "a1"}}}},
            {"min_bits": 100, "color": "#9c3ee8", "images": {"dark": {"animated": {"2": "a100"}}}}
        ]}]});
        let list = parse(&v);
        let (e, bits, _) = find(Some(&list), "kappa250").unwrap();
        assert_eq!((e.url.as_str(), bits), ("a100", 250));
        assert!(find(Some(&list), "Cheer100").is_none());
    }
}
