//! HTTP/1.1 requests one after another on one open connection, each with its body in hand and
//! its answer read whole. Who it is to, and over what, is the caller's: the relay's `/f/`
//! (`files.rs`), the inbox for problem reports (`problem_report/send.rs`).

use std::time::Instant;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use voipc_protocol::ws;

#[cfg(test)]
mod tests;

/// The longest answer head the relay writes is well under this.
const MAX_HEAD: usize = 8 * 1024;
/// The longest answer: one chunk of a file, with some room.
const MAX_BODY: u64 = (1024 + 64) * 1024;

/// One answer.
pub(crate) struct Reply {
    pub(crate) status: u16,
    head: String,
    pub(crate) body: Vec<u8>,
    /// The relay closes the connection after it.
    pub(crate) close: bool,
}

impl Reply {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        ws::header(&self.head, name)
    }
}

/// HTTP/1.1 requests one after another on `stream`, each with its body in
/// hand, as the relay's `/f/` serves them (`files.rs serve_http1`).
pub(crate) struct Http<S> {
    stream: S,
    buf: Vec<u8>,
    /// When its last answer ended.
    pub(crate) used: Instant,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Http<S> {
    pub(crate) fn new(stream: S) -> Self {
        Http {
            stream,
            buf: Vec::new(),
            used: Instant::now(),
        }
    }

    pub(crate) async fn request(&mut self, head: &str, body: &[u8]) -> std::io::Result<Reply> {
        let wrote = async {
            self.stream.write_all(head.as_bytes()).await?;
            self.stream.write_all(body).await?;
            self.stream.flush().await
        }
        .await;
        // The relay may answer before the body (a ticket that has gone) and
        // close: that answer is still worth reading
        match (wrote, self.answer().await) {
            (Ok(()), Ok(reply)) => Ok(reply),
            // Not all of the body went out: nothing more goes on this one
            (Err(_), Ok(reply)) => Ok(Reply {
                close: true,
                ..reply
            }),
            (Err(e), Err(_)) | (Ok(()), Err(e)) => Err(e),
        }
    }

    async fn answer(&mut self) -> std::io::Result<Reply> {
        let bad =
            |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_string());
        let end = loop {
            if let Some(end) = ws::find_header_end(&self.buf) {
                break end;
            }
            if self.buf.len() > MAX_HEAD {
                return Err(bad("an answer head that does not end"));
            }
            self.fill().await?;
        };
        let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
        self.buf.drain(..end);
        let status = head
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("HTTP/1.1 "))
            .and_then(|rest| rest.get(..3))
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| bad("not an HTTP/1.1 answer"))?;
        let len = match ws::header(&head, "content-length").map(str::parse::<u64>) {
            Some(Ok(n)) => n,
            None if status == 204 => 0,
            _ => return Err(bad("an answer without its length")),
        };
        if len > MAX_BODY {
            return Err(bad("an answer longer than a chunk"));
        }
        let len = len as usize;
        while self.buf.len() < len {
            self.fill().await?;
        }
        let rest = self.buf.split_off(len);
        let body = std::mem::replace(&mut self.buf, rest);
        self.used = Instant::now();
        let close =
            ws::header(&head, "connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
        Ok(Reply {
            status,
            head,
            body,
            close,
        })
    }

    async fn fill(&mut self) -> std::io::Result<()> {
        // Straight into the heap buffer: a stack array here is held across the
        // await and lands in every command future, which Android starts on the
        // WebView's small JavaBridge stack (D2-02, a crash on Load)
        self.buf.reserve(16 * 1024);
        let n = self.stream.read_buf(&mut self.buf).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}
