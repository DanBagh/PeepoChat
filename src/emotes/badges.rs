//! FrankerFaceZ and BetterTTV user badges (developers, supporters, bots...), shown on Twitch chatters like Chatterino does.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;
use serde_json::Value;

use crate::model::{Badge, EmoteProvider};

#[derive(Default)]
struct Store {
    /// Twitch user id -> badges.
    users: HashMap<String, Vec<Arc<Badge>>>,
    /// FFZ badge id -> background colour (RGBA); FFZ badges are drawn on it.
    backgrounds: HashMap<String, u32>,
}

fn store() -> &'static RwLock<Store> {
    static S: OnceLock<RwLock<Store>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// FFZ and BTTV badges for a Twitch user id.
pub fn for_user(user_id: &str) -> Vec<Arc<Badge>> {
    store().read().users.get(user_id).cloned().unwrap_or_default()
}

/// Background colour to draw behind a badge, if it needs one.
pub fn background(badge: &Badge) -> Option<u32> {
    if badge.provider != EmoteProvider::Ffz {
        return None;
    }
    store().read().backgrounds.get(&badge.id).copied()
}

pub async fn load() -> anyhow::Result<()> {
    let (ffz, bttv) = futures::join!(
        crate::rt::get_json::<Value>("https://api.frankerfacez.com/v1/badges/ids"),
        crate::rt::get_json::<Value>("https://api.betterttv.net/3/cached/badges/twitch"),
    );
    let mut s = Store::default();
    match ffz {
        Ok(v) => parse_ffz(&v, &mut s),
        Err(err) => log::warn!("ffz badges: {err:#}"),
    }
    match bttv {
        Ok(v) => parse_bttv(&v, &mut s),
        Err(err) => log::warn!("bttv badges: {err:#}"),
    }
    log::info!("third-party badges for {} users", s.users.len());
    *store().write() = s;
    Ok(())
}

fn parse_ffz(v: &Value, s: &mut Store) {
    let mut by_id: HashMap<String, Arc<Badge>> = HashMap::new();
    for b in v.get("badges").and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = b.get("id").map(|i| i.to_string().trim_matches('"').to_string()) else { continue };
        let url = |k: &str| b.get("urls").and_then(|u| u.get(k)).and_then(Value::as_str).map(str::to_string);
        let Some(small) = url("2").or_else(|| url("1")) else { continue };
        let title = b.get("title").and_then(Value::as_str).unwrap_or("FrankerFaceZ").to_string();
        if let Some(bg) = b.get("color").and_then(Value::as_str).and_then(crate::ui::theme::hex::parse) {
            s.backgrounds.insert(id.clone(), bg);
        }
        by_id.insert(
            id.clone(),
            Arc::new(Badge { id, title: format!("{title} (FrankerFaceZ)").into(), preview_url: url("4").unwrap_or_else(|| small.clone()), url: small, provider: EmoteProvider::Ffz }),
        );
    }
    for (badge_id, users) in v.get("users").and_then(Value::as_object).into_iter().flatten() {
        let Some(badge) = by_id.get(badge_id) else { continue };
        for u in users.as_array().into_iter().flatten() {
            let uid = u.to_string().trim_matches('"').to_string();
            s.users.entry(uid).or_default().push(badge.clone());
        }
    }
}

fn parse_bttv(v: &Value, s: &mut Store) {
    for u in v.as_array().into_iter().flatten() {
        let (Some(uid), Some(b)) = (u.get("providerId").and_then(Value::as_str), u.get("badge")) else { continue };
        let Some(svg) = b.get("svg").and_then(Value::as_str) else { continue };
        let title = b.get("description").and_then(Value::as_str).unwrap_or("BetterTTV");
        let badge = Badge { id: format!("bttv-{}", b.get("type").map(|t| t.to_string()).unwrap_or_default()), title: title.to_string().into(), url: svg.to_string(), preview_url: svg.to_string(), provider: EmoteProvider::Bttv };
        s.users.entry(uid.to_string()).or_default().push(Arc::new(badge));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_apis() {
        let ffz: Value = serde_json::from_str(r##"{"badges":[{"id":2,"title":"Bot","color":"#595959","urls":{"1":"https://x/1","2":"https://x/2","4":"https://x/4"}}],"users":{"2":[47852576]}}"##).unwrap();
        let bttv: Value = serde_json::from_str(r#"[{"providerId":"11785491","badge":{"type":1,"description":"NightDev Developer","svg":"https://cdn.betterttv.net/badges/developer.svg"}}]"#).unwrap();
        let mut s = Store::default();
        parse_ffz(&ffz, &mut s);
        parse_bttv(&bttv, &mut s);
        let b = &s.users["47852576"][0];
        assert_eq!(b.url, "https://x/2");
        assert_eq!(s.backgrounds["2"], 0x595959FF);
        assert_eq!(s.users["11785491"][0].title.as_ref(), "NightDev Developer");
    }
}
