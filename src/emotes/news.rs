//! New 7TV paints, badges and global emotes, and new Twitch badges.
//!
//! 7TV's ids carry the time they were made. Twitch doesn't date its badges, so those are remembered and dated when one is first seen.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use parking_lot::RwLock;
use serde_json::{Value, json};

use crate::model::Paint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Paint,
    Badge,
    Emote,
    TwitchBadge,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Paint => "7TV paint",
            Kind::Badge => "7TV badge",
            Kind::Emote => "7TV emote",
            Kind::TwitchBadge => "Twitch badge",
        }
    }
}

#[derive(Clone)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    pub about: Option<String>,
    pub image: Option<String>,
    pub paint: Option<Arc<Paint>>,
    pub at: DateTime<Local>,
}

#[derive(Clone, Default)]
pub struct News {
    pub items: Vec<Item>,
    /// Sources that couldn't be read.
    pub failed: Vec<&'static str>,
}

/// How many of each 7TV kind are listed.
const EACH: usize = 25;

static LAST: RwLock<Option<(Instant, News)>> = RwLock::new(None);

pub fn last() -> Option<News> {
    LAST.read().as_ref().map(|(_, n)| n.clone())
}

/// Whether the list is old enough to read again by itself.
pub fn stale() -> bool {
    LAST.read().as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(600))
}

/// When a ULID was made: its first ten characters are milliseconds.
fn ulid_time(id: &str) -> Option<DateTime<Local>> {
    if id.len() != 26 {
        return None;
    }
    let ms = id.bytes().take(10).try_fold(0i64, |n, b| Some(n * 32 + b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".iter().position(|c| *c == b.to_ascii_uppercase())? as i64))?;
    Local.timestamp_millis_opt(ms).single()
}

async fn cosmetics(query: String) -> anyhow::Result<Value> {
    let v: Value = crate::rt::http().post("https://7tv.io/v3/gql").json(&json!({ "query": query })).send().await?.error_for_status()?.json().await?;
    v.pointer("/data/cosmetics").cloned().ok_or_else(|| anyhow::anyhow!("no cosmetics"))
}

fn newest(v: &Value, key: &str) -> Vec<String> {
    let mut ids: Vec<String> = v.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.get("id")?.as_str().map(str::to_string)).collect();
    ids.sort_by(|a, b| b.cmp(a));
    ids.truncate(EACH);
    ids
}

async fn seventv() -> anyhow::Result<Vec<Item>> {
    let all = cosmetics("{cosmetics(list:[]){paints{id} badges{id}}}".into()).await?;
    let ids: Vec<String> = newest(&all, "paints").into_iter().chain(newest(&all, "badges")).collect();
    let layer = "function angle shape image_url repeat stops{at color}";
    let v = cosmetics(format!(
        "{{cosmetics(list:{}){{paints{{id name color {layer} shadows{{x_offset y_offset radius color}} gradients{{{layer}}}}} badges{{id name tooltip host{{url files{{name format}}}}}}}}}}",
        serde_json::to_string(&ids)?
    ))
    .await?;
    let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let paints = list("paints").into_iter().filter_map(|p| {
        let paint = super::seventv::parse_paint(&p)?;
        Some(Item { kind: Kind::Paint, name: paint.name.to_string(), about: None, image: None, at: ulid_time(&paint.id)?, paint: Some(Arc::new(paint)) })
    });
    let badges = list("badges").into_iter().filter_map(|b| {
        let badge = super::seventv::parse_badge(&b)?;
        Some(Item { kind: Kind::Badge, name: badge.title.to_string(), about: None, image: Some(badge.preview_url.clone()), paint: None, at: ulid_time(&badge.id)? })
    });
    Ok(paints.chain(badges).collect())
}

async fn global_emotes() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::http().get("https://7tv.io/v3/emote-sets/global").send().await?.error_for_status()?.json().await?;
    let mut out: Vec<Item> = v
        .get("emotes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let at = Local.timestamp_millis_opt(e.get("timestamp")?.as_i64()?).single()?;
            let emote = super::seventv::parse_active_emote(e, crate::model::EmoteScope::Global)?;
            Some(Item { kind: Kind::Emote, name: emote.name.to_string(), about: Some("Works in every chat".into()), image: Some(emote.preview_url.clone()), paint: None, at })
        })
        .collect();
    out.sort_by(|a, b| b.at.cmp(&a.at));
    out.truncate(EACH);
    Ok(out)
}

/// Badge → when it was first seen, or None for those that were there from the start.
type Seen = HashMap<String, Option<DateTime<Local>>>;

/// Add badges that weren't seen before, dated now. On the first look none of them count as new.
fn remember(seen: &mut Seen, ids: impl Iterator<Item = String>, now: DateTime<Local>) {
    let first = seen.is_empty();
    for id in ids {
        seen.entry(id).or_insert((!first).then_some(now));
    }
}

async fn twitch_badges() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::http().get("https://api.ivr.fi/v2/twitch/badges/global").send().await?.error_for_status()?.json().await?;
    let sets = v.as_array().filter(|a| !a.is_empty()).ok_or_else(|| anyhow::anyhow!("no badges"))?;
    let id = |s: &Value| s.get("set_id").and_then(Value::as_str).map(str::to_string);
    let path = crate::config::config_dir().join("twitch-badges.json");
    let mut seen: Seen = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let known: HashSet<String> = seen.keys().cloned().collect();
    remember(&mut seen, sets.iter().filter_map(id), Local::now());
    if seen.len() != known.len() {
        std::fs::write(&path, serde_json::to_vec(&seen)?)?;
    }
    Ok(sets
        .iter()
        .filter_map(|s| {
            let at = (*seen.get(&id(s)?)?)?;
            let b = s.pointer("/versions/0")?;
            let text = |k: &str| b.get(k).and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
            Some(Item { kind: Kind::TwitchBadge, name: text("title")?, about: text("description"), image: text("image_url_4x"), paint: None, at })
        })
        .collect())
}

/// Read every source and keep the result, newest first.
pub async fn load() {
    let (a, b, c) = futures::join!(seventv(), global_emotes(), twitch_badges());
    let mut news = News::default();
    for (name, part) in [("7TV cosmetics", a), ("7TV emotes", b), ("Twitch badges", c)] {
        match part {
            Ok(items) => news.items.extend(items),
            Err(err) => {
                log::warn!("cosmetic news: {name}: {err:#}");
                news.failed.push(name);
            }
        }
    }
    news.items.sort_by(|a, b| b.at.cmp(&a.at));
    *LAST.write() = Some((Instant::now(), news));
}

#[cfg(test)]
mod tests {
    use super::{Seen, remember, ulid_time};
    use chrono::Local;

    #[test]
    fn ids_carry_their_date() {
        let day = |id| ulid_time(id).map(|d| d.with_timezone(&chrono::Utc).format("%Y-%m").to_string());
        assert_eq!(day("01MA2SSX62QB6C4Y6TD2TTKG7T").as_deref(), Some("2026-12"));
        assert_eq!(day("not an id"), None);
    }

    #[test]
    fn only_later_badges_are_new() {
        let mut seen = Seen::new();
        remember(&mut seen, ["a".to_string(), "b".to_string()].into_iter(), Local::now());
        assert!(seen.values().all(Option::is_none));
        remember(&mut seen, ["b".to_string(), "c".to_string()].into_iter(), Local::now());
        assert!(seen["b"].is_none() && seen["c"].is_some());
    }

    /// `cargo test -- --ignored news_live`
    #[tokio::test]
    #[ignore]
    async fn news_live() {
        for i in super::seventv().await.unwrap().iter().chain(super::global_emotes().await.unwrap().iter()).take(60) {
            println!("{} {:?} {} paint={} image={}", i.at.format("%F"), i.kind, i.name, i.paint.is_some(), i.image.is_some());
        }
    }
}
