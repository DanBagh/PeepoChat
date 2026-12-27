//! Notices when the mouse has left a window. Windows sometimes doesn't say so (when the mouse leaves over a tooltip that closes, for one), and whatever was hovered then stays lit up.

use std::cell::RefCell;
use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::*;

thread_local! {
    /// Windows the mouse was last seen in.
    static WATCHED: RefCell<HashSet<WindowId>> = RefCell::default();
}

/// Goes in each window: once the mouse has moved there, checks where it is until it's gone, then clears what was hovered.
pub fn watch() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseMoveEvent, phase, window, cx| {
                let id = window.window_handle().window_id();
                if phase != DispatchPhase::Capture || !WATCHED.with_borrow_mut(|w| w.insert(id)) {
                    return;
                }
                window
                    .spawn(cx, async move |cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_millis(250)).await;
                            let left = cx.update(|window, cx| {
                                let left = !inside(window);
                                if left {
                                    // The exit alone keeps the last position, so a card or tooltip could still open there.
                                    let position = point(px(-1.), px(-1.));
                                    window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }), cx);
                                    window.dispatch_event(PlatformInput::MouseExited(MouseExitEvent { position, ..Default::default() }), cx);
                                    window.refresh();
                                }
                                left
                            });
                            if left.unwrap_or(true) {
                                break;
                            }
                        }
                        WATCHED.with_borrow_mut(|w| w.remove(&id));
                    })
                    .detach();
            });
        },
    )
    .absolute()
    .size_0()
}

/// Whether the mouse is over this window or one of its tooltips and cards, or is dragging something from it.
fn inside(window: &Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, POINT};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetCursorPos, WindowFromPoint};
    let Ok(RawWindowHandle::Win32(handle)) = HasWindowHandle::window_handle(window).map(|h| h.as_raw()) else { return true };
    let hwnd = handle.hwnd.get() as HWND;
    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: plain queries; a window that's gone gives null.
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON as i32) < 0 {
            return true;
        }
        // No position means another desktop has the mouse, such as the lock screen.
        if GetCursorPos(&mut at) == 0 {
            return false;
        }
        let over = WindowFromPoint(at);
        over == hwnd || (!over.is_null() && GetAncestor(over, GA_ROOTOWNER) == hwnd)
    }
}
