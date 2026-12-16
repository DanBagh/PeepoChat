//! Browser: futures run on the page's event loop (`spawn_local`), timers are
//! `setTimeout`.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{AbortHandle as FutAbortHandle, Abortable};

/// The task ended before producing a value (aborted, or it panicked).
#[derive(Debug)]
pub struct JoinError;

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("task was cancelled")
    }
}

impl std::error::Error for JoinError {}

/// Stops a spawned task the next time it yields.
#[derive(Clone, Debug)]
pub struct AbortHandle(FutAbortHandle);

impl AbortHandle {
    pub fn abort(&self) {
        self.0.abort();
    }
}

/// Like tokio's: await it for the task's output; dropping it detaches the task.
pub struct JoinHandle<T> {
    rx: oneshot::Receiver<T>,
    abort: AbortHandle,
}

impl<T> JoinHandle<T> {
    pub fn abort_handle(&self) -> AbortHandle {
        self.abort.clone()
    }

    pub fn abort(&self) {
        self.abort.abort();
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.rx).poll(cx).map(|r| r.map_err(|_| JoinError))
    }
}

/// Spawn a future on the page's event loop. The handle can be awaited from GPUI.
pub fn spawn<F>(fut: F) -> JoinHandle<F::Output>
where
    F: Future + 'static,
    F::Output: 'static,
{
    let (handle, registration) = FutAbortHandle::new_pair();
    let (tx, rx) = oneshot::channel();
    let fut = Abortable::new(fut, registration);
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(out) = fut.await {
            let _ = tx.send(out);
        }
    });
    JoinHandle { rx, abort: AbortHandle(handle) }
}

/// There are no other threads to move work to, so this runs `f` right away.
pub async fn spawn_blocking<T: 'static>(f: impl FnOnce() -> T + 'static) -> Result<T, JoinError> {
    Ok(f())
}

pub async fn sleep(duration: Duration) {
    // setTimeout takes a 32-bit millisecond count.
    let ms = duration.as_millis().min(i32::MAX as u128) as u32;
    gloo_timers::future::TimeoutFuture::new(ms).await
}

/// Open a link in a new tab.
pub fn open_url(url: &str) {
    let Some(window) = web_sys::window() else { return };
    if let Err(err) = window.open_with_url_and_target(url, "_blank") {
        log::warn!("could not open {url}: {err:?}");
    }
}

/// A web page has no folders to show.
pub fn open_path(path: &std::path::Path) {
    log::info!("can't open {} in the browser", path.display());
}
