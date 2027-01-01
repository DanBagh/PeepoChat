//! New paints, badges and global emotes from 7TV, Twitch, BadgeHQ, BetterTTV and FrankerFaceZ.
//!
//! 7TV's ids carry the time they were made, and StreamDatabase knows when Twitch added something. The others don't say, so theirs are remembered and dated when first seen.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use parking_lot::RwLock;
use serde_json::{Value, json};

use crate::model::Paint;
use crate::rt::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Paint,
    Badge,
    Emote,
    TwitchBadge,
    TwitchEmote,
    BadgeHq,
    Bttv,
    Ffz,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Paint => "7TV paint",
            Kind::Badge => "7TV badge",
            Kind::Emote => "7TV emote",
            Kind::TwitchBadge => "Twitch badge",
            Kind::TwitchEmote => "Twitch emote",
            Kind::BadgeHq => "BadgeHQ badge",
            Kind::Bttv => "BTTV emote",
            Kind::Ffz => "FFZ emote",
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
    /// The page about it.
    pub link: Option<String>,
    pub at: DateTime<Local>,
}

#[derive(Clone, Default)]
pub struct News {
    pub items: Vec<Item>,
    /// Sources that couldn't be read.
    pub failed: Vec<&'static str>,
}

/// How many of each kind are listed.
const EACH: usize = 25;

/// 7TV has no page for a single paint or badge; this is where they come from.
const SEVENTV_STORE: &str = "https://7tv.app/store";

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

pub(super) async fn cosmetics(query: String) -> anyhow::Result<Value> {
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
    let (paints, badges) = super::looks::by_id(ids).await?;
    let paints = paints.into_iter().filter_map(|paint| {
        Some(Item { kind: Kind::Paint, name: paint.name.to_string(), about: None, image: None, link: Some(SEVENTV_STORE.into()), at: ulid_time(&paint.id)?, paint: Some(Arc::new(paint)) })
    });
    let badges = badges.into_iter().filter_map(|badge| {
        Some(Item { kind: Kind::Badge, name: badge.title.to_string(), about: None, image: Some(badge.url.clone()), paint: None, link: Some(SEVENTV_STORE.into()), at: ulid_time(&badge.id)? })
    });
    Ok(paints.chain(badges).collect())
}

async fn global_emotes() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::http().get("https://7tv.io/v3/emote-sets/global").send().await?.error_for_status()?.json().await?;
    let out: Vec<Item> = v
        .get("emotes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let at = Local.timestamp_millis_opt(e.get("timestamp")?.as_i64()?).single()?;
            let emote = super::seventv::parse_active_emote(e, crate::model::EmoteScope::Global)?;
            Some(Item { kind: Kind::Emote, name: emote.name.to_string(), about: Some("Works in every chat".into()), image: Some(emote.url.clone()), paint: None, link: Some(format!("https://7tv.app/emotes/{}", emote.id)), at })
        })
        .collect();
    Ok(latest(out))
}

/// `source:id` → when it was first seen, or None for those that were there from the start.
type Seen = HashMap<String, Option<DateTime<Local>>>;

/// Add what wasn't seen before, dated now. On the first look none of them count as new.
fn remember<'a>(seen: &mut Seen, source: &str, ids: impl Iterator<Item = &'a str>, now: DateTime<Local>) {
    let prefix = format!("{source}:");
    let first = !seen.keys().any(|k| k.starts_with(&prefix));
    for id in ids {
        seen.entry(format!("{prefix}{id}")).or_insert((!first).then_some(now));
    }
}

/// Date what the site doesn't date itself, by when it was first seen here.
fn first_seen(source: &str, items: Vec<(String, Item)>) -> Vec<Item> {
    static FILE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = FILE.lock();
    let path = crate::config::config_dir().join("cosmetics-seen.json");
    let mut seen: Seen = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let before = seen.len();
    remember(&mut seen, source, items.iter().map(|(id, _)| id.as_str()), Local::now());
    if seen.len() != before {
        if let Err(err) = serde_json::to_vec(&seen).map_err(std::io::Error::from).and_then(|d| std::fs::write(&path, d)) {
            log::warn!("cosmetic news: {err}");
        }
    }
    items.into_iter().filter_map(|(id, item)| Some(Item { at: (*seen.get(&format!("{source}:{id}"))?)?, ..item })).collect()
}

fn text(v: &Value, path: &str) -> Option<String> {
    v.pointer(path).and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string)
}

const STREAM_DATABASE: &str = "https://api.streamdatabase.com/twitch";

/// When something on StreamDatabase was last added, if it's still there.
fn added(v: &Value) -> Option<DateTime<Local>> {
    if v.get("removed").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let history = v.get("history")?.as_array()?;
    let times = history.iter().filter(|h| text(h, "/type").as_deref() == Some("added")).filter_map(|h| DateTime::parse_from_rfc3339(h.get("timestamp")?.as_str()?).ok());
    Some(times.max()?.with_timezone(&Local))
}

fn latest(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by(|a, b| b.at.cmp(&a.at));
    items.truncate(EACH);
    items
}

fn parse_twitch_badges(v: &Value, about: &HashMap<String, String>) -> Vec<Item> {
    let list = v.get("data").and_then(Value::as_array).into_iter().flatten();
    latest(
        list.filter_map(|b| {
            let (set, version) = (text(b, "/current/set_id")?, text(b, "/current/version/id")?);
            Some(Item {
                kind: Kind::TwitchBadge,
                name: text(b, "/current/version/title")?,
                about: about.get(&format!("{set}/{version}")).cloned(),
                image: text(b, "/current/version/image_url_4x"),
                paint: None,
                link: Some(format!("https://www.streamdatabase.com/twitch/global-badges/{set}/{version}")),
                at: added(b)?,
            })
        })
        .collect(),
    )
}

async fn twitch_badges() -> anyhow::Result<Vec<Item>> {
    let url = format!("{STREAM_DATABASE}/global-badges");
    let (list, details) = futures::join!(
        crate::rt::get_json::<Value>(&url),
        // How each one is earned; nice to have.
        crate::rt::get_json::<Value>("https://api.ivr.fi/v2/twitch/badges/global"),
    );
    let mut about = HashMap::new();
    for set in details.unwrap_or_default().as_array().into_iter().flatten() {
        for v in set.get("versions").and_then(Value::as_array).into_iter().flatten() {
            if let (Some(s), Some(id), Some(d)) = (text(set, "/set_id"), text(v, "/id"), text(v, "/description")) {
                about.insert(format!("{s}/{id}"), d);
            }
        }
    }
    Ok(parse_twitch_badges(&list?, &about))
}

async fn twitch_emotes() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::get_json(&format!("{STREAM_DATABASE}/global-emotes")).await?;
    let list = v.get("data").and_then(Value::as_array).into_iter().flatten();
    Ok(latest(
        list.filter_map(|e| {
            let id = text(e, "/current/id")?;
            Some(Item {
                kind: Kind::TwitchEmote,
                name: text(e, "/current/name")?,
                about: None,
                image: Some(super::twitch::native_emote(&id, "").url.clone()),
                paint: None,
                link: Some(format!("https://www.streamdatabase.com/twitch/global-emotes/{id}")),
                at: added(e)?,
            })
        })
        .collect(),
    ))
}

async fn badgehq() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::get_json("https://www.badgehq.xyz/api/v1/badges").await?;
    let sections: Vec<&Value> = v.get("available").and_then(Value::as_array).into_iter().flatten().collect();
    let items = v.get("badges").and_then(Value::as_array).into_iter().flatten().filter_map(|b| {
        let id = text(b, "/id")?;
        // Only the ones people can get.
        let section = sections.iter().find(|s| s.get("badges").and_then(Value::as_array).is_some_and(|l| l.iter().any(|x| x.as_str() == Some(&id))))?;
        let image = text(b, "/images/2x");
        let item = Item { kind: Kind::BadgeHq, name: text(b, "/tooltip")?, about: text(section, "/section"), image, paint: None, link: Some("https://www.badgehq.xyz".into()), at: Local::now() };
        Some((id, item))
    });
    Ok(first_seen("badgehq", items.collect()))
}

async fn bttv() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::get_json("https://api.betterttv.net/3/cached/emotes/global").await?;
    let items = v.as_array().into_iter().flatten().filter_map(|e| {
        let id = text(e, "/id")?;
        let image = Some(format!("https://cdn.betterttv.net/emote/{id}/2x.webp"));
        let item = Item { kind: Kind::Bttv, name: text(e, "/code")?, about: None, image, paint: None, link: Some(format!("https://betterttv.com/emotes/{id}")), at: Local::now() };
        Some((id, item))
    });
    Ok(first_seen("bttv", items.collect()))
}

async fn ffz() -> anyhow::Result<Vec<Item>> {
    let v: Value = crate::rt::get_json("https://api.frankerfacez.com/v1/set/global").await?;
    let defaults: Vec<String> = v.get("default_sets").and_then(Value::as_array).into_iter().flatten().map(Value::to_string).collect();
    let sets = defaults.iter().filter_map(|id| v.pointer(&format!("/sets/{id}/emoticons"))?.as_array());
    let items = sets.flatten().filter_map(|e| {
        let (id, name) = (e.get("id")?.to_string(), text(e, "/name")?);
        let image = text(e, "/urls/2").or_else(|| text(e, "/urls/1"));
        let link = Some(format!("https://www.frankerfacez.com/emoticon/{id}-{name}"));
        Some((id, Item { kind: Kind::Ffz, name, about: None, image, paint: None, link, at: Local::now() }))
    });
    Ok(first_seen("ffz", items.collect()))
}

/// Read every source and keep the result, newest first.
pub async fn load() {
    let (a, b, c, d, e, f, g) = futures::join!(seventv(), global_emotes(), twitch_badges(), twitch_emotes(), badgehq(), bttv(), ffz());
    let mut news = News::default();
    for (name, part) in [("7TV cosmetics", a), ("7TV emotes", b), ("Twitch badges", c), ("Twitch emotes", d), ("BadgeHQ", e), ("BetterTTV", f), ("FrankerFaceZ", g)] {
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
        remember(&mut seen, "x", ["a", "b"].into_iter(), Local::now());
        assert!(seen.values().all(Option::is_none));
        remember(&mut seen, "x", ["b", "c"].into_iter(), Local::now());
        assert!(seen["x:b"].is_none() && seen["x:c"].is_some());
        // A source read for the first time isn't all new either.
        remember(&mut seen, "y", ["a"].into_iter(), Local::now());
        assert!(seen["y:a"].is_none());
    }

    #[test]
    fn reads_twitch_badges() {
        let v = serde_json::json!({"data": [
            {"current": {"set_id": "cube", "version": {"id": "1", "title": "The CUBE", "image_url_4x": "https://x/3"}}, "history": [{"type": "added", "timestamp": "2026-12-07T18:00:47.219Z"}], "removed": false},
            {"current": {"set_id": "gone", "version": {"id": "1", "title": "Gone"}}, "history": [{"type": "added", "timestamp": "2026-12-08T18:00:47.219Z"}], "removed": true},
            {"current": {"set_id": "old", "version": {"id": "1", "title": "Old"}}, "history": [{"type": "added", "timestamp": null}]},
        ]});
        let items = super::parse_twitch_badges(&v, &[("cube/1".to_string(), "Watch".to_string())].into());
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].about.as_deref(), Some("Watch"));
        assert_eq!(items[0].link.as_deref(), Some("https://www.streamdatabase.com/twitch/global-badges/cube/1"));
    }

    /// `cargo test -- --ignored news_live`
    #[tokio::test]
    #[ignore]
    async fn news_live() {
        super::load().await;
        let news = super::last().unwrap();
        for i in &news.items {
            println!("{} {:?} {} paint={} image={:?} {:?}", i.at.format("%F"), i.kind, i.name, i.paint.is_some(), i.image, i.link);
        }
        assert!(news.failed.is_empty(), "{:?}", news.failed);
    }
}
