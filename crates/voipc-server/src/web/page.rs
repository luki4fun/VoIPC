//! The HTTPS page on the TLS port: the web client's files over HTTP/2, the provider
//! sign-in confirmation, and file transfers that arrive there.

use super::*;

/// Sent with every response. Scripts are the bundle's own (wasm needs
/// `wasm-unsafe-eval`), `connect-src https:` lets the page fetch `/wt.json`
/// and open the WebTransport session, `wss:` the TCP fallback tunnel (to this
/// server or another one the client has open), media comes from blob: URLs,
/// and Svelte's component styles are inline. Nothing may frame the client: a
/// page embedding it could lend it the microphone and screen capture and
/// steer the clicks. `base-uri` and `form-action` are not covered by
/// `default-src`: no injected `<base>` or form may point anywhere.
pub(super) const CSP: &str = "default-src 'self'; connect-src 'self' https: wss:; \
    script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; \
    img-src 'self' data: blob:; media-src blob:; style-src 'self' 'unsafe-inline'; \
    frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// The built web client (`./build-web.sh`), embedded at compile time.
#[derive(Embed)]
#[folder = "../../client/dist-web/"]
pub(super) struct WebAssets;

/// What the page needs to open the WebTransport session, published at `/wt.json`.
pub struct WtInfo {
    pub(super) port: u16,
    /// SHA-256 of the current browser certificate; replaced on rotation.
    pub(super) cert_hash: RwLock<Sha256Digest>,
    /// Whether the TCP fallback tunnel is on (`tcp_fallback`), so a page whose
    /// WebTransport session cannot get through knows whether to try it.
    pub(super) tcp: bool,
}

/// How long one page connection lives. A browser loads the page and
/// `/wt.json` in seconds and then keeps the connection open with nothing on
/// it, holding one of the connection slots QUIC sessions need too — so a few
/// addresses opening idle ones could lock everybody out. After this the
/// connection is closed gracefully; browsers, and the game server's HTTP
/// client on `/game/v1/routes`, simply open a new one for their next request.
///
/// shortcut: a fixed lifetime, not an idle timer — re-dialling is bounded by
/// the connect rate, and these connections sit in the pre-authentication pool
/// (`ConnLimits`). An idle timer if a real page load (about 1.7 MB in all, packed, on a slow
/// phone) ever takes longer than the lifetime plus the same again for the
/// requests in flight.
pub(super) const PAGE_CONN_LIFETIME: Duration = Duration::from_secs(30);

/// Streams at once on one page connection (hyper's default is 200).
pub(super) const MAX_H2_STREAMS: u32 = 16;

/// Serve the web client over HTTP/2 on a TLS stream that negotiated `h2`.
pub async fn serve_h2(
    tls: TlsStream<TcpStream>,
    wt: Arc<WtInfo>,
    state: Arc<ServerState>,
    peer: SocketAddr,
) {
    let service = service_fn(move |req: Request<Incoming>| {
        let wt = wt.clone();
        let state = state.clone();
        async move { Ok::<_, Infallible>(handle_request(req, &wt, &state, peer.ip()).await) }
    });
    serve_page_conn(tls, service, PAGE_CONN_LIFETIME, peer).await;
}

/// One page connection's life: served until it ends or `lifetime` passes, then sent away, and
/// closed so that its last response reaches the browser whole (`linger`).
pub(super) async fn serve_page_conn<T, S>(io: T, service: S, lifetime: Duration, peer: SocketAddr)
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    S: hyper::service::HttpService<Incoming, ResBody = Full<Bytes>>,
    S::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    S::Future: Send + 'static,
{
    let (io, back) = linger::Lent::new(io);
    // A page load needs a handful of streams; each `/f/` download in flight
    // may hold a chunk (files.rs `get`)
    let mut conn = Box::pin(
        hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .max_concurrent_streams(MAX_H2_STREAMS)
            .serve_connection(TokioIo::new(io), service),
    );
    let result = tokio::select! {
        result = conn.as_mut() => result,
        _ = tokio::time::sleep(lifetime) => {
            // GOAWAY: requests in flight finish; a peer that ignores the
            // goodbye, or never even sent its preface (hyper waits for it),
            // is dropped after as long again
            conn.as_mut().graceful_shutdown();
            tokio::time::timeout(lifetime, conn.as_mut()).await.unwrap_or(Ok(()))
        }
    };
    if let Err(e) = result {
        debug!(%peer, "h2 connection ended: {e}");
    }
    // hyper lets go of the stream, which comes back to be closed
    drop(conn);
    let io = back.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(io) = io {
        linger::close(io).await;
    }
}

pub(super) async fn handle_request(
    req: Request<Incoming>,
    wt: &WtInfo,
    state: &Arc<ServerState>,
    peer_ip: std::net::IpAddr,
) -> Response<Full<Bytes>> {
    let head_only = req.method() == Method::HEAD;
    let path = req.uri().path();
    let mut resp = if crate::files::is_file_path(path) {
        files(req, state, peer_ip).await
    } else if req.method() == Method::POST && path == crate::accounts::db::provider::CONFIRM_PATH {
        provider_confirm(req, state, peer_ip).await
    } else if req.method() == Method::GET
        && path.starts_with(crate::accounts::db::provider::CALLBACK_PREFIX)
    {
        provider::page::callback(state, path, req.uri().query().unwrap_or_default())
    } else if req.method() == Method::GET || head_only {
        let accept = req.headers().get(header::ACCEPT_ENCODING);
        route(req.uri().path(), takes_br(accept), wt)
    } else if req.method() == Method::POST && req.uri().path() == GAME_ROUTES_PATH {
        game_routes(req, state, peer_ip).await
    } else {
        let mut resp = plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        resp
    };
    let headers = resp.headers_mut();
    // A provider's page sets its own: a form, where this one forbids any
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(CSP));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if head_only {
        *resp.body_mut() = Full::new(Bytes::new());
    }
    resp
}

/// The person tapped a code on a provider's page: a state, the page's key and a
/// three-digit pick.
pub(super) const MAX_CONFIRM_BODY: usize = 1024;

pub(super) async fn provider_confirm(
    req: Request<Incoming>,
    state: &Arc<ServerState>,
    peer_ip: IpAddr,
) -> Response<Full<Bytes>> {
    match http_body_util::Limited::new(req.into_body(), MAX_CONFIRM_BODY)
        .collect()
        .await
    {
        Ok(b) => provider::page::confirm(state, &b.to_bytes(), peer_ip).await,
        Err(_) => plain(StatusCode::PAYLOAD_TOO_LARGE, "body too large"),
    }
}

/// `/f/` on h2, the browser's carrier: refused before its body is read
/// wherever it can be (`files::prepare`), and a body read only up to what its
/// upload has left.
pub(super) async fn files<B>(
    req: Request<B>,
    state: &Arc<ServerState>,
    peer_ip: IpAddr,
) -> Response<Full<Bytes>>
where
    B: hyper::body::Body<Data = Bytes>,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    use crate::files::Prepared;
    let (parts, body) = req.into_parts();
    let header = |name: header::HeaderName| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let target = parts
        .uri
        .path_and_query()
        .map_or(parts.uri.path(), |pq| pq.as_str());
    let auth = header(header::AUTHORIZATION);
    let reply = match crate::files::prepare(
        state,
        peer_ip,
        parts.method.as_str(),
        target,
        auth.as_deref(),
    ) {
        Prepared::Reply(reply) => reply,
        Prepared::Put(claim) => {
            match http_body_util::Limited::new(body, claim.max_body)
                .collect()
                .await
            {
                Ok(b) => crate::files::finish_put(state, claim, b.to_bytes()).await,
                Err(_) => crate::files::text(413, "more bytes than the upload has left"),
            }
        }
        Prepared::Get { hash, ticket } => {
            let range = header(header::RANGE);
            crate::files::finish_get(state, peer_ip, hash, &ticket, range.as_deref()).await
        }
        Prepared::EmotePut(upload) => {
            match http_body_util::Limited::new(body, upload.len)
                .collect()
                .await
            {
                Ok(b) => crate::emotes::finish_put(state, upload, b.to_bytes()).await,
                Err(_) => crate::files::text(413, "more bytes than the file was said to be"),
            }
        }
    };
    let mut resp = Response::new(Full::new(reply.body));
    *resp.status_mut() =
        StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in reply.headers {
        if let Ok(value) = HeaderValue::from_str(&value) {
            resp.headers_mut().append(name, value);
        }
    }
    resp
}

/// `br`: the browser takes Brotli (`takes_br`).
pub(super) fn route(path: &str, br: bool, wt: &WtInfo) -> Response<Full<Bytes>> {
    if path == "/wt.json" {
        let hash = wt.cert_hash.read().unwrap_or_else(PoisonError::into_inner);
        let hash: &[u8; 32] = hash.as_ref();
        let body = format!(
            r#"{{"port":{},"hash":"{}","tcp":{}}}"#,
            wt.port,
            hex::encode(hash),
            wt.tcp
        );
        let mut resp = Response::new(Full::new(Bytes::from(body)));
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return resp;
    }

    let rel = if path == "/" {
        "index.html"
    } else {
        path.trim_start_matches('/')
    };
    // The embed is a fixed map so nothing outside the bundle can be reached,
    // but be explicit at the trust boundary anyway.
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return plain(StatusCode::NOT_FOUND, "not found");
    }

    match WebAssets::get(rel) {
        Some(file) => {
            // Written beside the file by the web build (client/vite.config.ts)
            let packed = br.then(|| WebAssets::get(&format!("{rel}.br"))).flatten();
            let packed = packed.map(|f| embedded(f.data));
            asset(rel, file.metadata.mimetype(), embedded(file.data), packed)
        }
        None if rel == "index.html" && WebAssets::iter().next().is_none() => plain(
            StatusCode::NOT_FOUND,
            "web client not built: run ./build-web.sh",
        ),
        None => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn embedded(data: Cow<'static, [u8]>) -> Bytes {
    match data {
        Cow::Borrowed(bytes) => Bytes::from_static(bytes),
        Cow::Owned(vec) => Bytes::from(vec),
    }
}

/// A bundle file, as `packed` (its Brotli form) where there is one to send.
pub(super) fn asset(
    rel: &str,
    mime: &str,
    plain: Bytes,
    packed: Option<Bytes>,
) -> Response<Full<Bytes>> {
    let br = packed.is_some();
    let mut resp = Response::new(Full::new(packed.unwrap_or(plain)));
    let headers = resp.headers_mut();
    // The file's own type, packed or not: the browser compiles the wasm as it streams in
    let mime = HeaderValue::from_str(mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, mime);
    headers.insert(header::CACHE_CONTROL, cache_policy(rel));
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if br {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
    }
    resp
}

/// Whether an `Accept-Encoding` names Brotli and does not refuse it (`br;q=0`).
pub(super) fn takes_br(accept: Option<&HeaderValue>) -> bool {
    let Some(accept) = accept.and_then(|v| v.to_str().ok()) else {
        return false;
    };
    accept.split(',').any(|coding| {
        let mut parts = coding.split(';').map(str::trim);
        let named = parts.next().is_some_and(|c| c.eq_ignore_ascii_case("br"));
        let refused = parts
            .filter_map(|p| p.strip_prefix("q="))
            .any(|q| q.parse::<f32>().is_ok_and(|q| q <= 0.0));
        named && !refused
    })
}

/// How long a bundle file may be reused without asking us again.
///
/// Everything under `assets/` carries a hash of its own contents in its name,
/// so a changed file is a different URL and the old one can be kept forever.
/// `index.html` is the opposite: one fixed URL whose whole job is to name the
/// current hashed files. Served without a policy — which is what this did —
/// a browser is free to apply its own heuristic to it, and a reload then
/// quietly re-runs the previous release against a server that has moved on,
/// with nothing on screen to say so. `no-cache` still lets it be stored; it
/// just has to ask first, and index.html is a couple of kilobytes.
pub(super) fn cache_policy(rel: &str) -> HeaderValue {
    if rel.starts_with("assets/") {
        HeaderValue::from_static("public, max-age=31536000, immutable")
    } else {
        HeaderValue::from_static("no-cache")
    }
}

pub(super) fn plain(status: StatusCode, text: &'static str) -> Response<Full<Bytes>> {
    owned(status, Bytes::from_static(text.as_bytes()))
}

/// The same, for a message built at runtime (a parse error, a count).
pub(super) fn owned(status: StatusCode, body: Bytes) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp
}

#[cfg(test)]
mod tests;
