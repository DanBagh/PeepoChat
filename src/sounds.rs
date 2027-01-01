//! Alert sounds: a few made here, or a file of your own.

#[cfg(not(target_family = "wasm"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};

#[cfg(not(target_family = "wasm"))]
use rodio::Source;
#[cfg(not(target_family = "wasm"))]
use rodio::buffer::SamplesBuffer;
use serde::{Deserialize, Serialize};

use crate::config::Settings;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sound {
    /// The one Windows plays with a notification. Other systems get `Ping`.
    #[default]
    System,
    Ping,
    Chime,
    Pop,
    /// A file of your own.
    File,
    Off,
}

impl Sound {
    pub const ALL: &[(Sound, &str)] = &[
        #[cfg(windows)]
        (Sound::System, "Windows"),
        (Sound::Ping, "Ping"),
        (Sound::Chime, "Chime"),
        (Sound::Pop, "Pop"),
        // A page can't open a file again after a reload.
        #[cfg(not(target_family = "wasm"))]
        (Sound::File, "Your own…"),
        (Sound::Off, "Off"),
    ];

    /// What it means on this system.
    pub fn here(self) -> Sound {
        match self {
            Sound::System if !cfg!(windows) => Sound::Ping,
            Sound::File if cfg!(target_family = "wasm") => Sound::Ping,
            _ => self,
        }
    }

    /// Played by the app itself rather than by the system.
    pub fn ours(self) -> bool {
        !matches!(self.here(), Sound::System | Sound::Off)
    }
}

/// What a sound is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alert {
    Mention,
    Live,
}

impl Alert {
    pub fn sound(self, s: &Settings) -> Sound {
        match self {
            Alert::Mention => s.mention_sound,
            Alert::Live => s.live_sound,
        }
        .here()
    }

    pub fn file(self, s: &Settings) -> &str {
        match self {
            Alert::Mention => &s.mention_sound_file,
            Alert::Live => &s.live_sound_file,
        }
    }
}

/// Longest a file plays.
#[cfg(not(target_family = "wasm"))]
const LONGEST: Duration = Duration::from_secs(10);
#[cfg(not(target_family = "wasm"))]
const MAX_BYTES: u64 = 30 * 1024 * 1024;
const RATE: u32 = 44_100;

/// One at a time, so alerts that come together don't pile up.
#[cfg(not(target_family = "wasm"))]
static PLAYING: AtomicBool = AtomicBool::new(false);

#[cfg(not(target_family = "wasm"))]
/// Play the sound chosen for `alert`, unless the system plays it or it's off.
pub fn play(alert: Alert) {
    let (sound, file) = {
        let cfg = crate::config::config().read();
        (alert.sound(&cfg.settings), alert.file(&cfg.settings).to_string())
    };
    play_one(sound, file);
}

/// Play this sound, unless the system plays it or it's off.
#[cfg(not(target_family = "wasm"))]
pub fn play_one(sound: Sound, file: String) {
    let sound = sound.here();
    let volume = crate::config::config().read().settings.sound_volume.min(100) as f32 / 100.;
    if !sound.ours() || PLAYING.swap(true, Ordering::Relaxed) {
        return;
    }
    // Opened for each sound, so it goes to the output device in use now.
    std::thread::spawn(move || {
        if let Err(err) = play_now(sound, &file, volume) {
            log::warn!("could not play the alert sound: {err:#}");
        }
        PLAYING.store(false, Ordering::Relaxed);
    });
}

#[cfg(not(target_family = "wasm"))]
fn play_now(sound: Sound, file: &str, volume: f32) -> anyhow::Result<()> {
    let mut stream = rodio::OutputStreamBuilder::open_default_stream()?;
    stream.log_on_drop(false);
    let sink = rodio::Sink::connect_new(stream.mixer());
    sink.set_volume(volume);
    match (sound == Sound::File).then(|| open(file)) {
        Some(Ok(source)) => sink.append(source),
        other => {
            if let Some(Err(err)) = other {
                log::warn!("alert sound {file}: {err:#}");
            }
            sink.append(SamplesBuffer::new(1, RATE, samples(sound)));
        }
    }
    let started = Instant::now();
    while !sink.empty() && started.elapsed() < LONGEST {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
/// Whether a file can be used as a sound.
pub fn check(file: &str) -> anyhow::Result<()> {
    open(file).map(|_| ())
}

#[cfg(not(target_family = "wasm"))]
fn open(file: &str) -> anyhow::Result<impl Source + Send + 'static> {
    if std::fs::metadata(file)?.len() > MAX_BYTES {
        anyhow::bail!("larger than 30 MB");
    }
    let data = std::fs::read(file)?;
    let len = data.len() as u64;
    Ok(rodio::decoder::DecoderBuilder::new().with_data(std::io::Cursor::new(data)).with_byte_len(len).build()?)
}

#[cfg(target_family = "wasm")]
thread_local! {
    static ELEMENT: std::cell::RefCell<Option<web_sys::HtmlAudioElement>> = const { std::cell::RefCell::new(None) };
}

/// Play the sound chosen for `alert`, unless it's off. Browsers only allow it once the page has been clicked.
#[cfg(target_family = "wasm")]
pub fn play(alert: Alert) {
    let sound = alert.sound(&crate::config::config().read().settings);
    play_one(sound, String::new());
}

/// Play this sound, unless it's off. There are no files of your own here.
#[cfg(target_family = "wasm")]
pub fn play_one(sound: Sound, _: String) {
    let sound = sound.here();
    let volume = crate::config::config().read().settings.sound_volume.min(100) as f64 / 100.;
    if !sound.ours() || ELEMENT.with(|e| e.borrow().as_ref().is_some_and(|el| !el.paused() && !el.ended())) {
        return;
    }
    let Ok(el) = web_sys::HtmlAudioElement::new_with_src(&wav_url(&samples(sound))) else { return };
    el.set_volume(volume);
    if let Ok(started) = el.play() {
        crate::rt::spawn(async move {
            if wasm_bindgen_futures::JsFuture::from(started).await.is_err() {
                log::info!("the browser blocked the alert sound");
            }
        });
    }
    ELEMENT.with(|e| *e.borrow_mut() = Some(el));
}

/// A mono 16-bit WAV file, as an address the browser can play.
#[cfg(any(target_family = "wasm", test))]
fn wav_url(samples: &[f32]) -> String {
    use base64::Engine;
    let size = samples.len() as u32 * 2;
    let mut wav = Vec::with_capacity(44 + size as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    for s in samples {
        wav.extend(((s.clamp(-1., 1.) * i16::MAX as f32) as i16).to_le_bytes());
    }
    format!("data:audio/wav;base64,{}", base64::engine::general_purpose::STANDARD.encode(wav))
}

/// The built-in sounds: notes that ring out, as (start, pitch, how fast it fades).
fn samples(sound: Sound) -> Vec<f32> {
    let notes: &[(f32, f32, f32)] = match sound {
        Sound::Chime => &[(0., 659.3, 5.), (0.13, 880., 4.5), (0.26, 1108.7, 4.)],
        Sound::Pop => &[(0., 520., 38.)],
        _ => &[(0., 1174.7, 7.)],
    };
    let length = if sound == Sound::Pop { 0.16 } else { 1.1 };
    let total = (length * RATE as f32) as usize;
    (0..total)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let v: f32 = notes
                .iter()
                .filter(|n| t >= n.0)
                .map(|&(start, pitch, fade)| {
                    let t = t - start;
                    let turn = std::f32::consts::TAU * t;
                    // A pop slides up in pitch; the others have a quiet octave on top.
                    let wave = if sound == Sound::Pop { (turn * (pitch + 1500. * t)).sin() } else { (turn * pitch).sin() + 0.25 * (turn * pitch * 2.).sin() * (-t * fade).exp() };
                    // Eased in over 4 ms, so it doesn't click.
                    wave * (-t * fade).exp() * (t / 0.004).min(1.)
                })
                .sum();
            // Faded to nothing at the end, for the same reason.
            v * 0.4 * ((total - i) as f32 / (RATE as f32 * 0.02)).min(1.)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_sounds_dont_clip_or_click() {
        for s in [Sound::Ping, Sound::Chime, Sound::Pop] {
            let v = samples(s);
            let loudest = v.iter().fold(0f32, |m, x| m.max(x.abs()));
            assert!((0.2..=1.).contains(&loudest), "{s:?} {loudest}");
            assert!(v[0].abs() < 0.01 && v[v.len() - 1].abs() < 0.01, "{s:?}");
        }
    }

    /// Opens the speakers but plays at no volume: `cargo test -- --ignored sounds_play`
    #[test]
    #[ignore]
    fn sounds_play() {
        for s in [Sound::Ping, Sound::Chime, Sound::Pop, Sound::File] {
            let started = Instant::now();
            play_now(s, "missing.wav", 0.).unwrap();
            assert!(started.elapsed() < Duration::from_secs(3), "{s:?}");
        }
    }

    #[test]
    fn browser_sounds_are_real_wavs() {
        use base64::Engine;
        let v = samples(Sound::Pop);
        let url = wav_url(&v);
        let wav = base64::engine::general_purpose::STANDARD.decode(url.strip_prefix("data:audio/wav;base64,").unwrap()).unwrap();
        let len = wav.len() as u64;
        let read = rodio::decoder::DecoderBuilder::new().with_data(std::io::Cursor::new(wav)).with_byte_len(len).build().unwrap();
        assert_eq!((read.sample_rate(), read.channels(), read.count()), (RATE, 1, v.len()));
    }

    #[test]
    fn only_audio_files_are_taken() {
        assert!(check("no such file.wav").is_err());
        assert!(check(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).is_err());
    }
}
