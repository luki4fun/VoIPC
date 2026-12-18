//! The HTTP side of files: the HTTP/1 requests on the TLS port that put and get chunks,
//! and their replies.

use super::*;

/// An answer to a `/f/` request, for either carrier to write.
pub(crate) struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Bytes,
}

/// Every `/f/` answer carries these: a page from another relay may fetch
/// here, never with credentials (the ticket is the only one, in a header).
pub(super) fn with_cors(mut reply: Reply) -> Reply {
    reply
        .headers
        .push(("access-control-allow-origin", "*".into()));
    reply.headers.push((
        "access-control-expose-headers",
        "content-range, upload-offset".into(),
    ));
    reply.headers.push(("cache-control", "no-store".into()));
    reply
}

/// A short answer in words, with the CORS headers.
pub(crate) fn text(status: u16, body: &'static str) -> Reply {
    with_cors(Reply {
        status,
        headers: vec![("content-type", "text/plain; charset=utf-8".into())],
        body: Bytes::from_static(body.as_bytes()),
    })
}

pub(super) fn at_offset(mut reply: Reply, n: u64) -> Reply {
    reply.headers.push(("upload-offset", n.to_string()));
    reply
}

/// Whether a request belongs here rather than to the tunnel or the page:
/// files, and the server's emotes (emotes.rs), on the same carriers.
pub(crate) fn is_file_path(target: &str) -> bool {
    target.starts_with("/f/") || target.starts_with("/e/")
}

/// A `/f/` request after its head, before its body.
pub(crate) enum Prepared {
    /// Answered already; there is no body to read.
    Reply(Reply),
    /// A chunk to upload: read at most `claim.max_body` bytes, then `finish_put`.
    Put(Claim),
    /// A download: `finish_get`, no body.
    Get { hash: [u8; 32], ticket: String },
    /// An emote's file to upload: read at most `len` bytes, then
    /// `emotes::finish_put`.
    EmotePut(crate::emotes::Upload),
}

/// Everything a `/f/` request can be refused for without its body: the
/// path, the method, the address's wrong tickets, the ticket, the offset, and
/// the upload's one slot for a chunk. No body is read for a request refused
/// here, and a body is never larger than its upload has left.
pub(crate) fn prepare(
    state: &ServerState,
    ip: IpAddr,
    method: &str,
    target: &str,
    authorization: Option<&str>,
) -> Prepared {
    if target.starts_with("/e/") {
        return crate::emotes::prepare(state, method, target, authorization);
    }
    let Some(store) = state.files.as_ref() else {
        return Prepared::Reply(text(404, NO_FILES.1));
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let Some(hash) = path.strip_prefix("/f/v1/").and_then(unhex::<32>) else {
        return Prepared::Reply(text(404, "not found"));
    };
    match method {
        "OPTIONS" => {
            return Prepared::Reply(with_cors(Reply {
                status: 204,
                headers: vec![
                    ("access-control-allow-methods", "GET, HEAD, PUT".into()),
                    (
                        "access-control-allow-headers",
                        "authorization, content-type, range".into(),
                    ),
                    ("access-control-max-age", "600".into()),
                ],
                body: Bytes::new(),
            }))
        }
        "GET" | "HEAD" | "PUT" => {}
        _ => {
            let mut reply = text(405, "method not allowed");
            reply
                .headers
                .push(("allow", "GET, HEAD, PUT, OPTIONS".into()));
            return Prepared::Reply(reply);
        }
    }
    let now = Instant::now();
    let Some(ticket) = authorization.and_then(|v| v.strip_prefix("Bearer ")) else {
        return Prepared::Reply(text(401, "a ticket is needed"));
    };
    if method != "PUT" {
        return Prepared::Get {
            hash,
            ticket: ticket.to_owned(),
        };
    }
    let offset = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("offset="))
        .and_then(|v| v.parse::<u64>().ok());
    let Some(offset) = offset else {
        return Prepared::Reply(text(400, "the offset is missing"));
    };
    match store.claim(hash, ticket, offset, now) {
        Ok(claim) => Prepared::Put(claim),
        Err(Put::Unauthorized) => Prepared::Reply(wrong_ticket(store, ip, now)),
        Err(Put::Conflict(n)) => {
            Prepared::Reply(at_offset(text(409, "the upload is elsewhere"), n))
        }
        Err(_) => Prepared::Reply(text(404, "the upload has ended")),
    }
}

/// A chunk's body is in: write it.
pub(crate) async fn finish_put(state: &Arc<ServerState>, claim: Claim, body: Bytes) -> Reply {
    let Some(store) = state.files.clone() else {
        return text(404, NO_FILES.1);
    };
    // In a task of its own, awaited: hyper drops a request on a reset stream
    // or at its connection's deadline, and a chunk cut off mid-write had its
    // bytes counted but not hashed, so the upload ended 422 (R1-05). The task
    // writes the chunk and tells whom it concerns whatever becomes of the
    // request; a retry then hears where the upload is.
    let state = state.clone();
    let task = tokio::spawn(async move {
        let (result, out) = store.put(claim, &body, Instant::now()).await;
        deliver(&state, out).await;
        result
    });
    let result = task.await.unwrap_or(Put::Failed);
    match result {
        Put::Accepted(n) => at_offset(text(204, ""), n),
        Put::Stored => text(201, "stored"),
        Put::Conflict(n) => at_offset(text(409, "the upload is elsewhere"), n),
        Put::Empty => text(400, "an empty chunk"),
        Put::TooLong => text(413, "more bytes than the upload has left"),
        Put::Mismatch => text(422, "the bytes are not the file named"),
        Put::Unauthorized | Put::Gone => text(404, "the upload has ended"),
        Put::Failed => text(500, "the relay could not store the file"),
    }
}

/// A download's range.
pub(crate) async fn finish_get(
    state: &ServerState,
    ip: IpAddr,
    hash: [u8; 32],
    ticket: &str,
    range: Option<&str>,
) -> Reply {
    let Some(store) = state.files.clone() else {
        return text(404, NO_FILES.1);
    };
    let now = Instant::now();
    match store.get(hash, ticket, range, now).await {
        Get::Bytes {
            start,
            end,
            total,
            data,
        } => with_cors(Reply {
            status: 206,
            headers: vec![
                ("content-type", "application/octet-stream".into()),
                ("content-range", format!("bytes {start}-{end}/{total}")),
            ],
            body: data,
        }),
        Get::Unsatisfiable(total) => {
            let mut reply = text(416, "outside the file");
            reply
                .headers
                .push(("content-range", format!("bytes */{total}")));
            reply
        }
        Get::Unauthorized => wrong_ticket(&store, ip, now),
        Get::Gone => text(404, "the file has gone: fetch it again"),
    }
}

/// One whole `/f/` request with its body in hand: what tests use.
#[cfg(test)]
pub(crate) async fn http(
    state: &Arc<ServerState>,
    ip: IpAddr,
    method: &str,
    target: &str,
    authorization: Option<&str>,
    range: Option<&str>,
    body: Bytes,
) -> Reply {
    match prepare(state, ip, method, target, authorization) {
        Prepared::Reply(reply) => reply,
        Prepared::Put(claim) if body.len() > claim.max_body => {
            text(413, "more bytes than the upload has left")
        }
        Prepared::Put(claim) => finish_put(state, claim, body).await,
        Prepared::Get { hash, ticket } => finish_get(state, ip, hash, &ticket, range).await,
        Prepared::EmotePut(upload) if body.len() != upload.len => {
            text(400, "the file is not the size it was said to be")
        }
        Prepared::EmotePut(upload) => crate::emotes::finish_put(state, upload, body).await,
    }
}

/// A file connection on HTTP/1.1 (the native clients'): requests one after
/// another, each body at most `MAX_CHUNK` with a `Content-Length`, until the
/// client is done or `CONN_LIFETIME` has passed, and never past
/// `CONN_LIFETIME` and `GRACE`, writes included. Like a page's h2
/// connection, it holds a pre-authentication slot while it lives.
pub(crate) async fn serve_http1<S>(
    mut stream: S,
    head: String,
    buf: Vec<u8>,
    state: Arc<ServerState>,
    peer: SocketAddr,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    const CONN_LIFETIME: Duration = Duration::from_secs(60);
    const GRACE: Duration = Duration::from_secs(30);
    let deadline = Instant::now() + CONN_LIFETIME;
    let mut slot = FileSlot {
        state: &state,
        ip: peer.ip(),
        held: false,
    };
    let served = serve_requests(&mut stream, head, buf, &state, peer, deadline, &mut slot);
    // No request starts after `deadline`, and the one under way gets its own
    // `BODY_TIME`
    if tokio::time::timeout(CONN_LIFETIME + BODY_TIME + GRACE, served)
        .await
        .is_err()
    {
        debug!(%peer, "file connection outlived its time");
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.shutdown()).await;
    debug!(%peer, "file connection closed");
}

/// A file connection's place in the file pool (`ConnLimits::to_files`), given
/// back to the pre pool when the connection ends, however it ends.
pub(super) struct FileSlot<'a> {
    state: &'a ServerState,
    ip: IpAddr,
    held: bool,
}

impl Drop for FileSlot<'_> {
    fn drop(&mut self) {
        if self.held {
            self.state.limits.back_from_files(self.ip);
        }
    }
}

/// How long one request's body may take on HTTP/1.1: a 1 MiB chunk needs
/// about 140 kbit/s for it, and a slower link sends smaller chunks.
pub(super) const BODY_TIME: Duration = Duration::from_secs(60);

pub(super) async fn serve_requests<S>(
    stream: &mut S,
    head: String,
    mut buf: Vec<u8>,
    state: &Arc<ServerState>,
    peer: SocketAddr,
    deadline: Instant,
    slot: &mut FileSlot<'_>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut next = Some(head);
    loop {
        let head = match next.take() {
            Some(head) => head,
            None => match tokio::time::timeout(
                crate::tunnel::HEAD_TIMEOUT,
                crate::tunnel::read_head(stream, &mut buf),
            )
            .await
            {
                Ok(crate::tunnel::Head::Got(head)) => head,
                _ => return,
            },
        };
        let Some((method, target)) = request_line(&head).filter(|_| crlf_only(&head)) else {
            let _ = write_reply(stream, &text(400, "bad request"), false, true).await;
            return;
        };
        let header = |name: &str| voipc_protocol::ws::header(&head, name);
        if header("transfer-encoding").is_some() {
            let _ = write_reply(
                stream,
                &text(501, "only Content-Length bodies"),
                false,
                true,
            )
            .await;
            return;
        }
        let Some(len) = content_length(&head) else {
            let _ = write_reply(stream, &text(400, "bad Content-Length"), false, true).await;
            return;
        };
        let closing = header("connection").is_some_and(|v| v.trim().eq_ignore_ascii_case("close"))
            || Instant::now() >= deadline;
        let reply = match prepare(state, peer.ip(), method, target, header("authorization")) {
            // Refused before its body: a body there may be is not read, so the
            // connection cannot carry on past it
            Prepared::Reply(reply) => {
                let _ = write_reply(stream, &reply, method == "HEAD", closing || len > 0).await;
                if len > 0 {
                    linger(stream, &buf, len).await;
                }
                if closing || len > 0 {
                    return;
                }
                continue;
            }
            Prepared::Put(claim) => {
                if len > claim.max_body {
                    let reply = text(413, "more bytes than the upload has left");
                    let _ = write_reply(stream, &reply, false, true).await;
                    linger(stream, &buf, len).await;
                    return;
                }
                // Counted from this request's head, not the connection's
                // start: a chunk on a reused connection gets as long as one on
                // a fresh one
                let body = match tokio::time::timeout(
                    BODY_TIME,
                    read_body(stream, &mut buf, len, BODY_IDLE),
                )
                .await
                {
                    Ok(Ok(body)) => body,
                    _ => return,
                };
                finish_put(state, claim, body).await
            }
            Prepared::Get { hash, ticket } => {
                if len > 0 {
                    let reply = text(400, "a download has no body");
                    let _ = write_reply(stream, &reply, false, true).await;
                    return;
                }
                finish_get(state, peer.ip(), hash, &ticket, header("range")).await
            }
            Prepared::EmotePut(upload) => {
                if len != upload.len {
                    let reply = text(400, "the file is not the size it was said to be");
                    let _ = write_reply(stream, &reply, false, true).await;
                    linger(stream, &buf, len).await;
                    return;
                }
                let body = match tokio::time::timeout(
                    BODY_TIME,
                    read_body(stream, &mut buf, len, BODY_IDLE),
                )
                .await
                {
                    Ok(Ok(body)) => body,
                    _ => return,
                };
                crate::emotes::finish_put(state, upload, body).await
            }
        };
        // A good ticket: out of the pre-authentication pool, which voice
        // joins from this address need, into the file one (`ConnLimits`)
        if !slot.held && reply.status < 300 {
            slot.held = state.limits.to_files(peer.ip());
        }
        if write_reply(stream, &reply, method == "HEAD", closing)
            .await
            .is_err()
            || closing
        {
            return;
        }
    }
}

/// How long a refused request's body is read for before the close.
pub(super) const LINGER: Duration = Duration::from_secs(5);

/// Before closing on a request whose body was refused unread: read and drop
/// what is left of it, at most `MAX_CHUNK`, for at most `LINGER`. Closed with
/// the body unread, the socket answers it with a reset, and a peer that has
/// not read the answer yet loses it (Windows drops received data on a reset):
/// a 409's `upload-offset` among them, which the resume path depends on
/// (P9-01). `buf` holds what was read past the head already.
pub(super) async fn linger<S: AsyncRead + Unpin>(stream: &mut S, buf: &[u8], len: usize) {
    let mut left = len.min(MAX_CHUNK).saturating_sub(buf.len());
    let mut chunk = [0u8; 16 * 1024];
    let _ = tokio::time::timeout(LINGER, async {
        while left > 0 {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    })
    .await;
}

/// Whether every line of a head ends in CRLF. A bare LF is a line break to
/// this parser (`str::lines`) and not to every other one, so a proxy in front
/// could read other headers than we do. There is none, so this is hardening
/// (S-029).
pub(super) fn crlf_only(head: &str) -> bool {
    let bytes = head.as_bytes();
    bytes.iter().enumerate().all(|(i, &b)| match b {
        b'\n' => i > 0 && bytes[i - 1] == b'\r',
        b'\r' => bytes.get(i + 1) == Some(&b'\n'),
        _ => true,
    })
}

/// The body's length: 0 without a `Content-Length`, `None` for one that is
/// repeated or not plain digits (`+5`, which `parse` takes), the other two
/// ways a proxy and this parser could disagree about where a body ends.
pub(super) fn content_length(head: &str) -> Option<usize> {
    let mut values = head.lines().skip(1).filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim())
    });
    let Some(value) = values.next() else {
        return Some(0);
    };
    if values.next().is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// `GET /f/v1/… HTTP/1.1` → the method and the target.
pub(super) fn request_line(head: &str) -> Option<(&str, &str)> {
    let mut parts = head.lines().next()?.split(' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    (version.starts_with("HTTP/1.") && parts.next().is_none()).then_some((method, target))
}

/// How long a body may go without a byte: a sender whose connection died (a
/// phone changing networks) would otherwise keep its upload's one chunk slot,
/// and every retry at that offset would hear 409, for all of `BODY_TIME`
/// (P9-02).
pub(super) const BODY_IDLE: Duration = Duration::from_secs(15);

/// `len` bytes of body, after what `buf` holds already; none for `idle` ends it.
pub(super) async fn read_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    len: usize,
    idle: Duration,
) -> std::io::Result<Bytes> {
    let mut chunk = [0u8; 16 * 1024];
    while buf.len() < len {
        let n = tokio::time::timeout(idle, stream.read(&mut chunk))
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let rest = buf.split_off(len);
    Ok(Bytes::from(std::mem::replace(buf, rest)))
}

pub(super) fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        501 => "Not Implemented",
        _ => "Internal Server Error",
    }
}

pub(super) async fn write_reply<S: AsyncWrite + Unpin>(
    stream: &mut S,
    reply: &Reply,
    head_only: bool,
    closing: bool,
) -> std::io::Result<()> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
    for (name, value) in &reply.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    if reply.status != 204 {
        out.push_str(&format!("content-length: {}\r\n", reply.body.len()));
    }
    out.push_str(if closing {
        "connection: close\r\n\r\n"
    } else {
        "connection: keep-alive\r\n\r\n"
    });
    let mut bytes = out.into_bytes();
    if !head_only && reply.status != 204 {
        bytes.extend_from_slice(&reply.body);
    }
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// A ticket that matched nothing: 401 while the address has wrong tickets to
/// spend, 429 once it has none left (`FileStore::guess_failed`).
fn wrong_ticket(store: &FileStore, ip: IpAddr, now: Instant) -> Reply {
    if store.guess_failed(ip, now) {
        text(401, "bad ticket")
    } else {
        text(429, "too many wrong tickets")
    }
}
