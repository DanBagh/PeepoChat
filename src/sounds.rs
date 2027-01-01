//! Alert sounds: a few made here, or a file of your own.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rodio::Source;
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
        (Sound::File, "Your own…"),
        (Sound::Off, "Off"),
    ];

    /// What it means on this system.
    pub fn here(self) -> Sound {
        if self == Sound::System && !cfg!(windows) { Sound::Ping } else { self }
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
const LONGEST: Duration = Duration::from_secs(10);
const MAX_BYTES: u64 = 30 * 1024 * 1024;
const RATE: u32 = 44_100;

/// One at a time, so alerts that come together don't pile up.
static PLAYING: AtomicBool = AtomicBool::new(false);

/// Play the sound chosen for `alert`, unless the system plays it or it's off.
pub fn play(alert: Alert) {
    let (sound, file) = {
        let cfg = crate::config::config().read();
        (alert.sound(&cfg.settings), alert.file(&cfg.settings).to_string())
    };
    play_one(sound, file);
}

/// Play this sound, unless the system plays it or it's off.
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

/// Whether a file can be used as a sound.
pub fn check(file: &str) -> anyhow::Result<()> {
    open(file).map(|_| ())
}

fn open(file: &str) -> anyhow::Result<impl Source + Send + 'static> {
    if std::fs::metadata(file)?.len() > MAX_BYTES {
        anyhow::bail!("larger than 30 MB");
    }
    let data = std::fs::read(file)?;
    let len = data.len() as u64;
    Ok(rodio::decoder::DecoderBuilder::new().with_data(std::io::Cursor::new(data)).with_byte_len(len).build()?)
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
    fn only_audio_files_are_taken() {
        assert!(check("no such file.wav").is_err());
        assert!(check(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).is_err());
    }
}
