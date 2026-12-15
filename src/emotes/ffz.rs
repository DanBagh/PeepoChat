//! FrankerFaceZ emotes (via BetterTTV's cached FFZ API).
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use crate::channel::ChannelState;
use crate::model::{Emote, EmoteProvider, EmoteScope};

pub(crate) fn parse_emote(v: &Value, scope: EmoteScope) -> Option<Emote> {
    if v.get("modifier").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let id = match v.get("id")? {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let code = v.get("code")?.as_str()?.to_string();
    let images = v.get("images");
    let img = |k: &str| images.and_then(|i| i.get(k)).and_then(Value::as_str).map(str::to_string);
    let x1 = img("1x");
    let url = img("2x").or_else(|| x1.clone())?;
    let preview_url = img("4x").unwrap_or_else(|| url.clone());
    let owner = v
        .get("user")
        .and_then(|u| u.get("displayName").or_else(|| u.get("name")))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(Emote {
        id,
        name: code.into(),
        provider: EmoteProvider::Ffz,
        scope,
        url,
        preview_url,
        width: v.get("width").and_then(Value::as_f64).unwrap_or(28.0) as f32,
        height: v.get("height").and_then(Value::as_f64).unwrap_or(28.0) as f32,
        zero_width: false,
        animated: v.get("animated").and_then(Value::as_bool).unwrap_or(false),
        owner,
    })
}

fn parse_list(v: &Value, scope: EmoteScope) -> HashMap<String, Arc<Emote>> {
    v.as_array()
        .map(|l| {
            l.iter()
                .filter_map(|e| parse_emote(e, scope))
                .map(|e| (e.name.to_string(), Arc::new(e)))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn load_global() -> anyhow::Result<()> {
    let v: Value = crate::rt::get_json("https://api.betterttv.net/3/cached/frankerfacez/emotes/global").await?;
    let map = parse_list(&v, EmoteScope::Global);
    log::info!("ffz: loaded {} global emotes", map.len());
    crate::emotes::global().write().ffz = map;
    Ok(())
}

/// Twitch channels only.
pub async fn load_channel(channel: Arc<ChannelState>) -> anyhow::Result<()> {
    let url = format!("https://api.betterttv.net/3/cached/frankerfacez/users/twitch/{}", channel.key.id);
    let resp = crate::rt::http().get(&url).send().await?;
    let map = if resp.status() == reqwest::StatusCode::NOT_FOUND {
        HashMap::new()
    } else {
        if !resp.status().is_success() {
            anyhow::bail!("GET {url} -> {}", resp.status());
        }
        parse_list(&resp.json::<Value>().await?, EmoteScope::Channel)
    };
    channel.emotes.write().ffz = map;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ffz() {
        let e = parse_emote(
            &json!({"id": 9, "code": "ZrehplaR", "user": {"displayName": "dansalvato"},
                "images": {"1x": "https://a/1", "2x": "https://a/2", "4x": "https://a/4"}, "animated": false}),
            EmoteScope::Global,
        )
        .unwrap();
        assert_eq!(e.id, "9");
        assert_eq!(e.url, "https://a/2");
        assert_eq!(e.preview_url, "https://a/4");
        assert_eq!(e.owner.as_deref(), Some("dansalvato"));
    }
}
