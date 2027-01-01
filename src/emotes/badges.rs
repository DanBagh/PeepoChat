//! Badges people get from chat apps and extensions (FrankerFaceZ, BetterTTV, Chatterino, Homies and many more), shown on Twitch chatters. BadgeHQ collects them; without it, FFZ's and BTTV's own lists still work.

use crate::cache::{self, From};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use serde_json::Value;

use crate::model::{Author, Badge, EmoteProvider, Platform};

const API: &str = "https://www.badgehq.xyz/api/v1";
const REFRESH: Duration = Duration::from_secs(300);

/// A group of badges that can be turned off.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: &'static str,
    pub name: &'static str,
}

/// The lists, each loaded and replaced on its own. The name is the one in BadgeHQ's list of versions.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Feed {
    BadgeHq,
    Homies,
    HomiesSupport,
    Moltorino,
    Third,
    /// Straight from FrankerFaceZ and BetterTTV, while BadgeHQ can't be reached.
    Direct,
}

impl Feed {
    const HOSTED: [(Feed, &'static str, &'static str); 5] = [
        (Feed::Third, "third", "third-party-badges?v=2"),
        (Feed::BadgeHq, "badgehq", "badges"),
        (Feed::HomiesSupport, "homiesSupport", "source-badges/homies-support"),
        (Feed::Moltorino, "moltorino", "source-badges/moltorino"),
        (Feed::Homies, "homies", "source-badges/homies"),
    ];
}

/// One list, by Twitch user id (or `@login` where a source only knows that).
#[derive(Default)]
struct List {
    users: HashMap<String, Vec<Arc<Badge>>>,
    /// Picture -> the colour it's drawn on (RGBA).
    backgrounds: HashMap<String, u32>,
}

impl List {
    fn add(&mut self, user: &str, badge: &Arc<Badge>) {
        self.users.entry(user.to_string()).or_default().push(badge.clone());
    }
}

#[derive(Default)]
struct Store {
    lists: HashMap<Feed, List>,
    /// In the order badges are shown.
    sources: Vec<Source>,
    /// What people chose on BadgeHQ: the order of their badges, and the sources they hide.
    orders: HashMap<String, Vec<&'static str>>,
    hidden: HashMap<String, Vec<&'static str>>,
}

fn store() -> &'static RwLock<Store> {
    static S: OnceLock<RwLock<Store>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Names from the lists, kept for good: there are only a few dozen.
fn intern(s: &str) -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock();
    if let Some(n) = names.iter().find(|n| **n == s) {
        return n;
    }
    let n: &'static str = Box::leak(s.to_string().into_boxed_str());
    names.push(n);
    n
}

/// The sources that can be turned off, in the order they're shown.
pub fn sources() -> Vec<Source> {
    let s = store().read();
    let mut all = vec![Source { id: "7tv", name: "7TV" }];
    if s.sources.is_empty() {
        all.extend([Source { id: "ffz", name: "FrankerFaceZ" }, Source { id: "bttv", name: "BetterTTV" }]);
    } else {
        all.push(Source { id: "badgehq", name: "BadgeHQ" });
        all.extend(s.sources.iter().cloned());
    }
    all
}

/// The source a badge belongs to.
fn source_of(b: &Badge) -> &'static str {
    match b.provider {
        EmoteProvider::SevenTv => "7tv",
        EmoteProvider::Ffz => "ffz",
        EmoteProvider::Bttv => "bttv",
        EmoteProvider::Other(name) => {
            if name == "BadgeHQ" {
                return "badgehq";
            }
            // Hidden on its own on BadgeHQ, but one source here.
            if b.id.starts_with("homies-sup/") {
                return "homies-sup";
            }
            store().read().sources.iter().find(|s| s.name == name).map(|s| s.id).unwrap_or(name)
        }
        EmoteProvider::Twitch | EmoteProvider::Kick | EmoteProvider::YouTube | EmoteProvider::TikTok => "twitch",
    }
}

/// The badges to show for a chatter: the platform's, then the ones from elsewhere, as far as they're wanted.
pub fn of(author: &Author) -> Vec<Arc<Badge>> {
    let mut all = author.badges.clone();
    // Looked up when drawn, because they often come in after the message.
    if let Some(b) = crate::emotes::seventv_badge_for(author.platform, &author.id) {
        all.push(b);
    }
    let (off, every) = {
        let cfg = crate::config::config().read();
        (cfg.settings.badges_off.clone(), cfg.settings.third_party_badges)
    };
    if !every {
        all.truncate(author.badges.len());
        return all;
    }
    let s = if author.platform == Platform::Twitch { Some(store().read()) } else { None };
    if let Some(s) = &s {
        let login = format!("@{}", author.login);
        // The direct list only stands in for the collected one.
        let third = if s.lists.contains_key(&Feed::Third) { Feed::Third } else { Feed::Direct };
        for feed in [Feed::BadgeHq, third, Feed::HomiesSupport, Feed::Homies, Feed::Moltorino] {
            let Some(list) = s.lists.get(&feed) else { continue };
            all.extend([author.id.as_str(), login.as_str()].iter().filter_map(|k| list.users.get(*k)).flatten().cloned());
        }
    }
    let (order, hidden) = match &s {
        Some(s) => (s.orders.get(&author.id).cloned(), s.hidden.get(&author.id).cloned().unwrap_or_default()),
        None => (None, Vec::new()),
    };
    drop(s);
    if all.len() == author.badges.len() {
        return all;
    }
    let mut with: Vec<(&'static str, Arc<Badge>)> = all.into_iter().map(|b| (source_of(&b), b)).collect();
    with.retain(|(src, _)| {
        let main = if *src == "homies-sup" { "homies" } else { src };
        main == "twitch" || !(off.iter().any(|o| o == main) || hidden.contains(src) || hidden.contains(&main) || (*src == "homies" && hidden.contains(&"homies-custom")))
    });
    if let Some(order) = order {
        let place = |src: &str| order.iter().position(|o| *o == src).unwrap_or(usize::MAX);
        with.sort_by_key(|(src, _)| place(src));
    }
    with.into_iter().map(|(_, b)| b).collect()
}

/// Background colour to draw behind a badge, if it needs one.
pub fn background(badge: &Badge) -> Option<u32> {
    if badge.provider != EmoteProvider::Ffz {
        return None;
    }
    store().read().lists.values().find_map(|l| l.backgrounds.get(&badge.url).copied())
}

pub async fn load() -> anyhow::Result<()> {
    let saved = crate::rt::spawn(async { load_saved() }).await.unwrap_or_default();
    let seen = refresh(saved).await;
    if !store().read().lists.contains_key(&Feed::Third) {
        load_direct().await;
    }
    crate::rt::spawn(async move {
        let mut seen = seen;
        loop {
            tokio::time::sleep(REFRESH).await;
            if crate::config::config().read().settings.third_party_badges {
                seen = refresh(seen).await;
            }
        }
    });
    Ok(())
}

/// What the versions of the kept lists are kept under.
const VERSIONS: &str = "badgehq versions";

/// Use the lists kept from last time, and say which versions they are.
fn load_saved() -> HashMap<&'static str, String> {
    let versions: HashMap<String, String> = crate::cache::read(VERSIONS).and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
    let mut seen = HashMap::new();
    for (feed, name, path) in Feed::HOSTED {
        let Some(version) = versions.get(name) else { continue };
        let Some(v) = crate::cache::read(&format!("{API}/{path}")).and_then(|d| serde_json::from_slice::<Value>(&d).ok()) else { continue };
        store().write().take(feed, &v);
        seen.insert(name, version.clone());
    }
    crate::rt::request_redraw();
    seen
}

/// Fetch the lists that changed since `seen`, and return the versions we have now.
async fn refresh(mut seen: HashMap<&'static str, String>) -> HashMap<&'static str, String> {
    let versions = match crate::rt::get_json::<Value>(&format!("{API}/feeds-version")).await {
        Ok(v) => v,
        Err(err) => {
            log::warn!("badgehq: {err:#}");
            return seen;
        }
    };
    let changed = Feed::HOSTED.iter().filter_map(|(feed, name, path)| {
        let version = versions.get(*name).and_then(Value::as_str)?.to_string();
        (seen.get(name) != Some(&version)).then_some((*feed, *name, *path, version))
    });
    let loads = changed.map(|(feed, name, path, version)| async move {
        match cache::json(&format!("{API}/{path}"), From::Network).await {
            Ok(None) => None,
            Ok(Some(v)) => {
                store().write().take(feed, &v);
                Some((name, version))
            }
            Err(err) => {
                log::warn!("badgehq {name}: {err:#}");
                None
            }
        }
    });
    let loaded: Vec<_> = futures::future::join_all(loads).await.into_iter().flatten().collect();
    let changed = !loaded.is_empty();
    seen.extend(loaded);
    if changed {
        crate::cache::write(VERSIONS, &serde_json::to_vec(&seen).unwrap_or_default());
        crate::rt::request_redraw();
    }
    seen
}

/// Load BadgeHQ's own list again right away, after changing a badge.
pub async fn reload_own() -> anyhow::Result<()> {
    let v = crate::rt::get_json::<Value>(&format!("{API}/badges")).await?;
    store().write().take(Feed::BadgeHq, &v);
    crate::rt::request_redraw();
    Ok(())
}

async fn load_direct() {
    let (ffz, bttv) = futures::join!(
        crate::rt::get_json::<Value>("https://api.frankerfacez.com/v1/badges/ids"),
        crate::rt::get_json::<Value>("https://api.betterttv.net/3/cached/badges/twitch"),
    );
    let mut list = List::default();
    match ffz {
        Ok(v) => parse_ffz(&v, &mut list),
        Err(err) => log::warn!("ffz badges: {err:#}"),
    }
    match bttv {
        Ok(v) => parse_bttv(&v, &mut list),
        Err(err) => log::warn!("bttv badges: {err:#}"),
    }
    store().write().lists.insert(Feed::Direct, list);
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn items<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn entries<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    v.get(key).and_then(Value::as_object).into_iter().flatten()
}

/// A badge from its pictures, smallest first.
fn badge(id: String, title: &str, urls: [&str; 3], provider: EmoteProvider) -> Option<Arc<Badge>> {
    let first = |order: [usize; 3]| order.into_iter().map(|i| urls[i]).find(|u| u.starts_with("https://")).map(str::to_string);
    let (url, preview_url) = (first([1, 2, 0])?, first([2, 1, 0])?);
    Some(Arc::new(Badge { id, title: title.trim().to_string().into(), url, preview_url, provider }))
}

impl Store {
    fn take(&mut self, feed: Feed, v: &Value) {
        let mut list = List::default();
        match feed {
            Feed::BadgeHq => {
                let own = own_badges(v, EmoteProvider::Other("BadgeHQ"));
                for (user, u) in entries(v, "users") {
                    for id in items(u, "badges").filter_map(Value::as_str) {
                        if let Some((_, b)) = own.iter().find(|(i, _)| i == id) {
                            list.add(user, b);
                        }
                    }
                }
                let lists = |key: &str| -> HashMap<String, Vec<&'static str>> {
                    entries(v, key)
                        .map(|(user, ids)| {
                            let ids = ids.as_array().into_iter().flatten().filter_map(Value::as_str);
                            (user.clone(), ids.map(intern).collect())
                        })
                        .collect()
                };
                self.orders = lists("orders");
                self.hidden = lists("hidden");
            }
            Feed::Third => {
                let mut sources: Vec<(i64, Source)> = items(v, "sources")
                    .filter(|s| s.get("enabled").and_then(Value::as_bool) != Some(false))
                    .map(|s| (s.get("order").and_then(Value::as_i64).unwrap_or(99), Source { id: intern(text(s, "id")), name: intern(text(s, "name")) }))
                    .filter(|(_, s)| !s.id.is_empty() && !s.name.is_empty())
                    .collect();
                sources.sort_by_key(|(order, _)| *order);
                self.sources = sources.into_iter().map(|(_, s)| s).collect();
                // The order of the sources is the order of the badges.
                for source in &self.sources {
                    let provider = match source.id {
                        "ffz" => EmoteProvider::Ffz,
                        "bttv" => EmoteProvider::Bttv,
                        _ => EmoteProvider::Other(source.name),
                    };
                    for b in items(v, "badges").filter(|b| text(b, "s") == source.id) {
                        let title = text(b, "t");
                        let Some(badge) = badge(format!("{}/{title}", source.id), title, [text(b, "i1"), text(b, "i2"), text(b, "i3")], provider) else { continue };
                        if let Some(color) = b.get("c").and_then(Value::as_str).and_then(crate::ui::theme::hex::parse) {
                            list.backgrounds.insert(badge.url.clone(), color);
                        }
                        for user in items(b, "users").filter_map(Value::as_str) {
                            list.add(user, &badge);
                        }
                        for login in items(b, "logins").filter_map(Value::as_str) {
                            list.add(&format!("@{}", login.to_lowercase()), &badge);
                        }
                    }
                }
            }
            Feed::Homies | Feed::HomiesSupport => {
                for b in items(v, "badges") {
                    let id = if feed == Feed::Homies { format!("homies/{}", text(b, "badgeId")) } else { format!("homies-sup/{}", text(b, "id")) };
                    let Some(badge) = badge(id, text(b, "tooltip"), [text(b, "image1"), text(b, "image2"), text(b, "image3")], EmoteProvider::Other("Chatterino Homies")) else { continue };
                    for user in items(b, "users").chain(b.get("userId")).filter_map(Value::as_str) {
                        list.add(user, &badge);
                    }
                }
            }
            Feed::Moltorino => {
                let badges = own_badges(v, EmoteProvider::Other("Moltorino"));
                for (user, u) in entries(v, "users") {
                    // `m` is Moltorino's own name for its badges.
                    if items(u, "hidden").any(|h| h == "m") {
                        continue;
                    }
                    // People with several choose one; else it's the first.
                    let Some(id) = u.get("activeBadge").and_then(Value::as_str).or_else(|| items(u, "badges").find_map(Value::as_str)) else { continue };
                    if let Some((_, b)) = badges.iter().find(|(i, _)| i == id) {
                        list.add(user, b);
                    }
                }
            }
            Feed::Direct => return,
        }
        log::info!("badges: {feed:?} for {} people", list.users.len());
        self.lists.insert(feed, list);
    }
}

/// The badges in a list shaped like BadgeHQ's own.
fn own_badges(v: &Value, provider: EmoteProvider) -> Vec<(String, Arc<Badge>)> {
    let one = |b: &Value| {
        let images = b.get("images")?;
        let id = text(b, "id").to_string();
        let badge = badge(format!("{}/{id}", provider.label()), text(b, "tooltip"), [text(images, "1x"), text(images, "2x"), text(images, "3x")], provider)?;
        Some((id, badge))
    };
    items(v, "badges").filter_map(one).collect()
}

fn parse_ffz(v: &Value, s: &mut List) {
    let mut by_id: HashMap<String, Arc<Badge>> = HashMap::new();
    for b in items(v, "badges") {
        let Some(id) = b.get("id").map(|i| i.to_string().trim_matches('"').to_string()) else { continue };
        let Some(urls) = b.get("urls") else { continue };
        let title = b.get("title").and_then(Value::as_str).unwrap_or("FrankerFaceZ");
        let Some(badge) = badge(format!("ffz/{id}"), title, [text(urls, "1"), text(urls, "2"), text(urls, "4")], EmoteProvider::Ffz) else { continue };
        if let Some(bg) = b.get("color").and_then(Value::as_str).and_then(crate::ui::theme::hex::parse) {
            s.backgrounds.insert(badge.url.clone(), bg);
        }
        by_id.insert(id, badge);
    }
    for (badge_id, users) in entries(v, "users") {
        let Some(badge) = by_id.get(badge_id) else { continue };
        for u in users.as_array().into_iter().flatten() {
            s.add(u.to_string().trim_matches('"'), badge);
        }
    }
}

fn parse_bttv(v: &Value, s: &mut List) {
    for u in v.as_array().into_iter().flatten() {
        let (Some(uid), Some(b)) = (u.get("providerId").and_then(Value::as_str), u.get("badge")) else { continue };
        let svg = text(b, "svg");
        let title = b.get("description").and_then(Value::as_str).unwrap_or("BetterTTV");
        if let Some(badge) = badge(format!("bttv/{title}"), title, [svg; 3], EmoteProvider::Bttv) {
            s.add(uid, &badge);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_both_apis() {
        let ffz: Value = serde_json::from_str(r##"{"badges":[{"id":2,"title":"Bot","color":"#595959","urls":{"1":"https://x/1","2":"https://x/2","4":"https://x/4"}}],"users":{"2":[47852576]}}"##).unwrap();
        let bttv: Value = serde_json::from_str(r#"[{"providerId":"11785491","badge":{"type":1,"description":"NightDev Developer","svg":"https://cdn.betterttv.net/badges/developer.svg"}}]"#).unwrap();
        let mut s = List::default();
        parse_ffz(&ffz, &mut s);
        parse_bttv(&bttv, &mut s);
        let b = &s.users["47852576"][0];
        assert_eq!(b.url, "https://x/2");
        assert_eq!(s.backgrounds["https://x/2"], 0x595959FF);
        assert_eq!(s.users["11785491"][0].title.as_ref(), "NightDev Developer");
    }

    #[test]
    fn reads_the_collected_lists() {
        let mut s = Store::default();
        s.take(
            Feed::Third,
            &json!({
                "sources": [{"id": "chatty", "name": "Chatty", "order": 2, "enabled": true}, {"id": "ffz", "name": "FrankerFaceZ", "order": 0, "enabled": true}, {"id": "gone", "name": "Gone", "order": 1, "enabled": false}],
                "badges": [
                    {"s": "chatty", "t": "Chatty Developer", "i1": "https://x/a1", "i2": "https://x/a2", "i3": "https://x/a3", "users": ["5"], "logins": ["Tduva"]},
                    {"s": "ffz", "t": "FFZ Supporter", "i1": "https://x/f1", "i2": "https://x/f2", "i3": "https://x/f4", "c": "#755000", "users": ["5"]},
                    {"s": "gone", "t": "Gone", "i1": "https://x/g1", "i2": "", "i3": "", "users": ["5"]}
                ]
            }),
        );
        assert_eq!(s.sources.iter().map(|s| s.id).collect::<Vec<_>>(), ["ffz", "chatty"]);
        let third = &s.lists[&Feed::Third];
        assert_eq!(third.users["5"].iter().map(|b| b.title.as_ref()).collect::<Vec<_>>(), ["FFZ Supporter", "Chatty Developer"]);
        assert_eq!(third.users["@tduva"].len(), 1);
        assert_eq!(third.backgrounds["https://x/f2"], 0x755000FF);

        s.take(
            Feed::BadgeHq,
            &json!({"badges": [{"id": "cake", "tooltip": "Cake", "images": {"1x": "https://x/c1", "2x": "https://x/c2", "3x": "https://x/c3"}}], "users": {"5": {"badges": ["cake", "unknown"]}}, "orders": {"5": ["ffz", "twitch"]}, "hidden": {"5": ["homies", "homies-sup"]}}),
        );
        assert_eq!(s.lists[&Feed::BadgeHq].users["5"].len(), 1);
        assert_eq!((s.orders["5"].as_slice(), s.hidden["5"].as_slice()), (["ffz", "twitch"].as_slice(), ["homies", "homies-sup"].as_slice()));

        let images = json!({"1x": "https://x/1", "2x": "https://x/2", "3x": "https://x/3"});
        s.take(
            Feed::Moltorino,
            &json!({"badges": [{"id": "a", "tooltip": "A", "images": images}, {"id": "b", "tooltip": "B", "images": images}], "users": {"1": {"badges": ["a", "b"], "activeBadge": "b"}, "2": {"badges": ["a"]}, "3": {"badges": ["a"], "hidden": ["m"]}, "4": {"order": ["m"]}}}),
        );
        let m = &s.lists[&Feed::Moltorino].users;
        assert_eq!((m.len(), m["1"][0].title.as_ref(), m["2"][0].title.as_ref()), (2, "B", "A"));
    }

    /// Reads the real lists: cargo test badge_lists -- --ignored --nocapture
    #[test]
    #[ignore]
    fn badge_lists() {
        crate::rt::runtime().block_on(async {
            let seen = refresh(HashMap::new()).await;
            assert_eq!(seen.len(), 5);
            let s = store().read();
            for (feed, list) in &s.lists {
                println!("{feed:?}: {}", list.users.len());
                assert!(!list.users.is_empty());
            }
            println!("{:?}", s.sources.iter().map(|s| s.name).collect::<Vec<_>>());
        });
    }
}
