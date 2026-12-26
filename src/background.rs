//! Running on after the window is closed, so mentions still notify you: on Windows behind a tray icon, on macOS as a hidden app in the Dock. Off unless turned on in Settings.
//!
//! Closing hides the window and nothing else, so every chat stays connected. Starting PeepoChat again while it is hidden shows the hidden one.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{App, Window};

static HIDDEN: AtomicBool = AtomicBool::new(false);
/// Set from the tray icon or by a second copy starting; the workspace picks it up.
static SHOW: AtomicBool = AtomicBool::new(false);
static QUIT: AtomicBool = AtomicBool::new(false);

/// Whether this system can keep the app running with its window closed.
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

pub fn hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

/// Asked to show the window again.
pub fn take_show() -> bool {
    SHOW.swap(false, Ordering::Relaxed)
}

/// Asked to quit from the tray.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::Relaxed)
}

/// The main window is closing: true lets it, false means it was hidden instead.
pub fn may_close(window: &mut Window, cx: &mut App) -> bool {
    if !supported() || !crate::config::config().read().settings.run_in_background {
        return true;
    }
    crate::config::save();
    crate::ui::place::save();
    !hide(window, cx)
}

/// Whether Windows started the app at sign-in, which leaves the window hidden.
pub fn started_hidden() -> bool {
    cfg!(windows) && crate::config::config().read().settings.run_in_background && std::env::args().any(|a| a == "--background")
}

#[cfg(target_os = "macos")]
pub fn hide(_: &mut Window, cx: &mut App) -> bool {
    // Clicking the Dock icon brings a hidden app back.
    cx.hide();
    true
}

#[cfg(target_os = "macos")]
pub fn show(window: &mut Window, cx: &mut App) {
    cx.activate(true);
    window.activate_window();
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn hide(_: &mut Window, _: &mut App) -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn show(window: &mut Window, _: &mut App) {
    window.activate_window();
}

#[cfg(windows)]
pub use win::{hide, show, show_running, set_start_with_system, starts_with_system};

#[cfg(windows)]
mod win {
    use std::cell::RefCell;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND};
    use windows_sys::Win32::System::Threading::{CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow};

    use super::*;

    thread_local! {
        static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        }
    }

    /// Hide the window behind a tray icon. False if there is no icon to bring it back with.
    pub fn hide(window: &mut Window, _: &mut App) -> bool {
        let Some(hwnd) = hwnd(window) else { return false };
        match tray() {
            Ok(icon) => TRAY.with(|t| *t.borrow_mut() = Some(icon)),
            Err(err) => {
                log::warn!("could not add the tray icon: {err:#}");
                return false;
            }
        }
        HIDDEN.store(true, Ordering::Relaxed);
        listen_for_second_copy();
        unsafe { ShowWindow(hwnd, SW_HIDE) };
        true
    }

    pub fn show(window: &mut Window, _: &mut App) {
        if let Some(hwnd) = hwnd(window) {
            if HIDDEN.swap(false, Ordering::Relaxed) {
                unsafe { ShowWindow(hwnd, SW_SHOW) };
                TRAY.with(|t| t.borrow_mut().take());
                // Lets the listening thread end.
                signal_running();
            }
            unsafe { SetForegroundWindow(hwnd) };
        }
        window.activate_window();
    }

    fn tray() -> anyhow::Result<TrayIcon> {
        let icon = tray_icon::Icon::from_resource(1, None)?;
        let open = MenuItem::new("Open PeepoChat", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &quit])?;
        let (open, quit) = (open.id().clone(), quit.id().clone());
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |ev: MenuEvent| {
            if ev.id == open {
                SHOW.store(true, Ordering::Relaxed);
            } else if ev.id == quit {
                QUIT.store(true, Ordering::Relaxed);
            }
        })));
        TrayIconEvent::set_event_handler(Some(|ev: TrayIconEvent| {
            if matches!(ev, TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }) {
                SHOW.store(true, Ordering::Relaxed);
            }
        }));
        Ok(TrayIconBuilder::new().with_icon(icon).with_tooltip("PeepoChat").with_menu(Box::new(menu)).with_menu_on_left_click(false).build()?)
    }

    /// Named after the config folder, so a test profile never answers for the real one.
    fn event_name() -> Vec<u16> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        crate::config::config_dir().hash(&mut h);
        format!("Local\\PeepoChat-show-{:016x}\0", h.finish()).encode_utf16().collect()
    }

    /// The event exists only while the window is hidden.
    fn listen_for_second_copy() {
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name().as_ptr()) };
        if event.is_null() {
            return;
        }
        let event = event as usize;
        std::thread::spawn(move || {
            let event = event as HANDLE;
            unsafe {
                WaitForSingleObject(event, INFINITE);
                CloseHandle(event);
            }
            if hidden() {
                SHOW.store(true, Ordering::Relaxed);
            }
        });
    }

    fn signal_running() -> bool {
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, event_name().as_ptr());
            if event.is_null() {
                return false;
            }
            // Only the app just started may bring a window to the front, so it passes that on.
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            CloseHandle(event);
            true
        }
    }

    /// Show the copy of the app that is running hidden, if there is one.
    pub fn show_running() -> bool {
        signal_running()
    }

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    pub fn starts_with_system() -> bool {
        windows_registry::CURRENT_USER.open(RUN).and_then(|k| k.get_string("PeepoChat")).is_ok()
    }

    pub fn set_start_with_system(on: bool) {
        let set = || -> windows_registry::Result<()> {
            let key = windows_registry::CURRENT_USER.create(RUN)?;
            match std::env::current_exe() {
                Ok(exe) if on => key.set_string("PeepoChat", format!("\"{}\" --background", exe.display())),
                _ => key.remove_value("PeepoChat"),
            }
        };
        if let Err(err) = set() {
            log::warn!("could not change starting with Windows: {err}");
        }
    }
}
