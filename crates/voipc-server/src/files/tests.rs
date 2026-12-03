use super::test_support::*;
use super::*;

const A: SessionId = 1;
const B: SessionId = 2;
const C: SessionId = 3;
const D: SessionId = 4;
const IP_A: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));
const IP_B: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));
const IP_C: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 3));
const IP_D: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 4));
const CH: Place = Place::Channel(7);

fn store(tweak: impl FnOnce(&mut FilesConfig)) -> (Arc<FileStore>, TempDir) {
    let dir = TempDir::new();
    let mut config = config_in(&dir);
    tweak(&mut config);
    (Arc::new(FileStore::open(&config).unwrap()), dir)
}

fn messages(out: &[Out], session: SessionId) -> Vec<&ServerMessage> {
    out.iter()
        .filter_map(|o| match o {
            Out::To(s, m)
            | Out::Waited {
                session: s, msg: m, ..
            } if *s == session => Some(m),
            _ => None,
        })
        .collect()
}

fn upload_ticket(out: &[Out], session: SessionId) -> String {
    messages(out, session)
        .into_iter()
        .find_map(|m| match m {
            ServerMessage::FileUploadReady { ticket, .. } => Some(ticket.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no upload ticket for {session}"))
}

fn read_ticket(out: &[Out], session: SessionId) -> (String, u64) {
    messages(out, session)
        .into_iter()
        .find_map(|m| match m {
            ServerMessage::FileReady { ticket, size, .. } => Some((ticket.clone(), *size)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no download ticket for {session}"))
}

fn refusal(out: &[Out], session: SessionId) -> String {
    refusal_with_code(out, session).1
}

fn refusal_with_code(out: &[Out], session: SessionId) -> (u16, String) {
    messages(out, session)
        .into_iter()
        .find_map(|m| match m {
            ServerMessage::FileRefused { code, reason, .. } => Some((*code, reason.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no refusal for {session}"))
}

fn says(out: &[Out], session: SessionId, what: fn(&ServerMessage) -> bool) -> bool {
    messages(out, session).into_iter().any(what)
}

/// Upload `bytes` whole for `session`, in chunks of 1 MiB.
async fn upload_all(
    store: &Arc<FileStore>,
    hash: [u8; 32],
    bytes: &[u8],
    place: Place,
    who: (SessionId, IpAddr),
    now: Instant,
) -> Vec<Out> {
    let ticket = upload_ticket(
        &store.upload(hash, place, bytes.len() as u64, who, now),
        who.0,
    );
    let mut last = Vec::new();
    for (i, chunk) in bytes.chunks(MAX_CHUNK).enumerate() {
        let (result, out) = store
            .put_chunk(hash, &ticket, (i * MAX_CHUNK) as u64, chunk, now)
            .await;
        assert!(matches!(result, Put::Accepted(_) | Put::Stored));
        last = out;
    }
    last
}

async fn download_all(
    store: &Arc<FileStore>,
    hash: [u8; 32],
    ticket: &str,
    size: u64,
    now: Instant,
) -> Vec<u8> {
    let mut got = Vec::new();
    while (got.len() as u64) < size {
        let range = format!("bytes={}-", got.len());
        match store.get(hash, ticket, Some(&range), now).await {
            Get::Bytes {
                start,
                end,
                total,
                data,
            } => {
                assert_eq!((start, total), (got.len() as u64, size));
                assert!(end - start < MAX_CHUNK as u64);
                got.extend_from_slice(&data);
            }
            _ => panic!("no bytes at {}", got.len()),
        }
    }
    got
}

#[tokio::test]
async fn a_blob_goes_up_and_down_in_chunks() {
    let (store, dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(2 * MAX_CHUNK + 1234, 1);
    let up = upload_ticket(
        &store.upload(hash, CH, bytes.len() as u64, (A, IP_A), now),
        A,
    );
    let mut out = Vec::new();
    for (i, chunk) in bytes.chunks(MAX_CHUNK).enumerate() {
        let (result, o) = store
            .put_chunk(hash, &up, (i * MAX_CHUNK) as u64, chunk, now)
            .await;
        match (i, result) {
            (0 | 1, Put::Accepted(n)) => assert_eq!(n, ((i + 1) * MAX_CHUNK) as u64),
            (2, Put::Stored) => out = o,
            _ => panic!("chunk {i}"),
        }
    }
    assert!(says(&out, A, |m| matches!(
        m,
        ServerMessage::FileStored { .. }
    )));
    assert!(dir.0.join(hex(&hash)).exists(), "stored under its hash");

    let out = store.fetch(hash, CH, (B, IP_B), now);
    let (ticket, size) = read_ticket(&out, B);
    assert_eq!(size, bytes.len() as u64);
    assert_eq!(download_all(&store, hash, &ticket, size, now).await, bytes);

    // No range: the first chunk. Past the end: refused.
    match store.get(hash, &ticket, None, now).await {
        Get::Bytes { start: 0, end, .. } => assert_eq!(end, MAX_CHUNK as u64 - 1),
        _ => panic!("no first chunk"),
    }
    let past = format!("bytes={}-", bytes.len());
    assert!(matches!(
        store.get(hash, &ticket, Some(&past), now).await,
        Get::Unsatisfiable(n) if n == size
    ));
    // The upload ticket is spent: it was never a download ticket, and a
    // chunk sent with it now hears that the upload has ended
    assert!(!matches!(
        store.get(hash, &up, None, now).await,
        Get::Bytes { .. }
    ));
    assert!(matches!(
        store.put_chunk(hash, &up, 0, &bytes[..10], now).await.0,
        Put::Gone
    ));
}

#[tokio::test]
async fn an_upload_resumes_where_the_relay_has_it() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(MAX_CHUNK + 10, 2);
    let ticket = upload_ticket(
        &store.upload(hash, CH, bytes.len() as u64, (A, IP_A), now),
        A,
    );
    assert!(matches!(
        store
            .put_chunk(hash, &ticket, 0, &bytes[..MAX_CHUNK], now)
            .await
            .0,
        Put::Accepted(_)
    ));
    // The connection dropped; the client sends the first chunk again
    assert!(matches!(
        store.put_chunk(hash, &ticket, 0, &bytes[..MAX_CHUNK], now).await.0,
        Put::Conflict(n) if n == MAX_CHUNK as u64
    ));
    assert!(matches!(
        store
            .put_chunk(hash, &ticket, MAX_CHUNK as u64, &bytes[MAX_CHUNK..], now)
            .await
            .0,
        Put::Stored
    ));
}

#[tokio::test]
async fn the_same_blob_is_stored_once_and_registered_again() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(5000, 3);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    // A forward into another conversation: no upload, just a registration
    let elsewhere = Place::Channel(8);
    let out = store.upload(hash, elsewhere.clone(), 5000, (B, IP_B), now);
    assert!(says(&out, B, |m| matches!(
        m,
        ServerMessage::FileStored { .. }
    )));
    let (ticket, _) = read_ticket(&store.fetch(hash, elsewhere, (C, IP_C), now), C);
    assert_eq!(download_all(&store, hash, &ticket, 5000, now).await, bytes);
}

#[tokio::test]
async fn one_upload_at_a_time_and_the_others_hear_when_it_lands() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 4);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    let waiting = store.upload(hash, CH, 3000, (B, IP_B), now);
    assert!(messages(&waiting, B).is_empty(), "B waits behind A");
    // A asks again: the same ticket
    assert_eq!(
        upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A),
        ticket
    );
    let (result, out) = store.put_chunk(hash, &ticket, 0, &bytes, now).await;
    assert!(matches!(result, Put::Stored));
    assert!(says(&out, A, |m| matches!(
        m,
        ServerMessage::FileStored { .. }
    )));
    assert!(says(&out, B, |m| matches!(
        m,
        ServerMessage::FileStored { .. }
    )));
}

#[tokio::test]
async fn a_cancelled_or_abandoned_upload_passes_to_the_next_member() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 5);
    upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    store.upload(hash, CH, 3000, (B, IP_B), now);
    store.upload(hash, CH, 3000, (C, IP_C), now);
    let ticket_b = upload_ticket(&store.cancel(hash, A, now), B);
    // B's connection ends: C is next
    let ticket_c = upload_ticket(&store.forget_session(B, now), C);
    assert!(matches!(
        store.put_chunk(hash, &ticket_b, 0, &bytes, now).await.0,
        Put::Gone
    ));
    assert!(matches!(
        store.put_chunk(hash, &ticket_c, 0, &bytes, now).await.0,
        Put::Stored
    ));
}

/// A chunk that arrives after its upload was cancelled writes nothing
/// that stays.
#[tokio::test]
async fn a_chunk_racing_a_cancel_leaves_no_file() {
    let (store, dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(2 * MAX_CHUNK, 23);
    let ticket = upload_ticket(
        &store.upload(hash, CH, bytes.len() as u64, (A, IP_A), now),
        A,
    );
    // The request has the upload's handle when the cancel lands
    let io = store.lock().entries[&hash]
        .upload
        .as_ref()
        .unwrap()
        .io
        .clone();
    let held = io.lock().await;
    let put = store.put_chunk(hash, &ticket, 0, &bytes[..MAX_CHUNK], now);
    let racing = async {
        store.cancel(hash, A, now);
        drop(held);
    };
    let ((result, _), ()) = tokio::join!(put, racing);
    assert!(matches!(result, Put::Gone));
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    let inner = store.lock();
    assert_eq!((inner.stored, inner.writing, inner.reserved), (0, 0, 0));
}

#[tokio::test]
async fn bytes_that_are_not_the_blob_are_refused() {
    let (store, dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 6);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    store.upload(hash, CH, 3000, (B, IP_B), now);
    let mut wrong = bytes.clone();
    wrong[0] ^= 1;
    let (result, out) = store.put_chunk(hash, &ticket, 0, &wrong, now).await;
    assert!(matches!(result, Put::Mismatch));
    assert!(refusal(&out, A).contains("not the file"));
    upload_ticket(&out, B);
    assert!(!dir.0.join(hex(&hash)).exists());
    assert_eq!(
        std::fs::read_dir(&dir.0).unwrap().count(),
        0,
        "the part file is gone too"
    );
}

#[tokio::test]
async fn sizes_out_of_bounds_are_refused() {
    let (store, _dir) = store(|c| c.max_size_mb = 1);
    let now = Instant::now();
    let (_, hash) = blob(10, 7);
    assert!(refusal(&store.upload(hash, CH, MIB + 1, (A, IP_A), now), A).contains("larger"));
    assert!(refusal(&store.upload(hash, CH, 0, (A, IP_A), now), A).contains("larger"));
    let ticket = upload_ticket(&store.upload(hash, CH, 10, (A, IP_A), now), A);
    assert!(matches!(
        store.put_chunk(hash, &ticket, 0, &[0; 11], now).await.0,
        Put::TooLong
    ));
}

#[tokio::test]
async fn budgets_are_per_connection_and_per_address() {
    let (store, _dir) = store(|c| {
        c.max_size_mb = 2;
        c.upload_mb_per_hour = 2;
        c.download_mb_per_hour = 2;
    });
    let now = Instant::now();
    let (one, h1) = blob(2 * MAX_CHUNK, 8);
    let (_, h2) = blob(MAX_CHUNK, 9);
    upload_all(&store, h1, &one, CH, (A, IP_A), now).await;
    assert!(refusal(&store.upload(h2, CH, MIB, (A, IP_A), now), A).contains("a lot"));
    // Another connection from the same address shares its budget
    assert!(refusal(&store.upload(h2, CH, MIB, (B, IP_A), now), B).contains("a lot"));
    upload_ticket(&store.upload(h2, CH, MIB, (C, IP_C), now), C);
    // An hour later it has refilled
    let later = now + Duration::from_secs(3600);
    store.cancel(h2, C, later);
    upload_ticket(&store.upload(h2, CH, MIB, (A, IP_A), later), A);

    read_ticket(&store.fetch(h1, CH, (B, IP_B), now), B);
    assert!(refusal(&store.fetch(h1, CH, (B, IP_B), now), B).contains("a lot"));
}

#[tokio::test]
async fn tickets_end_after_ten_minutes_and_with_their_session() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 10);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert!(matches!(
        store.get(hash, "0123", None, now).await,
        Get::Unauthorized
    ));
    let soon = now + TICKET_LIFETIME - Duration::from_secs(1);
    assert!(matches!(
        store.get(hash, &ticket, None, soon).await,
        Get::Bytes { .. }
    ));
    let late = now + TICKET_LIFETIME;
    assert!(matches!(
        store.get(hash, &ticket, None, late).await,
        Get::Unauthorized
    ));

    // Its session ended: spent, so a request still on its way is told so
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    store.forget_session(B, now);
    assert!(matches!(
        store.get(hash, &ticket, None, now).await,
        Get::Gone
    ));
}

/// R1-03: a slow link that keeps sending real chunks keeps its upload
/// (to `UPLOAD_MAX_LIFE`); a trickle of tiny chunks still ends at
/// `TICKET_LIFETIME`.
#[tokio::test]
async fn an_upload_that_keeps_sending_outlives_ten_minutes_and_a_trickle_does_not() {
    let (store, _dir) = store(|_| {});
    let t0 = Instant::now();
    // The first chunk at once, then one every 2.5 min: never stalled,
    // done after 12.5 min
    let (bytes, hash) = blob(6 * SLIDE_CHUNK as usize, 21);
    let ticket = upload_ticket(
        &store.upload(hash, CH, bytes.len() as u64, (A, IP_A), t0),
        A,
    );
    let mut at = t0;
    for (i, chunk) in bytes.chunks(SLIDE_CHUNK as usize).enumerate() {
        if i > 0 {
            at += Duration::from_secs(150);
        }
        assert!(
            messages(&store.sweep(at), A).is_empty(),
            "ended before chunk {i}"
        );
        let off = (i as u64) * SLIDE_CHUNK;
        let (put, out) = store.put_chunk(hash, &ticket, off, chunk, at).await;
        assert!(matches!(put, Put::Accepted(_) | Put::Stored), "chunk {i}");
        if i == 5 {
            assert!(says(&out, A, |m| matches!(
                m,
                ServerMessage::FileStored { .. }
            )));
        }
    }

    let (bytes, hash) = blob(4096, 22);
    let ticket = upload_ticket(
        &store.upload(hash, CH, bytes.len() as u64, (B, IP_B), t0),
        B,
    );
    for i in 0..9u64 {
        let at = t0 + Duration::from_secs(60 * (i + 1));
        let (put, _) = store
            .put_chunk(hash, &ticket, i, &bytes[i as usize..][..1], at)
            .await;
        assert!(matches!(put, Put::Accepted(_)));
    }
    let out = store.sweep(t0 + TICKET_LIFETIME);
    assert!(refusal(&out, B).contains("too long"));
}

/// S-001: a ticket's budget was charged for one read, so it reads its
/// blob once and a retry, then hears "gone, fetch it again".
#[tokio::test]
async fn a_ticket_reads_its_blob_at_most_twice() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 18);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let (ticket, size) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert_eq!(download_all(&store, hash, &ticket, size, now).await, bytes);
    assert_eq!(download_all(&store, hash, &ticket, size, now).await, bytes);
    assert!(matches!(
        store.get(hash, &ticket, Some("bytes=0-0"), now).await,
        Get::Gone
    ));
    // A new fetch is a new ticket, charged again
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert!(matches!(
        store.get(hash, &ticket, None, now).await,
        Get::Bytes { .. }
    ));
}

/// S-001: bytes a reader never takes hold their ticket's turn, so one
/// ticket never has more than one chunk waiting in memory.
#[tokio::test]
async fn a_ticket_has_one_request_in_flight_until_its_bytes_are_dropped() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 19);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    let Get::Bytes { data: first, .. } = store.get(hash, &ticket, None, now).await else {
        panic!("no bytes");
    };
    let second = store.get(hash, &ticket, None, now);
    tokio::pin!(second);
    let waited = tokio::time::timeout(Duration::from_millis(100), &mut second).await;
    assert!(waited.is_err(), "the second request did not wait");
    drop(first);
    assert!(matches!(second.await, Get::Bytes { .. }));
}

#[tokio::test]
async fn a_blob_lives_while_fetched_but_never_past_its_age() {
    let (store, dir) = store(|c| {
        c.cache_mins = 30;
        c.max_age_hours = 1;
    });
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 11);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    let min = |m: u64| t0 + Duration::from_secs(m * 60);
    // Fetched every 25 minutes: alive past the first 30
    for m in [25, 50] {
        store.sweep(min(m));
        read_ticket(&store.fetch(hash, CH, (B, IP_B), min(m)), B);
    }
    // 61 minutes after it arrived it goes, though fetched 11 minutes ago
    store.sweep(min(61));
    assert!(!dir.0.join(hex(&hash)).exists());
    let out = store.fetch(hash, CH, (B, IP_B), min(61));
    assert!(says(&out, B, |m| matches!(
        m,
        ServerMessage::FileSeeking { .. }
    )));
}

#[tokio::test]
async fn a_blob_nobody_fetches_goes_after_cache_mins() {
    let (store, dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 12);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    store.sweep(t0 + Duration::from_secs(29 * 60));
    assert!(dir.0.join(hex(&hash)).exists());
    store.sweep(t0 + Duration::from_secs(30 * 60));
    assert!(!dir.0.join(hex(&hash)).exists());
    assert_eq!(store.lock().stored, 0);
}

#[tokio::test]
async fn a_blob_that_has_gone_is_asked_for_and_the_waiter_is_served() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 13);
    let dm = direct(Party::Guest(A), Party::Guest(B));
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    store.upload(hash, dm.clone(), 3000, (A, IP_A), t0);
    let gone = t0 + Duration::from_secs(31 * 60);
    store.sweep(gone);

    let out = store.fetch(hash, CH, (C, IP_C), gone);
    assert!(says(&out, C, |m| matches!(
        m,
        ServerMessage::FileSeeking { .. }
    )));
    let mut asked: Vec<Place> = out
        .iter()
        .filter_map(|o| match o {
            Out::Want { place, except, .. } => {
                assert_eq!(*except, C);
                Some(place.clone())
            }
            _ => None,
        })
        .collect();
    asked.sort_by_key(|p| format!("{p:?}"));
    // D-5: the asker's conversation, not the direct one it was also
    // posted in
    assert_eq!(asked, vec![CH]);
    // A second fetch waits too, without asking again
    let again = store.fetch(hash, CH, (B, IP_B), gone);
    assert!(!again.iter().any(|o| matches!(o, Out::Want { .. })));

    // A holds it and uploads it again; both waiters get a ticket
    let out = upload_all(&store, hash, &bytes, CH, (A, IP_A), gone).await;
    let (ticket, size) = read_ticket(&out, C);
    read_ticket(&out, B);
    assert_eq!(download_all(&store, hash, &ticket, size, gone).await, bytes);
}

// R1-07: a member without the blob claims its re-seed and trickles. The
// holder is still asked, queues behind it, and takes over once it is
// quiet for `QUEUED_IDLE`; the waiter is served.
#[tokio::test]
async fn a_bogus_upload_does_not_keep_a_blob_from_its_holders() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 44);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    let gone = t0 + Duration::from_secs(31 * 60);
    store.sweep(gone);
    let bogus = upload_ticket(&store.upload(hash, CH, 3000, (C, IP_C), gone), C);
    store.put_chunk(hash, &bogus, 0, &[0], gone).await;

    let out = store.fetch(hash, CH, (B, IP_B), gone);
    assert!(
        out.iter()
            .any(|o| matches!(o, Out::Want { place, .. } if *place == CH)),
        "asked with an upload under way"
    );
    assert!(messages(&store.upload(hash, CH, 3000, (A, IP_A), gone), A).is_empty());
    let out = store.sweep(gone + QUEUED_IDLE);
    assert!(refusal(&out, C).contains("stalled"));
    let ticket = upload_ticket(&out, A);
    let (put, out) = store
        .put_chunk(hash, &ticket, 0, &bytes, gone + QUEUED_IDLE)
        .await;
    assert!(matches!(put, Put::Stored));
    read_ticket(&out, B);
}

// R1-07: an upload that sends nothing ends after `FIRST_BYTE`.
#[tokio::test]
async fn an_upload_that_never_sends_a_byte_ends_soon() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (_, hash) = blob(3000, 45);
    upload_ticket(&store.upload(hash, CH, 3000, (C, IP_C), now), C);
    let out = store.sweep(now + FIRST_BYTE - Duration::from_secs(1));
    assert!(messages(&out, C).is_empty());
    assert!(refusal(&store.sweep(now + FIRST_BYTE), C).contains("stalled"));
}

// S-005: an upload that stalls with members waiting and nobody behind it.
// Their conversation is asked again then, and the seek starts over, so
// nobody hears "unavailable" without a holder asked since.
#[tokio::test]
async fn a_stalled_re_seed_asks_again_before_anyone_hears_unavailable() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 46);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    let gone = t0 + Duration::from_secs(31 * 60);
    store.sweep(gone);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (C, IP_C), gone), C);
    store.put_chunk(hash, &ticket, 0, &bytes[..10], gone).await;
    store.fetch(hash, CH, (B, IP_B), gone);

    let stalled = gone + UPLOAD_IDLE;
    let out = store.sweep(stalled);
    assert!(refusal(&out, C).contains("stalled"));
    assert!(out.iter().any(|o| matches!(
        o,
        Out::Want { place, except, .. } if *place == CH && *except == C
    )));
    let unavailable = |m: &ServerMessage| matches!(m, ServerMessage::FileUnavailable { .. });
    assert!(!says(&out, B, unavailable));
    let out = store.sweep(stalled + SEEK_TIMEOUT - Duration::from_secs(1));
    assert!(!says(&out, B, unavailable));
    assert!(says(&store.sweep(stalled + SEEK_TIMEOUT), B, unavailable));
}

// R1-11 / S-020 (D-6): a guest's side of a direct conversation is their
// connection. A later guest who takes the same name is no party to it:
// not asked for its files, and their own conversation with the same
// person is another one.
#[tokio::test]
async fn a_later_guest_with_the_same_name_is_no_party_to_a_dm() {
    use crate::state::test_support::add_user;
    let (state, _dir) = state_with_files(|_| {});
    let (_, alice) = add_user(&state, "alice#0001");
    let (bob_uid, bob) = add_user(&state, "bob#0012");
    let (dm, _) = resolve(&state, alice, FileConv::Direct(bob_uid))
        .await
        .unwrap();
    let bob_side = Party::Guest(bob_uid);
    assert_eq!(dm, direct(Party::Guest(alice), bob_side.clone()));
    assert_eq!(sessions_of(&state, &bob_side), vec![bob]);

    state.remove_session(bob).await;
    let (later_uid, _) = add_user(&state, "bob#0012");
    assert!(sessions_of(&state, &bob_side).is_empty());
    assert_eq!(conv_for(&state, &bob_side), None);
    let (theirs, _) = resolve(&state, alice, FileConv::Direct(later_uid))
        .await
        .unwrap();
    assert_ne!(theirs, dm);
}

// R1-09: a waiter who asks late gets a whole `SEEK_TIMEOUT` of its own,
// not what is left of the first one's.
#[tokio::test]
async fn a_late_waiter_waits_as_long_as_the_first() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 47);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    let gone = t0 + Duration::from_secs(31 * 60);
    store.sweep(gone);
    store.fetch(hash, CH, (B, IP_B), gone);
    let late = gone + SEEK_TIMEOUT - Duration::from_secs(1);
    store.fetch(hash, CH, (C, IP_C), late);
    let unavailable = |m: &ServerMessage| matches!(m, ServerMessage::FileUnavailable { .. });
    let out = store.sweep(gone + SEEK_TIMEOUT);
    assert!(says(&out, B, unavailable));
    assert!(!says(&out, C, unavailable));
    assert!(!says(
        &store.sweep(late + SEEK_TIMEOUT - Duration::from_secs(1)),
        C,
        unavailable
    ));
    assert!(says(&store.sweep(late + SEEK_TIMEOUT), C, unavailable));
}

#[tokio::test]
async fn nobody_with_the_blob_in_time_is_unavailable() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 14);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    let gone = t0 + Duration::from_secs(31 * 60);
    store.sweep(gone);
    store.fetch(hash, CH, (C, IP_C), gone);
    assert!(store
        .sweep(gone + SEEK_TIMEOUT - Duration::from_secs(1))
        .is_empty());
    let out = store.sweep(gone + SEEK_TIMEOUT);
    assert!(says(&out, C, |m| matches!(
        m,
        ServerMessage::FileUnavailable { .. }
    )));
    // A later fetch asks again
    let out = store.fetch(hash, CH, (C, IP_C), gone + SEEK_TIMEOUT);
    assert!(out.iter().any(|o| matches!(o, Out::Want { .. })));
}

/// R1-02: a hash not registered in the asker's conversation (posted
/// before a restart, long ago, elsewhere, or never) is sought there, and
/// only there; a blob stored for other conversations is never handed over
/// without a member of the asker's posting it there. Unknown and
/// elsewhere look the same.
#[tokio::test]
async fn an_unregistered_hash_is_sought_in_the_askers_conversation_only() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let nine = Place::Channel(9);
    let (bytes, hash) = blob(3000, 15);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let (_, unknown) = blob(3000, 16);
    for h in [hash, unknown] {
        let out = store.fetch(h, nine.clone(), (B, IP_B), now);
        assert!(says(&out, B, |m| matches!(
            m,
            ServerMessage::FileSeeking { .. }
        )));
        assert!(!says(&out, B, |m| matches!(
            m,
            ServerMessage::FileReady { .. }
        )));
        let asked: Vec<&Place> = out
            .iter()
            .filter_map(|o| match o {
                Out::Want { place, .. } => Some(place),
                _ => None,
            })
            .collect();
        assert_eq!(asked, [&nine]);
    }
    // Asked once per `SEEK_TIMEOUT`, however often its members fetch
    let again = store.fetch(hash, nine.clone(), (C, IP_C), now);
    assert!(!again.iter().any(|o| matches!(o, Out::Want { .. })));

    // A member of channel 9 who holds it posts it there: the waiters are served
    let out = store.upload(hash, nine.clone(), bytes.len() as u64, (D, IP_D), now);
    assert!(says(&out, D, |m| matches!(
        m,
        ServerMessage::FileStored { .. }
    )));
    for who in [B, C] {
        assert!(out
            .iter()
            .any(|o| matches!(o, Out::Waited { session, .. } if *session == who)));
    }

    // Stored through channel 1 meanwhile: channel 9's waiter waits on
    let (bytes, hash) = blob(3000, 23);
    store.fetch(hash, nine.clone(), (B, IP_B), now);
    let out = upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    assert!(!out
        .iter()
        .any(|o| matches!(o, Out::Waited { session, .. } if *session == B)));
    let out = store.sweep(now + SEEK_TIMEOUT);
    assert!(says(&out, B, |m| matches!(
        m,
        ServerMessage::FileUnavailable { .. }
    )));
}

/// A program reads the class from the code, never from the words: under
/// 100 the same request gets the same answer, from 100 a later one may not.
#[tokio::test]
async fn a_refusal_says_by_its_code_whether_to_try_again() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (_, hash) = blob(3000, 17);
    let (code, _) = refusal_with_code(&store.upload(hash, CH, 0, (A, IP_A), now), A);
    assert_eq!(code, FILE_TOO_LARGE);
    for _ in 0..SESSION_OPS.0 as usize {
        store.fetch(hash, CH, (B, IP_B), now);
    }
    let (code, _) = refusal_with_code(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert_eq!(code, FILE_RATE);
    let finals = [
        FILE_NOT_HERE,
        FILE_OFF,
        FILE_TOO_LARGE,
        FILE_PLACES,
        FILE_MISMATCH,
    ];
    let later = [
        FILE_RATE,
        FILE_BUDGET,
        FILE_BUSY,
        FILE_STALLED,
        FILE_EXPIRED,
        FILE_FAILED,
    ];
    assert!(finals.iter().all(|c| *c < 100) && later.iter().all(|c| *c >= 100));
}

// S-004: an index full of small stored blobs still takes a new one. The
// blob used longest ago that nobody holds a ticket to makes way.
#[tokio::test]
async fn an_index_full_of_stored_blobs_still_takes_a_new_one() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let key = |i: u32| {
        let mut hash = [0u8; 32];
        hash[..4].copy_from_slice(&i.to_be_bytes());
        hash
    };
    {
        let mut inner = store.lock();
        for i in 0..MAX_ENTRIES as u32 {
            // 0 is being read; 1 is the least recently used of the rest
            let used = now + Duration::from_secs(if i < 2 { 1 } else { 2 });
            let mut entry = Entry {
                blob: Some(Blob {
                    size: 10,
                    stored: now,
                    used: if i == 0 { now } else { used },
                }),
                ever_stored: true,
                ..Entry::default()
            };
            entry.places.push((CH, now));
            if i == 0 {
                entry.readers.push(Ticket::new(B, now));
            }
            inner.entries.insert(key(i), entry);
            inner.stored += 10;
        }
    }
    let (_, hash) = blob(10, 40);
    let later = now + Duration::from_secs(3);
    upload_ticket(&store.upload(hash, CH, 10, (A, IP_A), later), A);
    let inner = store.lock();
    assert_eq!(inner.entries.len(), MAX_ENTRIES);
    assert!(
        inner.entries.contains_key(&key(0)),
        "a blob being read stays"
    );
    assert!(!inner.entries.contains_key(&key(1)));
    assert_eq!(inner.stored, (MAX_ENTRIES as u64 - 1) * 10);
}

// R1-04: a blob dropped while a new copy of it arrives. The unlink runs
// after the lock, by then the new copy is in place, and it must survive.
#[tokio::test]
async fn a_late_unlink_never_deletes_a_newer_copy() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(5000, 41);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let mut trash = Trash::default();
    {
        let mut inner = store.lock();
        store.drop_blob(&mut inner, &hash, &mut trash);
    }
    // Uploaded again before the unlink of the old one runs
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    trash.empty();
    let (ticket, size) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert_eq!(download_all(&store, hash, &ticket, size, now).await, bytes);
}

// R1-04: a blob whose file has gone from the disk leaves the index at the
// first read that misses it, so the next fetch seeks it again.
#[tokio::test]
async fn a_blob_lost_from_the_disk_is_sought_again() {
    let (store, dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(5000, 42);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    std::fs::remove_file(dir.0.join(hex(&hash))).unwrap();
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    assert!(matches!(
        store.get(hash, &ticket, None, now).await,
        Get::Gone
    ));
    let out = store.fetch(hash, CH, (B, IP_B), now);
    assert!(says(&out, B, |m| matches!(
        m,
        ServerMessage::FileSeeking { .. }
    )));
    assert_eq!(store.lock().stored, 0);
}

// R1-05: a PUT dropped while its chunk is written (a reset stream, the
// connection's deadline). The chunk is finished anyway, so the upload
// goes on from where the relay has it and ends stored, not 422.
#[tokio::test]
async fn a_put_dropped_mid_write_does_not_poison_its_upload() {
    let (state, _dir) = state_with_files(|_| {});
    let (bytes, hash) = blob(MAX_CHUNK + 10, 43);
    let ticket = super::test_support::upload_ticket(&state, hash, bytes.len() as u64);
    let auth = format!("Bearer {ticket}");
    let at = |offset: usize| format!("{}?offset={offset}", path_of(&hash));
    {
        let target = at(0);
        let first = http(
            &state,
            IP_A,
            "PUT",
            &target,
            Some(&auth),
            None,
            Bytes::copy_from_slice(&bytes[..MAX_CHUNK]),
        );
        tokio::pin!(first);
        // One poll, which starts the write, and then the request is gone
        tokio::select! {
            biased;
            _ = &mut first => panic!("the write took no time at all"),
            _ = std::future::ready(()) => {}
        }
    }
    let mut status = 0;
    // Until it is past the 409, however slow the machine: a minute is a hang
    let until = std::time::Instant::now() + Duration::from_secs(60);
    while std::time::Instant::now() < until {
        let rest = Bytes::copy_from_slice(&bytes[MAX_CHUNK..]);
        status = http(&state, IP_A, "PUT", &at(MAX_CHUNK), Some(&auth), None, rest)
            .await
            .status;
        if status != 409 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(status, 201, "the upload ends stored");
}

#[tokio::test]
async fn a_full_cache_makes_room_by_the_least_recently_used() {
    let (store, dir) = store(|c| {
        c.max_size_mb = 1;
        c.max_total_mb = 2;
    });
    let t0 = Instant::now();
    let at = |s: u64| t0 + Duration::from_secs(s);
    let (one, h1) = blob(MAX_CHUNK, 17);
    let (two, h2) = blob(MAX_CHUNK, 18);
    let (three, h3) = blob(MAX_CHUNK, 19);
    upload_all(&store, h1, &one, CH, (A, IP_A), at(0)).await;
    upload_all(&store, h2, &two, CH, (A, IP_A), at(1)).await;
    read_ticket(&store.fetch(h1, CH, (B, IP_B), at(2)), B);
    upload_all(&store, h3, &three, CH, (C, IP_C), at(3)).await;
    assert!(dir.0.join(hex(&h1)).exists(), "fetched last, kept");
    assert!(!dir.0.join(hex(&h2)).exists(), "used least recently, gone");
    assert!(dir.0.join(hex(&h3)).exists());
}

#[tokio::test]
async fn an_upload_that_never_finishes_leaves_nothing_behind() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (_, hash) = blob(3000, 20);
    upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    let out = store.sweep(now + TICKET_LIFETIME);
    assert!(refusal(&out, A).contains("too long"));
    assert!(store.lock().entries.is_empty());
    assert_eq!(store.lock().reserved, 0);
}

#[tokio::test]
async fn a_registration_outlives_its_blob_for_a_while() {
    let (store, _dir) = store(|c| c.cache_mins = 30);
    let t0 = Instant::now();
    let (bytes, hash) = blob(3000, 21);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), t0).await;
    store.sweep(t0 + Duration::from_secs(31 * 60));
    assert!(
        store.lock().entries.contains_key(&hash),
        "so a fetch can still ask"
    );
    store.sweep(t0 + REGISTRATION_LIFETIME);
    assert!(store.lock().entries.is_empty());
}

#[tokio::test]
async fn file_messages_are_rate_limited() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (_, hash) = blob(10, 22);
    for _ in 0..SESSION_OPS.0 as usize {
        store.fetch(hash, CH, (A, IP_A), now);
    }
    assert!(refusal(&store.fetch(hash, CH, (A, IP_A), now), A).contains("slow down"));
}

/// An upload that has not sent a byte evicts nobody's file: blobs go
/// for bytes as they arrive, and reservations alone only cap uploads.
#[tokio::test]
async fn a_reservation_alone_evicts_nothing() {
    let (store, dir) = store(|c| {
        c.max_size_mb = 2;
        c.max_total_mb = 2;
    });
    let now = Instant::now();
    let (one, h1) = blob(MAX_CHUNK, 24);
    let (two, h2) = blob(MAX_CHUNK, 25);
    upload_all(&store, h1, &one, CH, (A, IP_A), now).await;
    upload_all(&store, h2, &two, CH, (A, IP_A), now).await;
    let (three, h3) = blob(MAX_CHUNK, 26);
    let ticket = upload_ticket(&store.upload(h3, CH, MIB, (B, IP_B), now), B);
    assert!(dir.0.join(hex(&h1)).exists() && dir.0.join(hex(&h2)).exists());
    // Reservations together stay within the cache
    let (_, h4) = blob(10, 27);
    assert!(refusal(&store.upload(h4, CH, 2 * MIB, (C, IP_C), now), C).contains("busy"));
    // The bytes arriving make the room
    assert!(matches!(
        store.put_chunk(h3, &ticket, 0, &three, now).await.0,
        Put::Stored
    ));
    assert_eq!(
        [h1, h2, h3]
            .iter()
            .filter(|h| dir.0.join(hex(&h[..])).exists())
            .count(),
        2
    );
}

/// A member queued behind another upload keeps the size it asked for:
/// one that declared a wrong size cannot hand the next its mistake.
#[tokio::test]
async fn a_queued_member_keeps_its_own_size() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 28);
    upload_ticket(&store.upload(hash, CH, 1, (A, IP_A), now), A);
    store.upload(hash, CH, 3000, (B, IP_B), now);
    let ticket = upload_ticket(&store.cancel(hash, A, now), B);
    assert!(matches!(
        store.put_chunk(hash, &ticket, 0, &bytes, now).await.0,
        Put::Stored
    ));
}

#[tokio::test]
async fn a_stalled_upload_passes_to_the_next_member() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 29);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    store.put_chunk(hash, &ticket, 0, &bytes[..100], now).await;
    // Alone, it may be quiet for `UPLOAD_IDLE`
    let alone = now + UPLOAD_IDLE - Duration::from_secs(1);
    assert!(messages(&store.sweep(alone), A).is_empty());
    // With somebody queued behind it, for `QUEUED_IDLE`
    let (bytes, hash) = blob(3000, 30);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    store.put_chunk(hash, &ticket, 0, &bytes[..100], now).await;
    store.upload(hash, CH, 3000, (B, IP_B), now);
    let out = store.sweep(now + QUEUED_IDLE - Duration::from_secs(1));
    assert!(messages(&out, A).is_empty());
    let out = store.sweep(now + QUEUED_IDLE);
    assert!(refusal(&out, A).contains("stalled"));
    upload_ticket(&out, B);
}

/// One chunk at a time per upload, and none past its end: a carrier
/// never holds more than one body for an upload, or a body larger than
/// what it has left.
#[tokio::test]
async fn an_upload_takes_one_chunk_at_a_time() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 30);
    let ticket = upload_ticket(&store.upload(hash, CH, 3000, (A, IP_A), now), A);
    let first = store.claim(hash, &ticket, 0, now).ok().unwrap();
    assert_eq!(first.max_body, 3000);
    assert!(matches!(
        store.claim(hash, &ticket, 0, now),
        Err(Put::Conflict(0))
    ));
    drop(first);
    assert!(matches!(
        store.put_chunk(hash, &ticket, 0, &[], now).await.0,
        Put::Empty
    ));
    assert!(matches!(
        store.put_chunk(hash, &ticket, 0, &bytes, now).await.0,
        Put::Stored
    ));
    assert!(matches!(
        store.claim(hash, &ticket, 3000, now),
        Err(Put::Gone)
    ));
}

/// A write that fails ends the upload, and counts nothing.
#[tokio::test]
async fn a_failed_write_ends_the_upload() {
    let (store, dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 31);
    let out = store.upload(hash, CH, 3000, (A, IP_A), now);
    let ticket = upload_ticket(&out, A);
    // Its part file's name is taken by a directory: it cannot be made
    std::fs::create_dir(dir.0.join(format!("{}.0.part", hex(&hash)))).unwrap();
    let (result, out) = store.put_chunk(hash, &ticket, 0, &bytes, now).await;
    assert!(matches!(result, Put::Failed));
    assert!(refusal(&out, A).contains("could not store"));
    let inner = store.lock();
    assert_eq!((inner.stored, inner.writing, inner.reserved), (0, 0, 0));
}

/// A ticket that matched nothing counts against the address; one that
/// was good a moment ago does not.
#[tokio::test]
async fn only_tickets_that_match_nothing_are_guesses() {
    let (state, _dir) = state_with_files(|_| {});
    let store = state.files.clone().unwrap();
    let ip: IpAddr = "10.9.9.9".parse().unwrap();
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 32);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let (ticket, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    store.forget_session(B, now);
    let get = |ticket: String| {
        let state = state.clone();
        async move {
            let auth = format!("Bearer {ticket}");
            http(
                &state,
                ip,
                "GET",
                &path_of(&hash),
                Some(&auth),
                None,
                Bytes::new(),
            )
            .await
            .status
        }
    };
    for _ in 0..50 {
        assert_eq!(get(ticket.clone()).await, 404, "spent: gone, not a guess");
    }
    for _ in 0..GUESSES.0 as usize {
        assert_eq!(get("junk".into()).await, 401);
    }
    assert_eq!(get("junk".into()).await, 429);
    // S-022: a good ticket from the same address is still served
    let (good, _) = read_ticket(&store.fetch(hash, CH, (C, IP_C), now), C);
    assert_eq!(get(good).await, 206);
    // The admin token's budget is untouched
    assert!(state.token_guess_allowed(ip));
}

// P9-02: a body that stops arriving ends the request after `BODY_IDLE`,
// well before `BODY_TIME`, and gives its upload's chunk slot back.
#[tokio::test]
async fn a_body_that_stops_arriving_ends_its_request_soon() {
    use tokio::io::AsyncWriteExt as _;
    assert!(BODY_IDLE < BODY_TIME / 2);
    let idle = Duration::from_millis(100);
    let (mut sender, mut relay) = tokio::io::duplex(1 << 16);
    sender.write_all(&[7; 10]).await.unwrap();
    let started = Instant::now();
    let read = read_body(&mut relay, &mut Vec::new(), 100, idle).await;
    assert_eq!(read.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    assert!(started.elapsed() >= idle);
    // Bytes that keep coming, however slowly, do not trip it
    let (mut sender, mut relay) = tokio::io::duplex(1 << 16);
    let trickle = tokio::spawn(async move {
        for _ in 0..5 {
            sender.write_all(&[7; 20]).await.unwrap();
            tokio::time::sleep(idle / 2).await;
        }
    });
    let body = read_body(&mut relay, &mut Vec::new(), 100, idle).await;
    assert_eq!(body.unwrap().len(), 100);
    trickle.await.unwrap();
}

// S-026: a download ticket pushed out by newer ones is spent, not
// unknown: it hears "gone" (404) and costs its address no guess (401).
#[tokio::test]
async fn a_ticket_pushed_out_by_newer_ones_is_gone_not_a_guess() {
    let (state, _dir) = state_with_files(|_| {});
    let store = state.files.clone().unwrap();
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 49);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    let mut tickets = Vec::new();
    for _ in 0..=MAX_TICKETS {
        let mut inner = store.lock();
        match store.ready(&mut inner, hash, (B, IP_B, &CH), 3000, now, &mut Vec::new()) {
            Some(ServerMessage::FileReady { ticket, .. }) => tickets.push(ticket),
            _ => panic!("no ticket"),
        }
    }
    let status = |ticket: &str| {
        let auth = format!("Bearer {ticket}");
        let state = state.clone();
        async move {
            http(
                &state,
                IP_B,
                "GET",
                &path_of(&hash),
                Some(&auth),
                None,
                Bytes::new(),
            )
            .await
            .status
        }
    };
    assert_eq!(status(&tickets[0]).await, 404);
    assert_eq!(status(&tickets[MAX_TICKETS]).await, 206);
}

// S-021: leaving a channel ends the download tickets handed out there; a
// request still on its way hears "gone". A ticket from elsewhere stays.
#[tokio::test]
async fn leaving_a_channel_ends_its_download_tickets() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 50);
    let other = Place::Channel(8);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    store.upload(hash, other.clone(), 3000, (A, IP_A), now);
    let (here, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    let (there, _) = read_ticket(&store.fetch(hash, other, (B, IP_B), now), B);
    store.left(B, &CH);
    assert!(matches!(store.get(hash, &here, None, now).await, Get::Gone));
    assert!(matches!(
        store.get(hash, &there, None, now).await,
        Get::Bytes { .. }
    ));
}

// A channel that goes takes every ticket handed out there, whoever holds it, in the
// one pass an undo of hundreds of channels can afford.
#[tokio::test]
async fn a_channel_that_goes_ends_everyones_tickets_there() {
    let (store, _dir) = store(|_| {});
    let now = Instant::now();
    let (bytes, hash) = blob(3000, 51);
    let other = Place::Channel(8);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), now).await;
    store.upload(hash, other.clone(), 3000, (A, IP_A), now);
    let (b, _) = read_ticket(&store.fetch(hash, CH, (B, IP_B), now), B);
    let (c, _) = read_ticket(&store.fetch(hash, CH, (C, IP_C), now), C);
    let (there, _) = read_ticket(&store.fetch(hash, other, (B, IP_B), now), B);
    store.place_gone(&CH);
    assert!(matches!(store.get(hash, &b, None, now).await, Get::Gone));
    assert!(matches!(store.get(hash, &c, None, now).await, Get::Gone));
    assert!(matches!(
        store.get(hash, &there, None, now).await,
        Get::Bytes { .. }
    ));
}

// R1-12: the cache directory and its blobs are this user's only.
#[cfg(unix)]
#[tokio::test]
async fn the_cache_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let parent = TempDir::new();
    let config = FilesConfig {
        dir: parent.0.join("files").to_string_lossy().into_owned(),
        ..FilesConfig::default()
    };
    let store = Arc::new(FileStore::open(&config).unwrap());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&store.dir), 0o700);
    let (bytes, hash) = blob(3000, 48);
    upload_all(&store, hash, &bytes, CH, (A, IP_A), Instant::now()).await;
    assert_eq!(mode(&store.blob_path(&hash)), 0o600);
}

#[test]
fn only_blob_files_are_wiped_at_start() {
    let dir = TempDir::new();
    let hash = hex(&[0xab; 32]);
    for name in [
        "notes.txt".to_string(),
        hash.clone(),
        format!("{hash}.3.part"),
        format!("{hash}.x.part"),
        hash.to_uppercase(),
    ] {
        std::fs::write(dir.0.join(name), b"x").unwrap();
    }
    std::fs::create_dir(dir.0.join(hex(&[0xcd; 32]))).unwrap();
    FileStore::open(&config_in(&dir)).unwrap();
    let mut left: Vec<String> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    let mut want = vec![
        "notes.txt".to_string(),
        format!("{hash}.x.part"),
        hash.to_uppercase(),
        hex(&[0xcd; 32]),
    ];
    want.sort();
    assert_eq!(left, want);
}

#[test]
fn ranges() {
    let m = MAX_CHUNK as u64;
    assert_eq!(byte_range(None, 10), Some((0, 9)));
    assert_eq!(byte_range(None, 3 * m), Some((0, m - 1)));
    assert_eq!(byte_range(Some("bytes=2-5"), 10), Some((2, 5)));
    assert_eq!(byte_range(Some("bytes=2-"), 10), Some((2, 9)));
    assert_eq!(byte_range(Some("bytes=2-99"), 10), Some((2, 9)));
    assert_eq!(byte_range(Some("bytes=0-"), 3 * m), Some((0, m - 1)));
    assert_eq!(byte_range(Some("bytes=10-"), 10), None);
    assert_eq!(byte_range(Some("bytes=5-2"), 10), None);
    assert_eq!(byte_range(Some("bytes=-5"), 10), None);
    assert_eq!(byte_range(Some("bytes=0-1,4-5"), 10), None);
    assert_eq!(byte_range(Some("items=0-1"), 10), None);
    assert_eq!(byte_range(None, 0), None);
}
