//! Bridge between GPUI's executors and a tokio runtime.
//!
//! GPUI has its own async executors; networking crates (reqwest,
//! tokio-tungstenite) need tokio. All network work is spawned onto this
//! runtime. `tokio::task::JoinHandle` is executor-agnostic, so GPUI tasks can
//! simply `.await` the handle returned by [`spawn`].

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static HTTP: OnceLock<reqwest::Client> = OnceLock::new();

pub const USER_AGENT: &str = concat!("PeepoChat/", env!("CARGO_PKG_VERSION"));
/// Some sites (Kick, link previews) refuse non-browser user agents.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

pub fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("peepochat-net")
            .enable_all()
            .build()
            .expect("failed to start tokio runtime")
    })
}

/// Spawn a future on the tokio runtime. The handle can be awaited from GPUI.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(fut)
}

/// Run a future on tokio and await its result from any executor.
pub async fn run<F, T>(fut: F) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    spawn(fut).await?
}

/// Shared HTTP client (connection pooling, gzip, sane timeouts).
pub fn http() -> &'static reqwest::Client {
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .build()
            .expect("failed to build http client")
    })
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
