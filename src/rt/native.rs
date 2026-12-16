//! Desktop: a tokio runtime on its own threads.

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

pub use tokio::task::{AbortHandle, JoinError, JoinHandle};

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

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
pub fn spawn<F>(fut: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(fut)
}

/// Run CPU-heavy work (image decoding…) off the async threads.
pub async fn spawn_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, JoinError> {
    tokio::task::spawn_blocking(f).await
}

pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await
}

/// Open a link in the user's browser.
pub fn open_url(url: &str) {
    if let Err(err) = open::that(url) {
        log::warn!("could not open {url}: {err}");
    }
}

/// Open a folder in the file manager.
pub fn open_path(path: &std::path::Path) {
    if let Err(err) = open::that(path) {
        log::warn!("could not open {}: {err}", path.display());
    }
}
