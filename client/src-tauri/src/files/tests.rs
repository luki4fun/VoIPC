use super::*;

#[test]
fn a_saved_file_is_marked_as_from_the_internet_in_its_own_stream() {
    let p = std::path::Path::new(r"C:\Users\a\Downloads\setup.exe");
    assert_eq!(
        zone_stream(p),
        r"C:\Users\a\Downloads\setup.exe:Zone.Identifier"
    );
    assert_eq!(ZONE_INTERNET, b"[ZoneTransfer]\r\nZoneId=3\r\n");
}

/// D2-03: Android's bytes come staged in chunks, by id, at most
/// `MAX_FILE_PLAIN` each and `MAX_STAGED` at once; taking them empties the
/// stage.
#[test]
fn staged_bytes_add_up_and_are_taken_once() {
    assert_eq!(stage_append("t-a", b"hello "), Ok(6));
    assert_eq!(stage_append("t-a", b"world"), Ok(11));
    assert_eq!(stage_take("t-a").as_deref(), Some(&b"hello world"[..]));
    assert_eq!(stage_take("t-a"), None);
    // Over the limit: refused, and what was staged goes
    stage_append("t-b", b"x").unwrap();
    let big = vec![0u8; MAX_FILE_PLAIN as usize];
    assert!(stage_append("t-b", &big).is_err());
    assert_eq!(stage_take("t-b"), None);
    // The oldest stage goes when too many are open
    for i in 0..=MAX_STAGED {
        stage_append(&format!("t-c{i}"), b"x").unwrap();
    }
    assert_eq!(stage_take("t-c0"), None);
    assert!(stage_take(&format!("t-c{MAX_STAGED}")).is_some());
    for i in 1..MAX_STAGED {
        stage_take(&format!("t-c{i}"));
    }
    // file_stage takes base64 only
    assert_eq!(file_stage("t-d".into(), "aGk=".into()), Ok(2));
    assert!(file_stage("t-d".into(), "not base64!".into()).is_err());
    assert_eq!(stage_take("t-d").as_deref(), Some(&b"hi"[..]));
}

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
    assert_eq!(
        reply.header("content-range").and_then(content_range),
        Some((0, 2, 10))
    );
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

#[test]
fn chunks_follow_the_link_within_their_bounds() {
    let mut pace = Pace::default();
    assert_eq!(pace.chunk, FIRST_CHUNK);
    // 98 kbit/s: 15 s of it is about 180 KiB, well inside the relay's 60 s
    pace.took(
        256 * KIB,
        Duration::from_secs_f64(256.0 * 1024.0 * 8.0 / 98_000.0),
    );
    assert!(
        (175 * KIB..185 * KIB).contains(&pace.chunk),
        "{}",
        pace.chunk
    );
    // 20 kbit/s: under the floor
    pace.took(
        256 * KIB,
        Duration::from_secs_f64(256.0 * 1024.0 * 8.0 / 20_000.0),
    );
    assert_eq!(pace.chunk, MIN_CHUNK);
    // a fast link: the relay's ceiling
    pace.took(MIB, Duration::from_millis(50));
    assert_eq!(pace.chunk, MAX_CHUNK);
    // 1 Mbit/s: about 1.8 MB in 15 s, so the ceiling; 400 kbit/s about 732 KiB
    pace.took(
        MIB,
        Duration::from_secs_f64(1024.0 * 1024.0 * 8.0 / 400_000.0),
    );
    assert!(
        (700 * KIB..760 * KIB).contains(&pace.chunk),
        "{}",
        pace.chunk
    );
    // a short last chunk changes nothing
    let before = pace.chunk;
    pace.took(10, Duration::from_secs(5));
    assert_eq!(pace.chunk, before);
    // in a call: the floor, whatever the link
    assert_eq!(pace.next(true), CALL_CHUNK);
    assert_eq!(pace.next(false), pace.chunk);
    // cut: halve, down to the floor
    pace.cut();
    assert_eq!(pace.chunk, before / 2);
    for _ in 0..10 {
        pace.cut();
    }
    assert_eq!(pace.chunk, MIN_CHUNK);
}

#[test]
fn conversations_cross_as_the_front_end_names_them() {
    let account = "00112233445566778899aabbccddeeff";
    for (json, wire) in [
        (r#"{"channel":3}"#, FileConv::Channel(3)),
        (r#"{"direct":7}"#, FileConv::Direct(7)),
        (
            &format!(r#"{{"account":"{account}"}}"#)[..],
            FileConv::Account(unhex::<16>(account).unwrap()),
        ),
    ] {
        let conv: Conv = serde_json::from_str(json).unwrap();
        assert_eq!(conv.wire().unwrap(), wire);
        assert_eq!(serde_json::to_string(&Conv::of(&wire)).unwrap(), json);
    }
    let bad: Conv = serde_json::from_str(r#"{"account":"00"}"#).unwrap();
    assert!(bad.wire().is_err());
}

/// A guest on a live relay with only its file side wired up.
pub(crate) struct Guest {
    pub user_id: u32,
    pub files: Arc<Files>,
    /// Held: dropping it ends the session.
    pub _conn: crate::transport::Conn,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// `VOIPC_FILES_RELAY` (`host:port`, a self-signed relay with files on).
pub(crate) fn live_relay() -> (String, u16) {
    let addr = std::env::var("VOIPC_FILES_RELAY").expect("VOIPC_FILES_RELAY=host:port");
    let (host, port) = addr.rsplit_once(':').unwrap();
    (host.to_string(), port.parse().unwrap())
}

/// What a guest's file side emits.
type Events = mpsc::UnboundedReceiver<(String, serde_json::Value)>;

/// Connect and sign in as a guest; everything but file messages is
/// dropped.
pub(crate) async fn guest(host: &str, port: u16, name: &str) -> (Guest, Events) {
    use voipc_protocol::codec::{
        decode_server_msg, encode_client_msg, try_decode_frame, APP_VERSION, PROTOCOL_VERSION,
    };
    let (link, _) = crate::transport::connect(host, port, true).await.unwrap();
    let crate::transport::Link {
        conn,
        mut control_send,
        mut control_recv,
        ..
    } = link;
    let auth = ClientMessage::Authenticate {
        username: name.into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    control_send
        .write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();
    let mut buf = bytes::BytesMut::new();
    let (user_id, limits, emotes) = 'auth: loop {
        control_recv.read_buf(&mut buf).await.unwrap();
        while let Some(payload) = try_decode_frame(&mut buf).unwrap() {
            match decode_server_msg(&payload).unwrap() {
                ServerMessage::Authenticated {
                    user_id,
                    files,
                    emotes,
                    ..
                } => break 'auth (user_id, files, emotes),
                other => assert!(
                    !matches!(other, ServerMessage::AuthError { .. }),
                    "{other:?}"
                ),
            }
        }
    };
    let (tcp_tx, mut tcp_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let tcp_tx = crate::network::ControlTx::new(tcp_tx, PROTOCOL_VERSION);
    let (events_tx, events) = mpsc::unbounded_channel();
    // VOIPC_FILES_IN_CALL=1: as if voice were on
    let in_call = std::env::var("VOIPC_FILES_IN_CALL").is_ok_and(|v| v == "1");
    let files = Arc::new(Files::new(
        Box::new(move |event, data| {
            let _ = events_tx.send((event.to_string(), data));
        }),
        Box::new(move || in_call),
        host.to_string(),
        port,
        true,
        limits,
        emotes,
        tcp_tx,
    ));
    let writer = tokio::spawn(async move {
        while let Some(data) = tcp_rx.recv().await {
            if control_send.write_all(&data).await.is_err() {
                break;
            }
        }
    });
    let reader = tokio::spawn({
        let files = files.clone();
        async move {
            loop {
                if control_recv.read_buf(&mut buf).await.unwrap_or(0) == 0 {
                    break;
                }
                while let Ok(Some(payload)) = try_decode_frame(&mut buf) {
                    let Ok(msg) = decode_server_msg(&payload) else {
                        continue;
                    };
                    if is_file_message(&msg) {
                        files.on_message(msg);
                    }
                }
            }
            files.close();
        }
    });
    let guest = Guest {
        user_id,
        files,
        _conn: conn,
        tasks: vec![writer, reader],
    };
    (guest, events)
}

/// Protocol 14 over the native carrier against a real relay: a guest the
/// admin token made admin adds an emote (`EmoteAdd`, its ticket, one PUT
/// on `/e/v1` over HTTP/1.1 behind the pinned certificate); the list comes
/// to another guest, who fetches the file with its own bearer, checks it
/// against its hash and sanitizes it as `emote_image` does.
/// `VOIPC_FILES_RELAY=127.0.0.1:29987 VOIPC_ADMIN_TOKEN=… cargo test -p
/// voipc-client --lib an_emote_crosses -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a relay: VOIPC_FILES_RELAY=host:port and VOIPC_ADMIN_TOKEN"]
async fn an_emote_crosses_a_live_relay() {
    use crate::emotes::sha256;
    use voipc_protocol::types::Emote;
    let (host, port) = live_relay();
    let token = std::env::var("VOIPC_ADMIN_TOKEN").expect("VOIPC_ADMIN_TOKEN");
    let n = rand::random::<u16>();
    let (admin, _) = guest(&host, port, &format!("emote-admin-{n}")).await;
    let (member, mut member_events) = guest(&host, port, &format!("emote-member-{n}")).await;
    assert!(
        member.files.emotes.is_some(),
        "the relay has emotes, and said so"
    );
    // A real moving picture; the relay handles one session's messages in
    // order, so the login is done before the add
    let file: &[u8] = include_bytes!("../../tests/fixtures/anim3.webp");
    let hash = sha256(file);
    let name = format!("live_{n}");
    admin
        .files
        .send_msg(&ClientMessage::AdminLogin { token })
        .unwrap();
    let answer = admin.files.wait_emote(&name, hash);
    admin
        .files
        .send_msg(&ClientMessage::EmoteAdd {
            emote: Emote {
                name: name.clone(),
                hash,
                sticker: false,
                pack: String::new(),
                len: file.len() as u32,
                w: 0,
                h: 0,
            },
        })
        .unwrap();
    let ticket = tokio::time::timeout(Duration::from_secs(10), answer)
        .await
        .expect("an answer")
        .unwrap()
        .expect("added")
        .expect("a ticket: the relay did not have the file");
    let (status, body) = admin
        .files
        .emote_request("PUT", &hash, &ticket, file)
        .await
        .unwrap();
    assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));

    let listed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (event, data) = member_events.recv().await.expect("events");
            if event == "emote-list"
                && data["emotes"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|e| e["name"] == name.as_str()))
            {
                return data;
            }
        }
    })
    .await
    .expect("the new list reaches the member");
    assert!(listed["emotes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["hash"] == hex(&hash).as_str()));

    let bearer = member.files.emotes.as_ref().unwrap().token.0.clone();
    let (status, body) = member
        .files
        .emote_request("GET", &hash, &bearer, &[])
        .await
        .unwrap();
    assert_eq!((status, sha256(&body)), (200, hash));
    let p = l4f_media::Profile::Emote;
    let clean = crate::media::sanitize(body, p, p.max_output(), l4f_media::Motion::default())
        .await
        .unwrap();
    assert!(
        clean.frames > 1 && clean.still.is_some(),
        "a moving emote, and its first frame"
    );

    let (status, _) = member
        .files
        .emote_request("PUT", &hash, &bearer, file)
        .await
        .unwrap();
    assert_eq!(status, 401, "a member's bearer uploads nothing");
    admin
        .files
        .send_msg(&ClientMessage::EmoteRemove { names: vec![name] })
        .unwrap();
}

/// The whole path against a real relay: seal, `FileUpload`, chunked PUTs
/// over HTTP/1.1 behind the pinned certificate, `FileFetch`, ranged GETs,
/// open. `VOIPC_FILES_RELAY=127.0.0.1:29987 cargo test -p voipc-client
/// --lib a_file_crosses -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a relay: VOIPC_FILES_RELAY=host:port"]
async fn a_file_crosses_a_live_relay() {
    let (host, port) = live_relay();
    let tag = rand::random::<u16>();
    let (alice, _) = guest(&host, port, &format!("alice{tag}")).await;
    let (bob, _) = guest(&host, port, &format!("bob{tag}")).await;
    // VOIPC_FILES_KIB (10000, so it fits the default 10 MiB cap however
    // it seals): 1 MiB of text, then bytes that do not compress
    let kib: usize = std::env::var("VOIPC_FILES_KIB").map_or(10_000, |v| v.parse().unwrap());
    let mut plain = "a line of a log file, again and again\n"
        .repeat(27_000)
        .into_bytes();
    plain.resize(plain.len().min(kib * 1024), 0);
    plain.extend((plain.len()..kib * 1024).map(|_| rand::random::<u8>()));
    // What voice is sent from: a 20 ms tick on the same runtime, and how
    // late it ever ran while the file was sealed, sent, fetched and opened
    let late = Arc::new(Mutex::new(Duration::ZERO));
    let ticker = tokio::spawn({
        let late = late.clone();
        async move {
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut due = tokio::time::Instant::now();
            loop {
                tick.tick().await;
                let now = tokio::time::Instant::now();
                let mut l = lock(&late);
                *l = (*l).max(now.saturating_duration_since(due));
                due = now + Duration::from_millis(20);
            }
        }
    });
    let started = Instant::now();
    let plain = Arc::new(plain);
    let p = plain.clone();
    let (meta, blob) = blocking(move || voipc_crypto::file::seal(&p, true))
        .await
        .unwrap()
        .unwrap();
    alice
        .files
        .upload(FileConv::Direct(bob.user_id), meta.hash, &blob, None)
        .await
        .unwrap();
    let up = started.elapsed();
    // Posting it again is a dedupe: stored at once
    alice
        .files
        .upload(FileConv::Direct(bob.user_id), meta.hash, &blob, None)
        .await
        .unwrap();
    let started = Instant::now();
    let got = bob
        .files
        .fetch(FileConv::Direct(alice.user_id), meta.hash, None)
        .await
        .unwrap();
    let m = meta.clone();
    let opened = blocking(move || voipc_crypto::file::open(&m, &got))
        .await
        .unwrap();
    let down = started.elapsed();
    ticker.abort();
    assert_eq!(opened.unwrap(), *plain);
    eprintln!(
        "{} B blob: seal+up {up:?}, down+open {down:?}; a 20 ms tick ran at most {:?} late",
        blob.len(),
        *lock(&late)
    );
    // A blob nobody holds: the relay asks alice's side, nobody answers
    let nobody = [7u8; 32];
    let started = Instant::now();
    let err = bob
        .files
        .fetch(FileConv::Direct(alice.user_id), nobody, None)
        .await
        .unwrap_err();
    assert_eq!(err, UNAVAILABLE);
    assert!(started.elapsed() >= Duration::from_secs(55));
}

/// The re-seed: a blob the relay let go is asked of the conversation's
/// other side, which holds it, says so to its front end (`file-wanted`),
/// and uploads it again; whoever waited is served. Needs a relay with
/// `[files] cache_mins = 1`: `VOIPC_FILES_RELAY=… cargo test -p
/// voipc-client --lib a_held_file -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a relay with cache_mins = 1: VOIPC_FILES_RELAY=host:port"]
async fn a_held_file_is_seeded_again_once_the_relay_let_go_of_it() {
    let (host, port) = live_relay();
    let tag = rand::random::<u16>();
    let (alice, mut alice_events) = guest(&host, port, &format!("alice{tag}")).await;
    let (bob, mut bob_events) = guest(&host, port, &format!("bob{tag}")).await;
    let plain: Vec<u8> = (0..300 * KIB).map(|_| rand::random::<u8>()).collect();
    let (meta, blob) = voipc_crypto::file::seal(&plain, false).unwrap();
    alice
        .files
        .upload(FileConv::Direct(bob.user_id), meta.hash, &blob, None)
        .await
        .unwrap();
    // What send_file does after the upload: alice holds it now
    cache_write(&meta.hash, &blob, u64::MAX).unwrap();
    // A minute untouched, and the relay's sweep (every 5 s) lets go of it
    tokio::time::sleep(Duration::from_secs(70)).await;
    let fetch = tokio::spawn({
        let files = bob.files.clone();
        let hash = meta.hash;
        let alice_id = alice.user_id;
        async move {
            files
                .fetch(FileConv::Direct(alice_id), hash, Some("down"))
                .await
        }
    });
    // The ask reaches alice's front end, naming bob's side of the conversation
    let (event, data) = tokio::time::timeout(Duration::from_secs(20), alice_events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event, "file-wanted");
    assert_eq!(data["hash"], hex(&meta.hash));
    let conv: Conv = serde_json::from_value(data["conv"].clone()).unwrap();
    assert_eq!(conv, Conv::Direct(bob.user_id));
    // ...and bob's says the relay is asking
    let (event, data) = bob_events.recv().await.unwrap();
    assert_eq!(
        (event.as_str(), &data["stage"]),
        ("file-progress", &serde_json::json!("seeking"))
    );
    // What reseed_file does once the front end found the message
    let held = cache_read(&meta.hash).unwrap();
    alice
        .files
        .upload(conv.wire().unwrap(), meta.hash, &held, None)
        .await
        .unwrap();
    let got = fetch.await.unwrap().unwrap();
    assert_eq!(voipc_crypto::file::open(&meta, &got).unwrap(), plain);
    cache_remove(&meta.hash);
}

#[test]
fn content_ranges_read_strictly() {
    assert_eq!(content_range("bytes 5-9/20"), Some((5, 9, 20)));
    assert_eq!(content_range("bytes */20"), None);
    assert_eq!(content_range("5-9/20"), None);
}

/// The tests that use the one cache directory, one at a time: this one
/// empties it.
static CACHE_DIR: Mutex<()> = Mutex::new(());

#[test]
fn the_cache_keeps_the_newest_within_its_cap_and_lets_go_of_the_rest() {
    let _one = lock(&CACHE_DIR);
    let _ = std::fs::remove_dir_all(cache_dir());
    let (a, b, c) = ([1u8; 32], [2u8; 32], [3u8; 32]);
    cache_write(&a, &[0; 100], 1000).unwrap();
    // Older by an hour, so it is the first to go
    let old = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(blob_path(&a))
        .unwrap()
        .set_modified(old)
        .unwrap();
    cache_write(&b, &[0; 100], 1000).unwrap();
    assert!(cached(&a) && cached(&b));
    // Past the cap: the least recently used goes, never the one written
    cache_write(&c, &[0; 900], 1000).unwrap();
    assert!(!cached(&a) && cached(&b) && cached(&c));
    // Reading makes it the newest
    assert_eq!(cache_read(&b).unwrap().len(), 100);
    let names: HashSet<String> = cache_entries().into_iter().map(|e| e.hash).collect();
    assert_eq!(names, HashSet::from([hex(&b), hex(&c)]));
    // Retain: what is listed stays; the rest goes once past its grace
    cache_retain(&HashSet::from([hex(&b)]), Duration::from_secs(3600));
    assert!(cached(&b) && cached(&c));
    cache_retain(&HashSet::from([hex(&b)]), Duration::ZERO);
    assert!(cached(&b) && !cached(&c));
    // A smaller cap, set now: the least recently used goes first
    cache_write(&a, &[0; 100], u64::MAX).unwrap();
    std::fs::File::options()
        .write(true)
        .open(blob_path(&a))
        .unwrap()
        .set_modified(old)
        .unwrap();
    cache_trim(150, None);
    assert!(!cached(&a) && cached(&b));
    cache_remove(&b);
    assert!(!cached(&b));
    // Leftover pieces of a write go too; nothing else is ever read
    std::fs::write(cache_dir().join("junk.part"), b"x").unwrap();
    cache_retain(&HashSet::new(), Duration::ZERO);
    assert!(cache_entries().is_empty());
    assert_eq!(std::fs::read_dir(cache_dir()).unwrap().count(), 0);
    cache_wipe();
    assert!(!cache_dir().exists());
}

/// R3-02: a message that copies a real file's id with another key (or
/// size, or deflate flag) does not open, and the good copy stays for
/// the messages that name it rightly. Only bytes that are not the blob
/// go, and are fetched again.
#[test]
fn a_message_that_does_not_open_a_kept_blob_leaves_it_kept() {
    let _one = lock(&CACHE_DIR);
    let plain = b"the real file".to_vec();
    let (meta, blob) = voipc_crypto::file::seal(&plain, false).unwrap();
    cache_write(&meta.hash, &blob, u64::MAX).unwrap();
    let forged = [
        FileMeta {
            key: [9; 32],
            ..meta.clone()
        },
        FileMeta {
            size: meta.size + 1,
            ..meta.clone()
        },
        FileMeta {
            deflated: !meta.deflated,
            ..meta.clone()
        },
    ];
    for (i, other) in forged.iter().enumerate() {
        assert!(open_cached(other).is_err());
        assert!(cached(&meta.hash), "forged meta {i} made the copy go");
    }
    assert_eq!(open_cached(&meta).unwrap(), Some(plain));
    // A copy cut short is not the blob: it goes, and is fetched again
    cache_write(&meta.hash, &blob[..blob.len() - 1], u64::MAX).unwrap();
    assert_eq!(open_cached(&meta).unwrap(), None);
    assert!(!cached(&meta.hash));
    assert_eq!(open_cached(&meta).unwrap(), None, "nothing kept");
}

/// R3-04: a refusal that says a later try may pass is asked again; the
/// final ones and the hourly budget end the transfer.
#[test]
fn a_refusal_that_may_pass_later_is_asked_again() {
    use voipc_protocol::messages::*;
    for code in [FILE_RATE, FILE_BUSY, FILE_STALLED, FILE_EXPIRED] {
        assert!(asks_again(code), "{code}");
    }
    for code in [
        FILE_NOT_HERE,
        FILE_OFF,
        FILE_TOO_LARGE,
        FILE_PLACES,
        FILE_MISMATCH,
        FILE_BUDGET,
        FILE_FAILED,
    ] {
        assert!(!asks_again(code), "{code}");
    }
}

/// R3-05: `MAX_ASKS` that brought nothing end a transfer; a ticket that
/// brought bytes before it went costs no ask, however many it takes.
#[test]
fn a_download_that_moves_on_never_runs_out_of_asks() {
    let mut idle = Asks::default();
    assert_eq!((0..10).filter(|_| idle.next()).count(), MAX_ASKS as usize);
    let mut moving = Asks::default();
    for _ in 0..100 {
        assert!(moving.next());
        moving.moved();
    }
    // ...and once it stops moving, the count starts again
    assert_eq!((0..10).filter(|_| moving.next()).count(), MAX_ASKS as usize);
}
