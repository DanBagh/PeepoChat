//! The inline audio player in the browser: an `<audio>` element, which
//! streams the file itself (the desktop downloads it and plays it with
//! rodio). Same interface as `src/audio.rs`.

use std::cell::RefCell;
use std::time::Duration;

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::HtmlAudioElement;

#[derive(Clone, Debug, PartialEq)]
pub enum AudioState {
    Idle,
    Loading,
    Playing { position: Duration, duration: Option<Duration> },
    Paused { position: Duration, duration: Option<Duration> },
    Error(String),
}

/// The track that is playing or was played last.
struct Track {
    url: String,
    /// `None` while the file's address is looked up (Clyp).
    element: Option<HtmlAudioElement>,
    error: Option<String>,
    /// Kept alive for the element's event handlers.
    _handlers: Vec<Closure<dyn FnMut(web_sys::Event)>>,
}

impl Drop for Track {
    fn drop(&mut self) {
        if let Some(el) = &self.element {
            let _ = el.pause();
            el.set_onerror(None);
            el.set_onplaying(None);
            el.set_onpause(None);
            el.set_onended(None);
            el.set_onloadedmetadata(None);
            el.set_onwaiting(None);
            el.set_oncanplay(None);
            el.set_src("");
        }
    }
}

thread_local! {
    static TRACK: RefCell<Option<Track>> = const { RefCell::new(None) };
}

/// Play / pause `url`. Starting a new url stops the previous one.
pub fn toggle(url: &str) {
    if !crate::config::config().read().settings.inline_audio {
        return;
    }
    let restart = TRACK.with(|t| {
        let mut t = t.borrow_mut();
        let Some(track) = t.as_mut().filter(|track| track.url == url) else { return true };
        if track.error.is_some() {
            return true;
        }
        let Some(el) = &track.element else {
            // Still looking the file up: cancel.
            *t = None;
            return false;
        };
        if el.paused() || el.ended() {
            if el.ended() {
                el.set_current_time(0.0);
            }
            let _ = el.play();
        } else {
            el.pause().ok();
        }
        false
    });
    if restart {
        start(url);
    }
    crate::rt::request_redraw();
}

fn start(url: &str) {
    TRACK.with(|t| *t.borrow_mut() = Some(Track { url: url.to_string(), element: None, error: None, _handlers: Vec::new() }));
    let url = url.to_string();
    crate::rt::spawn(async move {
        let source = match crate::embeds::media_url(&url).await {
            Ok(s) => crate::rt::media_stream_url(&s),
            Err(err) => {
                set_error(&url, format!("{err:#}"));
                return;
            }
        };
        TRACK.with(|t| {
            let mut t = t.borrow_mut();
            // Cancelled or replaced while the address was looked up.
            let Some(track) = t.as_mut().filter(|track| track.url == url && track.element.is_none()) else { return };
            let Ok(el) = HtmlAudioElement::new_with_src(&source) else {
                track.error = Some("This browser can't play audio".into());
                return;
            };
            el.set_preload("auto");
            let redraw = || Closure::<dyn FnMut(web_sys::Event)>::new(|_| crate::rt::request_redraw());
            let failed = {
                let url = url.clone();
                Closure::<dyn FnMut(web_sys::Event)>::new(move |_| set_error(&url, "Can't play this file".into()))
            };
            el.set_onerror(Some(failed.as_ref().unchecked_ref()));
            let handlers = vec![redraw(), redraw(), redraw(), redraw(), redraw(), redraw()];
            el.set_onplaying(Some(handlers[0].as_ref().unchecked_ref()));
            el.set_onpause(Some(handlers[1].as_ref().unchecked_ref()));
            el.set_onended(Some(handlers[2].as_ref().unchecked_ref()));
            el.set_onloadedmetadata(Some(handlers[3].as_ref().unchecked_ref()));
            el.set_onwaiting(Some(handlers[4].as_ref().unchecked_ref()));
            el.set_oncanplay(Some(handlers[5].as_ref().unchecked_ref()));
            // The click that started this still counts as the user's, so autoplay is allowed.
            let _ = el.play();
            track.element = Some(el);
            track._handlers = handlers.into_iter().chain([failed]).collect();
        });
        crate::rt::request_redraw();
    });
}

fn set_error(url: &str, msg: String) {
    TRACK.with(|t| {
        if let Some(track) = t.borrow_mut().as_mut().filter(|track| track.url == url) {
            if let Some(el) = &track.element {
                let _ = el.pause();
            }
            track.error = Some(msg);
        }
    });
    crate::rt::request_redraw();
}

fn secs(s: f64) -> Option<Duration> {
    (s.is_finite() && s >= 0.0).then(|| Duration::from_secs_f64(s))
}

/// Current state of `url` (Idle if it is not the active track).
pub fn state(url: &str) -> AudioState {
    TRACK.with(|t| {
        let t = t.borrow();
        let Some(track) = t.as_ref().filter(|track| track.url == url) else { return AudioState::Idle };
        if let Some(e) = &track.error {
            return AudioState::Error(e.clone());
        }
        let Some(el) = &track.element else { return AudioState::Loading };
        if el.ended() {
            return AudioState::Idle;
        }
        // Not enough of the file yet to play (HAVE_FUTURE_DATA).
        if !el.paused() && el.ready_state() < 3 {
            return AudioState::Loading;
        }
        let position = secs(el.current_time()).unwrap_or_default();
        let duration = secs(el.duration());
        if el.paused() { AudioState::Paused { position, duration } } else { AudioState::Playing { position, duration } }
    })
}

/// Seek the active track to a fraction 0..1 of its duration.
pub fn seek(url: &str, fraction: f32) {
    TRACK.with(|t| {
        let t = t.borrow();
        let Some(el) = t.as_ref().filter(|track| track.url == url).and_then(|track| track.element.as_ref()) else { return };
        if let Some(d) = secs(el.duration()) {
            el.set_current_time(d.as_secs_f64() * f64::from(fraction.clamp(0.0, 1.0)));
        }
    });
    crate::rt::request_redraw();
}
