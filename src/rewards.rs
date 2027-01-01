//! Channel point rewards: what each one is called, and the line in chat when someone redeems one.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use chrono::{DateTime, Local};
use serde_json::{Value, json};

use crate::channel::ChannelState;
use crate::model::{ChatEvent, ChatMessage, MessageKind, rgba_u32};

pub const ACCENT: u32 = 0x755EBCFF;

/// `Hydrate · 500 points`.
fn name(reward: &Value) -> Option<String> {
    let title = reward.get("title").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())?;
    let amount = |key: &str| reward.get(key).and_then(Value::as_u64).filter(|n| *n > 0).map(crate::ui::compact_number);
    Some(if let Some(points) = amount("cost") {
        format!("{title} · {points} points")
    } else if let Some(bits) = amount("bits_cost") {
        format!("{title} · {bits} bits")
    } else {
        title.to_string()
    })
}

/// Learn a Twitch channel's rewards, as its chat only gives their ids.
pub async fn load(channel: &ChannelState) {
    if !channel.rewards.read().is_empty() {
        return;
    }
    let body = json!({ "query": "query($id:ID!){user(id:$id){channel{communityPointsSettings{customRewards{id title cost}}}}}", "variables": { "id": channel.key.id } });
    let ask = async { crate::rt::http().post("https://gql.twitch.tv/gql").header("Client-Id", crate::banners::CLIENT_ID).json(&body).send().await?.json::<Value>().await };
    match ask.await {
        Ok(v) => {
            let list = v.pointer("/data/user/channel/communityPointsSettings/customRewards").and_then(Value::as_array);
            let named = list.into_iter().flatten().filter_map(|r| Some((r.get("id")?.as_str()?.to_string(), name(r)?)));
            channel.rewards.write().extend(named);
        }
        Err(err) => log::info!("rewards: {err:#}"),
    }
}

/// The line above a message sent with a reward.
pub fn summary(channel: &ChannelState, id: &str) -> String {
    format!("Redeemed {}", channel.rewards.read().get(id).map_or("a channel points reward", String::as_str))
}

/// Something from Twitch's topic for channel points. Rewards that take a message come through chat as that message, so they're only remembered here.
pub fn twitch_event(channel: &ChannelState, v: &Value) -> Option<ChatMessage> {
    if v.get("type").and_then(Value::as_str) != Some("reward-redeemed") {
        return None;
    }
    let r = v.pointer("/data/redemption")?;
    let text = |p: &str| r.pointer(p).and_then(Value::as_str).unwrap_or_default();
    let name = name(r.get("reward")?)?;
    channel.rewards.write().insert(text("/reward/id").to_string(), name.clone());
    if r.pointer("/reward/is_user_input_required").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let (login, shown) = (text("/user/login"), text("/user/display_name"));
    if login.is_empty() {
        return None;
    }
    let shown = if shown.is_empty() { login } else { shown };
    let system = format!("{shown} redeemed {name}");
    Some(ChatMessage {
        id: text("/id").to_string(),
        channel: channel.key.clone(),
        received_at: DateTime::parse_from_rfc3339(text("/redeemed_at")).map(|t| t.with_timezone(&Local)).unwrap_or_else(|_| Local::now()),
        author: Some(crate::platforms::twitch::build_author(channel, text("/user/id"), login, shown, None, None)),
        segments: Vec::new(),
        kind: MessageKind::Event { accent: rgba_u32(ACCENT) },
        reply: None,
        plain_text: system.clone(),
        system_text: Some(system.into()),
        mentions_me: false,
        deleted: AtomicBool::new(false),
        historical: false,
    })
}

/// Put a redeem in the chat, if it's wanted there.
pub fn show(channel: &ChannelState, v: &Value) {
    let Some(msg) = twitch_event(channel, v) else { return };
    if !crate::config::config().read().settings.show_redeems {
        return;
    }
    if let Some(tx) = channel.events.read().as_ref() {
        let _ = tx.unbounded_send(ChatEvent::Message(Arc::new(msg)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redeems_show_once() {
        let info = json!({"platform": "Twitch", "id": "1", "login": "a", "display_name": "A", "avatar_url": null, "live": null});
        let channel = ChannelState::new(serde_json::from_value(info).unwrap());
        assert_eq!(summary(&channel, "r1"), "Redeemed a channel points reward");
        let mut v = json!({"type": "reward-redeemed", "data": {"redemption": {"id": "x", "redeemed_at": "2027-01-01T21:11:07.105677204Z",
            "user": {"id": "5", "login": "bob", "display_name": "Bob"}, "reward": {"id": "r1", "title": "Gift a raid ", "cost": 5000, "bits_cost": 0, "is_user_input_required": false}}}});
        let msg = twitch_event(&channel, &v).unwrap();
        assert_eq!((msg.id.as_str(), msg.plain_text.as_str()), ("x", "Bob redeemed Gift a raid · 5K points"));
        assert_eq!(crate::highlights::event_name(&msg), Some("Channel points"));
        // This one comes through chat, with its message.
        v["data"]["redemption"]["reward"] = json!({"id": "r2", "title": "Hydrate", "cost": 500, "is_user_input_required": true});
        assert!(twitch_event(&channel, &v).is_none());
        assert_eq!(summary(&channel, "r2"), "Redeemed Hydrate · 500 points");
    }

    /// Redeems from a busy channel: CHANNEL=<Twitch id> cargo test rewards_live -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn rewards_live() {
        let mut rxs = Vec::new();
        for id in std::env::var("CHANNEL").unwrap_or("71092938".into()).split(',') {
            let info = json!({"platform": "Twitch", "id": id, "login": "", "display_name": "", "avatar_url": null, "live": null});
            let channel = ChannelState::new(serde_json::from_value(info).unwrap());
            let (tx, rx) = futures::channel::mpsc::unbounded();
            *channel.events.write() = Some(tx);
            crate::banners::watch(&channel);
            load(&channel).await;
            println!("{id}: {} rewards", channel.rewards.read().len());
            rxs.push((channel, rx));
        }
        tokio::time::sleep(std::time::Duration::from_secs(40)).await;
        for (channel, rx) in &mut rxs {
            while let Ok(ChatEvent::Message(m)) = rx.try_recv() {
                println!("{}: {}", channel.key.id, m.plain_text);
            }
        }
    }
}
