//! Runtime theming: colours, fonts, spacing and density.
//!
//! A theme is a small JSON document, so themes can be shared by pasting text
//! or dropping a file into `<config dir>/themes/`. A theme may set
//! `"base": "<another theme>"` and only list what it changes. The active theme
//! file is watched, so editing it updates the app live.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use gpui_kit::{App, Hsla, Rgba, px};
use parking_lot::RwLock;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::model::rgba_u32;

pub const DEFAULT_THEME: &str = "PeepoChat Dark";
/// Follows the OS: PeepoChat Dark or Daylight.
pub const SYSTEM_THEME: &str = "System";

static SYSTEM_DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static FOLLOW_SYSTEM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Record the OS light/dark mode. Returns true if the active theme changed.
pub fn set_system_dark(dark: bool) -> bool {
    use std::sync::atomic::Ordering;
    let was = SYSTEM_DARK.swap(dark, Ordering::Relaxed);
    if was != dark && FOLLOW_SYSTEM.load(Ordering::Relaxed) {
        apply(SYSTEM_THEME);
        return true;
    }
    false
}

pub fn c(v: u32) -> Hsla {
    Hsla::from(rgba_u32(v))
}

pub fn rgba(v: u32) -> Rgba {
    rgba_u32(v)
}

// ---------------------------------------------------------------------------
// Theme document
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    pub author: String,
    pub description: String,
    /// Light themes darken chatter name colours so they stay readable.
    pub light: bool,
    pub colors: Colors,
    pub fonts: Fonts,
    pub layout: Layout,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: DEFAULT_THEME.into(),
            author: "PeepoChat".into(),
            description: String::new(),
            light: false,
            colors: Colors::default(),
            fonts: Fonts::default(),
            layout: Layout::default(),
        }
    }
}

macro_rules! colors {
    ($($(#[$doc:meta])* $name:ident = $default:expr),* $(,)?) => {
        #[derive(Clone, Copy, Debug, Serialize, Deserialize)]
        #[serde(default)]
        pub struct Colors {
            $($(#[$doc])* #[serde(with = "hex")] pub $name: u32,)*
        }
        impl Default for Colors {
            fn default() -> Self { Self { $($name: $default,)* } }
        }
    };
}

colors! {
    /// Chat background.
    bg = 0x0F1013FF,
    /// Sidebar and title bar.
    panel = 0x15161AFF,
    /// Cards, popovers, buttons.
    elevated = 0x1C1E23FF,
    elevated_2 = 0x24262DFF,
    border = 0x2A2D35FF,
    border_soft = 0x22242BFF,
    text = 0xE7E8ECFF,
    text_dim = 0xB9BCC6FF,
    muted = 0x81858FFF,
    faint = 0x5B5F69FF,
    // Spring green, the accent of the original PeepoChat (Nuxt UI's dark-mode shade, 400).
    accent = 0x33F594FF,
    accent_soft = 0x33F59426,
    /// Text drawn on top of `accent`.
    on_accent = 0x0B0B10FF,
    hover = 0xFFFFFF0A,
    row_alt = 0xFFFFFF04,
    row_separator = 0xFFFFFF08,
    mention_bg = 0xFF4D6D1F,
    mention_bar = 0xFF4D6DFF,
    mention_text = 0xB2FFD7FF,
    first_msg_bg = 0x3BD67F14,
    first_msg_bar = 0x3BD67FFF,
    live = 0xFF3B47FF,
    live_text = 0xFF8A92FF,
    success = 0x3BD67FFF,
    warning = 0xF5B941FF,
    danger = 0xFF5A5AFF,
    link = 0x7FB2FFFF,
    chip_bg = 0x22252CFF,
    chip_border = 0x30343DFF,
    timestamp = 0x5B5F69FF,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Fonts {
    pub ui: String,
    pub chat: String,
    pub mono: String,
}

impl Default for Fonts {
    fn default() -> Self {
        Self { ui: ".SystemUIFont".into(), chat: ".SystemUIFont".into(), mono: "Consolas".into() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub ui_font_size: f32,
    pub chat_font_size: f32,
    /// Multiple of the chat font size.
    pub line_height: f32,
    pub row_padding_x: f32,
    pub row_padding_y: f32,
    /// Horizontal gap between words, badges and emotes.
    pub inline_gap: f32,
    pub emote_height: f32,
    pub badge_size: f32,
    pub radius: f32,
    pub sidebar_width: f32,
    pub sidebar_compact_width: f32,
    pub avatar_size: f32,
    pub titlebar_height: f32,
    pub header_height: f32,
    pub alternate_rows: bool,
    pub row_separators: bool,
    pub bold_names: bool,
    pub colon_after_name: bool,
    /// chrono format string for message timestamps.
    pub timestamp_format: Option<String>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            ui_font_size: 13.0,
            chat_font_size: 14.0,
            line_height: 1.45,
            row_padding_x: 6.0,
            row_padding_y: 2.5,
            inline_gap: 4.0,
            emote_height: 28.0,
            badge_size: 18.0,
            radius: 8.0,
            sidebar_width: 220.0,
            sidebar_compact_width: 56.0,
            avatar_size: 36.0,
            titlebar_height: 34.0,
            header_height: 36.0,
            alternate_rows: true,
            row_separators: false,
            bold_names: true,
            colon_after_name: true,
            timestamp_format: None,
        }
    }
}

// Layout holds an Option<String>, so it can't be Copy; keep the hot path cheap.
impl Layout {
    pub fn timestamp_format(&self) -> &str {
        self.timestamp_format.as_deref().unwrap_or("%H:%M")
    }
}

pub(crate) mod hex {
    use super::*;

    pub fn serialize<S: Serializer>(v: &u32, s: S) -> Result<S::Ok, S::Error> {
        if v & 0xFF == 0xFF {
            s.serialize_str(&format!("#{:06X}", v >> 8))
        } else {
            s.serialize_str(&format!("#{v:08X}"))
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        let s = String::deserialize(d)?;
        parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid colour {s:?} (use #RRGGBB or #RRGGBBAA)")))
    }

    pub fn parse(s: &str) -> Option<u32> {
        let h = s.trim().trim_start_matches('#');
        let expand = |h: &str| h.chars().flat_map(|c| [c, c]).collect::<String>();
        let full = match h.len() {
            3 => expand(h) + "FF",
            4 => expand(h),
            6 => format!("{h}FF"),
            8 => h.to_string(),
            _ => return None,
        };
        u32::from_str_radix(&full, 16).ok()
    }
}

// ---------------------------------------------------------------------------
// Built-in themes
// ---------------------------------------------------------------------------

pub fn builtin() -> Vec<Theme> {
    let dark = Theme::default();

    let mut midnight = dark.clone();
    midnight.name = "Midnight".into();
    midnight.description = "Pure black for OLED screens".into();
    midnight.colors = Colors {
        bg: 0x000000FF,
        panel: 0x08080AFF,
        elevated: 0x121215FF,
        elevated_2: 0x1A1A1FFF,
        border: 0x232329FF,
        border_soft: 0x16161BFF,
        row_alt: 0xFFFFFF05,
        accent: 0x33F594FF,
        accent_soft: 0x33F59426,
        mention_text: 0xB2FFD7FF,
        ..Colors::default()
    };

    let mut classic = dark.clone();
    classic.name = "Classic Compact".into();
    classic.description = "Dense rows in the spirit of Chatterino".into();
    classic.colors = Colors {
        bg: 0x111111FF,
        panel: 0x1A1A1AFF,
        elevated: 0x222222FF,
        elevated_2: 0x2B2B2BFF,
        border: 0x333333FF,
        border_soft: 0x262626FF,
        row_alt: 0xFFFFFF07,
        accent: 0x33F594FF,
        accent_soft: 0x33F59426,
        mention_text: 0xB2FFD7FF,
        timestamp: 0x7A7A7AFF,
        ..Colors::default()
    };
    classic.layout = Layout {
        chat_font_size: 13.0,
        line_height: 1.35,
        row_padding_x: 4.0,
        row_padding_y: 1.0,
        inline_gap: 3.0,
        badge_size: 18.0,
        radius: 3.0,
        sidebar_width: 190.0,
        sidebar_compact_width: 48.0,
        avatar_size: 28.0,
        titlebar_height: 30.0,
        header_height: 30.0,
        ..Layout::default()
    };

    let mut daylight = dark.clone();
    daylight.name = "Daylight".into();
    daylight.description = "Light theme".into();
    daylight.light = true;
    daylight.colors = Colors {
        bg: 0xFAFAFBFF,
        panel: 0xF0F1F4FF,
        elevated: 0xFFFFFFFF,
        elevated_2: 0xE7E8ECFF,
        border: 0xD6D8DEFF,
        border_soft: 0xE3E5EAFF,
        text: 0x17181CFF,
        text_dim: 0x3A3D45FF,
        muted: 0x6A6E78FF,
        faint: 0x9A9EA8FF,
        // A deeper spring green: the bright one is hard to read on white, and so is white text on green.
        accent: 0x01B85DFF,
        accent_soft: 0x01B85D22,
        on_accent: 0x0B0B10FF,
        hover: 0x0000000A,
        row_alt: 0x00000005,
        row_separator: 0x0000000A,
        mention_bg: 0xFF4D6D1A,
        mention_text: 0x05904CFF,
        first_msg_bg: 0x1FAF5F14,
        live_text: 0xD1293AFF,
        link: 0x2D6FD6FF,
        chip_bg: 0xF1F2F5FF,
        chip_border: 0xDADCE2FF,
        timestamp: 0x9A9EA8FF,
        ..Colors::default()
    };

    vec![dark, midnight, classic, daylight]
}

// ---------------------------------------------------------------------------
// Active theme
// ---------------------------------------------------------------------------

struct Active {
    theme: Arc<Theme>,
    file: Option<(PathBuf, Option<SystemTime>)>,
}

fn active() -> &'static RwLock<Active> {
    static ACTIVE: OnceLock<RwLock<Active>> = OnceLock::new();
    ACTIVE.get_or_init(|| RwLock::new(Active { theme: Arc::new(for_platform(Theme::default())), file: None }))
}

fn set_active(theme: Theme, file: Option<(PathBuf, Option<SystemTime>)>) {
    *active().write() = Active { theme: Arc::new(for_platform(theme)), file };
}

/// The browser has only the fonts the app brings (see `main.rs`): (ui and chat, mono).
static WEB_FONTS: OnceLock<(String, String)> = OnceLock::new();

/// Called once in the browser, after the bundled fonts are registered.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub fn set_web_fonts(ui: String, mono: String) {
    let _ = WEB_FONTS.set((ui, mono));
    let theme = (*th()).clone();
    let file = active().read().file.clone();
    set_active(theme, file);
}

/// A theme's fonts, swapped for bundled ones where the system's can't be used.
fn for_platform(mut theme: Theme) -> Theme {
    if let Some((ui, mono)) = WEB_FONTS.get() {
        theme.fonts.ui = ui.clone();
        theme.fonts.chat = ui.clone();
        theme.fonts.mono = mono.clone();
    }
    theme
}

/// The active theme.
pub fn th() -> Arc<Theme> {
    active().read().theme.clone()
}

/// The active palette (cheap copy).
pub fn pal() -> Colors {
    active().read().theme.colors
}

/// The active spacing / size settings.
pub fn lay() -> Layout {
    let mut l = active().read().theme.layout.clone();
    let z = zoom();
    if z != 1.0 {
        l.chat_font_size *= z;
        l.emote_height *= z;
        l.badge_size *= z;
    }
    l
}

static ZOOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3F80_0000); // 1.0

/// Chat zoom (Ctrl+= / Ctrl+- / Ctrl+0), on top of the theme's sizes.
pub fn zoom() -> f32 {
    f32::from_bits(ZOOM.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn set_zoom(z: f32) {
    ZOOM.store(z.clamp(0.5, 3.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// Make a chatter's name colour readable on the active background.
pub fn name_color(color: Rgba) -> Rgba {
    if !active().read().theme.light {
        return color;
    }
    let lum = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    if lum <= 0.45 {
        return color;
    }
    let k = 0.45 / lum;
    Rgba { r: color.r * k, g: color.g * k, b: color.b * k, a: color.a }
}

/// Where custom themes live: a folder on the desktop. In the browser this is
/// `themes/`, and each theme is a `localStorage` entry under that name (see
/// [`files`]).
pub fn themes_dir() -> PathBuf {
    #[cfg(target_family = "wasm")]
    return PathBuf::from("themes");
    #[cfg(not(target_family = "wasm"))]
    crate::config::config_dir().join("themes")
}

/// Theme files: real files on the desktop, `localStorage` entries named by
/// their path in the browser. Everything above works the same on both.
pub mod files {
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    #[cfg(not(target_family = "wasm"))]
    pub fn list(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
        files.sort();
        files
    }

    #[cfg(target_family = "wasm")]
    pub fn list(dir: &Path) -> Vec<PathBuf> {
        crate::store::list(&key(dir)).into_iter().filter(|k| k.ends_with(".json")).map(PathBuf::from).collect()
    }

    pub fn read(path: &Path) -> anyhow::Result<String> {
        #[cfg(not(target_family = "wasm"))]
        return Ok(std::fs::read_to_string(path)?);
        #[cfg(target_family = "wasm")]
        crate::store::read(&key(path)).ok_or_else(|| anyhow::anyhow!("no such theme"))
    }

    pub fn write(path: &Path, json: &str) -> anyhow::Result<()> {
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            return Ok(std::fs::write(path, json)?);
        }
        #[cfg(target_family = "wasm")]
        {
            // store::write logs failures; themes report them instead.
            let storage = web_sys::window().and_then(|w| w.local_storage().ok().flatten()).ok_or_else(|| anyhow::anyhow!("this browser has no localStorage"))?;
            storage
                .set_item(&format!("peepochat/{}", key(path)), json)
                .map_err(|_| anyhow::anyhow!("the browser's storage for this site is full"))
        }
    }

    pub fn remove(path: &Path) -> anyhow::Result<()> {
        #[cfg(not(target_family = "wasm"))]
        return Ok(std::fs::remove_file(path)?);
        #[cfg(target_family = "wasm")]
        crate::store::remove(&key(path))
    }

    /// When the file last changed, to reload it live. Nothing else edits the
    /// browser's copies, so there it is always `None`.
    pub fn modified(path: &Path) -> Option<SystemTime> {
        #[cfg(not(target_family = "wasm"))]
        return std::fs::metadata(path).and_then(|m| m.modified()).ok();
        #[cfg(target_family = "wasm")]
        {
            let _ = path;
            None
        }
    }

    #[cfg(target_family = "wasm")]
    fn key(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }
}

pub struct ThemeEntry {
    pub name: String,
    pub author: String,
    pub description: String,
    pub path: Option<PathBuf>,
}

/// Built-in themes followed by the files in the themes folder.
pub fn list() -> Vec<ThemeEntry> {
    let mut out: Vec<ThemeEntry> = vec![ThemeEntry {
        name: SYSTEM_THEME.into(),
        author: String::new(),
        description: if cfg!(target_family = "wasm") { "Matches your system: PeepoChat Dark or Daylight" } else { "Matches Windows: PeepoChat Dark or Daylight" }.into(),
        path: None,
    }];
    out.extend(builtin()
        .into_iter()
        .map(|t| ThemeEntry { name: t.name, author: t.author, description: t.description, path: None }));
    for path in files::list(&themes_dir()) {
        match load_file(&path) {
            Ok(t) => out.push(ThemeEntry { name: t.name, author: t.author, description: t.description, path: Some(path) }),
            Err(err) => log::warn!("theme {}: {err:#}", path.display()),
        }
    }
    out
}

fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// Parse a theme document. `"base"` picks the theme it extends (default:
/// PeepoChat Dark, or Daylight when `"light": true`).
pub fn parse(json: &str) -> anyhow::Result<Theme> {
    // Notepad and PowerShell can save files with a byte-order mark, which JSON parsers reject.
    let over: Value = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
    let base_name = over.get("base").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
        if over.get("light").and_then(Value::as_bool) == Some(true) { "Daylight".into() } else { DEFAULT_THEME.into() }
    });
    let base = builtin().into_iter().find(|t| t.name.eq_ignore_ascii_case(&base_name)).unwrap_or_default();
    let mut doc = serde_json::to_value(&base)?;
    merge(&mut doc, over);
    if let Value::Object(map) = &mut doc {
        map.remove("base");
    }
    let mut theme: Theme = serde_json::from_value(doc)?;
    if theme.name.trim().is_empty() {
        theme.name = "Untitled theme".into();
    }
    Ok(theme)
}

fn load_file(path: &Path) -> anyhow::Result<Theme> {
    let json = files::read(path)?;
    let mut t = parse(&json)?;
    // A custom theme's own author and description only, not the ones of the theme it builds on.
    let own: Value = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
    let field = |k: &str| own.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    t.author = field("author");
    t.description = field("description");
    Ok(t)
}

fn mtime(path: &Path) -> Option<SystemTime> {
    files::modified(path)
}

/// Switch to the named theme (built-in or file). Returns false if not found.
pub fn apply(name: &str) -> bool {
    use std::sync::atomic::Ordering;
    let follow = name == SYSTEM_THEME;
    FOLLOW_SYSTEM.store(follow, Ordering::Relaxed);
    if follow {
        let pick = if SYSTEM_DARK.load(Ordering::Relaxed) { DEFAULT_THEME } else { "Daylight" };
        let theme = builtin().into_iter().find(|t| t.name == pick).unwrap_or_default();
        set_active(theme, None);
        crate::config::config().write().settings.theme = SYSTEM_THEME.to_string();
        return true;
    }
    for entry in list() {
        if entry.name != name {
            continue;
        }
        let (theme, file) = match &entry.path {
            None => match builtin().into_iter().find(|t| t.name == name) {
                Some(t) => (t, None),
                None => continue,
            },
            Some(p) => match load_file(p) {
                Ok(t) => (t, Some((p.clone(), mtime(p)))),
                Err(_) => continue,
            },
        };
        set_active(theme, file);
        crate::config::config().write().settings.theme = name.to_string();
        return true;
    }
    false
}

/// Load the theme chosen in settings.
pub fn init() {
    let name = crate::config::config().read().settings.theme.clone();
    if !apply(&name) {
        apply(SYSTEM_THEME);
    }
}

/// Reload the active theme if its file changed on disk. Returns true if it did.
pub fn poll_reload() -> bool {
    let (path, seen) = match &active().read().file {
        Some((p, t)) => (p.clone(), *t),
        None => return false,
    };
    let now = mtime(&path);
    if now == seen {
        return false;
    }
    match load_file(&path) {
        Ok(theme) => {
            set_active(theme, Some((path, now)));
            true
        }
        Err(err) => {
            log::warn!("theme {}: {err:#}", path.display());
            if let Some((_, t)) = &mut active().write().file {
                *t = now;
            }
            false
        }
    }
}

/// The active theme as shareable JSON.
pub fn export_current() -> String {
    serde_json::to_string_pretty(&*th()).unwrap_or_default()
}

fn file_name_for(name: &str) -> String {
    let slug: String = name.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    format!("{}.json", slug.trim_matches('-'))
}

pub(crate) fn unique_name(base: &str) -> String {
    let taken: Vec<String> = list().into_iter().map(|e| e.name).collect();
    if !taken.iter().any(|t| t == base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken.contains(n)).unwrap()
}

pub(crate) fn write_theme(theme: &Theme) -> anyhow::Result<PathBuf> {
    let path = themes_dir().join(file_name_for(&theme.name));
    files::write(&path, &serde_json::to_string_pretty(theme)?)?;
    Ok(path)
}

/// Import a pasted theme, save it to the themes folder and switch to it.
pub fn import(json: &str) -> anyhow::Result<String> {
    let mut theme = parse(json)?;
    if builtin().iter().any(|b| b.name == theme.name) {
        theme.name = unique_name(&format!("{} (imported)", theme.name));
    }
    write_theme(&theme)?;
    apply(&theme.name);
    Ok(theme.name)
}

/// Save an editable copy of the active theme and switch to it. Edits to the
/// file show up live.
pub fn customize() -> anyhow::Result<PathBuf> {
    let mut theme = (*th()).clone();
    if active().read().file.is_none() {
        theme.name = unique_name(&format!("{} (custom)", theme.name));
        theme.author = String::new();
    }
    let path = write_theme(&theme)?;
    apply(&theme.name);
    Ok(path)
}

/// Push our palette into GPUI Kit so its widgets (inputs, title bar) match.
pub fn sync_kit(cx: &mut App) {
    let t = th();
    let k = gpui_kit::component::Theme::global_mut(cx);
    let p = &t.colors;
    k.background = c(p.bg);
    k.foreground = c(p.text);
    k.border = c(p.border);
    k.input = c(p.border);
    k.primary = c(p.accent);
    k.primary_foreground = c(p.on_accent);
    k.ring = c(p.accent);
    k.caret = c(p.text);
    k.selection = c(p.accent_soft);
    k.muted_foreground = c(p.muted);
    k.popover = c(p.elevated);
    k.popover_foreground = c(p.text);
    k.secondary = c(p.elevated);
    k.secondary_hover = c(p.elevated_2);
    k.secondary_active = c(p.border);
    k.secondary_foreground = c(p.text);
    k.accent = c(p.elevated_2);
    k.accent_foreground = c(p.text);
    k.danger = c(0xE81123FF);
    k.list_active = c(p.accent_soft);
    k.scrollbar_thumb = c(p.border);
    k.title_bar = c(p.panel);
    k.title_bar_border = c(p.border_soft);
    k.font_family = t.fonts.ui.clone().into();
    k.font_size = px(t.layout.ui_font_size);
    k.mono_font_family = t.fonts.mono.clone().into();
    k.radius = px(t.layout.radius);
    k.radius_lg = px(t.layout.radius + 4.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_theme_extends_base() {
        let t = parse(r##"{"name":"Mine","base":"Classic Compact","colors":{"accent":"#FF0000"},"layout":{"chat_font_size":12}}"##).unwrap();
        assert_eq!(t.name, "Mine");
        assert_eq!(t.colors.accent, 0xFF0000FF);
        assert_eq!(t.colors.bg, 0x111111FF);
        assert_eq!(t.layout.chat_font_size, 12.0);
        assert_eq!(t.layout.row_padding_y, 1.0);
    }

    #[test]
    fn roundtrip() {
        for t in builtin() {
            let json = serde_json::to_string(&t).unwrap();
            let back = parse(&json).unwrap();
            assert_eq!(back.colors.bg, t.colors.bg);
            assert_eq!(back.colors.accent_soft, t.colors.accent_soft);
        }
        assert_eq!(hex::parse("#abc"), Some(0xAABBCCFF));
    }
}
