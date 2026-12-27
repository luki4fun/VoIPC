//! A page connection's life (page.rs `serve_page_conn`): a response still going out when the
//! connection's lifetime ends reaches the browser whole (CI's UI lane, 2026-12-08: the wasm cut
//! short by a reset 10 ms after the GOAWAY).

use std::pin::Pin;
use std::task::{Context, Poll};

use http_body_util::Empty;
use hyper_util::rt::TokioTimer;
use tokio::io::ReadBuf;
use tokio::net::TcpListener;

use super::*;

/// What a [`SlowReader`] reads in a millisecond.
const READ_PER_MS: usize = 64 * 1024;

/// A browser's socket that reads slower than the relay writes: [`READ_PER_MS`] a millisecond.
struct SlowReader {
    tcp: TcpStream,
    /// Left to read before the next millisecond.
    budget: usize,
    wait: Pin<Box<tokio::time::Sleep>>,
}

impl SlowReader {
    fn new(tcp: TcpStream) -> Self {
        Self {
            tcp,
            budget: READ_PER_MS,
            wait: Box::pin(tokio::time::sleep(Duration::ZERO)),
        }
    }
}

impl AsyncRead for SlowReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.budget == 0 {
            if self.wait.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.budget = READ_PER_MS;
        }
        let room = buf.remaining().min(self.budget);
        let mut part = ReadBuf::new(buf.initialize_unfilled_to(room));
        let read = Pin::new(&mut self.tcp).poll_read(cx, &mut part);
        if let Poll::Ready(Ok(())) = read {
            let n = part.filled().len();
            buf.advance(n);
            self.budget -= n;
            if self.budget == 0 {
                let next = tokio::time::Instant::now() + Duration::from_millis(1);
                self.wait.as_mut().reset(next);
            }
        }
        read
    }
}

impl AsyncWrite for SlowReader {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn a_response_going_out_when_the_lifetime_ends_reaches_the_browser_whole() {
    // More than the sockets' buffers hold: its tail is still queued when the relay is done
    const BODY: usize = 16 << 20;
    // The relay's grace after its GOAWAY is as long again: the answer and its body fit in it
    const LIFETIME: Duration = Duration::from_millis(1500);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, peer) = listener.accept().await.unwrap();
        // It answers after the lifetime: the GOAWAY goes out while the request waits
        let service = service_fn(|_req: Request<Incoming>| async {
            tokio::time::sleep(LIFETIME + Duration::from_millis(200)).await;
            Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(vec![7u8; BODY]))))
        });
        serve_page_conn(tcp, service, LIFETIME, peer).await;
    });
    let tcp = TcpStream::connect(addr).await.unwrap();
    // As Chrome: a 6 MiB stream window, so its window updates go out while it takes the body in
    let (mut send, conn) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .initial_stream_window_size(6 << 20)
        .initial_connection_window_size(15 << 20)
        .handshake(TokioIo::new(SlowReader::new(tcp)))
        .await
        .unwrap();
    tokio::spawn(conn);
    let request = Request::get("https://relay.test/assets/voipc_web_bg.wasm")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let started = tokio::time::Instant::now();
    let mut body = send.send_request(request).await.unwrap().into_body();
    let mut got = 0;
    while let Some(frame) = body.frame().await {
        // Before the grace ends (2x LIFETIME), a break is the reset this is about
        let frame = frame.unwrap_or_else(|e| {
            let at = started.elapsed();
            panic!("the body broke off after {got} bytes, {at:?} in: {e}")
        });
        if let Some(data) = frame.data_ref() {
            got += data.len();
        }
    }
    assert_eq!(got, BODY);
    server.await.unwrap();
}

/// A bundle file goes out packed to a browser that takes Brotli and has one, under the file's
/// own type (the browser compiles the wasm as it streams in), and as it is to any other.
#[tokio::test]
async fn a_bundle_file_goes_out_packed_only_to_a_browser_that_takes_it() {
    let takes = |v: &'static str| takes_br(Some(&HeaderValue::from_static(v)));
    assert!(takes("gzip, deflate, br, zstd"));
    assert!(takes("br;q=0.5"));
    assert!(!takes("br;q=0, gzip"), "refused by name");
    assert!(!takes("gzip, brotli"));
    assert!(!takes_br(None));

    for packed in [None, Some(Bytes::from_static(b"small"))] {
        let br = packed.is_some();
        let resp = asset(
            "assets/x.wasm",
            "application/wasm",
            Bytes::from_static(b"plain bytes"),
            packed,
        );
        let h = resp.headers().clone();
        assert_eq!(h[header::CONTENT_TYPE], "application/wasm");
        assert_eq!(
            h[header::VARY],
            "accept-encoding",
            "a cache keeps both apart"
        );
        assert_eq!(h.contains_key(header::CONTENT_ENCODING), br);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], if br { &b"small"[..] } else { b"plain bytes" });
    }
}
