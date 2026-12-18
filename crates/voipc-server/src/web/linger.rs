//! A page connection's close that its last response survives: the stream hyper served on comes
//! back when hyper lets go of it ([`Lent`]), and is shut and read until the browser closes too
//! ([`close`]), instead of dropped.
//!
//! Dropped, a socket with the browser's last frames still unread (the window updates it sends
//! as it takes in a response) makes the kernel answer with a reset, which throws away whatever
//! of the response is still queued to go: a 2.4 MB wasm, or a file, cut short at the page
//! connection's lifetime (page.rs `PAGE_CONN_LIFETIME`), on CI's UI lane on 2026-12-08.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};

/// The longest a closed page connection is read for the browser's own close, as long as the
/// QUIC session's (quic_session.rs `LINGER`). A browser closes once it has the last byte, which
/// on a slow or crowded link can still be seconds away (the socket holds up to two congestion
/// windows); this bounds one that never closes. The connection keeps its pre-authentication slot
/// meanwhile, so one address holds no more sockets than before.
pub(super) const MOST_LINGER: Duration = Duration::from_secs(5);

/// Where a [`Lent`] stream comes back to.
pub(super) type Back<T> = Arc<Mutex<Option<T>>>;

/// A stream lent to hyper, which owns it until its connection ends and then drops it: the drop
/// hands the stream back (`Back`) instead of closing it.
pub(super) struct Lent<T> {
    io: Option<T>,
    back: Back<T>,
}

impl<T> Lent<T> {
    pub(super) fn new(io: T) -> (Self, Back<T>) {
        let back = Arc::new(Mutex::new(None));
        (
            Self {
                io: Some(io),
                back: back.clone(),
            },
            back,
        )
    }

    fn io(&mut self) -> Pin<&mut T>
    where
        T: Unpin,
    {
        // Only `drop` takes it out
        Pin::new(
            self.io
                .as_mut()
                .expect("a held stream is there until its drop"),
        )
    }
}

impl<T> Drop for Lent<T> {
    fn drop(&mut self) {
        if let Some(io) = self.io.take() {
            *self.back.lock().unwrap_or_else(PoisonError::into_inner) = Some(io);
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Lent<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.io().poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Lent<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.io().poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        self.io().poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.as_ref().is_some_and(T::is_write_vectored)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.io().poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.io().poll_shutdown(cx)
    }
}

/// Closes `io` so that what was written reaches the peer: its write side shut (TLS's
/// close_notify, then a FIN), then read and dropped until the peer closes as well, an error, or
/// [`MOST_LINGER`].
pub(super) async fn close<T: AsyncRead + AsyncWrite + Unpin>(mut io: T) {
    let _ = tokio::time::timeout(MOST_LINGER, async {
        // A stream hyper shut already says so, or shuts again: either is fine
        let _ = io.shutdown().await;
        let mut sink = [0u8; 4096];
        while let Ok(n) = io.read(&mut sink).await {
            if n == 0 {
                break;
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests;
