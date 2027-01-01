//! The app's async runtime, the same API on desktop and in the browser.
//!
//! GPUI has its own async executors; networking needs something else:
//!
//! * Desktop: a tokio runtime. `reqwest` and `tokio-tungstenite` need it, and
//!   all network work is spawned onto it. `tokio::task::JoinHandle` is
//!   executor-agnostic, so GPUI tasks can simply `.await` what [`spawn`] returns.
//! * Browser: the page's own event loop. `reqwest` speaks `fetch`, sockets are
//!   the browser's `WebSocket` ([`ws`]), timers are `setTimeout`, and spawned
//!   futures run on the main thread, so they need not be `Send` ([`MaybeSend`]).
//!
//! Code outside this module uses only what is here (`rt::sleep`, not
//! `tokio::time::sleep`) so it builds for both. tokio's channels and `select!`
//! are runtime-free and fine everywhere.

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

pub use web_time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub use native::*;

#[cfg(target_family = "wasm")]
mod web;
#[cfg(target_family = "wasm")]
pub use web::*;

pub mod ws;

static HTTP: OnceLock<reqwest::Client> = OnceLock::new();

pub const USER_AGENT: &str = concat!("PeepoChat/", env!("CARGO_PKG_VERSION"));
/// Some sites (Kick, link previews) refuse non-browser user agents. Browsers
/// send their own and ignore this.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

/// Requests that should look like they come from a browser.
pub trait BrowserUa {
    /// Send a browser's user agent on the desktop. In the browser the page's
    /// own is sent anyway, and setting one makes Firefox ask the site for
    /// permission first (a CORS preflight), which most sites refuse.
    fn browser_ua(self) -> Self;
}

impl BrowserUa for reqwest::RequestBuilder {
    fn browser_ua(self) -> Self {
        #[cfg(not(target_family = "wasm"))]
        return self.header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT);
        #[cfg(target_family = "wasm")]
        self
    }
}

/// The site the browser build is served from (`https://preview.peepochat.com`).
#[cfg(target_family = "wasm")]
pub fn site_origin() -> String {
    web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default()
}

#[cfg(target_family = "wasm")]
fn site_route(route: &str, url: &str) -> String {
    let enc: String = url::form_urlencoded::byte_serialize(url.as_bytes()).collect();
    format!("{}/api/{route}?url={enc}", site_origin())
}

/// Where to fetch another site's page or API from. A page can only read
/// sites that send CORS headers, so the browser build goes through the
/// site's Worker (`/api/preview`, webapp/worker/proxy.ts). Its answer has
/// the page's final address in `X-Final-Url`, and for files no body but
/// their size in `X-Upstream-Length`.
pub fn page_url(url: &str) -> String {
    #[cfg(target_family = "wasm")]
    return site_route("preview", url);
    #[cfg(not(target_family = "wasm"))]
    url.to_string()
}

/// Where to fetch an image from. Most emote and avatar hosts send CORS
/// headers; the rest (BetterTTV's CDN, link thumbnails) go through the
/// site's Worker in the browser build.
pub fn image_url(url: &str) -> std::borrow::Cow<'_, str> {
    #[cfg(target_family = "wasm")]
    {
        const CORS_HOSTS: &[&str] = &[
            "cdn.7tv.app",
            "static-cdn.jtvnw.net",
            "cdn.frankerfacez.com",
            "files.kick.com",
            "i.ytimg.com",
            "pbs.twimg.com",
            "cdn.discordapp.com",
            "i.imgur.com",
        ];
        let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string));
        if host.is_some_and(|h| CORS_HOSTS.contains(&h.as_str())) || url.starts_with(&site_origin()) || url.starts_with("data:") {
            return std::borrow::Cow::Borrowed(url);
        }
        return std::borrow::Cow::Owned(site_route("image", url));
    }
    #[cfg(not(target_family = "wasm"))]
    std::borrow::Cow::Borrowed(url)
}

/// Where audio plays from in the browser: the file itself, or through the
/// site's Worker for hosts that only serve their own site (Vocaroo).
#[cfg(target_family = "wasm")]
pub fn media_stream_url(url: &str) -> String {
    if url.contains("vocaroo.com/") {
        return site_route("media", url);
    }
    url.to_string()
}

/// Where to call a kick.com API from. kick.com is behind bot protection and
/// web.kick.com sends no CORS headers, so the browser build goes through the
/// site's Worker (`/api/kick/…`, webapp/worker/kick.ts). So does StreamDatabase, for cosmetic news.
pub fn kick_url(url: String) -> String {
    #[cfg(target_family = "wasm")]
    {
        for (from, to) in [
            ("https://kick.com/api/v2/", "/api/kick/v2/"),
            ("https://kick.com/emotes/", "/api/kick/emotes/"),
            ("https://web.kick.com/api/v1/realtime/", "/api/kick/realtime/"),
            ("https://api.streamdatabase.com/twitch/", "/api/news/"),
        ] {
            if let Some(rest) = url.strip_prefix(from) {
                return format!("{}{to}{rest}", site_origin());
            }
        }
    }
    url
}

/// `Send` on desktop, where spawned work runs on tokio's thread pool; nothing
/// in the browser, where everything runs on the page's one thread and
/// `fetch`/`WebSocket` futures aren't `Send`.
#[cfg(not(target_family = "wasm"))]
pub trait MaybeSend: Send {}
#[cfg(not(target_family = "wasm"))]
impl<T: Send> MaybeSend for T {}
#[cfg(target_family = "wasm")]
pub trait MaybeSend {}
#[cfg(target_family = "wasm")]
impl<T> MaybeSend for T {}

/// A boxed future that is `Send` where [`MaybeSend`] means `Send`.
#[cfg(not(target_family = "wasm"))]
pub type BoxFuture<'a, T> = futures::future::BoxFuture<'a, T>;
#[cfg(target_family = "wasm")]
pub type BoxFuture<'a, T> = futures::future::LocalBoxFuture<'a, T>;

/// Run a future on the network runtime and await its result from any executor.
pub async fn run<F, T>(fut: F) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>> + MaybeSend + 'static,
    T: MaybeSend + 'static,
{
    spawn(fut).await?
}

/// Whether the computer slept between two looks at the clock, `waited` apart as far as the app knows.
pub fn slept(since: SystemTime, now: SystemTime, waited: Duration) -> bool {
    // Browsers run the timers of a tab in the background only once a minute.
    let late = Duration::from_secs(if cfg!(target_family = "wasm") { 240 } else { 45 });
    now.duration_since(since).is_ok_and(|gone| gone > waited + late)
}

/// Shared HTTP client (connection pooling, gzip, sane timeouts on desktop;
/// the browser decides those itself).
pub fn http() -> &'static reqwest::Client {
    HTTP.get_or_init(|| {
        let builder = reqwest::Client::builder();
        #[cfg(not(target_family = "wasm"))]
        let builder = builder
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8);
        builder.build().expect("failed to build http client")
    })
}

/// Wait until `deadline`.
pub async fn sleep_until(deadline: Instant) {
    sleep(deadline.saturating_duration_since(Instant::now())).await
}

/// A future didn't finish in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elapsed;

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("deadline has elapsed")
    }
}

impl std::error::Error for Elapsed {}

/// Run `fut`, giving up after `duration`.
pub async fn timeout<F: Future>(duration: Duration, fut: F) -> Result<F::Output, Elapsed> {
    timeout_at(Instant::now() + duration, fut).await
}

/// Run `fut`, giving up at `deadline`.
pub async fn timeout_at<F: Future>(deadline: Instant, fut: F) -> Result<F::Output, Elapsed> {
    let fut = std::pin::pin!(fut);
    let sleep = std::pin::pin!(sleep_until(deadline));
    match futures::future::select(fut, sleep).await {
        futures::future::Either::Left((out, _)) => Ok(out),
        futures::future::Either::Right(_) => Err(Elapsed),
    }
}

/// Ticks every `period`, the first one at `start`. Ticks missed while the
/// owner was busy are skipped, not bunched up.
pub struct Interval {
    next: Instant,
    period: Duration,
}

/// An interval whose first tick is immediate.
pub fn interval(period: Duration) -> Interval {
    interval_at(Instant::now(), period)
}

pub fn interval_at(start: Instant, period: Duration) -> Interval {
    Interval { next: start, period }
}

impl Interval {
    /// Wait for the next tick; cancel-safe, so it can sit in `select!`.
    pub async fn tick(&mut self) -> Instant {
        sleep_until(self.next).await;
        let now = Instant::now();
        let at = self.next;
        self.next += self.period;
        if self.next <= now {
            self.next = now + self.period;
        }
        at
    }
}

// ---------------------------------------------------------------------------
// Redraw requests from background work (image decoded, link preview fetched…)
// ---------------------------------------------------------------------------

static REDRAW_TX: OnceLock<futures::channel::mpsc::UnboundedSender<()>> = OnceLock::new();

/// Called once by the UI; returns the receiving end it should poll.
pub fn install_redraw_channel() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let _ = REDRAW_TX.set(tx);
    rx
}

/// Ask the UI to repaint (coalesced by the receiver). Safe from any thread.
pub fn request_redraw() {
    if let Some(tx) = REDRAW_TX.get() {
        let _ = tx.unbounded_send(());
    }
}

/// GET a URL and deserialize JSON, with a useful error on non-2xx.
pub async fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> anyhow::Result<T> {
    let resp = http().get(url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("GET {url} -> {status}");
    }
    Ok(resp.json::<T>().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_sleep() {
        let (t, s) = (UNIX_EPOCH, Duration::from_secs);
        assert!(!slept(t, t + s(6), s(5)));
        assert!(slept(t, t + s(600), s(5)));
        // The clock was set back.
        assert!(!slept(t + s(600), t, s(5)));
    }
}
