//! Browser stand-in for the inline audio player. Playing a track will use an
//! `<audio>` element (see web/README.md); until then a play shows a note.

use std::time::Duration;

use parking_lot::Mutex;

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub enum AudioState {
    Idle,
    Loading,
    Playing { position: Duration, duration: Option<Duration> },
    Paused { position: Duration, duration: Option<Duration> },
    Error(String),
}

static ACTIVE: Mutex<Option<String>> = Mutex::new(None);

pub fn toggle(url: &str) {
    let mut active = ACTIVE.lock();
    *active = if active.as_deref() == Some(url) { None } else { Some(url.to_string()) };
    crate::rt::request_redraw();
}

pub fn state(url: &str) -> AudioState {
    if ACTIVE.lock().as_deref() == Some(url) {
        AudioState::Error("Not in the browser yet".into())
    } else {
        AudioState::Idle
    }
}

pub fn seek(_url: &str, _fraction: f32) {}
