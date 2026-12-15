//! Twitch native emotes and badges.
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;

use crate::channel::ChannelState;
use crate::model::{Badge, Emote, EmoteProvider, EmoteScope};

/// Parse IVR's badge list (`[{set_id, versions:[{id, title, image_url_*}]}]`)
/// into a map keyed `"{set_id}/{version}"`.
pub(crate) fn parse_badges(v: &Value) -> HashMap<String, Arc<Badge>> {
    let mut out = HashMap::new();
    for set in v.as_array().into_iter().flatten() {
        let Some(set_id) = set.get("set_id").and_then(Value::as_str) else { continue };
        for ver in set.get("versions").and_then(Value::as_array).into_iter().flatten() {
            let Some(id) = ver.get("id").and_then(Value::as_str) else { continue };
            let img = |k: &str| ver.get(k).and_then(Value::as_str).map(str::to_string);
            let Some(url) = img("image_url_2x").or_else(|| img("image_url_1x")) else { continue };
            let preview_url = img("image_url_4x").unwrap_or_else(|| url.clone());
            let title = ver.get("title").and_then(Value::as_str).unwrap_or(set_id).to_string();
            let key = format!("{set_id}/{id}");
            out.insert(
                key.clone(),
                Arc::new(Badge { id: key, title: title.into(), url, preview_url, provider: EmoteProvider::Twitch }),
            );
        }
    }
    out
}

pub async fn load_global_badges() -> anyhow::Result<()> {
    let v: Value = crate::rt::get_json("https://api.ivr.fi/v2/twitch/badges/global").await?;
    let badges = parse_badges(&v);
    log::info!("twitch: loaded {} global badges", badges.len());
    crate::emotes::global().write().twitch_badges = badges;
    Ok(())
}

pub async fn load_channel_badges(channel: Arc<ChannelState>) -> anyhow::Result<()> {
    let login = channel.info.read().login.clone();
    if login.is_empty() {
        return Ok(());
    }
    let url = format!("https://api.ivr.fi/v2/twitch/badges/channel?login={}", login.to_ascii_lowercase());
    let v: Value = crate::rt::get_json(&url).await?;
    let badges = parse_badges(&v);
    channel.badges.write().extend(badges);
    Ok(())
}

/// Build a Twitch native emote from an IRC `emotes` tag entry.
pub fn native_emote(id: &str, name: &str) -> Arc<Emote> {
    Arc::new(Emote {
        id: id.to_string(),
        name: name.to_string().into(),
        provider: EmoteProvider::Twitch,
        scope: EmoteScope::Native,
        url: format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/2.0"),
        preview_url: format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/3.0"),
        width: 28.0,
        height: 28.0,
        zero_width: false,
        animated: false,
        owner: None,
    })
}

/// Resolve an IRC badge (`set/version`), channel badges first then global.
pub fn badge(channel: &ChannelState, set: &str, version: &str) -> Option<Arc<Badge>> {
    let key = format!("{set}/{version}");
    if let Some(b) = channel.badges.read().get(&key) {
        return Some(b.clone());
    }
    crate::emotes::global().read().twitch_badges.get(&key).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ivr_badges() {
        let b = parse_badges(&json!([{"set_id": "subscriber", "versions": [
            {"id": "12", "title": "1-Year Subscriber", "image_url_1x": "u1", "image_url_2x": "u2", "image_url_4x": "u4"}
        ]}]));
        let badge = &b["subscriber/12"];
        assert_eq!(badge.url, "u2");
        assert_eq!(badge.preview_url, "u4");
        assert_eq!(badge.title.as_ref(), "1-Year Subscriber");
    }
}
