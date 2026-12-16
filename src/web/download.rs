//! The browser build's "Download for desktop" link: the newest release's
//! file for the visitor's OS, else the releases page.
//!
//! Pre-releases count (the first release is one), so this reads the releases
//! list rather than `/releases/latest`. GitHub allows 60 unauthenticated calls
//! an hour per address, so the answer is kept in localStorage for an hour.

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

pub const REPO_URL: &str = "https://github.com/DanBagh/PeepoChat";
const RELEASES_URL: &str = "https://github.com/DanBagh/PeepoChat/releases/latest";
const API_URL: &str = "https://api.github.com/repos/DanBagh/PeepoChat/releases?per_page=10";
const CACHE: &str = "release-cache.json";
const CACHE_SECS: i64 = 60 * 60;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Cached {
    fetched_at: i64,
    os: Os,
    version: String,
    url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Os {
    Windows,
    MacArm,
    MacIntel,
    Linux,
    Other,
}

impl Os {
    fn asset(self) -> Option<&'static str> {
        Some(match self {
            Os::Windows => "peepochat-windows-x86_64.zip",
            Os::MacArm => "peepochat-macos-aarch64.zip",
            Os::MacIntel => "peepochat-macos-x86_64.zip",
            Os::Linux => "peepochat-linux-x86_64.tar.gz",
            Os::Other => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Os::Windows => "Windows",
            Os::MacArm => "macOS (Apple silicon)",
            Os::MacIntel => "macOS (Intel)",
            Os::Linux => "Linux",
            Os::Other => "",
        }
    }
}

static FOUND: RwLock<Option<Cached>> = RwLock::new(None);

/// Where the link goes right now.
pub fn url() -> String {
    FOUND.read().as_ref().and_then(|c| c.url.clone()).unwrap_or_else(|| RELEASES_URL.to_string())
}

/// What the link's tooltip says.
pub fn tooltip() -> String {
    match FOUND.read().as_ref() {
        Some(c) if c.url.is_some() => format!("PeepoChat {} for {}, from GitHub", c.version, c.os.label()),
        _ => "All PeepoChat downloads, on GitHub".to_string(),
    }
}

/// Look up the download in the background.
pub fn start() {
    crate::rt::spawn(async {
        let os = detect().await;
        let now = chrono::Utc::now().timestamp();
        let cached = crate::store::read(CACHE).and_then(|s| serde_json::from_str::<Cached>(&s).ok());
        if let Some(c) = cached.filter(|c| c.os == os && now - c.fetched_at < CACHE_SECS) {
            *FOUND.write() = Some(c);
            return;
        }
        match lookup(os).await {
            Ok((version, url)) => {
                let c = Cached { fetched_at: now, os, version, url };
                crate::store::write(CACHE, &serde_json::to_string(&c).unwrap_or_default());
                *FOUND.write() = Some(c);
            }
            Err(err) => log::warn!("could not look up the desktop download: {err:#}"),
        }
    });
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// The newest release (pre-releases included) and its file for `os`.
async fn lookup(os: Os) -> anyhow::Result<(String, Option<String>)> {
    let releases: Vec<Release> = crate::rt::get_json(API_URL).await?;
    let release = releases.into_iter().find(|r| !r.draft).ok_or_else(|| anyhow::anyhow!("no releases"))?;
    let url = os
        .asset()
        .and_then(|name| release.assets.iter().find(|a| a.name == name))
        .map(|a| a.browser_download_url.clone());
    Ok((release.tag_name, url))
}

async fn detect() -> Os {
    let Some(nav) = web_sys::window().map(|w| w.navigator()) else { return Os::Other };
    let ua = nav.user_agent().unwrap_or_default();
    // Phones and tablets first: their user agents also name Linux or Mac OS.
    if ["Android", "iPhone", "iPad", "CrOS"].iter().any(|s| ua.contains(s)) {
        return Os::Other;
    }
    if ua.contains("Windows") {
        return Os::Windows;
    }
    if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        // iPads ask for the desktop site with a Mac user agent; they have touch.
        if nav.max_touch_points() > 1 {
            return Os::Other;
        }
        // Every browser says "Intel" here. Chromium can say which CPU it really
        // is; otherwise assume Apple silicon, which every Mac since 2020 has.
        return match arch(&nav).await.as_deref() {
            Some("x86") => Os::MacIntel,
            _ => Os::MacArm,
        };
    }
    if ua.contains("Linux") {
        return Os::Linux;
    }
    Os::Other
}

/// `navigator.userAgentData.getHighEntropyValues(["architecture"])`, where available.
async fn arch(nav: &web_sys::Navigator) -> Option<String> {
    use wasm_bindgen::{JsCast, JsValue};
    let data = js_sys::Reflect::get(nav, &JsValue::from_str("userAgentData")).ok().filter(|d| d.is_object())?;
    let get = js_sys::Reflect::get(&data, &JsValue::from_str("getHighEntropyValues")).ok()?.dyn_into::<js_sys::Function>().ok()?;
    let hints = js_sys::Array::of1(&JsValue::from_str("architecture"));
    let promise = get.call1(&data, &hints).ok()?.dyn_into::<js_sys::Promise>().ok()?;
    let values = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
    js_sys::Reflect::get(&values, &JsValue::from_str("architecture")).ok()?.as_string()
}
