//! Your own looks: the 7TV paint and badge, and the BadgeHQ badge, that others see on you.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::model::{Badge, Paint, Platform};

/// What you own on 7TV, and what you wear.
#[derive(Clone, Debug, Default)]
pub struct SevenTv {
    user: String,
    /// Your accounts there, as (platform, user id).
    people: Vec<(Platform, String)>,
    pub paints: Vec<Arc<Paint>>,
    pub badges: Vec<Arc<Badge>>,
    pub paint: Option<String>,
    pub badge: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    Paint,
    Badge,
}

fn ids(v: &Value, list: &str, key: &str) -> Vec<String> {
    v.pointer(list).and_then(Value::as_array).into_iter().flatten().filter_map(|i| i.pointer(key)?.as_str()).map(str::to_string).collect()
}

fn read(me: &Value) -> (SevenTv, Vec<String>) {
    let worn = |key: &str| me.pointer(key).and_then(Value::as_str).map(str::to_string);
    let people = me.get("connections").and_then(Value::as_array).into_iter().flatten().filter_map(|c| {
        let platform = match c.get("platform")?.as_str()? {
            "TWITCH" => Platform::Twitch,
            "KICK" => Platform::Kick,
            "GOOGLE" => Platform::YouTube,
            _ => return None,
        };
        Some((platform, c.get("platformId")?.as_str()?.to_string()))
    });
    let mut owned = ids(me, "/inventory/paints", "/to/paintId");
    owned.extend(ids(me, "/inventory/badges", "/to/badgeId"));
    let own = SevenTv {
        user: me.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
        people: people.collect(),
        paint: worn("/style/activePaintId"),
        badge: worn("/style/activeBadgeId"),
        ..Default::default()
    };
    (own, owned)
}

pub async fn seventv() -> anyhow::Result<SevenTv> {
    let v = super::edit::ask("{users{me{id connections{platform platformId} inventory{paints{to{paintId}} badges{to{badgeId}}} style{activePaintId activeBadgeId}}}}", json!({})).await?;
    let me = v.pointer("/data/users/me").filter(|m| m.is_object()).ok_or_else(|| anyhow::anyhow!("7TV doesn't know this account"))?;
    let (mut own, owned) = read(me);
    for ids in owned.chunks(100) {
        let (paints, badges) = super::looks::by_id(ids.to_vec()).await?;
        own.paints.extend(paints.into_iter().map(Arc::new));
        own.badges.extend(badges.into_iter().map(Arc::new));
    }
    own.paints.sort_by_key(|p| p.name.to_lowercase());
    own.badges.sort_by_key(|b| b.title.to_lowercase());
    Ok(own)
}

impl SevenTv {
    /// Wear a paint or badge, or none.
    pub async fn wear(mut self, piece: Piece, id: Option<String>) -> anyhow::Result<SevenTv> {
        let query = match piece {
            Piece::Paint => "mutation($u:Id!,$i:Id){users{user(id:$u){activePaint(paintId:$i){id}}}}",
            Piece::Badge => "mutation($u:Id!,$i:Id){users{user(id:$u){activeBadge(badgeId:$i){id}}}}",
        };
        super::edit::ask(query, json!({ "u": self.user, "i": id })).await?;
        // Shown in chat right away.
        let mut cos = super::cosmetics().write();
        for p in &self.paints {
            cos.paints.entry(p.id.clone()).or_insert_with(|| p.clone());
        }
        for b in &self.badges {
            cos.badges.entry(b.id.clone()).or_insert_with(|| b.clone());
        }
        for who in &self.people {
            let worn = if piece == Piece::Paint { &mut cos.user_paint } else { &mut cos.user_badge };
            match &id {
                Some(id) => worn.insert(who.clone(), id.clone()),
                None => worn.remove(who),
            };
        }
        drop(cos);
        match piece {
            Piece::Paint => self.paint = id,
            Piece::Badge => self.badge = id,
        }
        crate::rt::request_redraw();
        Ok(self)
    }
}

/// A badge you own on BadgeHQ.
#[derive(Clone, Debug, PartialEq)]
pub struct Owned {
    pub id: String,
    pub title: String,
    pub image: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BadgeHq {
    pub selected: Option<String>,
    pub owned: Vec<Owned>,
}

const BADGEHQ: &str = "https://www.badgehq.xyz/api/v1/users/twitch";

fn read_badgehq(v: &Value) -> BadgeHq {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    BadgeHq {
        selected: v.pointer("/badge/selected").and_then(Value::as_str).map(str::to_string),
        owned: v.pointer("/badge/owned").and_then(Value::as_array).into_iter().flatten().map(|b| Owned { id: text(b, "id"), title: text(b, "title"), image: text(b, "image") }).filter(|b| !b.id.is_empty()).collect(),
    }
}

pub async fn badgehq() -> anyhow::Result<BadgeHq> {
    let account = crate::config::account(Platform::Twitch).ok_or_else(|| anyhow::anyhow!("Sign in to Twitch first"))?;
    Ok(read_badgehq(&crate::rt::get_json(&format!("{BADGEHQ}/{}", account.user_id)).await?))
}

/// Wear a BadgeHQ badge, or none. BadgeHQ gets your Twitch sign-in to check that it's you, so this is only for people who said that's fine.
pub async fn wear_badgehq(id: Option<String>) -> anyhow::Result<BadgeHq> {
    anyhow::ensure!(crate::config::config().read().settings.badgehq_allowed, "Allow it first");
    let account = crate::config::account(Platform::Twitch).ok_or_else(|| anyhow::anyhow!("Sign in to Twitch first"))?;
    let resp = crate::rt::http().put(format!("{BADGEHQ}/{}/badge", account.user_id)).bearer_auth(&account.access_token).json(&json!({ "badge": id })).send().await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!(match v.get("error").and_then(Value::as_str) {
            Some("missing_token" | "invalid_token") => "Sign in to Twitch again".to_string(),
            Some("badge_not_owned" | "supporter_only") => "You don't have that badge".to_string(),
            Some("rate_limited") => "Too many changes, try again in a minute".to_string(),
            _ => format!("BadgeHQ answered {status}"),
        });
    }
    if let Err(err) = super::badges::reload_own().await {
        log::warn!("badgehq: {err:#}");
    }
    Ok(read_badgehq(&v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_you_own() {
        let (own, owned) = read(&json!({
            "id": "me",
            "connections": [{"platform": "TWITCH", "platformId": "1"}, {"platform": "DISCORD", "platformId": "2"}],
            "inventory": {"paints": [{"to": {"paintId": "p1"}}], "badges": [{"to": {"badgeId": "b1"}}]},
            "style": {"activePaintId": "p1", "activeBadgeId": null}
        }));
        assert_eq!((own.user.as_str(), own.people.as_slice()), ("me", [(Platform::Twitch, "1".to_string())].as_slice()));
        assert_eq!((own.paint.as_deref(), own.badge, owned), (Some("p1"), None, vec!["p1".to_string(), "b1".to_string()]));

        let b = read_badgehq(&json!({"badge": {"selected": "cake", "owned": [{"id": "cake", "title": "Cake", "image": "https://x/1"}]}, "staff": null}));
        assert_eq!((b.selected.as_deref(), b.owned.len()), (Some("cake"), 1));
        assert_eq!(read_badgehq(&json!({"badge": null})), BadgeHq::default());
    }
}
