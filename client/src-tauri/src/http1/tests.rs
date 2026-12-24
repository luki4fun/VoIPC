use super::*;

/// D2-02: Android starts a command's future on the WebView's small
/// JavaBridge stack, and a 40 KB one overflowed it on Load. A request's
/// future must not hold a buffer; the transfers are boxed at `cancellable`.
#[test]
fn a_request_future_holds_no_buffer() {
    let (client, _relay) = tokio::io::duplex(1024);
    let mut http = Http::new(client);
    let size = std::mem::size_of_val(&http.request("GET / HTTP/1.1\r\n\r\n", b""));
    assert!(size < 4096, "{size} bytes");
    let size = std::mem::size_of_val(&http.fill());
    assert!(size < 1024, "{size} bytes");
}

/// The relay's side of one exchange, over a pipe.
async fn exchange(
    answer: &'static [u8],
    head: &str,
    body: &[u8],
) -> (std::io::Result<Reply>, Vec<u8>) {
    let (client, mut relay) = tokio::io::duplex(4 * 1024 * 1024);
    let mut http = Http::new(client);
    let serve = async move {
        let mut got = vec![0u8; head.len() + body.len()];
        relay.read_exact(&mut got).await.unwrap();
        relay.write_all(answer).await.unwrap();
        got
    };
    let (reply, got) = tokio::join!(http.request(head, body), serve);
    (reply, got)
}

#[tokio::test]
async fn an_answer_is_read_with_its_body_and_its_headers() {
    let (reply, got) = exchange(
        b"HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-2/10\r\ncontent-length: 3\r\nconnection: keep-alive\r\n\r\nabc",
        "GET /f/v1/x HTTP/1.1\r\n\r\n",
        b"",
    )
    .await;
    let reply = reply.unwrap();
    assert_eq!(got, b"GET /f/v1/x HTTP/1.1\r\n\r\n");
    assert_eq!(
        (reply.status, reply.body.as_slice(), reply.close),
        (206, &b"abc"[..], false)
    );
    assert_eq!(reply.header("content-range"), Some("bytes 0-2/10"));
}

#[tokio::test]
async fn a_204_has_no_length_and_a_close_is_noticed() {
    let (reply, got) = exchange(
        b"HTTP/1.1 204 No Content\r\nupload-offset: 5\r\nconnection: close\r\n\r\n",
        "PUT /f/v1/x?offset=0 HTTP/1.1\r\nContent-Length: 5\r\n\r\n",
        b"hello",
    )
    .await;
    let reply = reply.unwrap();
    assert!(got.ends_with(b"\r\n\r\nhello"));
    assert_eq!(
        (reply.status, reply.body.len(), reply.close),
        (204, 0, true)
    );
    assert_eq!(reply.header("upload-offset"), Some("5"));
}

#[tokio::test]
async fn answers_without_a_length_or_too_long_are_refused() {
    let (reply, _) = exchange(b"HTTP/1.1 200 OK\r\n\r\n", "GET / HTTP/1.1\r\n\r\n", b"").await;
    assert!(reply.is_err());
    let (reply, _) = exchange(
        b"HTTP/1.1 206 Partial Content\r\ncontent-length: 99999999\r\n\r\n",
        "GET / HTTP/1.1\r\n\r\n",
        b"",
    )
    .await;
    assert!(reply.is_err());
}

#[tokio::test]
async fn two_answers_on_one_connection_stay_apart() {
    let (client, mut relay) = tokio::io::duplex(64 * 1024);
    let mut http = Http::new(client);
    relay
        .write_all(b"HTTP/1.1 204 No Content\r\nupload-offset: 1\r\n\r\nHTTP/1.1 201 Created\r\ncontent-length: 6\r\n\r\nstored")
        .await
        .unwrap();
    let first = http.request("PUT a\r\n\r\n", b"x").await.unwrap();
    let second = http.request("PUT b\r\n\r\n", b"y").await.unwrap();
    assert_eq!((first.status, second.status), (204, 201));
    assert_eq!(second.body, b"stored");
}
