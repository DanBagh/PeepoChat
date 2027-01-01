//! Core data model shared by the network layer and the UI.
//!
//! Everything in here is `Send + Sync` so it can be produced on the tokio
//! runtime and handed to the GPUI thread wrapped in `Arc`s.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Local};
use gpui_kit::{Rgba, SharedString};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Platforms & channels
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Platform {
    Twitch,
    Kick,
    YouTube,
    TikTok,
}

impl Platform {
    pub const ALL: [Platform; 4] = [Platform::Twitch, Platform::Kick, Platform::YouTube, Platform::TikTok];

    /// Chat can be read but not written (no sending, accounts or moderation).
    pub fn read_only(self) -> bool {
        self == Platform::TikTok
    }

    pub fn label(self) -> &'static str {
        match self {
            Platform::Twitch => "Twitch",
            Platform::Kick => "Kick",
            Platform::YouTube => "YouTube",
            Platform::TikTok => "TikTok",
        }
    }

    /// Brand colour, used for the small platform glyphs next to chatters.
    pub fn color(self) -> Rgba {
        match self {
            Platform::Twitch => rgba_u32(0x9146FFFF),
            Platform::Kick => rgba_u32(0x53FC18FF),
            Platform::YouTube => rgba_u32(0xFF0033FF),
            Platform::TikTok => rgba_u32(0xFE2C55FF),
        }
    }

    /// 7TV's platform identifier in URLs (`/v3/users/{platform}/{id}`).
    pub fn seventv_slug(self) -> &'static str {
        match self {
            Platform::Twitch => "twitch",
            Platform::Kick => "kick",
            Platform::YouTube => "youtube",
            Platform::TikTok => "tiktok",
        }
    }

    /// 7TV's platform identifier in JSON payloads (`"TWITCH"`, ...).
    pub fn seventv_key(self) -> &'static str {
        match self {
            Platform::Twitch => "TWITCH",
            Platform::Kick => "KICK",
            Platform::YouTube => "YOUTUBE",
            Platform::TikTok => "TIKTOK",
        }
    }

    pub fn from_seventv_key(key: &str) -> Option<Platform> {
        match key.to_ascii_uppercase().as_str() {
            "TWITCH" => Some(Platform::Twitch),
            "KICK" => Some(Platform::Kick),
            "YOUTUBE" => Some(Platform::YouTube),
            _ => None,
        }
    }
}

/// Uniquely identifies a channel: platform + the platform's stable id
/// (Twitch user id, Kick user id, YouTube channel id).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChannelKey {
    pub platform: Platform,
    pub id: String,
}

impl ChannelKey {
    pub fn new(platform: Platform, id: impl Into<String>) -> Self {
        Self { platform, id: id.into() }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LiveInfo {
    pub title: String,
    pub viewers: Option<u64>,
    pub category: Option<String>,
    /// YouTube: the id of the live broadcast video.
    pub video_id: Option<String>,
    /// When the stream went live.
    #[serde(default)]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    /// A preview image of the stream, when the platform gives one directly.
    #[serde(default)]
    pub thumbnail: Option<String>,
}

impl LiveInfo {
    /// "2h 05m" since the stream started.
    pub fn uptime(&self) -> Option<String> {
        let secs = (chrono::Utc::now() - self.started_at?).num_seconds().max(0);
        let (h, m) = (secs / 3600, secs / 60 % 60);
        Some(if h > 0 { format!("{h}h {m:02}m") } else { format!("{m}m") })
    }
}

/// Static-ish information about a channel, resolved when it is added.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub platform: Platform,
    /// Stable platform id. Twitch: user id. Kick: *user* id (matches 7TV).
    /// YouTube: channel id (`UC...`).
    pub id: String,
    /// Login / slug / handle used in URLs (`xqc`, `@LofiGirl`).
    pub login: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    /// Kick only: the chatroom id used for the Pusher subscription.
    #[serde(default)]
    pub kick_chatroom_id: Option<u64>,
    /// Kick only: the *channel* id (differs from user id).
    #[serde(default)]
    pub kick_channel_id: Option<u64>,
    #[serde(skip)]
    pub live: Option<LiveInfo>,
    /// Title of the current or most recent stream, shown while offline.
    #[serde(default)]
    pub last_title: Option<String>,
}

impl ChannelInfo {
    pub fn key(&self) -> ChannelKey {
        ChannelKey::new(self.platform, self.id.clone())
    }

    /// A preview image of the live stream (refreshes every few minutes).
    pub fn thumbnail_url(&self) -> Option<String> {
        let live = self.live.as_ref()?;
        // The image at a URL changes over time; a new URL every 5 minutes fetches it again.
        let bucket = chrono::Utc::now().timestamp() / 300;
        match self.platform {
            Platform::Twitch => Some(format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{}-440x248.jpg?t={bucket}", self.login.to_lowercase())),
            Platform::YouTube => live.video_id.as_ref().map(|v| format!("https://i.ytimg.com/vi/{v}/mqdefault_live.jpg?t={bucket}")),
            _ => live.thumbnail.clone(),
        }
    }

    pub fn url(&self) -> String {
        match self.platform {
            Platform::Twitch => format!("https://twitch.tv/{}", self.login),
            Platform::Kick => format!("https://kick.com/{}", self.login),
            Platform::YouTube => {
                if self.login.starts_with('@') {
                    format!("https://youtube.com/{}", self.login)
                } else {
                    format!("https://youtube.com/channel/{}", self.id)
                }
            }
            Platform::TikTok => format!("https://www.tiktok.com/@{}/live", self.login),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConnStatus {
    Connecting,
    Connected,
    /// Connected but not receiving (e.g. YouTube channel not live).
    Idle(String),
    Disconnected(String),
    Error(String),
}

// ---------------------------------------------------------------------------
// Emotes, badges, cosmetics
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EmoteProvider {
    Twitch,
    Kick,
    SevenTv,
    Bttv,
    Ffz,
    YouTube,
    TikTok,
    /// A chat app or extension with badges, by its name.
    Other(&'static str),
}

impl Serialize for EmoteProvider {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.label())
    }
}

impl<'de> Deserialize<'de> for EmoteProvider {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use EmoteProvider::*;
        let label = String::deserialize(d)?;
        Ok([Twitch, Kick, SevenTv, Bttv, Ffz, YouTube, TikTok].into_iter().find(|p| p.label() == label).unwrap_or(Other("Other")))
    }
}

impl EmoteProvider {
    pub fn label(self) -> &'static str {
        match self {
            EmoteProvider::Twitch => "Twitch",
            EmoteProvider::Kick => "Kick",
            EmoteProvider::SevenTv => "7TV",
            EmoteProvider::Bttv => "BetterTTV",
            EmoteProvider::Ffz => "FrankerFaceZ",
            EmoteProvider::YouTube => "YouTube",
            EmoteProvider::TikTok => "TikTok",
            EmoteProvider::Other(name) => name,
        }
    }
}

/// Where an emote came from, shown in tooltips ("7TV Channel Emote").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmoteScope {
    Global,
    Channel,
    Personal,
    Native,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Emote {
    pub id: String,
    pub name: SharedString,
    pub provider: EmoteProvider,
    pub scope: EmoteScope,
    /// Image shown inline (aim for ~2x density).
    pub url: String,
    /// Large image for tooltips (~4x).
    pub preview_url: String,
    /// Logical size at 1x in pixels (Twitch default is 28x28). Used to reserve
    /// layout space before the image has loaded.
    pub width: f32,
    pub height: f32,
    pub zero_width: bool,
    pub animated: bool,
    /// Emote author / owner, when the provider exposes it.
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Badge {
    pub id: String,
    pub title: SharedString,
    pub url: String,
    pub preview_url: String,
    pub provider: EmoteProvider,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PaintKind {
    Linear { angle: f32, repeat: bool },
    Radial { repeat: bool },
    /// Image-based paint; we approximate with the image's dominant stops.
    Image { url: String },
}

/// A 7TV "paint": a gradient (or image) applied to a chatter's name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Paint {
    pub id: String,
    pub name: SharedString,
    pub kind: PaintKind,
    /// Gradient stops as (position 0..1, colour).
    pub stops: Vec<(f32, Rgba)>,
    /// Solid fallback colour.
    pub color: Option<Rgba>,
    pub shadows: Vec<PaintShadow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaintShadow {
    pub x: f32,
    pub y: f32,
    pub radius: f32,
    pub color: Rgba,
}

impl Author {
    /// Someone known only by name.
    pub fn named(platform: Platform, name: &str) -> Self {
        let name = name.trim_start_matches('@').trim_end_matches([',', '.', ':', '!', '?']);
        Self { platform, id: String::new(), login: name.to_lowercase(), display_name: name.to_string().into(), color: None, badges: Vec::new(), paint: None }
    }
}

impl Paint {
    /// Where along the gradient (0..1) a point `x` (0..1 across the name) sits,
    /// for a name `aspect` times wider than tall. Follows CSS: a linear
    /// gradient at `angle` degrees (90 = left to right) spans the box's
    /// projection on that direction; a radial one grows from the centre.
    pub fn position(&self, x: f32, aspect: f32) -> f32 {
        let t = match &self.kind {
            PaintKind::Linear { angle, .. } => {
                let a = angle.to_radians();
                let (w, h) = (aspect.max(0.1), 1.0);
                let len = (w * a.sin()).abs() + (h * a.cos()).abs();
                // The glyph's centre line: y is the middle of the box.
                0.5 + (x - 0.5) * w * a.sin() / len.max(f32::EPSILON)
            }
            PaintKind::Radial { .. } => {
                // Farthest-corner circle; along the middle row the distance is horizontal.
                let w = aspect.max(0.1);
                let r = ((w / 2.0).powi(2) + 0.25).sqrt();
                ((x - 0.5).abs() * w) / r
            }
            PaintKind::Image { .. } => x,
        };
        let repeat = matches!(self.kind, PaintKind::Linear { repeat: true, .. } | PaintKind::Radial { repeat: true });
        match (repeat, self.stops.last()) {
            (true, Some(&(end, _))) if end > 0.01 => {
                let start = self.stops[0].0;
                let span = (end - start).max(0.01);
                start + (t - start).rem_euclid(span)
            }
            _ => t,
        }
    }

    /// Sample the gradient at `t` in 0..1 — used to colour a name glyph by glyph.
    pub fn sample(&self, t: f32) -> Rgba {
        self.sample_stops(&self.stops, t)
    }

    pub fn sample_stops(&self, stops: &[(f32, Rgba)], t: f32) -> Rgba {
        if stops.is_empty() {
            return self.color.unwrap_or(rgba_u32(0xFFFFFFFF));
        }
        let t = t.clamp(0.0, 1.0);
        let mut prev = stops[0];
        if t <= prev.0 {
            return prev.1;
        }
        for &stop in &stops[1..] {
            if t <= stop.0 {
                let span = (stop.0 - prev.0).max(f32::EPSILON);
                let f = (t - prev.0) / span;
                return lerp_rgba(prev.1, stop.1, f);
            }
            prev = stop;
        }
        prev.1
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Author {
    pub platform: Platform,
    pub id: String,
    pub login: String,
    pub display_name: SharedString,
    pub color: Option<Rgba>,
    pub badges: Vec<Arc<Badge>>,
    pub paint: Option<Arc<Paint>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Segment {
    Text(SharedString),
    /// An emote, optionally with zero-width emotes stacked on top of it.
    /// `base` is `None` when zero-width emotes appear with nothing to attach to.
    Emote {
        base: Option<Arc<Emote>>,
        overlays: Vec<Arc<Emote>>,
    },
    Mention(SharedString),
    Link(SharedString),
    /// A Twitch cheer (`Cheer100`): its tier's image, then the amount in the tier's colour.
    Cheer { emote: Arc<Emote>, bits: u32, color: Rgba },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MessageKind {
    Chat,
    /// `/me` action — rendered in the user's colour.
    Action,
    /// Twitch "first message in channel".
    FirstMessage,
    /// Subs, raids, gift subs, super chats… `system_text` holds the summary.
    Event { accent: Rgba },
    /// Local / server notices (connected, emote added, timeouts...).
    System,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplyRef {
    pub author: SharedString,
    pub text: SharedString,
    pub parent_id: Option<String>,
    /// First message of the thread, when the platform says (Twitch).
    pub thread_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Platform message id (used for deletions and replies).
    pub id: String,
    pub channel: ChannelKey,
    pub received_at: DateTime<Local>,
    pub author: Option<Author>,
    pub segments: Vec<Segment>,
    pub kind: MessageKind,
    pub reply: Option<ReplyRef>,
    /// Header line for events, e.g. "xQc gifted 5 subs".
    pub system_text: Option<SharedString>,
    /// True when the logged-in user is mentioned.
    pub mentions_me: bool,
    /// Plain text of the message (for copy / reply quoting / search).
    pub plain_text: String,
    pub deleted: AtomicBool,
    /// Loaded from chat history when the channel was opened (drawn faded).
    pub historical: bool,
}

impl ChatMessage {
    /// The same message with other segments.
    pub fn with_segments(&self, segments: Vec<Segment>) -> Self {
        Self {
            id: self.id.clone(),
            channel: self.channel.clone(),
            received_at: self.received_at,
            author: self.author.clone(),
            segments,
            kind: self.kind.clone(),
            reply: self.reply.clone(),
            system_text: self.system_text.clone(),
            mentions_me: self.mentions_me,
            plain_text: self.plain_text.clone(),
            deleted: AtomicBool::new(self.is_deleted()),
            historical: self.historical,
        }
    }

    pub fn system(channel: ChannelKey, text: impl Into<SharedString>) -> Self {
        let text: SharedString = text.into();
        Self {
            id: String::new(),
            channel,
            received_at: Local::now(),
            author: None,
            segments: vec![Segment::Text(text.clone())],
            kind: MessageKind::System,
            reply: None,
            system_text: None,
            mentions_me: false,
            plain_text: text.to_string(),
            deleted: AtomicBool::new(false),
            historical: false,
        }
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted.load(Ordering::Relaxed)
    }

    pub fn mark_deleted(&self) {
        self.deleted.store(true, Ordering::Relaxed);
    }
}

/// Events pushed from a channel's network task to the room that owns it.
#[derive(Debug)]
pub enum ChatEvent {
    Message(Arc<ChatMessage>),
    Status { channel: ChannelKey, status: ConnStatus },
    /// Timeout / ban: hide every message from this user.
    ClearUser { channel: ChannelKey, user_id: String },
    DeleteMessage { channel: ChannelKey, message_id: String },
    ClearChat { channel: ChannelKey },
    /// Channel info (live status, title, avatar...) changed.
    ChannelUpdated(ChannelInfo),
    /// Emotes finished loading: messages shown before that still have them as words.
    EmotesLoaded { channel: ChannelKey },
}

/// Messages the UI asks a connection to send.
#[derive(Debug, Clone)]
pub enum Outgoing {
    /// `reply` describes the message replied to, for the copy of ours shown before (or instead of) the platform's echo.
    Say { text: String, reply_to: Option<String>, reply: Option<ReplyRef> },
}

// ---------------------------------------------------------------------------
// Colour helpers
// ---------------------------------------------------------------------------

pub fn rgba_u32(v: u32) -> Rgba {
    Rgba {
        r: ((v >> 24) & 0xFF) as f32 / 255.0,
        g: ((v >> 16) & 0xFF) as f32 / 255.0,
        b: ((v >> 8) & 0xFF) as f32 / 255.0,
        a: (v & 0xFF) as f32 / 255.0,
    }
}

/// Parse `#RRGGBB` / `#RGB` / `RRGGBB`.
pub fn parse_hex_color(s: &str) -> Option<Rgba> {
    let s = s.trim().trim_start_matches('#');
    let v = match s.len() {
        6 => u32::from_str_radix(s, 16).ok()? << 8 | 0xFF,
        8 => u32::from_str_radix(s, 16).ok()?,
        3 => {
            let mut out = 0u32;
            for c in s.chars() {
                let d = c.to_digit(16)?;
                out = (out << 8) | (d * 17);
            }
            out << 8 | 0xFF
        }
        _ => return None,
    };
    Some(rgba_u32(v))
}

pub fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

fn luminance(c: Rgba) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// Make a user's chosen colour readable on a dark background (Chatterino does
/// the same): lift very dark colours towards white.
pub fn readable_on_dark(c: Rgba) -> Rgba {
    let l = luminance(c);
    if l >= 0.35 {
        c
    } else {
        let t = ((0.35 - l) / 0.35).clamp(0.0, 1.0) * 0.6;
        lerp_rgba(c, rgba_u32(0xFFFFFFFF), t)
    }
}

/// Deterministic fallback colour for users without one.
pub fn fallback_name_color(login: &str) -> Rgba {
    const PALETTE: [u32; 15] = [
        0xFF4A4AFF, 0x5B8DEFFF, 0x3FBF3FFF, 0xB22222FF, 0xFF7F50FF, 0x9ACD32FF, 0xFF6A00FF,
        0x2E8B57FF, 0xDAA520FF, 0xD2691EFF, 0x5F9EA0FF, 0x1E90FFFF, 0xFF69B4FF, 0x8A2BE2FF,
        0x00FF7FFF,
    ];
    let h = login.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    rgba_u32(PALETTE[(h as usize) % PALETTE.len()])
}

#[cfg(test)]
mod paint_tests {
    use super::*;

    fn paint(kind: PaintKind) -> Paint {
        Paint { id: String::new(), name: "".into(), kind, stops: vec![(0.0, rgba_u32(0x000000FF)), (0.5, rgba_u32(0xFFFFFFFF))], color: None, shadows: vec![] }
    }

    #[test]
    fn linear_angle_and_repeat() {
        let p = paint(PaintKind::Linear { angle: 90.0, repeat: false });
        assert!(p.position(0.0, 4.0) < 0.15 && p.position(1.0, 4.0) > 0.85);
        // Top to bottom: every glyph sits mid-gradient.
        let p = paint(PaintKind::Linear { angle: 180.0, repeat: false });
        assert!((p.position(0.0, 4.0) - 0.5).abs() < 0.01 && (p.position(1.0, 4.0) - 0.5).abs() < 0.01);
        // Repeating stops at 0.5 wrap back round.
        let p = paint(PaintKind::Linear { angle: 90.0, repeat: true });
        assert!(p.position(1.0, 4.0) <= 0.5);
    }

    #[test]
    fn radial_from_centre() {
        let p = paint(PaintKind::Radial { repeat: false });
        assert!(p.position(0.5, 4.0) < 0.01);
        assert!(p.position(0.0, 4.0) > 0.8);
    }
}
