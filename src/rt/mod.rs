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
