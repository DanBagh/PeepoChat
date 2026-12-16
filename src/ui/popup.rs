//! Menus in borderless windows of their own, so they can reach past the app window.
//!
//! A pop-up is a transparent window over the usable area of the display the
//! menu opens on, with the menu drawn at its anchor. A click anywhere else in
//! it closes the menu, as with a native context menu. On macOS the window is a
//! non-activating panel, so the app window keeps focus throughout. On Windows
//! clicking it activates it, so closing hands activation back.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    Point, Render, SharedString, Styled, Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowKind,
    WindowOptions, div, prelude::*, px,
};

use crate::ui::theme::*;

/// Draws a pop-up's content with its anchor in pop-up window coordinates.
type Content = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App) -> AnyElement>;

struct Open {
    popup: AnyWindowHandle,
    /// The window the pop-up belongs to.
    owner: AnyWindowHandle,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// Closes pop-ups on Esc, in whichever window has the keyboard.
    static ESCAPE: RefCell<Option<Subscription>> = const { RefCell::new(None) };
}

/// Whether a pop-up is showing.
pub fn is_open() -> bool {
    OPEN.with(|o| !o.borrow().is_empty())
}

fn is_popup(window: AnyWindowHandle) -> bool {
    OPEN.with(|o| o.borrow().iter().any(|p| p.popup == window))
}

/// Show `content` at `at` (in `owner`'s coordinates), closing any other pop-up.
pub fn open(owner: &Window, at: Point<Pixels>, cx: &mut App, content: impl Fn(Point<Pixels>, &mut Window, &mut App) -> AnyElement + 'static) {
    close_now(cx);
    let screen_at = owner.bounds().origin + at;
    let displays = cx.displays();
    let Some(display) = displays.iter().find(|d| d.bounds().contains(&screen_at)).or_else(|| displays.first()).cloned() else {
        return;
    };
    let area = display.visible_bounds();
    let anchor = screen_at - area.origin;
    let options = WindowOptions {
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
    let owner = owner.window_handle();
    let content: Content = Rc::new(content);
    let escape = cx.intercept_keystrokes(|ev, _, cx| {
        if ev.keystroke.key == "escape" && is_open() {
            cx.stop_propagation();
            close_all(cx);
        }
    });
    ESCAPE.with(|e| *e.borrow_mut() = Some(escape));
    cx.open_window(options, move |window, cx| {
        OPEN.with(|o| o.borrow_mut().push(Open { popup: window.window_handle(), owner }));
        cx.new(|cx| Popup::new(anchor, content, window, cx))
    })
    .detach_and_log_err(cx);
}

/// Close every pop-up once the current event is handled.
pub fn close_all(cx: &mut App) {
    if is_open() {
        cx.defer(close_now);
    }
}

fn close_now(cx: &mut App) {
    ESCAPE.with(|e| e.borrow_mut().take());
    let open = OPEN.with(|o| std::mem::take(&mut *o.borrow_mut()));
    let Some(first) = open.first() else { return };
    // A clicked pop-up took activation (Windows): give it back to its window.
    let refocus = cx.active_window().is_some_and(|w| open.iter().any(|p| p.popup == w)).then_some(first.owner);
    for p in open {
        let _ = p.popup.update(cx, |_, window, _| window.remove_window());
    }
    if let Some(owner) = refocus {
        let _ = owner.update(cx, |_, window, _| window.activate_window());
    }
}

/// The app window lost activation. Close pop-ups unless one of them took it.
pub fn owner_deactivated(cx: &mut App) {
    if !is_open() {
        return;
    }
    cx.spawn(async move |cx| {
        // Activation moves between windows in two steps; let both land.
        cx.background_executor().timer(Duration::from_millis(120)).await;
        let _ = cx.update(|cx| {
            if !cx.active_window().is_some_and(is_popup) {
                close_now(cx);
            }
        });
    })
    .detach();
}

struct Popup {
    anchor: Point<Pixels>,
    content: Content,
    /// Set once the pop-up was activated; losing activation then closes it.
    was_active: bool,
    _sub: Subscription,
}

impl Popup {
    fn new(anchor: Point<Pixels>, content: Content, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                close_all(cx);
            }
        });
        Self { anchor, content, was_active: false, _sub: sub }
    }
}

impl Render for Popup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let close = |_: &gpui_kit::MouseDownEvent, _: &mut Window, cx: &mut App| close_all(cx);
        div()
            .id("popup")
            .size_full()
            .text_color(c(pal().text))
            .text_size(px(lay().ui_font_size))
            .font_family(SharedString::from(th().fonts.ui.clone()))
            .on_mouse_down(MouseButton::Left, close)
            .on_mouse_down(MouseButton::Right, close)
            .on_mouse_down(MouseButton::Middle, close)
            .child((self.content)(self.anchor, window, cx))
    }
}
