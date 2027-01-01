//! Persistent settings, saved rooms and accounts.
//!
//! Stored as JSON in the platform config dir
//! (`%APPDATA%\PeepoChat\config.json` on Windows). The app's developer
//! credentials are baked in at build time (see `build.rs`).

use std::path::PathBuf;
use std::sync::OnceLock;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::model::{ChannelInfo, Platform};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub rooms: Vec<SavedRoom>,
    pub folders: Vec<Folder>,
    pub settings: Settings,
    pub accounts: Accounts,
    /// Saved split arrangements, restorable from the sidebar.
    pub layouts: Vec<SavedLayout>,
    /// Your notes on chatters, by `platform:user id`.
    pub user_notes: std::collections::HashMap<String, String>,
}

/// Your note on a chatter.
pub fn user_note(platform: Platform, user_id: &str) -> Option<String> {
    config().read().user_notes.get(&format!("{}:{user_id}", platform.label().to_lowercase())).cloned()
}

/// Save (or with an empty note, forget) your note on a chatter.
pub fn set_user_note(platform: Platform, user_id: &str, note: &str) {
    let key = format!("{}:{user_id}", platform.label().to_lowercase());
    {
        let mut cfg = config().write();
        match note.trim() {
            "" => cfg.user_notes.remove(&key),
            n => cfg.user_notes.insert(key, n.to_string()),
        };
    }
    save();
}

/// A saved arrangement of splits.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedLayout {
    pub name: String,
    /// Room keys (see `Room::key`), left to right.
    pub rooms: Vec<String>,
    /// Relative widths, same order as `rooms`.
    pub weights: Vec<f32>,
    /// Relative heights, for chats stacked in a column.
    #[serde(default)]
    pub heights: Vec<f32>,
    /// Which ones sit below the one before them.
    #[serde(default)]
    pub below: Vec<bool>,
    /// Which ones are pinned.
    #[serde(default)]
    pub pinned: Vec<usize>,
}

/// A room is one chat view; it can merge channels from several platforms.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedRoom {
    pub name: String,
    pub channels: Vec<ChannelInfo>,
    #[serde(default)]
    pub pinned: bool,
    /// Sidebar folder this chat is in (`Folder::id`).
    #[serde(default)]
    pub folder: Option<String>,
    /// Notify when one of its channels goes live.
    #[serde(default = "yes")]
    pub live_alert: bool,
    #[serde(default)]
    pub translation: ChatTranslation,
}

/// Translating a whole chat, both off unless turned on for it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatTranslation {
    /// Translate every message that comes in.
    pub read: bool,
    /// Language what you write is sent in.
    pub write: Option<String>,
}

impl Folder {
    /// The name it was given, or nothing. "Folder" is what older versions called every new one.
    pub fn title(&self) -> &str {
        if self.name == "Folder" { "" } else { &self.name }
    }
}

/// A Discord-style folder of chats in the sidebar.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Folder {
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub expanded: bool,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub show_timestamps: bool,
    /// 12- or 24-hour times.
    pub clock: crate::clock::Clock,
    /// Seconds in message times.
    pub clock_seconds: bool,
    pub show_platform_icons: bool,
    pub animate_emotes: bool,
    /// Fetch titles / metadata for links. Contacts the linked site.
    pub link_previews: bool,
    /// Inline audio players for .mp3/.ogg/.wav links.
    pub inline_audio: bool,
    pub seventv_paints: bool,
    pub seventv_live_updates: bool,
    /// Badges from chat apps and extensions.
    pub third_party_badges: bool,
    /// The badge sources left out, by id.
    pub badges_off: Vec<String>,
    /// Badge sources picked by hand. None: the usual ones, or all but `badges_off` from older versions.
    pub badges_on: Option<Vec<String>>,
    /// BadgeHQ may check your Twitch sign-in when you change your badge there.
    pub badgehq_allowed: bool,
    pub max_messages: usize,
    pub emote_scale: f32,
    pub sidebar_expanded: bool,
    /// Which edge of the window the sidebar runs along.
    pub sidebar_side: SidebarSide,
    /// Chats are listed by name instead of picture.
    pub sidebar_names: bool,
    /// Name of the active theme (built-in or a file in the themes folder).
    pub theme: String,
    /// Only list rooms that are live (pinned rooms always show).
    pub live_only: bool,
    /// Order of the chat list (pinned rooms always come first).
    pub sort: RoomSort,
    /// Rooms shown side by side, as indices into `rooms`.
    pub panes: Vec<usize>,
    /// Relative widths of their columns.
    pub pane_weights: Vec<f32>,
    /// Relative heights in their columns.
    pub pane_heights: Vec<f32>,
    /// Which ones sit below the one before them.
    pub pane_below: Vec<bool>,
    /// Where Mentions is among the splits, when it has one (it isn't in `panes`).
    pub pane_mentions: Option<usize>,
    /// Which splits are pinned.
    pub pane_pinned: Vec<usize>,
    /// Words that count as mentioning you in every chat, on any platform (credited to the active account there). Per-account words are on each account.
    pub mention_words: Vec<String>,
    /// Messages to colour (and optionally count as mentions).
    pub highlights: Vec<crate::highlights::HighlightRule>,
    /// Your own chat commands.
    pub commands: Vec<crate::commands::Command>,
    /// Streamer mode: no link previews, stream preview images or desktop notifications.
    pub streamer_mode: bool,
    /// Read Twitch chat without joining as yourself, so you aren't in the viewer list.
    pub anonymous_mode: bool,
    /// Get the same message past Twitch twice in a row.
    pub allow_repeats: bool,
    /// What happens to a picture or video pasted in a message box.
    pub uploads: crate::upload::Uploads,
    /// New messages push the chat up smoothly.
    pub smooth_chat: bool,
    /// Language messages are translated into.
    pub translate_to: String,
    /// Show polls, predictions and pinned messages above the chat.
    pub chat_banners: bool,
    /// Say in chat when someone redeems a channel points reward.
    pub show_redeems: bool,
    /// Fade the messages from before the chat was opened.
    pub dim_history: bool,
    /// A 7TV token is kept, for editing emote sets.
    pub seventv_connected: bool,
    /// The token itself, only where there is no credential store.
    pub seventv_token: String,
    /// Twitch accounts signed in for channel points, by id.
    pub points_accounts: Vec<String>,
    /// Their sign-ins, only where there is no credential store.
    pub points_tokens: std::collections::HashMap<String, String>,
    /// Turn streamer mode on while OBS is running.
    pub streamer_mode_obs: bool,
    /// Chat zoom on top of the theme's sizes (1.0 = as the theme says).
    pub zoom: f32,
    /// A notification when a channel goes live, for the chats that have `live_alert` on.
    pub live_notifications: bool,
    /// A notification when someone says your name or one of your mention words. Highlights have their own switch.
    pub mention_notifications: bool,
    pub mention_sound: crate::sounds::Sound,
    /// The file `Sound::File` plays.
    pub mention_sound_file: String,
    pub live_sound: crate::sounds::Sound,
    pub live_sound_file: String,
    /// Percent, for the sounds the app plays itself.
    pub sound_volume: u8,
    /// Mentions make their sound while the app is in front too.
    pub sound_in_front: bool,
    /// Closing the window keeps the app running, so notifications still come.
    pub run_in_background: bool,
    /// The version whose changes were last shown.
    pub seen_version: String,
    /// Chatters whose messages are hidden.
    pub ignored_users: Vec<String>,
    /// Messages containing any of these are hidden (case-insensitive).
    pub ignored_phrases: Vec<String>,
    /// Cover ignored messages instead of dropping them; a click shows one.
    pub blur_ignored: bool,
    /// Emotes covered until clicked, by name.
    pub blurred_emotes: Vec<String>,
    /// Chatters whose messages are never highlighted or counted as mentions.
    pub quiet_users: Vec<String>,
    /// Offer preview releases as updates, not only stable ones.
    pub preview_updates: bool,
}

/// Which edge of the window the sidebar runs along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarSide {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl SidebarSide {
    pub const ALL: [SidebarSide; 4] = [SidebarSide::Left, SidebarSide::Right, SidebarSide::Top, SidebarSide::Bottom];

    pub fn label(self) -> &'static str {
        match self {
            SidebarSide::Left => "Left",
            SidebarSide::Right => "Right",
            SidebarSide::Top => "Top",
            SidebarSide::Bottom => "Bottom",
        }
    }

    /// Top and bottom bars run across the window.
    pub fn horizontal(self) -> bool {
        matches!(self, SidebarSide::Top | SidebarSide::Bottom)
    }
}

/// How the sidebar orders chats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RoomSort {
    /// Your own order, set by dragging chats in the sidebar.
    #[default]
    #[serde(alias = "Added")]
    Custom,
    /// Live chats first, then the rest in the order added.
    LiveFirst,
    /// Most viewers first; offline chats last.
    Viewers,
    /// Alphabetical.
    Name,
}

impl RoomSort {
    pub const ALL: [RoomSort; 4] = [RoomSort::Custom, RoomSort::LiveFirst, RoomSort::Viewers, RoomSort::Name];

    pub fn label(self) -> &'static str {
        match self {
            RoomSort::Custom => "Custom (drag to reorder)",
            RoomSort::LiveFirst => "Live first",
            RoomSort::Viewers => "Most viewers",
            RoomSort::Name => "Name",
        }
    }
}

/// Badge sources shown until you pick your own.
pub const USUAL_BADGES: [&str; 3] = ["7tv", "ffz", "bttv"];

impl Settings {
    pub fn shows_badges_of(&self, source: &str) -> bool {
        match &self.badges_on {
            Some(on) => on.iter().any(|o| o == source),
            None if !self.badges_off.is_empty() => !self.badges_off.iter().any(|o| o == source),
            None => USUAL_BADGES.contains(&source),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_timestamps: true,
            clock: crate::clock::Clock::Auto,
            clock_seconds: false,
            show_platform_icons: true,
            animate_emotes: true,
            link_previews: true,
            inline_audio: true,
            seventv_paints: true,
            seventv_live_updates: true,
            third_party_badges: true,
            badges_off: Vec::new(),
            badges_on: None,
            badgehq_allowed: false,
            max_messages: 1000,
            emote_scale: 1.0,
            sidebar_expanded: true,
            sidebar_side: SidebarSide::Left,
            sidebar_names: false,
            theme: crate::ui::theme::SYSTEM_THEME.to_string(),
            live_only: false,
            sort: RoomSort::Custom,
            panes: Vec::new(),
            pane_weights: Vec::new(),
            pane_heights: Vec::new(),
            pane_below: Vec::new(),
            pane_mentions: None,
            pane_pinned: Vec::new(),
            mention_words: Vec::new(),
            highlights: Vec::new(),
            commands: Vec::new(),
            zoom: 1.0,
            streamer_mode: false,
            anonymous_mode: false,
            allow_repeats: false,
            uploads: Default::default(),
            smooth_chat: true,
            translate_to: "en".into(),
            chat_banners: true,
            show_redeems: true,
            dim_history: true,
            seventv_connected: false,
            seventv_token: String::new(),
            points_accounts: Vec::new(),
            points_tokens: Default::default(),
            streamer_mode_obs: true,
            live_notifications: true,
            mention_notifications: true,
            mention_sound: Default::default(),
            mention_sound_file: String::new(),
            live_sound: Default::default(),
            live_sound_file: String::new(),
            sound_volume: 50,
            sound_in_front: false,
            run_in_background: false,
            seen_version: String::new(),
            ignored_users: Vec::new(),
            ignored_phrases: Vec::new(),
            blur_ignored: false,
            blurred_emotes: Vec::new(),
            quiet_users: Vec::new(),
            preview_updates: false,
        }
    }
}

/// Developer application credentials. These identify *the app* to each
/// platform (not the user) and are baked in at build time from `PEEPOCHAT_*`
/// variables, set in the environment or in `.env` at the repo root (see
/// `.env.example`). Users never see or enter them.
#[derive(Clone, Debug, Default)]
pub struct Credentials {
    pub twitch_client_id: String,
    pub kick_client_id: String,
    pub kick_client_secret: String,
    pub youtube_api_key: String,
    pub google_client_id: String,
    pub google_client_secret: String,
}

impl Credentials {
    /// The values baked into this build.
    #[cfg(not(target_family = "wasm"))]
    pub fn built_in() -> Credentials {
        let s = |v: Option<&str>| v.unwrap_or_default().to_string();
        Credentials {
            twitch_client_id: s(option_env!("PEEPOCHAT_TWITCH_CLIENT_ID")),
            kick_client_id: s(option_env!("PEEPOCHAT_KICK_CLIENT_ID")),
            kick_client_secret: s(option_env!("PEEPOCHAT_KICK_CLIENT_SECRET")),
            youtube_api_key: s(option_env!("PEEPOCHAT_YOUTUBE_API_KEY")),
            google_client_id: s(option_env!("PEEPOCHAT_GOOGLE_CLIENT_ID")),
            google_client_secret: s(option_env!("PEEPOCHAT_GOOGLE_CLIENT_SECRET")),
        }
    }

    /// The browser build only carries the public client ids: anything in the
    /// wasm is readable by every visitor. Kick's secret stays on the Worker,
    /// which does the token exchange (see webapp/worker.ts).
    #[cfg(target_family = "wasm")]
    pub fn built_in() -> Credentials {
        let s = |v: Option<&str>| v.unwrap_or_default().to_string();
        Credentials {
            twitch_client_id: s(option_env!("PEEPOCHAT_TWITCH_CLIENT_ID")),
            kick_client_id: s(option_env!("PEEPOCHAT_KICK_CLIENT_ID")),
            ..Credentials::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub platform: Platform,
    pub user_id: String,
    pub login: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Nicknames that count as mentioning this account (on its platform only).
    #[serde(default)]
    pub mention_words: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Accounts {
    /// Every signed-in account; any number per platform (alts included).
    pub list: Vec<Account>,
    /// The account chatting is done as on each platform, by user id.
    pub active: std::collections::HashMap<Platform, String>,
    // Older configs stored one account per platform under these keys.
    #[serde(skip_serializing)]
    twitch: Option<Account>,
    #[serde(skip_serializing)]
    kick: Option<Account>,
    #[serde(skip_serializing)]
    youtube: Option<Account>,
}

impl Accounts {
    /// Move accounts from the old one-per-platform keys into the list.
    fn migrate(&mut self) {
        for a in [self.twitch.take(), self.kick.take(), self.youtube.take()].into_iter().flatten() {
            self.upsert(a);
        }
    }

    /// The account used for chatting on `p`: the active one, else the first.
    pub fn get(&self, p: Platform) -> Option<&Account> {
        let active = self.active.get(&p);
        self.list
            .iter()
            .find(|a| a.platform == p && Some(&a.user_id) == active)
            .or_else(|| self.list.iter().find(|a| a.platform == p))
    }

    /// Add an account, or update it if it is already signed in (e.g. a token
    /// refresh). A new account becomes the active one for its platform.
    pub fn upsert(&mut self, mut account: Account) {
        match self.list.iter_mut().find(|a| a.platform == account.platform && a.user_id == account.user_id) {
            Some(existing) => {
                // Signing in again keeps the account's own settings.
                if account.mention_words.is_empty() {
                    account.mention_words = std::mem::take(&mut existing.mention_words);
                }
                *existing = account
            }
            None => {
                self.active.insert(account.platform, account.user_id.clone());
                self.list.push(account);
            }
        }
    }

    pub fn remove(&mut self, p: Platform, user_id: &str) {
        self.list.retain(|a| !(a.platform == p && a.user_id == user_id));
        if self.active.get(&p).is_some_and(|id| id == user_id) {
            self.active.remove(&p);
        }
    }

    pub fn set_active(&mut self, p: Platform, user_id: &str) {
        if self.list.iter().any(|a| a.platform == p && a.user_id == user_id) {
            self.active.insert(p, user_id.to_string());
        }
    }

    pub fn all(&self) -> Vec<Account> {
        self.list.clone()
    }
}

/// Whether `account` is the one chatting is done as on its platform.
pub fn is_active(account: &Account) -> bool {
    config().read().accounts.get(account.platform).is_some_and(|a| a.user_id == account.user_id)
}

static CONFIG: OnceLock<RwLock<Config>> = OnceLock::new();

/// Where the app keeps its files on desktop. The browser has no folder: see `crate::store`.
pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("PEEPOCHAT_CONFIG_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    #[cfg(not(target_family = "wasm"))]
    return dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("PeepoChat");
    #[cfg(target_family = "wasm")]
    return PathBuf::from("PeepoChat");
}

/// Global config, loaded lazily from disk.
pub fn config() -> &'static RwLock<Config> {
    CONFIG.get_or_init(|| {
        let cfg = crate::store::read("config.json")
            .and_then(|s| serde_json::from_str::<Config>(&s).ok())
            .unwrap_or_default();
        let mut cfg = cfg;
        cfg.accounts.migrate();
        // Tokens are kept in the OS credential store; older configs still have them here and move over on the next save.
        crate::secrets::load(&mut cfg.accounts.list);
        RwLock::new(cfg)
    })
}

/// The app's credentials (baked in at build time).
pub fn credentials() -> Credentials {
    Credentials::built_in()
}

pub fn account(p: Platform) -> Option<Account> {
    config().read().accounts.get(p).cloned()
}

/// Save the config (to disk atomically on desktop, to localStorage in the browser).
pub fn save() {
    let mut snapshot = config().read().clone();
    crate::secrets::store(&mut snapshot.accounts.list);
    match serde_json::to_string_pretty(&snapshot) {
        Ok(json) => crate::store::write("config.json", &json),
        Err(err) => log::error!("could not serialize config: {err}"),
    }
}

#[cfg(test)]
mod badge_tests {
    use super::*;

    #[test]
    fn badges_shown() {
        let shows = |s: &Settings| ["7tv", "bttv", "chatterino"].map(|b| s.shows_badges_of(b));
        let mut s = Settings::default();
        assert_eq!(shows(&s), [true, true, false]);
        // Picked in an older version, by what's off.
        s.badges_off = vec!["bttv".into()];
        assert_eq!(shows(&s), [true, false, true]);
        s.badges_on = Some(vec!["chatterino".into()]);
        assert_eq!(shows(&s), [false, false, true]);
    }
}
