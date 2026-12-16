//! Inline audio player (one track at a time).
//!
//! rodio's `OutputStream` is `!Send`, so a dedicated `peepochat-audio` thread
//! owns it and builds sinks on request. The `Sink` itself is thread-safe and
//! lives in shared state so the UI can read the position and pause/resume
//! without a round trip. Downloads run on tokio.
use std::io::Cursor;
use std::sync::mpsc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use rodio::{Sink, Source};

#[derive(Clone, Debug, PartialEq)]
pub enum AudioState {
    Idle,
    Loading,
    Playing { position: Duration, duration: Option<Duration> },
    Paused { position: Duration, duration: Option<Duration> },
    Error(String),
}

const MAX_BYTES: u64 = 30 * 1024 * 1024;

enum Status {
    Loading,
    Ready { sink: Arc<Sink>, duration: Option<Duration> },
    Error(String),
}

struct Shared {
    url: Option<String>,
    status: Status,
    /// Bumped whenever the active track changes; stale work is discarded.
    generation: u64,
    /// Downloaded bytes of the active track, kept to replay after the end.
    data: Option<(bytes::Bytes, Option<String>)>,
}

enum Cmd {
    Play { generation: u64, data: bytes::Bytes, hint: Option<String> },
    Seek { generation: u64, to: Duration },
}

struct Player {
    shared: Mutex<Shared>,
    tx: Mutex<mpsc::Sender<Cmd>>,
}

static PLAYER: OnceLock<Player> = OnceLock::new();

fn player() -> &'static Player {
    PLAYER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        if let Err(err) = std::thread::Builder::new().name("peepochat-audio".into()).spawn(move || audio_thread(rx)) {
            log::error!("could not start audio thread: {err}");
        }
        Player {
            shared: Mutex::new(Shared { url: None, status: Status::Loading, generation: 0, data: None }),
            tx: Mutex::new(tx),
        }
    })
}

fn send(cmd: Cmd) {
    let _ = player().tx.lock().send(cmd);
}

fn set_error(generation: u64, msg: impl Into<String>) {
    let mut s = player().shared.lock();
    if s.generation == generation {
        s.status = Status::Error(msg.into());
    }
    drop(s);
    crate::rt::request_redraw();
}

fn audio_thread(rx: mpsc::Receiver<Cmd>) {
    let mut stream: Option<rodio::OutputStream> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Play { generation, data, hint } => {
                if player().shared.lock().generation != generation {
                    continue;
                }
                if stream.is_none() {
                    match rodio::OutputStreamBuilder::open_default_stream() {
                        Ok(mut s) => {
                            s.log_on_drop(false);
                            stream = Some(s);
                        }
                        Err(err) => {
                            log::warn!("audio: no output device: {err}");
                            set_error(generation, "No audio device");
                            continue;
                        }
                    }
                }
                let len = data.len() as u64;
                let mut builder = rodio::decoder::DecoderBuilder::new()
                    .with_data(Cursor::new(data))
                    .with_byte_len(len)
                    .with_seekable(true);
                if let Some(h) = &hint {
                    builder = builder.with_hint(h);
                }
                let decoder = match builder.build() {
                    Ok(d) => d,
                    Err(err) => {
                        log::warn!("audio: decode failed: {err}");
                        set_error(generation, "Unsupported audio format");
                        continue;
                    }
                };
                let duration = decoder.total_duration();
                let sink = Sink::connect_new(stream.as_ref().unwrap().mixer());
                sink.append(decoder);
                let mut s = player().shared.lock();
                if s.generation == generation {
                    s.status = Status::Ready { sink: Arc::new(sink), duration };
                } else {
                    sink.stop();
                }
                drop(s);
                crate::rt::request_redraw();
            }
            Cmd::Seek { generation, to } => {
                let sink = {
                    let s = player().shared.lock();
                    match &s.status {
                        Status::Ready { sink, .. } if s.generation == generation => Some(sink.clone()),
                        _ => None,
                    }
                };
                if let Some(sink) = sink {
                    if let Err(err) = sink.try_seek(to) {
                        log::debug!("audio: seek failed: {err}");
                    }
                    crate::rt::request_redraw();
                }
            }
        }
    }
}

fn extension_hint(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let last = path.rsplit('/').next()?;
    let (_, ext) = last.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 5).then_some(ext)
}

async fn download(url: &str) -> anyhow::Result<bytes::Bytes> {
    let mut req = crate::rt::http().get(url).header(reqwest::header::USER_AGENT, crate::rt::BROWSER_USER_AGENT);
    // Vocaroo's media server refuses requests that don't come from its site.
    if url.contains("vocaroo.com/") {
        req = req.header(reqwest::header::REFERER, "https://vocaroo.com/");
    }
    let mut resp = req
        .timeout(Duration::from_secs(120))
        .send()
        .await?
        .error_for_status()?;
    if resp.content_length().is_some_and(|l| l > MAX_BYTES) {
        anyhow::bail!("File too large (max 30 MB)");
    }
    let mut buf = Vec::with_capacity(resp.content_length().unwrap_or(0) as usize);
    while let Some(chunk) = resp.chunk().await? {
        buf.extend_from_slice(&chunk);
        if buf.len() as u64 > MAX_BYTES {
            anyhow::bail!("File too large (max 30 MB)");
        }
    }
    Ok(buf.into())
}

fn start(url: &str) {
    let p = player();
    let generation = {
        let mut s = p.shared.lock();
        if let Status::Ready { sink, .. } = &s.status {
            sink.stop();
        }
        s.generation += 1;
        s.url = Some(url.to_string());
        s.status = Status::Loading;
        s.data = None;
        s.generation
    };
    crate::rt::request_redraw();
    let url = url.to_string();
    crate::rt::spawn(async move {
        // Links like voca.ro/<id> have no extension: fetch the real file.
        let res = async {
            let media = crate::embeds::media_url(&url).await?;
            let data = download(&media).await?;
            anyhow::Ok((media, data))
        }
        .await;
        match res.map(|(media, data)| {
            let hint = extension_hint(&media).or_else(|| (media != url).then(|| "mp3".to_string()));
            (data, hint)
        }) {
            Ok((data, hint)) => {
                {
                    let mut s = player().shared.lock();
                    if s.generation != generation {
                        return;
                    }
                    s.data = Some((data.clone(), hint.clone()));
                }
                send(Cmd::Play { generation, data, hint });
            }
            Err(err) => {
                log::warn!("audio: download {url} failed: {err:#}");
                let msg = err.to_string();
                let msg = if msg.starts_with("File too large") { msg } else { "Download failed".to_string() };
                set_error(generation, msg);
            }
        }
    });
}

/// Play / pause `url`. Starting a new url stops the previous one.
pub fn toggle(url: &str) {
    if !crate::config::config().read().settings.inline_audio {
        return;
    }
    let p = player();
    let mut s = p.shared.lock();
    if s.url.as_deref() == Some(url) {
        match &s.status {
            Status::Ready { sink, .. } => {
                if sink.empty() {
                    // Finished: replay from the start using the cached bytes.
                    if let Some((data, hint)) = s.data.clone() {
                        sink.stop();
                        s.generation += 1;
                        s.status = Status::Loading;
                        let generation = s.generation;
                        drop(s);
                        send(Cmd::Play { generation, data, hint });
                        crate::rt::request_redraw();
                        return;
                    }
                } else if sink.is_paused() {
                    sink.play();
                    drop(s);
                    crate::rt::request_redraw();
                    return;
                } else {
                    sink.pause();
                    drop(s);
                    crate::rt::request_redraw();
                    return;
                }
            }
            Status::Loading => {
                // Cancel the pending load.
                s.generation += 1;
                s.url = None;
                s.data = None;
                drop(s);
                crate::rt::request_redraw();
                return;
            }
            Status::Error(_) => {}
        }
    }
    drop(s);
    start(url);
}

/// Current state of `url` (Idle if it is not the active track).
pub fn state(url: &str) -> AudioState {
    let Some(p) = PLAYER.get() else {
        return AudioState::Idle;
    };
    let s = p.shared.lock();
    if s.url.as_deref() != Some(url) {
        return AudioState::Idle;
    }
    match &s.status {
        Status::Loading => AudioState::Loading,
        Status::Error(e) => AudioState::Error(e.clone()),
        Status::Ready { sink, duration } => {
            if sink.empty() {
                return AudioState::Idle;
            }
            let position = sink.get_pos();
            let duration = *duration;
            if sink.is_paused() {
                AudioState::Paused { position, duration }
            } else {
                AudioState::Playing { position, duration }
            }
        }
    }
}

/// Seek the active track to a fraction 0..1 of its duration.
pub fn seek(url: &str, fraction: f32) {
    let Some(p) = PLAYER.get() else { return };
    let s = p.shared.lock();
    if s.url.as_deref() != Some(url) {
        return;
    }
    if let Status::Ready { duration: Some(d), .. } = &s.status {
        let to = d.mul_f32(fraction.clamp(0.0, 1.0));
        let generation = s.generation;
        drop(s);
        send(Cmd::Seek { generation, to });
    }
}

/// Stop playback entirely (e.g. when the message scrolls away / app closes).
pub fn stop() {
    let Some(p) = PLAYER.get() else { return };
    let mut s = p.shared.lock();
    if let Status::Ready { sink, .. } = &s.status {
        sink.stop();
    }
    s.generation += 1;
    s.url = None;
    s.data = None;
    s.status = Status::Loading;
    drop(s);
    crate::rt::request_redraw();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        assert_eq!(extension_hint("https://a.b/c/song.MP3?x=1").as_deref(), Some("mp3"));
        assert_eq!(extension_hint("https://a.b/c/track.m4a#t").as_deref(), Some("m4a"));
        assert_eq!(extension_hint("https://a.b/c/noext"), None);
    }

    #[test]
    #[ignore]
    fn downloads_vocaroo_and_clyp() {
        for url in ["https://voca.ro/1kxyWzRgrkkH", "https://clyp.it/cywmbuxn"] {
            let data = crate::rt::runtime().block_on(async { download(&crate::embeds::media_url(url).await?).await }).unwrap();
            println!("{url}: {} bytes", data.len());
            assert!(data.len() > 10_000);
        }
    }
}
