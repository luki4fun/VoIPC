//! A page connection's close (linger.rs): what was written reaches a slow reader whole though
//! its own last bytes were never read, and a held stream comes back when hyper lets go of it.

use tokio::net::{TcpListener, TcpStream};

use super::*;

async fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    (server, client)
}

/// How much a slow reader got before its read ended, and how it ended.
async fn read_slowly(mut stream: TcpStream) -> (usize, std::io::Result<()>) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut got = 0;
    loop {
        match stream.read(&mut buf).await {
            Ok(0) => return (got, Ok(())),
            Ok(n) => got += n,
            Err(e) => return (got, Err(e)),
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn what_was_written_reaches_a_slow_reader_whole_though_its_last_bytes_were_never_read() {
    let (mut server, mut client) = pair().await;
    // The browser's last frames (window updates), which the server no longer reads
    client.write_all(&[0u8; 1024]).await.unwrap();
    let reader = tokio::spawn(read_slowly(client));
    let body = vec![7u8; 16 << 20];
    // Returns with the body's tail still queued to go, which a plain drop here loses to a reset
    server.write_all(&body).await.unwrap();
    close(server).await;
    let (got, end) = reader.await.unwrap();
    assert!(end.is_ok(), "the read ended in {end:?} after {got} bytes");
    assert_eq!(got, body.len());
}

#[tokio::test]
async fn a_held_stream_comes_back_when_its_holder_lets_go() {
    let (server, _client) = pair().await;
    let (held, back) = Lent::new(server);
    assert!(back.lock().unwrap().is_none(), "held while hyper has it");
    drop(held);
    assert!(back.lock().unwrap().is_some(), "back to be closed");
}
