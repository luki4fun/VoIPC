use super::*;
use crate::channels::ChannelEntry;
use crate::state::Channel;
use voipc_crypto::{prekey, ChannelKeying, LiveOut, SignalStores};

struct App {
    c: Client,
    id: UserId,
    stores: SignalStores,
    keying: ChannelKeying,
    shown: Vec<String>,
    sent: Vec<ClientMessage>,
    rings: usize,
}

async fn app(state: &Arc<ServerState>, name: &str, channels: &[ChannelId]) -> App {
    let identity = voipc_crypto::generate_identity_key_pair();
    let mut stores = SignalStores::new(&identity, rand::random());
    prekey::generate_prekeys(&mut stores, &identity).unwrap();
    let bundle = prekey::bundle(&stores).unwrap();
    let (mut c, id) = connect_with_bundle(state, name, bundle).await;
    stores.own_user_id = id;
    c.send(&ClientMessage::JoinTextChannels {
        channels: channels.to_vec(),
        quiet: vec![],
    })
    .await;
    let mut keying = ChannelKeying::default();
    keying.live_start(0);
    App {
        c,
        id,
        stores,
        keying,
        shown: Vec::new(),
        sent: Vec::new(),
        rings: 0,
    }
}

async fn apply(a: &mut App, out: LiveOut) -> bool {
    let moved = !out.send.is_empty();
    for (name, value) in &out.emit {
        match *name {
            "channel-chat-message" => {
                a.shown.push(value["content"].as_str().unwrap().to_string());
            }
            "channel-ring" => a.rings += 1,
            _ => {}
        }
    }
    for m in out.send {
        a.c.send(&m).await;
        a.sent.push(m);
    }
    moved
}

/// Everyone reads and answers until nobody has anything more. With no clock: a chain's
/// limits are the core's tests, and frames here all go at once.
async fn settle(apps: &mut [&mut App]) {
    let mut quiet_rounds = 0;
    while quiet_rounds < 3 {
        let mut moved = false;
        for a in apps.iter_mut() {
            let stamp: u64 = rand::random();
            a.c.send(&ClientMessage::Ping { timestamp: stamp }).await;
            loop {
                let m = a.c.next().await.expect("the connection stays");
                if matches!(m, ServerMessage::Pong { timestamp } if timestamp == stamp) {
                    break;
                }
                if let ServerMessage::UserList { users, .. }
                | ServerMessage::ChannelUsers { users, .. } = &m
                {
                    a.keying.live_note_rows(&a.stores, users);
                }
                if let ServerMessage::UserJoined { user } = &m {
                    a.keying
                        .live_note_rows(&a.stores, std::slice::from_ref(user));
                }
                let out = a.keying.live_frame(&mut a.stores, 0, &m, CLOCK);
                moved |= !matches!(m, ServerMessage::UserJoined { .. });
                moved |= apply(a, out).await;
            }
            while let Some(frame) = a.keying.live_next_frame(
                &mut a.stores,
                CLOCK,
                false,
                voipc_crypto::channel_state::WRAPS_A_FRAME,
            ) {
                a.c.send(&frame).await;
                a.sent.push(frame);
                moved = true;
            }
        }
        quiet_rounds = if moved { 0 } else { quiet_rounds + 1 };
    }
}

/// Past the two seconds a new connection's session keys wait before renewing.
const CLOCK: u64 = 10_000;

async fn post(a: &mut App, channel: ChannelId, text: &str, now: u64) {
    let payload = voipc_crypto::envelope("id", text, None);
    let out = a
        .keying
        .live_post(&mut a.stores, channel, payload, now)
        .unwrap();
    apply(a, out).await;
}

async fn channel(state: &ServerState, name: &str) -> ChannelId {
    let id = state.next_channel_id();
    let entry = ChannelEntry {
        name: name.into(),
        text: true,
        auto_join: true,
        ..ChannelEntry::default()
    };
    let made = Channel::from_entry(&entry, id, false, false);
    state.channels.write().await.insert(id, made);
    id
}

#[tokio::test]
async fn a_first_post_reaches_readers_who_open_the_session_themselves() {
    let state = admin_state();
    let ch = channel(&state, "general-chat").await;
    let mut w = app(&state, "writer", &[ch]).await;
    let mut r1 = app(&state, "reader1", &[ch]).await;
    let mut r2 = app(&state, "reader2", &[ch]).await;
    settle(&mut [&mut w, &mut r1, &mut r2]).await;
    // Everyone's list of General: what a bare id in `KeysOwed` goes by
    w.c.send(&ClientMessage::RequestChannelUsers { channel_id: 0 })
        .await;
    settle(&mut [&mut w, &mut r1, &mut r2]).await;

    post(&mut w, ch, "hello all", CLOCK).await;
    settle(&mut [&mut w, &mut r1, &mut r2]).await;
    assert_eq!(r1.shown, vec!["hello all"]);
    assert_eq!(r2.shown, vec!["hello all"]);
    assert_eq!(r1.rings + r2.rings, 0);

    // The reader opened the session, so the writer's wrap is the short one
    let wraps: Vec<&(UserId, u8, Vec<u8>)> = w
        .sent
        .iter()
        .filter_map(|m| match m {
            ClientMessage::DistributeSenderKeys { keys, .. } => Some(keys),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(wraps.len(), 2);
    assert!(wraps
        .iter()
        .all(|(_, kind, ct)| *kind == 2 && ct.len() < 400));
    let hello = |a: &App| {
        a.sent
            .iter()
            .filter(|m| matches!(m, ClientMessage::SessionHello { .. }))
            .count()
    };
    assert_eq!((hello(&r1), hello(&r2)), (1, 1));
    // And nobody who only reads wrapped anything
    for r in [&r1, &r2] {
        assert!(!r
            .sent
            .iter()
            .any(|m| matches!(m, ClientMessage::DistributeSenderKeys { .. })));
    }

    // New keys after the job, and the relay hands them out from then on
    assert!(w
        .sent
        .iter()
        .any(|m| matches!(m, ClientMessage::RenewSessionKeys { .. })));
    let held = state.sessions.get(&w.id).unwrap();
    let bundle = held.bundle.as_ref().unwrap();
    assert_eq!(bundle.signed_prekey_id, w.stores.signed_prekey.current);
    assert_eq!(bundle.kyber_prekey_id, w.stores.kyber.current);
}

#[tokio::test]
async fn a_leaver_reads_nothing_after_the_next_post_and_nobody_else_misses_a_word() {
    let state = admin_state();
    let ch = channel(&state, "chat").await;
    let mut w = app(&state, "writer", &[ch]).await;
    let mut stays = app(&state, "stays", &[ch]).await;
    let mut goes = app(&state, "goes", &[ch]).await;
    settle(&mut [&mut w, &mut stays, &mut goes]).await;
    w.c.send(&ClientMessage::RequestChannelUsers { channel_id: 0 })
        .await;
    settle(&mut [&mut w, &mut stays, &mut goes]).await;
    post(&mut w, ch, "first", CLOCK).await;
    settle(&mut [&mut w, &mut stays, &mut goes]).await;
    assert_eq!(goes.shown, vec!["first"]);

    goes.c
        .send(&ClientMessage::LeaveChannel { channel_id: ch })
        .await;
    settle(&mut [&mut w, &mut stays, &mut goes]).await;
    // The relay's tick passes on who is out
    crate::session::send_exits(&state);
    settle(&mut [&mut w, &mut stays, &mut goes]).await;

    post(&mut w, ch, "second", CLOCK + 2_000).await;
    settle(&mut [&mut w, &mut stays, &mut goes]).await;
    assert_eq!(stays.shown, vec!["first", "second"]);
    assert_eq!(goes.shown, vec!["first"], "the relay no longer forwards it");
    assert!(w
        .sent
        .iter()
        .any(|m| matches!(m, ClientMessage::KeyCheck { restart: true, .. })));
    let restarts = w
        .sent
        .iter()
        .filter(|m| matches!(m, ClientMessage::KeyCheck { restart: true, .. }))
        .count();
    assert_eq!(restarts, 2, "the exit started a new chain");
}

/// Someone who came after the post gets the next, and nothing further back.
#[tokio::test]
async fn a_newcomer_is_keyed_at_the_next_post() {
    let state = admin_state();
    let ch = channel(&state, "chat").await;
    let mut w = app(&state, "writer", &[ch]).await;
    let mut old = app(&state, "old", &[ch]).await;
    settle(&mut [&mut w, &mut old]).await;
    w.c.send(&ClientMessage::RequestChannelUsers { channel_id: 0 })
        .await;
    settle(&mut [&mut w, &mut old]).await;
    post(&mut w, ch, "before", CLOCK).await;
    settle(&mut [&mut w, &mut old]).await;

    let mut new = app(&state, "new", &[ch]).await;
    settle(&mut [&mut w, &mut old, &mut new]).await;
    post(&mut w, ch, "after", CLOCK + 2_000).await;
    settle(&mut [&mut w, &mut old, &mut new]).await;
    assert_eq!(new.shown, vec!["after"]);
    assert_eq!(old.shown, vec!["before", "after"]);
}

/// A sealed ask and its answer pass as direct messages, and the relay's only sight of
/// them is that: no channel in the frame, and no check of its own.
#[tokio::test]
async fn a_handoff_on_a_text_channel_is_only_a_direct_message() {
    let state = admin_state();
    let ch = channel(&state, "chat").await;
    let mut w = app(&state, "writer", &[ch]).await;
    let mut r = app(&state, "reader", &[ch]).await;
    settle(&mut [&mut w, &mut r]).await;
    w.c.send(&ClientMessage::RequestChannelUsers { channel_id: 0 })
        .await;
    settle(&mut [&mut w, &mut r]).await;
    post(&mut w, ch, "so they have a session", CLOCK).await;
    settle(&mut [&mut w, &mut r]).await;

    let asked = r.keying.live_ask_history(ch, &[w.id], CLOCK);
    assert_eq!(asked, vec![w.id]);
    let frame = r
        .keying
        .live_next_frame(
            &mut r.stores,
            CLOCK,
            false,
            voipc_crypto::channel_state::WRAPS_A_FRAME,
        )
        .expect("an ask");
    let ClientMessage::SendEncryptedDirectMessage { .. } = &frame else {
        panic!("{frame:?}");
    };
    r.c.send(&frame).await;
    let got =
        w.c.expect("the ask", |m| {
            matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
        })
        .await;
    let ServerMessage::EncryptedDirectChatMessage {
        from_user_id,
        ciphertext,
        message_type,
        ..
    } = got
    else {
        unreachable!()
    };
    let plain = voipc_session_decrypt(&mut w.stores, from_user_id, &ciphertext, message_type);
    assert_eq!(
        voipc_crypto::open_sealed(&plain),
        Some(voipc_crypto::Sealed::Ask { channel_id: ch })
    );

    let messages = serde_json::json!([{ "id": "a", "text": "so they have a session" }]);
    let frame = w
        .keying
        .live_seal_answer(&mut w.stores, ch, r.id, &messages, CLOCK)
        .unwrap();
    w.c.send(&frame).await;
    // Past its own echo, which an app skips before anything else
    let writer = w.id;
    let got =
        r.c.expect("the answer", |m| {
            matches!(m, ServerMessage::EncryptedDirectChatMessage { from_user_id, .. }
                if *from_user_id == writer)
        })
        .await;
    let ServerMessage::EncryptedDirectChatMessage {
        from_user_id,
        ciphertext,
        message_type,
        ..
    } = got
    else {
        unreachable!()
    };
    let plain = voipc_session_decrypt(&mut r.stores, from_user_id, &ciphertext, message_type);
    match voipc_crypto::open_sealed(&plain) {
        Some(voipc_crypto::Sealed::Answer {
            channel_id,
            messages,
        }) => {
            assert_eq!(channel_id, ch);
            assert_eq!(messages.len(), 1);
        }
        other => panic!("{other:?}"),
    }
    assert!(r.keying.live_answer_wanted(ch, w.id, CLOCK));
}

fn voipc_session_decrypt(
    stores: &mut SignalStores,
    from: UserId,
    ciphertext: &[u8],
    message_type: u8,
) -> Vec<u8> {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let fut = voipc_crypto::session::decrypt_message(stores, from, ciphertext, message_type);
    match Box::pin(fut)
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(result) => result.unwrap(),
        Poll::Pending => panic!("in-memory stores never pend"),
    }
}
