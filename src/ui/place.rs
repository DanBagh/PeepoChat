//! Where windows open: the main window where it was left, the others on its monitor.
//!
//! Every window names its monitor. Without one the toolkit assumes the active window's, and a position on another monitor
//! then counts as off screen and is swapped for a default window about 1536x1095 in size.

use std::cell::RefCell;
use std::path::PathBuf;

use gpui_kit::*;
use serde::{Deserialize, Serialize};

/// The main window's size and position, kept in `window.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    maximized: bool,
    /// The monitor's id, which stays the same between runs.
    display: Option<String>,
}

#[derive(Default)]
struct State {
    main: Option<Saved>,
    /// How far the position a window opens at is from where it then says it is (the toolkit counts a frame at the top that isn't there).
    frame: Point<Pixels>,
    unsaved: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Smallest main window.
pub const MIN_WIDTH: f32 = 300.;
pub const MIN_HEIGHT: f32 = 320.;

/// macOS counts positions from the corner of the window's own monitor, the others from the primary one's.
const PER_DISPLAY: bool = cfg!(target_os = "macos");

fn path() -> PathBuf {
    crate::config::config_dir().join("window.json")
}

fn display_name(d: &dyn PlatformDisplay) -> Option<String> {
    d.uuid().ok().map(|u| u.to_string())
}

/// The main window's bounds and monitor: as it was left, or centred the first time or when that monitor is gone.
pub fn main_window(cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let saved = std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str::<Saved>(&s).ok());
    if let Some(s) = saved.filter(|s| s.width.is_finite() && s.height.is_finite()) {
        let bounds = Bounds::new(point(px(s.x), px(s.y)), size(px(s.width.max(MIN_WIDTH)), px(s.height.max(MIN_HEIGHT))));
        let displays = cx.displays();
        let named = displays.iter().find(|d| s.display.is_some() && display_name(d.as_ref()) == s.display && d.bounds().contains(&bounds.center()));
        let display = named.or_else(|| displays.iter().find(|d| !PER_DISPLAY && d.bounds().contains(&bounds.center())));
        if let Some(d) = display {
            let id = d.id();
            STATE.with(|st| st.borrow_mut().main = Some(s.clone()));
            return (if s.maximized { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) }, Some(id));
        }
    }
    let id = cx.primary_display().map(|d| d.id());
    (WindowBounds::Windowed(Bounds::centered(id, size(px(1180.), px(780.)), cx)), id)
}

/// Note where the main window is now; `save` writes it down.
pub fn remember(window: &Window, cx: &App) {
    // The browser keeps its own window.
    if cfg!(target_family = "wasm") {
        return;
    }
    let (bounds, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (unsnapped(b, window.bounds()), false),
        WindowBounds::Maximized(b) => (b, true),
        WindowBounds::Fullscreen(b) => (b, false),
    };
    let display = window.display(cx);
    // A minimized window reports a place off every screen, or no size.
    let on_screen = PER_DISPLAY || cx.displays().iter().any(|d| d.bounds().contains(&bounds.center()));
    if !on_screen || f32::from(bounds.size.width) < MIN_WIDTH - 1. || f32::from(bounds.size.height) < MIN_HEIGHT - 1. {
        return;
    }
    let now = Saved {
        x: bounds.origin.x.into(),
        y: bounds.origin.y.into(),
        width: bounds.size.width.into(),
        height: bounds.size.height.into(),
        maximized,
        display: display.and_then(|d| display_name(d.as_ref())),
    };
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        if st.main.as_ref() != Some(&now) {
            st.main = Some(now);
            st.unsaved = true;
        }
    });
}

/// Where to open a window so it lands where it is now. `restore` is the toolkit's answer, which for a window snapped to a
/// screen edge is where it was before; `now` is what's on screen.
fn unsnapped(restore: Bounds<Pixels>, now: Bounds<Pixels>) -> Bounds<Pixels> {
    let off = restore.origin - now.origin;
    let near = |v: Pixels| f32::from(v).abs() < 100.;
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        if restore.size == now.size && near(off.x) && near(off.y) {
            st.frame = off;
            return restore;
        }
        Bounds::new(now.origin + st.frame, now.size)
    })
}

/// Write the main window's place down if it changed.
pub fn save() {
    let Some(place) = STATE.with(|st| {
        let mut st = st.borrow_mut();
        std::mem::take(&mut st.unsaved).then(|| st.main.clone()).flatten()
    }) else {
        return;
    };
    let _ = std::fs::create_dir_all(crate::config::config_dir());
    let tmp = path().with_extension("json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(&place) {
        if let Err(err) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, path())) {
            log::error!("could not save the window's place: {err}");
        }
    }
}

/// A new window of `size` in the middle of the main window's monitor.
pub fn centered(size: Size<Pixels>, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let name = STATE.with(|st| st.borrow().main.as_ref().and_then(|m| m.display.clone()));
    let on_main = name.and_then(|n| cx.displays().into_iter().find(|d| display_name(d.as_ref()).as_ref() == Some(&n)));
    let id = on_main.or_else(|| cx.primary_display()).map(|d| d.id());
    (WindowBounds::Windowed(Bounds::centered(id, size, cx)), id)
}

/// A new window of `size` around `at` (in `from`'s coordinates), inside the monitor `at` is on.
/// Like Chatterino's user card, the pointer ends up a third in from the left and a fifth down.
pub fn around(from: &Window, at: Point<Pixels>, size: Size<Pixels>, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let at = from.bounds().origin + at;
    let display = if PER_DISPLAY { None } else { cx.displays().into_iter().find(|d| d.bounds().contains(&at)) };
    let display = display.or_else(|| from.display(cx)).or_else(|| cx.primary_display());
    let origin = at - point(size.width / 3., size.height / 5.);
    let origin = display.as_ref().map_or(origin, |d| keep_inside(origin, size, d.visible_bounds()));
    (WindowBounds::Windowed(Bounds::new(origin, size)), display.map(|d| d.id()))
}

/// Move `origin` so a window of `size` stays inside `area`.
fn keep_inside(origin: Point<Pixels>, size: Size<Pixels>, area: Bounds<Pixels>) -> Point<Pixels> {
    point(origin.x.min(area.right() - size.width).max(area.left()), origin.y.min(area.bottom() - size.height).max(area.top()))
}

#[cfg(test)]
mod tests {
    use super::{Bounds, keep_inside, point, px, size, unsnapped};

    #[test]
    fn snapped_windows_reopen_where_they_are() {
        let b = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        // Not snapped: the toolkit's own answer, 4 px lower than the window says it is.
        assert_eq!(unsnapped(b(100., 54., 400., 700.), b(100., 50., 400., 700.)), b(100., 54., 400., 700.));
        // Then snapped to the edge of the second monitor.
        assert_eq!(unsnapped(b(100., 54., 400., 700.), b(1921., 0., 359., 1031.)), b(1921., 4., 359., 1031.));
    }

    #[test]
    fn cards_stay_on_their_monitor() {
        // The second of two monitors side by side, with a taskbar.
        let area = Bounds::new(point(px(1920.), px(0.)), size(px(1920.), px(1040.)));
        let card = size(px(380.), px(440.));
        assert_eq!(keep_inside(point(px(1800.), px(-20.)), card, area), point(px(1920.), px(0.)));
        assert_eq!(keep_inside(point(px(3700.), px(900.)), card, area), point(px(3460.), px(600.)));
        assert_eq!(keep_inside(point(px(2000.), px(100.)), card, area), point(px(2000.), px(100.)));
    }
}
