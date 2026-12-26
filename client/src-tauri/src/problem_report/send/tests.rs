use super::*;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The inbox's side of one post, answering `status` and `body`.
async fn posted(status: &str, body: &str) -> (Result<(), String>, String) {
    let sealed = Sealed {
        bytes: b"sealed bytes".to_vec(),
        reference: "K7Q4-9FMX".into(),
    };
    let (app, mut inbox) = tokio::io::duplex(64 * 1024);
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let serve = async move {
        let mut got = vec![0; 4096];
        let mut n = 0;
        while !got[..n].ends_with(b"sealed bytes") {
            n += inbox.read(&mut got[n..]).await.unwrap();
        }
        inbox.write_all(answer.as_bytes()).await.unwrap();
        String::from_utf8(got[..n].to_vec()).unwrap()
    };
    tokio::join!(post(app, "inbox.example", &sealed), serve)
}

#[tokio::test]
async fn a_report_is_sent_when_the_inbox_names_it_the_same() {
    let (sent, request) = posted("200 OK", "K7Q4-9FMX").await;
    assert_eq!(sent, Ok(()));
    assert!(request.starts_with("POST /voipc-feedback HTTP/1.1\r\nHost: inbox.example\r\n"));
    assert!(request.contains("\r\nContent-Length: 12\r\n"));
    // Nothing of this machine or person in the head: the inbox reads that much
    assert!(!request.to_lowercase().contains("user-agent"), "{request}");
}

#[tokio::test]
async fn anything_else_is_not_sent() {
    // Another reference: a part of it is missing, or something in between answered
    assert!(posted("200 OK", "AAAA-AAAA").await.0.is_err());
    assert!(posted("200 OK", "<html>sign in to this Wi-Fi</html>")
        .await
        .0
        .is_err());
    assert!(posted("429 Too Many Requests", "")
        .await
        .0
        .unwrap_err()
        .contains("in an hour"));
    assert!(posted("502 Bad Gateway", "").await.0.is_err());
}

#[tokio::test]
async fn without_an_inbox_nothing_leaves() {
    if INBOX.is_none() {
        assert_eq!(problem_report_send("x".into()).await, Err(NO_INBOX.into()));
    }
}
