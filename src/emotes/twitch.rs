//! Twitch native emotes and badges.
use crate::cache::{self, From};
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

pub async fn load_global_badges(from: From) -> anyhow::Result<()> {
    let v = cache::json("https://api.ivr.fi/v2/twitch/badges/global", from).await?.unwrap_or_default();
    let badges = parse_badges(&v);
    log::info!("twitch: loaded {} global badges", badges.len());
    crate::emotes::global().write().twitch_badges = badges;
    Ok(())
}

pub async fn load_channel_badges(channel: Arc<ChannelState>, from: From) -> anyhow::Result<()> {
    let login = channel.info.read().login.clone();
    if login.is_empty() {
        return Ok(());
    }
    let url = format!("https://api.ivr.fi/v2/twitch/badges/channel?login={}", login.to_ascii_lowercase());
    let v = cache::json(&url, from).await?.unwrap_or_default();
    let badges = parse_badges(&v);
    channel.badges.write().extend(badges);
    Ok(())
}

/// Emotes the signed-in Twitch account can use, grouped for the emote picker
/// (subscriptions and follower emotes by channel, then globals and the rest).
pub async fn user_emotes(account: &crate::config::Account) -> anyhow::Result<Vec<(String, Vec<Arc<Emote>>)>> {
    let client_id = crate::config::credentials().twitch_client_id;
    let http = crate::rt::http();
    let mut all: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let mut url = format!("https://api.twitch.tv/helix/chat/emotes/user?user_id={}", account.user_id);
        if let Some(c) = &cursor {
            url.push_str(&format!("&after={c}"));
        }
        let resp = http.get(url).bearer_auth(&account.access_token).header("Client-Id", &client_id).send().await?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            anyhow::bail!("Sign in to Twitch again to see your emotes");
        }
        let v: Value = resp.error_for_status()?.json().await?;
        all.extend(v.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default());
        cursor = v.pointer("/pagination/cursor").and_then(|c| c.as_str()).map(str::to_string).filter(|c| !c.is_empty());
        if cursor.is_none() {
            break;
        }
    }

    // Name the channels that own sub/follower/bits emotes.
    let mut owners: Vec<String> = all.iter().filter_map(|e| e.get("owner_id").and_then(|o| o.as_str())).filter(|o| !o.is_empty() && *o != "0" && *o != "twitch").map(str::to_string).collect();
    owners.sort();
    owners.dedup();
    let mut names: HashMap<String, String> = HashMap::new();
    for chunk in owners.chunks(100) {
        let q: Vec<String> = chunk.iter().map(|id| format!("id={id}")).collect();
        let resp = http.get(format!("https://api.twitch.tv/helix/users?{}", q.join("&"))).bearer_auth(&account.access_token).header("Client-Id", &client_id).send().await;
        if let Ok(v) = match resp {
            Ok(r) => r.json::<Value>().await.map_err(anyhow::Error::from),
            Err(e) => Err(e.into()),
        } {
            for u in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
                if let (Some(id), Some(name)) = (u.get("id").and_then(|x| x.as_str()), u.get("display_name").and_then(|x| x.as_str())) {
                    names.insert(id.to_string(), name.to_string());
                }
            }
        }
    }

    let mut groups: Vec<(String, Vec<Arc<Emote>>)> = Vec::new();
    for e in &all {
        let s = |k: &str| e.get(k).and_then(|x| x.as_str()).unwrap_or("");
        let (id, name) = (s("id"), s("name"));
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let label = match s("emote_type") {
            "subscriptions" | "follower" | "bitstier" => names.get(s("owner_id")).cloned().unwrap_or_else(|| "Channel emotes".into()),
            "globals" | "smilies" => "Twitch global".into(),
            "prime" | "turbo" => "Prime & Turbo".into(),
            _ => "Other Twitch emotes".into(),
        };
        let animated = e.get("format").and_then(|f| f.as_array()).is_some_and(|f| f.iter().any(|x| x == "animated"));
        let mut emote = (*native_emote(id, name)).clone();
        if animated {
            emote.url = format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/animated/dark/2.0");
            emote.preview_url = format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/animated/dark/3.0");
            emote.animated = true;
        }
        let emote = Arc::new(emote);
        match groups.iter_mut().find(|(l, _)| *l == label) {
            Some((_, list)) => list.push(emote),
            None => groups.push((label, vec![emote])),
        }
    }
    // Channel groups first (alphabetical), the generic ones last.
    let generic = |l: &str| matches!(l, "Twitch global" | "Prime & Turbo" | "Other Twitch emotes" | "Channel emotes");
    groups.sort_by(|a, b| generic(&a.0).cmp(&generic(&b.0)).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
    for (_, list) in &mut groups {
        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    }
    Ok(groups)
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
