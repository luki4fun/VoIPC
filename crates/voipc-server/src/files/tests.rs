use super::test_support::*;
use super::*;

const A: SessionId = 1;
const B: SessionId = 2;
const C: SessionId = 3;
const IP_A: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));
const IP_B: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));
const IP_C: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 3));
const CH: Place = Place::Channel(7);

fn upload_ticket(out: &[Out], session: SessionId) -> String {
    messages(out, session)
        .into_iter()
        .find_map(|m| match m {
            ServerMessage::FileUploadReady { ticket, .. } => Some(ticket.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no upload ticket for {session}"))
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

fn read_ticket(out: &[Out], session: SessionId) -> (String, u64) {
    messages(out, session)
        .into_iter()
        .find_map(|m| match m {
            ServerMessage::FileReady { ticket, size, .. } => Some((ticket.clone(), *size)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no download ticket for {session}"))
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
    assert!(state.token_guess_allowed(crate::state::TokenDoor::Admin, ip));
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
