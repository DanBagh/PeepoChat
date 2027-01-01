//! Remote image cache + decoder (emotes, badges, avatars, thumbnails).
//!
//! GPUI's built-in `img()` animates each element on its own clock, so two
//! copies of the same emote drift apart and memory isn't shared. Instead we
//! decode every URL once into a multi-frame `RenderImage`, and pick the frame
//! from a single global clock at paint time. Every copy of an animated emote is
//! therefore perfectly in sync, like Chatterino.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::rt::Instant;

use gpui_kit::{
    Bounds, Corners, EntityId, Image, ImageFormat, IntoElement, ParentElement, Pixels, RenderImage, Styled,
    SvgRenderer, Window, canvas, div, px,
};
use parking_lot::Mutex;

/// Hard cap for a single decoded image (all frames, BGRA). Huge animated
/// emotes are rejected rather than eating hundreds of MB.
const MAX_DECODED_BYTES: usize = 96 * 1024 * 1024;
/// How much decoded pictures may take before the ones not seen for longest go. They come back from disk when needed.
const CACHE_BUDGET_BYTES: usize = 160 * 1024 * 1024;
/// Pictures seen this recently stay, even over the budget: they're probably on screen.
const IN_USE: Duration = Duration::from_secs(15);

pub struct Loaded {
    pub image: Arc<RenderImage>,
    /// Cumulative frame end times in ms (empty for static images).
    frame_ends: Vec<u64>,
    total_ms: u64,
    pub width: u32,
    pub height: u32,
    bytes: usize,
}

impl Loaded {
    pub fn is_animated(&self) -> bool {
        self.frame_ends.len() > 1
    }

    pub fn aspect(&self) -> f32 {
        if self.height == 0 { 1.0 } else { self.width as f32 / self.height as f32 }
    }

    /// Frame for the shared clock.
    pub fn frame_at(&self, elapsed: Duration) -> usize {
        if self.frame_ends.len() <= 1 || self.total_ms == 0 {
            return 0;
        }
        let t = (elapsed.as_millis() as u64) % self.total_ms;
        self.frame_ends.partition_point(|&end| end <= t).min(self.frame_ends.len() - 1)
    }

    /// Shared-clock time (ms) at which the frame shown at `elapsed` ends.
    fn next_change_ms(&self, elapsed: Duration) -> u64 {
        let now = elapsed.as_millis() as u64;
        if self.frame_ends.len() <= 1 || self.total_ms == 0 {
            return u64::MAX;
        }
        let t = now % self.total_ms;
        let end = self.frame_ends.iter().copied().find(|&e| e > t).unwrap_or(self.total_ms);
        now - t + end
    }
}

enum Entry {
    Loading,
    /// With when it was last drawn.
    Ready(Arc<Loaded>, Duration),
    Failed,
}

#[derive(Default)]
struct Store {
    entries: HashMap<String, Entry>,
    /// Shapes of pictures that were dropped, so chat doesn't move when they come back.
    aspects: HashMap<String, f32>,
    total_bytes: usize,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
static SVG: OnceLock<SvgRenderer> = OnceLock::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();
/// Views that painted an animated image, with the shared-clock time (ms) at
/// which the earliest of them changes frame. Only those views are redrawn, so
/// an animated emote in one chat doesn't repaint the sidebar or other chats.
static ANIMATED_VIEWS: OnceLock<Mutex<HashMap<EntityId, u64>>> = OnceLock::new();
/// Views that painted an image still downloading; redrawn once images arrive.
static WAITING_VIEWS: OnceLock<Mutex<std::collections::HashSet<EntityId>>> = OnceLock::new();
static ANIMATIONS_ENABLED: AtomicBool = AtomicBool::new(true);

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(Default::default)
}

pub fn init(svg: SvgRenderer) {
    let _ = SVG.set(svg);
    let _ = EPOCH.set(Instant::now());
}

pub fn set_animations_enabled(on: bool) {
    ANIMATIONS_ENABLED.store(on, Ordering::Relaxed);
}

fn animated_views() -> &'static Mutex<HashMap<EntityId, u64>> {
    ANIMATED_VIEWS.get_or_init(Default::default)
}

fn waiting_views() -> &'static Mutex<std::collections::HashSet<EntityId>> {
    WAITING_VIEWS.get_or_init(Default::default)
}

/// Views whose animated images have reached their next frame. They are
/// forgotten until they paint again, so off-screen emotes stop costing redraws.
pub fn take_due_views() -> Vec<EntityId> {
    let now = elapsed().as_millis() as u64;
    let mut views = animated_views().lock();
    let due: Vec<EntityId> = views.iter().filter(|(_, at)| **at <= now).map(|(v, _)| *v).collect();
    for v in &due {
        views.remove(v);
    }
    due
}

/// Views that painted an image which was still downloading.
pub fn take_waiting_views() -> Vec<EntityId> {
    waiting_views().lock().drain().collect()
}

pub fn elapsed() -> Duration {
    EPOCH.get_or_init(Instant::now).elapsed()
}

/// Whether loading `url` already failed (so a fallback can be drawn instead).
pub fn failed(url: &str) -> bool {
    matches!(store().lock().entries.get(url), Some(Entry::Failed))
}

/// Get a decoded image, starting a download on first request.
pub fn get(url: &str) -> Option<Arc<Loaded>> {
    if url.is_empty() || url.starts_with("builtin:") {
        return None;
    }
    let mut s = store().lock();
    match s.entries.get_mut(url) {
        Some(Entry::Ready(l, seen)) => {
            *seen = elapsed();
            Some(l.clone())
        }
        Some(Entry::Loading) | Some(Entry::Failed) => None,
        None => {
            s.entries.insert(url.to_string(), Entry::Loading);
            drop(s);
            start_load(url.to_string());
            None
        }
    }
}

fn start_load(url: String) {
    crate::rt::spawn(async move {
        let result = fetch_and_decode(&url).await;
        let mut s = store().lock();
        match result {
            Ok(loaded) => {
                s.total_bytes += loaded.bytes;
                s.aspects.remove(&url);
                s.entries.insert(url, Entry::Ready(Arc::new(loaded), elapsed()));
                evict(&mut s, elapsed());
            }
            Err(err) => {
                log::debug!("image {url} failed: {err:#}");
                s.entries.insert(url, Entry::Failed);
            }
        }
        drop(s);
        crate::rt::request_redraw();
    });
}

/// The budget, or `PEEPOCHAT_DEV_IMAGE_MB` to try a smaller one.
fn budget() -> usize {
    static B: OnceLock<usize> = OnceLock::new();
    *B.get_or_init(|| std::env::var("PEEPOCHAT_DEV_IMAGE_MB").ok().and_then(|v| v.parse::<usize>().ok()).map_or(CACHE_BUDGET_BYTES, |mb| mb << 20))
}

fn evict(s: &mut Store, now: Duration) {
    if s.total_bytes <= budget() {
        return;
    }
    let mut old: Vec<(Duration, String)> = s
        .entries
        .iter()
        .filter_map(|(url, e)| match e {
            Entry::Ready(_, seen) if now.saturating_sub(*seen) > IN_USE => Some((*seen, url.clone())),
            _ => None,
        })
        .collect();
    old.sort();
    // A bit further than needed, so it isn't done again for every picture.
    for (_, url) in old {
        if s.total_bytes <= budget() / 10 * 9 {
            break;
        }
        if let Some(Entry::Ready(l, _)) = s.entries.remove(&url) {
            s.total_bytes = s.total_bytes.saturating_sub(l.bytes);
            s.aspects.insert(url, l.aspect());
        }
    }
    log::debug!("images: {} kept, {} MB", s.entries.len(), s.total_bytes >> 20);
}

/// Whether to keep a picture for next time: emotes, badges, paints and avatars, not stream previews, which change, or pictures people link.
fn is_kept(url: &str) -> bool {
    const HOSTS: &[&str] = &["cdn.7tv.app", "cdn.betterttv.net", "cdn.frankerfacez.com", "static-cdn.jtvnw.net", "files.kick.com", "d3aqoihi2n8ty8.cloudfront.net", "yt3.ggpht.com", "yt3.googleusercontent.com"];
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    !rest.contains("/previews-ttv/") && !rest.contains("thumbnail") && (HOSTS.contains(&host) || rest.contains("badge"))
}

async fn fetch_and_decode(url: &str) -> anyhow::Result<Loaded> {
    let kept = is_kept(url);
    if kept {
        let key = url.to_string();
        let saved = crate::rt::spawn_blocking(move || {
            let result = decode(crate::cache::read(&key)?);
            if result.is_err() {
                crate::cache::forget(&key);
            }
            result.ok()
        });
        if let Ok(Some(loaded)) = saved.await {
            return Ok(loaded);
        }
    }
    let bytes = match download(url).await {
        Ok(b) => b,
        // Once more after a hiccup, or the picture stays missing until a restart.
        Err(err) if err.downcast_ref::<reqwest::Error>().is_some_and(|e| e.status().is_none_or(|s| s.is_server_error() || s.as_u16() == 429)) => {
            crate::rt::sleep(Duration::from_secs(3)).await;
            download(url).await?
        }
        Err(err) => return Err(err),
    };
    let key = url.to_string();
    crate::rt::spawn_blocking(move || {
        let loaded = decode(bytes.clone())?;
        if kept {
            crate::cache::write(&key, &bytes);
        }
        Ok(loaded)
    })
    .await?
}

async fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    Ok(crate::rt::http().get(crate::rt::image_url(url).as_ref()).send().await?.error_for_status()?.bytes().await?.to_vec())
}

/// Colours across an image, left to right, as gradient stops: how image
/// paints (7TV) are drawn on names, a colour per glyph. `None` until the
/// image has loaded (it starts loading and the view is redrawn when it has).
/// Whether a loaded image is a dark mark on a see-through background (like GitHub's black cat), which would vanish on a dark theme.
pub fn is_dark(url: &str) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(d) = cache.lock().get(url) {
        return *d;
    }
    let Some(loaded) = get(url) else { return false };
    let Some(bytes) = loaded.image.as_bytes(0) else { return false };
    let (mut lum, mut a, mut clear) = (0f32, 0f32, 0usize);
    for px in bytes.chunks_exact(4) {
        let pa = px[3] as f32 / 255.;
        if pa < 0.1 {
            clear += 1;
        }
        // BGRA
        lum += (0.0722 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.2126 * px[2] as f32) / 255. * pa;
        a += pa;
    }
    let dark = a > 0.5 && lum / a < 0.25 && clear * 8 > bytes.len() / 4;
    cache.lock().insert(url.to_string(), dark);
    dark
}

pub fn colour_stops(url: &str) -> Option<Arc<Vec<(f32, gpui_kit::Rgba)>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<(f32, gpui_kit::Rgba)>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(s) = cache.lock().get(url) {
        return Some(s.clone());
    }
    let loaded = get(url)?;
    let size = loaded.image.size(0);
    let (w, h) = (size.width.0.max(1) as usize, size.height.0.max(1) as usize);
    let bytes = loaded.image.as_bytes(0)?;
    const N: usize = 12;
    let mut stops = Vec::with_capacity(N);
    for i in 0..N {
        // Average a column over the middle half of the image (BGRA).
        let x = ((i as f32 + 0.5) / N as f32 * w as f32) as usize;
        let (mut r, mut g, mut b, mut a, mut n) = (0f32, 0f32, 0f32, 0f32, 0f32);
        for y in h / 4..(h * 3 / 4).max(h / 4 + 1) {
            let o = (y * w + x.min(w - 1)) * 4;
            let Some(px) = bytes.get(o..o + 4) else { continue };
            let pa = px[3] as f32 / 255.;
            b += px[0] as f32 * pa;
            g += px[1] as f32 * pa;
            r += px[2] as f32 * pa;
            a += pa;
            n += 1.;
        }
        if a > 0.01 {
            stops.push((i as f32 / (N - 1) as f32, gpui_kit::Rgba { r: r / a / 255., g: g / a / 255., b: b / a / 255., a: (a / n).max(0.6) }));
        }
    }
    let stops = Arc::new(stops);
    cache.lock().insert(url.to_string(), stops.clone());
    Some(stops)
}

#[test]
fn keeps_emotes_not_previews() {
    assert!(is_kept("https://cdn.7tv.app/emote/x/2x.webp") && is_kept("https://www.badgehq.xyz/badges/v1/a-2x.webp"));
    assert!(!is_kept("https://static-cdn.jtvnw.net/previews-ttv/live_user_x-440x248.jpg") && !is_kept("https://i.imgur.com/a.png"));
}

fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        Some(ImageFormat::Svg)
    } else if bytes.starts_with(&[0, 0, 1, 0]) {
        // Favicons.
        Some(ImageFormat::Ico)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

fn decode(bytes: Vec<u8>) -> anyhow::Result<Loaded> {
    let format = sniff(&bytes).ok_or_else(|| anyhow::anyhow!("unsupported image format"))?;
    let svg = SVG.get().ok_or_else(|| anyhow::anyhow!("image decoder not initialised"))?;
    let image = Image::from_bytes(format, bytes).to_image_data(svg.clone())?;
    let frames = image.frame_count().max(1);
    let size = image.size(0);
    let (width, height) = (size.width.0.max(1) as u32, size.height.0.max(1) as u32);
    let bytes = width as usize * height as usize * 4 * frames;
    if bytes > MAX_DECODED_BYTES {
        anyhow::bail!("decoded image too large ({bytes} bytes)");
    }
    let mut frame_ends = Vec::with_capacity(frames);
    let mut total = 0u64;
    if frames > 1 {
        for i in 0..frames {
            let mut ms = Duration::from(image.delay(i)).as_millis() as u64;
            // Browsers treat <=10ms delays as 100ms; match that behaviour.
            if ms <= 10 {
                ms = 100;
            }
            total += ms;
            frame_ends.push(total);
        }
    }
    Ok(Loaded { image, frame_ends, total_ms: total, width, height, bytes })
}

/// An element that paints `url` into its bounds (keeping the given size),
/// animated from the shared clock.
pub fn remote_image(url: impl Into<String>, width: f32, height: f32, radius: f32) -> impl IntoElement {
    let url: String = url.into();
    div().w(px(width)).h(px(height)).flex_none().child(
        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                paint(&url, bounds, radius, window);
            },
        )
        .size_full(),
    )
}

/// An image that is only fetched once it's scrolled into view.
pub fn lazy_image(url: impl Into<String>, width: f32, height: f32) -> impl IntoElement {
    let url: String = url.into();
    div().w(px(width)).h(px(height)).flex_none().child(
        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                if window.content_mask().bounds.intersects(&bounds) {
                    paint(&url, bounds, 0., window);
                }
            },
        )
        .size_full(),
    )
}

pub fn paint(url: &str, bounds: Bounds<Pixels>, radius: f32, window: &mut Window) {
    let Some(img) = get(url) else {
        waiting_views().lock().insert(window.current_view());
        return;
    };
    let animate = ANIMATIONS_ENABLED.load(Ordering::Relaxed);
    let frame = if animate && img.is_animated() {
        let now = elapsed();
        let next = img.next_change_ms(now);
        let mut views = animated_views().lock();
        let at = views.entry(window.current_view()).or_insert(u64::MAX);
        *at = (*at).min(next);
        img.frame_at(now)
    } else {
        0
    };
    // Fit (contain) inside bounds, centered.
    let bw: f32 = bounds.size.width.into();
    let bh: f32 = bounds.size.height.into();
    let aspect = img.aspect();
    let (w, h) = if bw / bh.max(0.01) > aspect { (bh * aspect, bh) } else { (bw, bw / aspect.max(0.01)) };
    let origin = bounds.origin + gpui_kit::point(px((bw - w) / 2.0), px((bh - h) / 2.0));
    let image_bounds = Bounds::new(origin, gpui_kit::size(px(w), px(h)));
    let _ = window.paint_image(image_bounds, image_bounds, Corners::all(px(radius)), img.image.clone(), frame, false);
}

/// Logical (1x) width for an image displayed at `height`, using the decoded
/// aspect when available and `fallback_aspect` otherwise.
pub fn width_for(url: &str, height: f32, fallback_aspect: f32) -> f32 {
    let s = store().lock();
    let aspect = match s.entries.get(url) {
        Some(Entry::Ready(l, _)) => l.aspect(),
        _ => s.aspects.get(url).copied().unwrap_or(fallback_aspect),
    };
    (height * aspect).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_pictures_not_seen_for_longest() {
        let mut s = Store::default();
        let secs = Duration::from_secs;
        for (url, seen) in [("old", 10), ("older", 5), ("newer", 50), ("shown", 99)] {
            let image = Arc::new(RenderImage::new(Vec::new()));
            let bytes = CACHE_BUDGET_BYTES / 3;
            s.total_bytes += bytes;
            s.entries.insert(url.into(), Entry::Ready(Arc::new(Loaded { image, frame_ends: Vec::new(), total_ms: 0, width: 20, height: 10, bytes }), secs(seen)));
        }
        evict(&mut s, secs(100));
        let mut left: Vec<&str> = s.entries.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["newer", "shown"]);
        assert_eq!(s.aspects["older"], 2.);
        // What's on screen stays, whatever it takes.
        s.total_bytes *= 10;
        evict(&mut s, secs(51));
        assert_eq!(s.entries.len(), 2);
    }
}
