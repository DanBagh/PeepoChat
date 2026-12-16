//! Emote, badge and cosmetic registries plus third-party providers.
//!
//! Lookup priority for a word in a message (matches Chatterino7):
//! personal 7TV emotes of the sender > channel 7TV > channel BTTV >
//! channel FFZ > global 7TV > global BTTV > global FFZ.

pub mod badges;
pub mod bttv;
pub mod ffz;
pub mod seventv;
pub mod twitch;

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

/// Load the active Twitch account's own emotes once, for the picker.
pub async fn load_user_emotes() {
    let Some(account) = crate::config::account(Platform::Twitch) else { return };
    if user_emotes().read().contains_key(&account.user_id) {
        return;
    }
    let id = account.user_id.clone();
    let account = crate::auth::ensure_fresh(account).await;
    let res = twitch::user_emotes(&account).await.map_err(|e| format!("{e:#}"));
    if let Err(err) = &res {
        log::warn!("twitch user emotes: {err}");
    }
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

/// 7TV badge for a chatter, if any.
pub fn seventv_badge_for(platform: Platform, user_id: &str) -> Option<Arc<Badge>> {
    let cos = cosmetics().read();
    let id = cos.user_badge.get(&(platform, user_id.to_string()))?;
    cos.badges.get(id).cloned()
}

/// Every emote name usable in `channel` (for tab-completion), sorted.
pub fn completion_names(channel: &ChannelState) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    {
        let ch = channel.emotes.read();
        names.extend(ch.seventv.keys().cloned());
        names.extend(ch.bttv.keys().cloned());
        names.extend(ch.ffz.keys().cloned());
        names.extend(ch.native.keys().cloned());
    }
    {
        let g = global().read();
        names.extend(g.seventv.keys().cloned());
        names.extend(g.bttv.keys().cloned());
        names.extend(g.ffz.keys().cloned());
    }
    names.sort_unstable_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// Load global emotes/badges from every provider. Safe to call once at start.
pub async fn load_globals() {
    let (a, b, c, d, e) = futures::join!(
        seventv::load_global(),
        bttv::load_global(),
        ffz::load_global(),
        twitch::load_global_badges(),
        badges::load(),
    );
    for (name, res) in [("7tv", a), ("bttv", b), ("ffz", c), ("twitch badges", d), ("ffz/bttv badges", e)] {
        if let Err(err) = res {
            log::warn!("failed to load global {name}: {err:#}");
        }
    }
    crate::rt::request_redraw();
}

/// Load channel-level emotes and badges for a channel and start 7TV live
/// updates. Errors are logged, never fatal.
pub async fn load_channel(channel: Arc<ChannelState>, tx: futures::channel::mpsc::UnboundedSender<ChatEvent>) {
    let platform = channel.key.platform;
    // 7TV/BTTV/FFZ don't know TikTok channels; global emotes still apply.
    if platform == Platform::TikTok {
        return;
    }
    let seventv_fut = seventv::load_channel(channel.clone());
    let bttv_fut = async {
        if platform == Platform::Twitch { bttv::load_channel(channel.clone()).await } else { Ok(()) }
    };
    let ffz_fut = async {
        if platform == Platform::Twitch { ffz::load_channel(channel.clone()).await } else { Ok(()) }
    };
    let badges_fut = async {
        match platform {
            Platform::Twitch => twitch::load_channel_badges(channel.clone()).await,
            Platform::Kick => crate::platforms::kick::load_emotes(channel.clone()).await,
            Platform::YouTube | Platform::TikTok => Ok(()),
        }
    };
    let (a, b, c, d) = futures::join!(seventv_fut, bttv_fut, ffz_fut, badges_fut);
    for (name, res) in [("7tv", a), ("bttv", b), ("ffz", c), ("badges/kick emotes", d)] {
        if let Err(err) = res {
            log::warn!("failed to load {name} for {:?}: {err:#}", channel.key);
        }
    }
    // The EventAPI carries both live emote changes and cosmetics (paints,
    // badges); either setting needs it.
    let s = crate::config::config().read().settings.clone();
    if s.seventv_live_updates || s.seventv_paints {
        seventv::events::subscribe_channel(channel.clone(), tx);
    }
    crate::rt::request_redraw();
}
