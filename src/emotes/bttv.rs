//! BetterTTV emotes.
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use crate::channel::ChannelState;
use crate::model::{Emote, EmoteProvider, EmoteScope};

/// BTTV global emotes that are rendered on top of the previous emote.
const ZERO_WIDTH: &[&str] = &[
    "SoSnowy", "IceCold", "cvHazmat", "cvMask", "TopHat", "SantaHat", "ReinDeer", "CandyCane", "SnowTime",
];

pub(crate) fn parse_emote(v: &Value, scope: EmoteScope) -> Option<Emote> {
    // BTTV "modifier" pseudo-emotes (w!, h!, ...) are text modifiers, not emotes.
    if v.get("modifier").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let id = v.get("id")?.as_str()?.to_string();
    let code = v.get("code")?.as_str()?.to_string();
    let animated = v.get("animated").and_then(Value::as_bool).unwrap_or(false)
        || v.get("imageType").and_then(Value::as_str) == Some("gif");
    let width = v.get("width").and_then(Value::as_f64).unwrap_or(28.0) as f32;
    let height = v.get("height").and_then(Value::as_f64).unwrap_or(28.0) as f32;
    let owner = v
        .get("user")
        .and_then(|u| u.get("displayName").or_else(|| u.get("name")))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(Emote {
        zero_width: scope == EmoteScope::Global && ZERO_WIDTH.contains(&code.as_str()),
        url: format!("https://cdn.betterttv.net/emote/{id}/2x.webp"),
        preview_url: format!("https://cdn.betterttv.net/emote/{id}/3x.webp"),
        id,
        name: code.into(),
        provider: EmoteProvider::Bttv,
        scope,
        width,
        height,
        animated,
        owner,
    })
}

fn parse_list(v: Option<&Value>, scope: EmoteScope, out: &mut HashMap<String, Arc<Emote>>) {
    if let Some(list) = v.and_then(Value::as_array) {
        for e in list.iter().filter_map(|e| parse_emote(e, scope)) {
            out.insert(e.name.to_string(), Arc::new(e));
        }
    }
}

pub async fn load_global() -> anyhow::Result<()> {
    let v: Value = crate::rt::get_json("https://api.betterttv.net/3/cached/emotes/global").await?;
    let mut map = HashMap::new();
    parse_list(Some(&v), EmoteScope::Global, &mut map);
    log::info!("bttv: loaded {} global emotes", map.len());
    crate::emotes::global().write().bttv = map;
    Ok(())
}

/// Twitch channels only.
pub async fn load_channel(channel: Arc<ChannelState>) -> anyhow::Result<()> {
    let url = format!("https://api.betterttv.net/3/cached/users/twitch/{}", channel.key.id);
    let resp = crate::rt::http().get(&url).send().await?;
    let mut map = HashMap::new();
    if resp.status() != reqwest::StatusCode::NOT_FOUND {
        if !resp.status().is_success() {
            anyhow::bail!("GET {url} -> {}", resp.status());
        }
        let v: Value = resp.json().await?;
        // Shared emotes first so the channel's own emotes win on conflicts.
        parse_list(v.get("sharedEmotes"), EmoteScope::Channel, &mut map);
        parse_list(v.get("channelEmotes"), EmoteScope::Channel, &mut map);
    }
    channel.emotes.write().bttv = map;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_bttv() {
        let e = parse_emote(
            &json!({"id": "x1", "code": "IceCold", "imageType": "gif", "animated": true, "width": 36, "height": 30}),
            EmoteScope::Global,
        )
        .unwrap();
        assert!(e.zero_width && e.animated);
        assert_eq!(e.url, "https://cdn.betterttv.net/emote/x1/2x.webp");
        assert_eq!((e.width, e.height), (36.0, 30.0));
        assert!(parse_emote(&json!({"id": "m", "code": "w!", "modifier": true}), EmoteScope::Global).is_none());
    }
}
