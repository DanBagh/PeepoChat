//! Per-channel shared state, readable from both network tasks and the UI.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::model::{Badge, ChannelInfo, ChannelKey, ChatEvent, Emote};

/// Emote sets that belong to one channel.
#[derive(Default, Debug)]
pub struct ChannelEmotes {
    /// 7TV emotes keyed by name.
    pub seventv: HashMap<String, Arc<Emote>>,
    /// 7TV emote set id, needed for EventAPI `emote_set.update` subscriptions.
    pub seventv_set_id: Option<String>,
    /// 7TV user id of the channel owner (for `user.update`).
    pub seventv_user_id: Option<String>,
    pub bttv: HashMap<String, Arc<Emote>>,
    pub ffz: HashMap<String, Arc<Emote>>,
    /// Native platform emotes we have seen or been told about (Kick channel
    /// emotes, Twitch emotes from tags), keyed by name. Used for autocomplete.
    pub native: HashMap<String, Arc<Emote>>,
    /// Kick's own emote sets for the picker: the channel's, Global and Emojis.
    pub kick_sets: Vec<(String, Vec<Arc<Emote>>)>,
}

pub struct ChannelState {
    pub key: ChannelKey,
    pub info: RwLock<ChannelInfo>,
    pub emotes: RwLock<ChannelEmotes>,
    /// Channel-specific badges. Twitch: key `"{set_id}/{version}"`.
    /// Kick: key `"subscriber/{months}"`.
    pub badges: RwLock<HashMap<String, Arc<Badge>>>,
    /// What the account you chat as is here; None while unknown.
    pub my_role: RwLock<Option<crate::platforms::users::Role>>,
    /// Slow mode, followers only and so on.
    pub modes: RwLock<crate::platforms::moderation::ChatModes>,
    /// The poll, prediction and pinned message up right now.
    pub banners: RwLock<crate::banners::Banners>,
    /// Twitch's channel point rewards, by id: what each is called and costs.
    pub rewards: RwLock<HashMap<String, String>>,
    /// Where chat events for it go.
    pub events: RwLock<Option<futures::channel::mpsc::UnboundedSender<ChatEvent>>>,
}

impl std::fmt::Debug for ChannelState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelState").field("key", &self.key).finish()
    }
}

impl ChannelState {
    pub fn new(info: ChannelInfo) -> Arc<Self> {
        Arc::new(Self {
            key: info.key(),
            info: RwLock::new(info),
            emotes: RwLock::new(ChannelEmotes::default()),
            badges: RwLock::new(HashMap::new()),
            my_role: RwLock::new(None),
            modes: RwLock::new(Default::default()),
            banners: RwLock::new(Default::default()),
            rewards: RwLock::new(HashMap::new()),
            events: RwLock::new(None),
        })
    }

    /// Whether the account you chat as moderates (or owns) this channel.
    pub fn i_moderate(&self) -> bool {
        use crate::platforms::users::Role;
        let Some(me) = crate::config::account(self.key.platform) else { return false };
        me.user_id == self.key.id || matches!(*self.my_role.read(), Some(Role::Broadcaster | Role::Moderator))
    }

    pub fn info(&self) -> ChannelInfo {
        self.info.read().clone()
    }
}
