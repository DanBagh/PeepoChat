//! Desktop notifications. The browser build doesn't show any yet (the
//! Notification API needs a permission prompt; see web/README.md).

/// A whisper arrived while the app wasn't in front.
#[cfg(target_family = "wasm")]
pub fn whisper(from: &str, _text: &str) {
    log::info!("whisper from {from}");
}

#[cfg(target_family = "wasm")]
pub fn went_live(name: &str, platform: &str, _title: &str) {
    log::info!("{name} is live on {platform}");
}

#[cfg(not(target_family = "wasm"))]
pub fn whisper(from: &str, text: &str) {
    let summary = format!("Whisper from {from}");
    let body = text.to_string();
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&summary).body(&body).appname("PeepoChat");
        if let Err(err) = n.show() {
            log::warn!("whisper notification failed: {err}");
        }
    });
}

/// Tell the user a channel went live. Shown from a background thread so a slow notification service never stalls the UI.
#[cfg(not(target_family = "wasm"))]
pub fn went_live(name: &str, platform: &str, title: &str) {
    let summary = format!("{name} is live on {platform}");
    let body = if title.is_empty() { "Open PeepoChat to watch the chat.".to_string() } else { title.to_string() };
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&summary).body(&body).appname("PeepoChat");
        if let Err(err) = n.show() {
            log::warn!("live notification failed: {err}");
        }
    });
}

#[cfg(test)]
mod tests {
    /// Shows a real notification: cargo test notify_shows -- --ignored
    #[test]
    #[ignore]
    fn notify_shows() {
        let mut n = notify_rust::Notification::new();
        n.summary("PeepoChat test is live on Twitch").body("Notification check").appname("PeepoChat");
        n.show().expect("notification");
    }
}
