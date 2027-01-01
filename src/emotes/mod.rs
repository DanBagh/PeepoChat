//! Emote, badge and cosmetic registries plus third-party providers.
//!
//! Lookup priority for a word in a message (matches Chatterino7):
//! personal 7TV emotes of the sender > channel 7TV > channel BTTV >
//! channel FFZ > global 7TV > global BTTV > global FFZ.

pub mod badges;
pub mod bttv;
pub mod cheer;
pub mod edit;
pub mod ffz;
pub mod looks;
pub mod news;
pub mod seventv;
pub mod twitch;
pub mod wardrobe;

use crate::cache::From;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use parking_lot::RwLock;

use crate::channel::ChannelState;
use crate::model::{Badge, ChatEvent, Emote, Paint, Platform};

#[derive(Default)]
pub struct GlobalEmotes {
    pub seventv: HashMap<String, Arc<Emote>>,
    pub bttv: HashMap<String, Arc<Emote>>,
    pub ffz: HashMap<String, Arc<Emote>>,
    /// Twitch global badges keyed `"{set_id}/{version}"`.
    pub twitch_badges: HashMap<String, Arc<Badge>>,
}

/// 7TV cosmetics learned from the EventAPI (paints, badges, personal emotes).
#[derive(Default)]
pub struct Cosmetics {
    pub paints: HashMap<String, Arc<Paint>>,
    pub badges: HashMap<String, Arc<Badge>>,
    /// (platform, platform user id) -> paint id
    pub user_paint: HashMap<(Platform, String), String>,
    /// (platform, platform user id) -> badge id
    pub user_badge: HashMap<(Platform, String), String>,
    /// (platform, platform user id) -> personal emote set ids
    pub user_sets: HashMap<(Platform, String), Vec<String>>,
    /// personal emote set id -> emotes by name
    pub personal_sets: HashMap<String, HashMap<String, Arc<Emote>>>,
}

/// Emote picker groups for each signed-in Twitch account, by user id.
/// `Err` holds a message to show instead.
pub type EmoteGroups = Vec<(String, Vec<Arc<Emote>>)>;
static USER_EMOTES: OnceLock<RwLock<HashMap<String, Result<EmoteGroups, String>>>> = OnceLock::new();

pub fn user_emotes() -> &'static RwLock<HashMap<String, Result<EmoteGroups, String>>> {
    USER_EMOTES.get_or_init(Default::default)
}

/// One of a Twitch account's own emotes, by name.
pub fn user_emote(user_id: &str, name: &str) -> Option<Arc<Emote>> {
    let all = user_emotes().read();
    let groups = all.get(user_id)?.as_ref().ok()?;
    groups.iter().flat_map(|(_, list)| list).find(|e| e.name == name).cloned()
}

/// Load the active Twitch account's own emotes, for your messages, completion and the picker. Does nothing once they're loaded; a failed load is tried again.
pub async fn load_user_emotes() {
    static LOADING: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());
    let Some(account) = crate::config::account(Platform::Twitch) else { return };
    if matches!(user_emotes().read().get(&account.user_id), Some(Ok(_))) {
        return;
    }
    {
        let mut loading = LOADING.lock();
        if loading.contains(&account.user_id) {
            return;
        }
        loading.push(account.user_id.clone());
    }
    let id = account.user_id.clone();
    let account = crate::auth::ensure_fresh(account).await;
    let res = twitch::user_emotes(&account).await.map_err(|e| format!("{e:#}"));
    if let Err(err) = &res {
        log::warn!("twitch user emotes: {err}");
    }
    LOADING.lock().retain(|l| *l != id);
    user_emotes().write().insert(id, res);
    crate::rt::request_redraw();
}

static GLOBAL: OnceLock<RwLock<GlobalEmotes>> = OnceLock::new();
static COSMETICS: OnceLock<RwLock<Cosmetics>> = OnceLock::new();

pub fn global() -> &'static RwLock<GlobalEmotes> {
    GLOBAL.get_or_init(Default::default)
}

pub fn cosmetics() -> &'static RwLock<Cosmetics> {
    COSMETICS.get_or_init(Default::default)
}

/// Resolve a word to a third-party emote for a message sent by
/// `(platform, user_id)` in `channel`.
pub fn lookup(channel: &ChannelState, platform: Platform, user_id: &str, word: &str) -> Option<Arc<Emote>> {
    {
        let cos = cosmetics().read();
        if let Some(sets) = cos.user_sets.get(&(platform, user_id.to_string())) {
            for set in sets {
                if let Some(e) = cos.personal_sets.get(set).and_then(|s| s.get(word)) {
                    return Some(e.clone());
                }
            }
        }
    }
    {
        let ch = channel.emotes.read();
        if let Some(e) = ch.seventv.get(word).or_else(|| ch.bttv.get(word)).or_else(|| ch.ffz.get(word)) {
            return Some(e.clone());
        }
    }
    let g = global().read();
    g.seventv
        .get(word)
        .or_else(|| g.bttv.get(word))
        .or_else(|| g.ffz.get(word))
        .cloned()
}

/// 7TV paint for a chatter, if any.
pub fn paint_for(platform: Platform, user_id: &str) -> Option<Arc<Paint>> {
    let cos = cosmetics().read();
    let id = cos.user_paint.get(&(platform, user_id.to_string()))?;
    cos.paints.get(id).cloned()
}

/// The 7TV paint of a channel's owner, looked up the first time it's wanted. None while paints are off.
pub fn owner_paint(key: &crate::model::ChannelKey) -> Option<Arc<Paint>> {
    if !crate::config::config().read().settings.seventv_paints {
        return None;
    }
    looks::ask(key.platform, &key.id);
    paint_for(key.platform, &key.id)
}

/// 7TV badge for a chatter, if any.
pub fn seventv_badge_for(platform: Platform, user_id: &str) -> Option<Arc<Badge>> {
    let cos = cosmetics().read();
    let id = cos.user_badge.get(&(platform, user_id.to_string()))?;
    cos.badges.get(id).cloned()
}

/// Every emote you can type in these channels, channel ones first: your own Twitch emotes (subscriptions, follower emotes) on Twitch, your 7TV personal emotes, then the channels' 7TV/BTTV/FFZ/native emotes, then globals. The first emote with a given name wins, as in chat.
fn typeable(channels: &[Arc<ChannelState>]) -> Vec<Arc<Emote>> {
    let mut out: Vec<Arc<Emote>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |e: &Arc<Emote>, out: &mut Vec<Arc<Emote>>| {
        if seen.insert(e.name.to_string()) {
            out.push(e.clone());
        }
    };
    for ch in channels {
        let platform = ch.key.platform;
        if let Some(account) = crate::config::account(platform) {
            let cos = cosmetics().read();
            for set in cos.user_sets.get(&(platform, account.user_id.clone())).into_iter().flatten() {
                for e in cos.personal_sets.get(set).into_iter().flat_map(|s| s.values()) {
                    push(e, &mut out);
                }
            }
            if platform == Platform::Twitch {
                if let Some(Ok(groups)) = user_emotes().read().get(&account.user_id) {
                    for (_, list) in groups {
                        for e in list {
                            push(e, &mut out);
                        }
                    }
                }
            }
        }
        let em = ch.emotes.read();
        for map in [&em.seventv, &em.bttv, &em.ffz, &em.native] {
            for e in map.values() {
                push(e, &mut out);
            }
        }
    }
    let g = global().read();
    for map in [&g.seventv, &g.bttv, &g.ffz] {
        for e in map.values() {
            push(e, &mut out);
        }
    }
    out
}

/// Every emote you can type here, by name. `overlays` keeps only zero-width ones.
pub fn completions(channels: &[Arc<ChannelState>], overlays: bool) -> Vec<Arc<Emote>> {
    typeable(channels).into_iter().filter(|e| e.zero_width || !overlays).collect()
}

/// The names that fit what was typed, best first, in the order of Chatterino's smart completion. `from_start` leaves out names that only contain it.
///
/// Shorter names come first, then those with capitals where you typed them. A capital asks for that spelling; if nothing is spelled that way, case stops mattering and names with more capitals go ahead.
pub fn best_first<T>(items: Vec<(String, T)>, typed: &str, from_start: bool) -> Vec<T> {
    let lower = typed.to_lowercase();
    let fits = |name: &str, typed: &str| if from_start { name.starts_with(typed) } else { name.contains(typed) };
    let capitals = typed.chars().any(char::is_uppercase);
    let spelled = capitals && items.iter().any(|(n, _)| fits(n, typed));
    let length = typed.chars().count();
    let cost = |name: &str| {
        let case = if capitals && !spelled {
            name.chars().filter(|ch| !ch.is_uppercase()).count()
        } else {
            name.chars().zip(typed.chars()).filter(|(a, b)| a.is_uppercase() != b.is_uppercase()).count()
        } as i64;
        (if case == 0 { -10 } else { case }) + 100 * name.chars().count().saturating_sub(length) as i64
    };
    let mut hits: Vec<(i64, String, T)> = items
        .into_iter()
        .filter_map(|(name, item)| {
            let low = name.to_lowercase();
            (if spelled { fits(&name, typed) } else { fits(&low, &lower) }).then(|| (cost(&name), low, item))
        })
        .collect();
    hits.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    hits.into_iter().map(|h| h.2).collect()
}

/// `best_first`, then everything else with the typed text anywhere in its name, whatever the case, to browse through.
pub fn best_and_rest<T>(items: Vec<(String, T)>, typed: &str, from_start: bool) -> (Vec<T>, Vec<T>) {
    let numbered = || items.iter().enumerate().map(|(i, (name, _))| (name.clone(), i)).collect::<Vec<_>>();
    let best = best_first(numbered(), typed, from_start);
    let rest = best_first(numbered(), &typed.to_lowercase(), false);
    let mut items: Vec<Option<T>> = items.into_iter().map(|(_, item)| Some(item)).collect();
    let mut take = |ixs: Vec<usize>| ixs.into_iter().filter_map(|i| items[i].take()).collect::<Vec<T>>();
    (take(best), take(rest))
}

#[cfg(test)]
mod completion_tests {
    #[test]
    fn other_matches_follow_the_best() {
        let names = ["KappaPride", "MiniKap", "Kappa", "kapow", "LUL"].map(|n| (n.to_string(), n)).to_vec();
        let (best, rest) = super::best_and_rest(names, "Kap", true);
        assert_eq!(best, ["Kappa", "KappaPride"]);
        assert_eq!(rest, ["kapow", "MiniKap"]);
    }

    fn order(typed: &str, from_start: bool, names: &[&'static str]) -> Vec<&'static str> {
        super::best_first(names.iter().map(|n| (n.to_string(), *n)).collect(), typed, from_start)
    }

    #[test]
    fn best_name_first() {
        assert_eq!(order("kap", false, &["KappaPride", "MiniKap", "Kappa", "LUL"]), ["Kappa", "MiniKap", "KappaPride"]);
        assert_eq!(order("kap", true, &["KappaPride", "MiniKap", "Kappa"]), ["Kappa", "KappaPride"]);
        // The cases Chatterino's own source lists.
        assert_eq!(order("pajaw", false, &["PAJAW", "pajaW"]), ["pajaW", "PAJAW"]);
        assert_eq!(order("PA", false, &["pajaW", "PAJAW"]), ["PAJAW"]);
        assert_eq!(order("Pajaw", false, &["pajaW", "PAJAW"]), ["PAJAW", "pajaW"]);
        assert!(order("NOTHING", false, &["pajaW"]).is_empty());
    }
}

/// The emote a word in your draft would become, for the preview above the message box.
pub fn typed_emote(channels: &[Arc<ChannelState>], word: &str) -> Option<Arc<Emote>> {
    for ch in channels {
        let platform = ch.key.platform;
        if let Some(account) = crate::config::account(platform) {
            if let Some(e) = lookup(ch, platform, &account.user_id, word) {
                return Some(e);
            }
            if platform == Platform::Twitch {
                if let Some(e) = user_emote(&account.user_id, word) {
                    return Some(e);
                }
            }
        } else if let Some(e) = lookup(ch, platform, "", word) {
            return Some(e);
        }
        if let Some(e) = ch.emotes.read().native.get(word) {
            return Some(e.clone());
        }
    }
    None
}

type EventSender = futures::channel::mpsc::UnboundedSender<ChatEvent>;
/// Whether the global emotes have loaded, and the channels to tell when they have.
static WAITING: parking_lot::Mutex<(bool, Vec<(crate::model::ChannelKey, EventSender)>)> = parking_lot::Mutex::new((false, Vec::new()));

/// Have the room look again at messages that came in before their emotes: now, and once more if the global ones are still loading.
fn announce_loaded(channel: &ChannelState, tx: &EventSender) {
    let _ = tx.unbounded_send(ChatEvent::EmotesLoaded { channel: channel.key.clone() });
    let mut waiting = WAITING.lock();
    if !waiting.0 {
        waiting.1.push((channel.key.clone(), tx.clone()));
    }
}

/// Load global emotes/badges from every provider. Safe to call once at start.
pub async fn load_globals() {
    // What was there last time first, as it's mostly the same.
    let saved = From::Saved;
    let _ = futures::join!(seventv::load_global(saved), bttv::load_global(saved), ffz::load_global(saved), twitch::load_global_badges(saved));
    for (channel, tx) in &WAITING.lock().1 {
        let _ = tx.unbounded_send(ChatEvent::EmotesLoaded { channel: channel.clone() });
    }
    looks::load_saved();
    crate::rt::request_redraw();
    let new = From::Network;
    let (a, b, c, d, e) = futures::join!(seventv::load_global(new), bttv::load_global(new), ffz::load_global(new), twitch::load_global_badges(new), badges::load());
    for (name, res) in [("7tv", a), ("bttv", b), ("ffz", c), ("twitch badges", d), ("ffz/bttv badges", e)] {
        if let Err(err) = res {
            log::warn!("failed to load global {name}: {err:#}");
        }
    }
    let mut waiting = WAITING.lock();
    waiting.0 = true;
    for (channel, tx) in waiting.1.drain(..) {
        let _ = tx.unbounded_send(ChatEvent::EmotesLoaded { channel });
    }
    drop(waiting);
    crate::rt::request_redraw();
}

/// Load channel-level emotes and badges for a channel and start 7TV live
/// updates. Errors are logged, never fatal.
pub async fn load_channel(channel: Arc<ChannelState>, tx: futures::channel::mpsc::UnboundedSender<ChatEvent>) {
    let platform = channel.key.platform;
    // 7TV/BTTV/FFZ don't know TikTok channels; global emotes still apply.
    if platform == Platform::TikTok {
        announce_loaded(&channel, &tx);
        return;
    }
    // Last time's lists first, so nothing waits for the network.
    load_lists(&channel, From::Saved).await;
    announce_loaded(&channel, &tx);
    load_lists(&channel, From::Network).await;
    announce_loaded(&channel, &tx);
    // The EventAPI carries both live emote changes and cosmetics (paints,
    // badges); either setting needs it.
    let s = crate::config::config().read().settings.clone();
    if s.seventv_live_updates || s.seventv_paints {
        seventv::events::subscribe_channel(channel.clone(), tx);
    }
    crate::rt::request_redraw();
}

async fn load_lists(channel: &Arc<ChannelState>, from: From) {
    let platform = channel.key.platform;
    let seventv_fut = seventv::load_channel(channel.clone(), from);
    let bttv_fut = async {
        if platform == Platform::Twitch { bttv::load_channel(channel.clone(), from).await } else { Ok(()) }
    };
    let ffz_fut = async {
        if platform == Platform::Twitch { ffz::load_channel(channel.clone(), from).await } else { Ok(()) }
    };
    let badges_fut = async {
        match platform {
            Platform::Twitch => twitch::load_channel_badges(channel.clone(), from).await,
            Platform::Kick => crate::platforms::kick::load_emotes(channel.clone(), from).await,
            Platform::YouTube | Platform::TikTok => Ok(()),
        }
    };
    let cheer_fut = async {
        if platform == Platform::Twitch && from == From::Network { cheer::load(&channel.key.id).await } else { Ok(()) }
    };
    let (a, b, c, d, e) = futures::join!(seventv_fut, bttv_fut, ffz_fut, badges_fut, cheer_fut);
    for (name, res) in [("7tv", a), ("bttv", b), ("ffz", c), ("badges/kick emotes", d), ("cheermotes", e)] {
        // Not having a copy from last time is normal.
        if let (Err(err), From::Network) = (res, from) {
            log::warn!("failed to load {name} for {:?}: {err:#}", channel.key);
        }
    }
}
