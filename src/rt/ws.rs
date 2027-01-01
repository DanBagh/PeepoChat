//! WebSockets with one API: tokio-tungstenite on desktop, the browser's
//! `WebSocket` in wasm. Both yield and accept tungstenite's [`Message`], so
//! platform code is the same for each.
//!
//! In the browser, `Ping`/`Pong` frames are handled by the browser itself
//! (sending one is a no-op) and request headers can't be set.

#[cfg(not(target_family = "wasm"))]
pub use tokio_tungstenite::tungstenite;
#[cfg(target_family = "wasm")]
pub use ::tungstenite;

#[allow(unused_imports)]
pub use tungstenite::{Error, Message};

#[cfg(not(target_family = "wasm"))]
pub type WebSocket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Give up after a while: on a network that just went away the attempt can hang for good.
async fn in_time<T>(attempt: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    crate::rt::timeout(std::time::Duration::from_secs(20), attempt).await.unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "connecting took too long").into()))
}

/// Open a socket to `url`.
#[cfg(not(target_family = "wasm"))]
pub async fn connect(url: &str) -> Result<WebSocket, Error> {
    Ok(in_time(tokio_tungstenite::connect_async(url)).await?.0)
}

/// Open a socket with a custom handshake (extra headers, cookies…).
#[cfg(not(target_family = "wasm"))]
pub async fn connect_request(request: tungstenite::handshake::client::Request) -> Result<WebSocket, Error> {
    Ok(in_time(tokio_tungstenite::connect_async(request)).await?.0)
}

#[cfg(target_family = "wasm")]
#[allow(unused_imports)]
pub use web::{WebSocket, connect, connect_request};

#[cfg(target_family = "wasm")]
mod web {
    use std::cell::RefCell;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::task::{Context, Poll};

    use futures::channel::{mpsc, oneshot};
    use futures::{Sink, Stream};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    use super::{Error, Message, tungstenite};

    fn js_error(what: &str, err: impl std::fmt::Debug) -> Error {
        Error::Io(std::io::Error::other(format!("{what}: {err:?}")))
    }

    /// A browser `WebSocket` as a `Stream` of incoming and a `Sink` of outgoing
    /// messages. Dropping it closes the socket.
    pub struct WebSocket {
        socket: web_sys::WebSocket,
        incoming: mpsc::UnboundedReceiver<Result<Message, Error>>,
        // Kept alive for as long as the socket can call them.
        _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _on_error: Closure<dyn FnMut(web_sys::Event)>,
        _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
        _on_open: Closure<dyn FnMut(web_sys::Event)>,
    }

    pub async fn connect(url: &str) -> Result<WebSocket, Error> {
        let socket = web_sys::WebSocket::new(url).map_err(|e| js_error("could not open WebSocket", e))?;
        socket.set_binary_type(web_sys::BinaryType::Arraybuffer);

        // Every event lands in `incoming`. Close drops the sender so the stream ends.
        let (tx, incoming) = mpsc::unbounded::<Result<Message, Error>>();
        let tx = Rc::new(RefCell::new(Some(tx)));
        let send = {
            let tx = tx.clone();
            move |item: Result<Message, Error>| {
                if let Some(tx) = tx.borrow().as_ref() {
                    let _ = tx.unbounded_send(item);
                }
            }
        };
        // Resolved by the first of open, error or close.
        let (opened_tx, opened) = oneshot::channel::<Result<(), Error>>();
        let opened_tx = Rc::new(RefCell::new(Some(opened_tx)));

        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new({
            let send = send.clone();
            move |ev: web_sys::MessageEvent| {
                let data = ev.data();
                if let Some(text) = data.as_string() {
                    send(Ok(Message::text(text)));
                } else if let Ok(buf) = data.dyn_into::<js_sys::ArrayBuffer>() {
                    send(Ok(Message::binary(js_sys::Uint8Array::new(&buf).to_vec())));
                }
            }
        });
        let on_open = Closure::<dyn FnMut(web_sys::Event)>::new({
            let opened_tx = opened_tx.clone();
            move |_| {
                if let Some(o) = opened_tx.borrow_mut().take() {
                    let _ = o.send(Ok(()));
                }
            }
        });
        let on_error = Closure::<dyn FnMut(web_sys::Event)>::new({
            let opened_tx = opened_tx.clone();
            let send = send.clone();
            move |_| {
                // Browsers don't say what went wrong; a close event follows.
                match opened_tx.borrow_mut().take() {
                    Some(o) => {
                        let _ = o.send(Err(js_error("WebSocket error", "connection failed")));
                    }
                    None => send(Err(js_error("WebSocket error", "connection lost"))),
                }
            }
        });
        let on_close = Closure::<dyn FnMut(web_sys::CloseEvent)>::new({
            let opened_tx = opened_tx.clone();
            move |ev: web_sys::CloseEvent| {
                if let Some(o) = opened_tx.borrow_mut().take() {
                    let _ = o.send(Err(js_error("WebSocket closed", ev.code())));
                }
                let frame = tungstenite::protocol::CloseFrame { code: ev.code().into(), reason: ev.reason().into() };
                if let Some(tx) = tx.borrow_mut().take() {
                    let _ = tx.unbounded_send(Ok(Message::Close(Some(frame))));
                }
            }
        });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        socket.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));

        let ws = WebSocket { socket, incoming, _on_message: on_message, _on_error: on_error, _on_close: on_close, _on_open: on_open };
        super::in_time(async { opened.await.unwrap_or(Err(Error::ConnectionClosed)) }).await?;
        Ok(ws)
    }

    /// Browsers can't send custom handshake headers: only the URL is used.
    pub async fn connect_request(request: tungstenite::handshake::client::Request) -> Result<WebSocket, Error> {
        if request.headers().len() > 0 {
            log::debug!("ignoring WebSocket request headers in the browser");
        }
        connect(&request.uri().to_string()).await
    }

    impl Drop for WebSocket {
        fn drop(&mut self) {
            self.socket.set_onmessage(None);
            self.socket.set_onopen(None);
            self.socket.set_onerror(None);
            self.socket.set_onclose(None);
            let _ = self.socket.close();
        }
    }

    impl Stream for WebSocket {
        type Item = Result<Message, Error>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Pin::new(&mut self.incoming).poll_next(cx)
        }
    }

    impl Sink<Message> for WebSocket {
        type Error = Error;

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Error> {
            if self.socket.ready_state() != web_sys::WebSocket::OPEN {
                return Err(Error::AlreadyClosed);
            }
            match item {
                Message::Text(text) => self.socket.send_with_str(text.as_str()),
                Message::Binary(data) => self.socket.send_with_u8_array(&data),
                Message::Close(frame) => match frame {
                    Some(f) => self.socket.close_with_code_and_reason(f.code.into(), f.reason.as_str()),
                    None => self.socket.close(),
                },
                // The browser answers pings itself and doesn't let pages send them.
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => Ok(()),
            }
            .map_err(|e| js_error("WebSocket send failed", e))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Error>> {
            let _ = self.socket.close();
            Poll::Ready(Ok(()))
        }
    }
}
