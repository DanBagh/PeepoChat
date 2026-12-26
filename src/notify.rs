//! Desktop notifications, and going to the chat a clicked one is about.

use parking_lot::Mutex;

use crate::mentions::Mention;
use crate::model::ChannelKey;

/// What clicking a notification shows.
#[derive(Clone, Debug)]
pub enum Target {
    /// The message, in its chat.
    Mention(Box<Mention>),
    Chat(ChannelKey),
}

/// Clicked notifications the window hasn't handled yet.
static CLICKED: Mutex<Vec<Target>> = Mutex::new(Vec::new());

/// The notifications clicked since the last call.
pub fn clicked() -> Vec<Target> {
    std::mem::take(&mut *CLICKED.lock())
}

/// Someone mentioned you (or a highlight with its bell on matched).
pub fn mention(m: Mention) {
    show(format!("{} in {}", m.author_name, m.channel_name), m.text.clone(), Some(Target::Mention(Box::new(m))));
}

/// A whisper arrived while the app wasn't in front. `chat` is where it was shown.
pub fn whisper(from: &str, text: &str, chat: ChannelKey) {
    show(format!("Whisper from {from}"), text.to_string(), Some(Target::Chat(chat)));
}

/// Tell the user a channel went live.
pub fn went_live(name: &str, platform: &str, title: &str, chat: ChannelKey) {
    show(format!("{name} is live on {platform}"), title.to_string(), Some(Target::Chat(chat)));
}

/// Shown from a background thread so a slow notification service never stalls the UI.
#[cfg(not(target_family = "wasm"))]
fn show(title: String, body: String, target: Option<Target>) {
    std::thread::spawn(move || {
        if let Err(err) = send(&title, &body, target) {
            log::warn!("notification failed: {err}");
        }
    });
}

/// The browser build doesn't show any yet (the Notification API needs a permission prompt; see webapp/README.md).
#[cfg(target_family = "wasm")]
fn show(title: String, _: String, _: Option<Target>) {
    log::info!("{title}");
}

/// Windows names a notification after a registered app; without one it says it's from PowerShell.
#[cfg(windows)]
fn app_id() -> &'static str {
    use std::sync::OnceLock;
    const ID: &str = "PeepoChat.App";
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let registered = *REGISTERED.get_or_init(|| {
        let dir = crate::config::config_dir();
        let logo = dir.join("logo.png");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&logo, include_bytes!("../assets/logo.png"));
        let register = || -> windows_registry::Result<()> {
            let key = windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{ID}"))?;
            key.set_string("DisplayName", "PeepoChat")?;
            key.set_string("IconUri", logo.to_string_lossy())
        };
        register().inspect_err(|err| log::warn!("could not register for notifications: {err}")).is_ok()
    });
    if registered { ID } else { tauri_winrt_notification::Toast::POWERSHELL_APP_ID }
}

#[cfg(windows)]
fn send(title: &str, body: &str, target: Option<Target>) -> anyhow::Result<()> {
    // Straight to Windows rather than through notify-rust, which stops listening once the pop-up slides away; this one can still be clicked in the notification centre.
    let toast = tauri_winrt_notification::Toast::new(app_id()).title(title).text1(body).on_activated(move |_| {
        CLICKED.lock().extend(target.clone());
        Ok(())
    });
    toast.show().map_err(|err| anyhow::anyhow!("{err:?}"))
}

#[cfg(not(any(windows, target_family = "wasm")))]
fn send(title: &str, body: &str, target: Option<Target>) -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    /// Each unanswered notification holds a thread, so only so many are listened to at once.
    const MAX_WAITING: usize = 8;
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    let mut n = notify_rust::Notification::new();
    n.summary(title).body(body).appname("PeepoChat");
    #[cfg(not(target_os = "macos"))]
    n.action("default", "Open");
    let handle = n.show()?;
    if target.is_some() && WAITING.fetch_add(1, Ordering::Relaxed) < MAX_WAITING {
        handle.wait_for_action(|action| {
            if action == "default" {
                CLICKED.lock().extend(target);
            }
        });
    }
    WAITING.fetch_sub(1, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Shows a real notification: cargo test notify_shows -- --ignored
    #[test]
    #[ignore]
    fn notify_shows() {
        super::send("PeepoChat test is live on Twitch", "Notification check", None).expect("notification");
    }
}
