//! Menus and dialogs in borderless windows of their own, so they can reach past the app window.
//!
//! A pop-up is a transparent window over the usable area of the display it
//! opens on, with the content drawn at its anchor. A click anywhere else in it
//! closes it, as with a native context menu. On macOS the window is a
//! non-activating panel, so the app window keeps focus unless the pop-up needs
//! the keyboard. On Windows clicking it activates it, so closing hands
//! activation back.
//!
//! Browsers have no windows to open, so there the pop-up is drawn over the
//! owner window instead, by the layer its root adds with [`layer`].

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    AnyElement, AnyView, AnyWindowHandle, App, Bounds, Context, Entity, FocusHandle, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Pixels, Point, Render, SharedString, Size, Styled, Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
    div, prelude::*, px,
};

use crate::ui::theme::*;

/// Where a pop-up's content goes, in pop-up coordinates.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// The point the pop-up was opened at.
    pub anchor: Point<Pixels>,
    /// The owner window's area.
    pub owner: Bounds<Pixels>,
    /// The size of the whole pop-up area.
    pub area: Size<Pixels>,
}

/// Draws a pop-up's content.
type Content = Rc<dyn Fn(Place, &mut Window, &mut App) -> AnyElement>;

/// How a pop-up behaves besides its content.
#[derive(Default)]
pub struct Options {
    /// Take the keyboard and focus this.
    pub focus: Option<FocusHandle>,
    /// Runs once the pop-up has closed, however that happened.
    pub on_close: Option<Box<dyn FnOnce(&mut App)>>,
}

struct Open {
    /// The pop-up window, or the owner window when drawn inside it.
    popup: AnyWindowHandle,
    /// The window the pop-up belongs to.
    owner: AnyWindowHandle,
    /// The content view when drawn inside the owner window.
    inline: Option<Entity<Popup>>,
    on_close: Option<Box<dyn FnOnce(&mut App)>>,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Closes pop-ups on Esc, in whichever window has the keyboard.
    static ESCAPE: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

/// Pop-ups are drawn in the owner window where no other windows can be opened.
const INLINE: bool = cfg!(target_family = "wasm");

/// Whether a pop-up is showing.
pub fn is_open() -> bool {
    OPEN.with(|o| !o.borrow().is_empty())
}

/// Whether tooltips in `window` would cover a pop-up over it. The pop-up's own still show.
pub fn covers(window: &Window) -> bool {
    !INLINE && is_open() && !is_popup(window.window_handle())
}

fn is_popup(window: AnyWindowHandle) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|p| p.popup == window && p.inline.is_none()))
}

/// Whether a pop-up's window has the keyboard. Asks the pop-ups themselves, as
/// `App::active_window` leaves out panels on macOS.
pub fn has_keyboard(cx: &mut App) -> bool {
    let popups: Vec<_> = OPEN.with(|o| o.borrow().iter().filter(|p| p.inline.is_none()).map(|p| p.popup).collect());
    // One that can't be asked is busy handling input.
    popups.into_iter().any(|p| p.update(cx, |_, window, _| window.is_window_active()).unwrap_or(true))
}

/// Show a menu at `at` (in `owner`'s coordinates), closing any other pop-up.
pub fn open(owner: &Window, at: Point<Pixels>, cx: &mut App, content: impl Fn(Place, &mut Window, &mut App) -> AnyElement + 'static) {
    open_with(owner, at, Options::default(), cx, content);
}

/// Show a pop-up at `at` (in `owner`'s coordinates), closing any other pop-up.
/// It opens once the current update is done, so its content can read whatever opened it.
pub fn open_with(owner: &Window, at: Point<Pixels>, options: Options, cx: &mut App, content: impl Fn(Place, &mut Window, &mut App) -> AnyElement + 'static) {
    let content: Content = Rc::new(content);
    let owner_handle = owner.window_handle();
    let Options { focus, on_close } = options;
    if INLINE {
        let size = owner.viewport_size();
        let place = Place { anchor: at, owner: Bounds::new(Point::default(), size), area: size };
        cx.defer(move |cx| {
            close_now(cx);
            listen_for_escape(cx);
            let view = cx.new(|_| Popup { place, content, was_active: false, _sub: None });
            OPEN.with(|o| o.borrow_mut().push(Open { popup: owner_handle, owner: owner_handle, inline: Some(view), on_close }));
            let _ = owner_handle.update(cx, |_, window, cx| {
                if let Some(focus) = &focus {
                    focus.focus(window, cx);
                }
                window.refresh();
            });
        });
        return;
    }
    let owner_bounds = owner.bounds();
    let screen_at = owner_bounds.origin + at;
    let displays = cx.displays();
    let Some(display) = displays.iter().find(|d| d.bounds().contains(&screen_at)).or_else(|| displays.first()).cloned() else {
        return;
    };
    let area = display.visible_bounds();
    let place = Place {
        anchor: screen_at - area.origin,
        owner: Bounds::new(owner_bounds.origin - area.origin, owner_bounds.size),
        area: area.size,
    };
    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(area)),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: Some(display.id()),
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    cx.defer(move |cx| {
        close_now(cx);
        listen_for_escape(cx);
        let mut on_close = Some(on_close);
        cx.open_window(window_options, move |window, cx| {
            OPEN.with(|o| o.borrow_mut().push(Open { popup: window.window_handle(), owner: owner_handle, inline: None, on_close: on_close.take().flatten() }));
            if let Some(focus) = &focus {
                window.activate_window();
                focus.focus(window, cx);
            }
            cx.new(|cx| Popup::new(place, content, window, cx))
        })
        .detach_and_log_err(cx);
    });
}

fn listen_for_escape(cx: &mut App) {
    let escape = cx.intercept_keystrokes(|ev, _, cx| {
        if ev.keystroke.key == "escape" && is_open() {
            cx.stop_propagation();
            close_all(cx);
        }
    });
    ESCAPE.with(|e| *e.borrow_mut() = Some(escape));
}

/// Close every pop-up once the current event is handled.
pub fn close_all(cx: &mut App) {
    if is_open() {
        cx.defer(close_now);
    }
}

fn close_now(cx: &mut App) {
    ESCAPE.with(|e| e.borrow_mut().take());
    // A pop-up that took the keyboard gives it back to its window.
    let had_keyboard = has_keyboard(cx);
    let open = OPEN.with(|o| std::mem::take(&mut *o.borrow_mut()));
    let Some(first) = open.first() else { return };
    let refocus = had_keyboard.then_some(first.owner);
    for p in open {
        if p.inline.is_some() {
            let _ = p.owner.update(cx, |_, window, _| window.refresh());
        } else {
            let _ = p.popup.update(cx, |_, window, _| window.remove_window());
        }
        if let Some(f) = p.on_close {
            cx.defer(f);
        }
    }
    if let Some(owner) = refocus {
        let _ = owner.update(cx, |_, window, _| window.activate_window());
    }
}

/// The app window lost activation. Close pop-ups unless one of them took it.
pub fn owner_deactivated(cx: &mut App) {
    if !is_open() || INLINE {
        return;
    }
    cx.spawn(async move |cx| {
        // Activation moves between windows in two steps; let both land.
        cx.background_executor().timer(Duration::from_millis(120)).await;
        let _ = cx.update(|cx| {
            if !has_keyboard(cx) {
                close_now(cx);
            }
        });
    })
    .detach();
}

/// The pop-up drawn inside `window`, for its root to add last. Only used where
/// pop-ups can't have windows of their own.
pub fn layer(window: &Window) -> Option<AnyElement> {
    let handle = window.window_handle();
    let view = OPEN.with(|o| o.borrow().iter().find(|p| p.owner == handle).and_then(|p| p.inline.clone()))?;
    Some(gpui_kit::deferred(div().absolute().inset_0().child(AnyView::from(view))).with_priority(3).into_any_element())
}

/// Dims the owner window under a dialog.
pub fn dim(place: Place) -> impl IntoElement {
    div()
        .absolute()
        .left(place.owner.origin.x)
        .top(place.owner.origin.y)
        .w(place.owner.size.width)
        .h(place.owner.size.height)
        .rounded(px(if cfg!(target_os = "macos") { 10. } else { 0. }))
        .bg(c(0x00000099))
}

/// Centers `child` on the owner window. Where the window is smaller than
/// `size`, the box grows around the window's middle and moves as little as
/// needed to stay on screen.
pub fn centered(place: Place, size: Size<Pixels>, child: impl IntoElement) -> impl IntoElement {
    let fit = |start: Pixels, len: Pixels, want: Pixels, total: Pixels| {
        let full = len.max(want).min(total);
        let from = (start + len / 2. - full / 2.).min(total - full).max(px(0.));
        (from, full)
    };
    let o = place.owner;
    let (x, w) = fit(o.origin.x, o.size.width, size.width, place.area.width);
    let (y, h) = fit(o.origin.y, o.size.height, size.height, place.area.height);
    div().absolute().left(x).top(y).w(w).h(h).flex().items_center().justify_center().p_2().child(child)
}

struct Popup {
    place: Place,
    content: Content,
    /// Set once the pop-up was activated; losing activation then closes it.
    was_active: bool,
    _sub: Option<Subscription>,
}

impl Popup {
    fn new(place: Place, content: Content, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                close_all(cx);
            }
        });
        Self { place, content, was_active: false, _sub: Some(sub) }
    }
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = |_: &gpui_kit::MouseDownEvent, _: &mut Window, cx: &mut App| close_all(cx);
        div()
            .id("popup")
            .size_full()
            .occlude()
            .text_color(c(pal().text))
            .text_size(px(lay().ui_font_size))
            .font_family(SharedString::from(th().fonts.ui.clone()))
            .on_mouse_down(MouseButton::Left, close)
            .on_mouse_down(MouseButton::Right, close)
            .on_mouse_down(MouseButton::Middle, close)
            .child(crate::ui::autoscroll::watch(window))
            .child((self.content)(self.place, window, cx))
    }
}
