use super::*;
use crate::bans::{now_secs, Key};
use crate::media::handle_packet;
use crate::restrict::{self, GuestClock, Held, Silence, CLOCKS_MAX, TEXT_HELD};
use crate::state::test_support::{add_user, add_user_with_media, put_in_channel};
use crate::state::PostStamp;
use voipc_protocol::voice::VoicePacket;

const LO: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const FAR: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));
const FARTHER: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8));

fn clock(first: i64, last: i64) -> GuestClock {
    GuestClock { first, last }
}

fn ask(user_id: UserId, voice: bool, text: bool, duration_secs: u32) -> ClientMessage {
    ClientMessage::AdminRestrict {
        user_id,
        voice,
        text,
        duration_secs,
        reason: "too loud".into(),
    }
}

fn lift(user_id: UserId) -> ClientMessage {
    ask(user_id, false, false, 0)
}

fn named(state: &ServerState, name: &str) -> UserId {
    *state.username_to_session.get(name).unwrap()
}

fn id_of(state: &ServerState, account: [u8; 16]) -> UserId {
    *state.account_sessions.get(&account).unwrap()
}

/// What the relay holds of them now: voice, text, direct.
fn held(state: &ServerState, sid: SessionId) -> (bool, bool, bool) {
    let s = state.sessions.get(&sid).unwrap();
    (s.silence.voice(), s.silence.text(), s.silence.direct())
}

const FREE: (bool, bool, bool) = (false, false, false);

/// The next row about `user`.
async fn row_of(c: &mut Client, user: UserId) -> Restriction {
    let m = c
        .expect("a row", |m| {
            matches!(m, ServerMessage::Restrictions { list } if list.iter().any(|r| r.user_id == user))
        })
        .await;
    let ServerMessage::Restrictions { list } = m else {
        unreachable!()
    };
    list.into_iter().find(|r| r.user_id == user).unwrap()
}

/// W3-17: a moderator's voice-only mute on someone still in the new-member wait goes out
/// as the moderator's voice and the wait's writing, each with its own end.
#[tokio::test]
async fn a_mute_during_the_wait_is_told_as_a_mute() {
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        s.settings.new_member_wait_mins = 60;
    })
    .await;
    let (mut ann, ai) = register(&state, "ann").await;
    let sid = *state.account_sessions.get(&ai.id).unwrap();
    let until = crate::bans::now_secs() + 86_400;
    state.restrictions.insert(
        crate::bans::Key::Account(ai.id),
        crate::restrict::Held {
            voice: true,
            text: false,
            by: "mod".into(),
            reason: String::new(),
            expires_at: Some(until),
        },
    );
    crate::restrict::settle(&state, sid).await;
    let r = row_of(&mut ann, sid).await;
    assert!(r.voice && r.text && r.direct, "{r:?}");
    assert_eq!((r.by.as_str(), r.by_voice, r.by_text), ("mod", true, false));
    let wait = r.wait_in_secs.expect("the wait's own end");
    assert!((3500..=3600).contains(&wait), "{wait}");
    assert!(r.expires_in_secs.unwrap() > 86_000, "the mod's end");
}

async fn admin_error(c: &mut Client) -> String {
    let m = c
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    let ServerMessage::AdminError { reason } = m else {
        unreachable!()
    };
    reason
}

async fn channel_error(c: &mut Client) -> String {
    let m = c
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    let ServerMessage::ChannelError { reason } = m else {
        unreachable!()
    };
    reason
}

/// All they are sent before a ping comes back, so all they were sent by then.
async fn drained(c: &mut Client) -> Vec<ServerMessage> {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await.expect("the connection stays") {
            ServerMessage::Pong { timestamp } if timestamp == stamp => return seen,
            m => seen.push(m),
        }
    }
}

fn told_of(seen: &[ServerMessage], user: UserId) -> bool {
    seen.iter().any(|m| {
        matches!(m, ServerMessage::Restrictions { list } if list.iter().any(|r| r.user_id == user))
    })
}

/// `connect`, past all a connection is told at first, so what comes next is news.
async fn arrive(state: &Arc<ServerState>, name: &str, ip: IpAddr) -> Client {
    let mut c = connect(state, name, ip).await;
    drained(&mut c).await;
    c
}

/// `register`, likewise.
async fn signed_up(state: &Arc<ServerState>, name: &str) -> (Client, AccountInfo) {
    let (mut c, info) = register(state, name).await;
    drained(&mut c).await;
    (c, info)
}

async fn token_admin(state: &Arc<ServerState>, name: &str, ip: IpAddr) -> Client {
    let mut c = connect(state, name, ip).await;
    c.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    c.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    c
}

fn voice_of(sid: SessionId) -> Bytes {
    Bytes::from(VoicePacket::encrypted_voice(sid, 1, 1, 0x5EED, vec![9; 40]).to_bytes())
}

fn position_of(sid: SessionId) -> Bytes {
    let size = voipc_protocol::voice::POSITION_PACKET_SIZE
        - voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
    Bytes::from(VoicePacket::position(sid, 1, 1, 0x5EED, vec![0; size]).to_bytes())
}

/// Someone in channel `at` with `sid`, listening on a queue the test reads.
async fn listener(
    state: &Arc<ServerState>,
    at: ChannelId,
    name: &str,
    sid: SessionId,
) -> mpsc::Receiver<Bytes> {
    let (uid, listener, media) = add_user_with_media(state, name);
    put_in_channel(state, at, &[(uid, listener), (sid, sid)]).await;
    media
}

// ── Voice, posts and everything else that speaks ──

#[tokio::test]
async fn a_restricted_member_is_not_heard_and_a_lift_restores_it() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let b = named(&state, "bob");
    let mut heard = listener(&state, 5, "carol", b).await;

    // The control: the same packet reaches them first
    let packet = voice_of(b);
    handle_packet(b, packet.clone(), &state).await;
    assert_eq!(heard.try_recv().unwrap(), packet);

    ann.send(&ask(b, true, false, 600)).await;
    let row = row_of(&mut bob, b).await;
    assert!(row.voice && !row.text && !row.direct, "{row:?}");
    assert!(row
        .expires_in_secs
        .is_some_and(|s| (590..=600).contains(&s)));
    handle_packet(b, voice_of(b), &state).await;
    assert!(heard.try_recv().is_err(), "a restricted member was heard");

    ann.send(&lift(b)).await;
    let row = row_of(&mut bob, b).await;
    assert!(!row.voice && !row.text && !row.direct, "{row:?}");
    assert!(row.by.is_empty() && row.reason.is_empty() && row.expires_in_secs.is_none());
    handle_packet(b, packet.clone(), &state).await;
    assert_eq!(heard.try_recv().unwrap(), packet, "the lift restores it");
}

#[tokio::test]
async fn a_text_only_restriction_leaves_voice_and_a_voice_only_one_leaves_posts() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let b = named(&state, "bob");
    let mut heard = listener(&state, 5, "carol", b).await;

    ann.send(&ask(b, false, true, 600)).await;
    row_of(&mut bob, b).await;
    assert_eq!(held(&state, b), (false, true, false));
    let packet = voice_of(b);
    handle_packet(b, packet.clone(), &state).await;
    assert_eq!(heard.try_recv().unwrap(), packet);
    assert_eq!(
        state
            .post_rules(b, b, 5, PostStamp::Live)
            .await
            .unwrap_err(),
        TEXT_HELD
    );

    ann.send(&ask(b, true, false, 600)).await;
    row_of(&mut bob, b).await;
    assert_eq!(held(&state, b), (true, false, false));
    handle_packet(b, voice_of(b), &state).await;
    assert!(heard.try_recv().is_err());
    assert!(state.post_rules(b, b, 5, PostStamp::Live).await.is_ok());
}

#[tokio::test]
async fn a_restriction_does_not_stop_position_packets() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let b = named(&state, "bob");
    let mut heard = listener(&state, 5, "carol", b).await;
    state
        .channels
        .write()
        .await
        .get_mut(&5)
        .unwrap()
        .info
        .proximity = ProximityMode::TwoD;
    ann.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;
    let position = position_of(b);
    handle_packet(b, position.clone(), &state).await;
    assert_eq!(heard.try_recv().unwrap(), position);
    handle_packet(b, voice_of(b), &state).await;
    assert!(heard.try_recv().is_err(), "control: their voice stays out");
}

#[tokio::test]
async fn a_restriction_survives_a_gate_change_and_a_change_of_groups() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    give(&state, bi.id, "leads", true).await;
    let deck = create(&mut ann, "deck", false).await;
    bob.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    bob.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == deck),
    )
    .await;
    let b = id_of(&state, bi.id);
    ann.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;

    // The gate names who speaks, takes bob's group, and gives it back: the two
    // ListenOnly turn listen_only on and off, and the restriction stays
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: Vec::new(),
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    give(&state, bi.id, "leads", false).await;
    bob.expect("ListenOnly on", |m| {
        matches!(m, ServerMessage::ListenOnly { on: true, .. })
    })
    .await;
    give(&state, bi.id, "leads", true).await;
    bob.expect("ListenOnly off", |m| {
        matches!(m, ServerMessage::ListenOnly { on: false, .. })
    })
    .await;
    assert_eq!(held(&state, b), (true, true, false));
    assert!(state.sessions.get(&b).unwrap().listen_only.is_empty());
    assert_eq!(
        state
            .post_rules(b, b, deck, PostStamp::Live)
            .await
            .unwrap_err(),
        TEXT_HELD
    );
    // And a gate opened altogether
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate::default(),
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    drained(&mut bob).await;
    assert_eq!(held(&state, b), (true, true, false));
}

#[tokio::test]
async fn post_rules_refuses_a_restricted_manager_and_spends_no_slow_mode_stamp() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let mut dan = arrive(&state, "dan", FARTHER).await;
    let (b, d) = (named(&state, "bob"), named(&state, "dan"));
    let (cleo_id, cleo_sid) = add_user(&state, "cleo");
    grant(&state, cleo_sid, &["voipc:channels"]);
    let news = text_channel_with_two(&mut bob, &mut dan, "news").await;
    put_in_channel(&state, news, &[(cleo_id, cleo_sid)]).await;
    bob.send(&ClientMessage::SetChannelOptions {
        channel_id: news,
        options: ChannelOptions {
            slow_mode_secs: Some(60),
            ..Default::default()
        },
    })
    .await;
    bob.expect(
        "ChannelUpdated",
        |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.slow_mode_secs == 60),
    )
    .await;
    // bob made it, cleo holds voipc:channels, dan is a plain member
    for (who, sid) in [(b, b), (cleo_id, cleo_sid), (d, d)] {
        ann.send(&ask(who, false, true, 600)).await;
        row_of(&mut ann, who).await;
        for stamp in [PostStamp::Live, PostStamp::Kept] {
            assert_eq!(
                state.post_rules(sid, who, news, stamp).await.unwrap_err(),
                TEXT_HELD,
                "{who} {stamp:?}"
            );
        }
    }
    assert!(state.post_marks.is_empty(), "a refused post spent a stamp");
    // Right after the lift dan's post passes, and only then does slow mode count
    ann.send(&lift(d)).await;
    row_of(&mut ann, d).await;
    assert!(state.post_rules(d, d, news, PostStamp::Live).await.is_ok());
    let err = state
        .post_rules(d, d, news, PostStamp::Live)
        .await
        .unwrap_err();
    assert!(err.contains("slow mode"), "control: {err}");
}

#[tokio::test]
async fn a_kept_channel_copy_is_refused_while_restricted() {
    use voipc_crypto::sync::Event;
    let (state, _db, log) = relay_with_log().await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let uid = id_of(&state, a.id);
    ann.send(&ask(uid, false, true, 600)).await;
    row_of(&mut alice, uid).await;
    let AccountReply::Error { request, reason } = append_raw(&mut alice, &log, 16).await else {
        panic!("a stored copy got past the restriction")
    };
    assert_eq!(
        (request.as_str(), reason.as_str()),
        ("LogAppend", TEXT_HELD)
    );
    ann.send(&lift(uid)).await;
    row_of(&mut alice, uid).await;
    let out = sa.send_channel(&log, say("k1", "kept now"), 1, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "the control: {events:?}"
    );
}

async fn direct(from: &mut Client, to_id: UserId) {
    from.send(&ClientMessage::SendEncryptedDirectMessage {
        target_user_id: to_id,
        ciphertext: vec![1, 2, 3],
        message_type: 2,
    })
    .await;
}

#[tokio::test]
async fn a_moderators_restriction_leaves_direct_messages_and_kept_direct_copies_open() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    ann.send(&ask(b, true, true, 600)).await;
    let row = row_of(&mut bob, b).await;
    assert!(!row.direct, "only the wait sets this");
    direct(&mut bob, id_of(&state, ai.id)).await;
    ann.expect("the message", |m| {
        matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
    })
    .await;
    let conv = voipc_protocol::conv::dm_conv(&ai.id, &bi.id);
    epoch_put(&mut bob, &conv, 1, &[ai.id, bi.id]).await;
    let kept = append_raw(&mut bob, &conv, 16).await;
    assert!(matches!(kept, AccountReply::LogAppended { .. }), "{kept:?}");
}

/// Who to report to, and the report: a timeout stops neither.
#[tokio::test]
async fn a_timed_out_member_can_still_report() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    ann.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;
    assert_eq!(held(&state, b), (true, true, false));
    bob.send(&ClientMessage::ReportTakersGet).await;
    let m = bob
        .expect("ReportTakers", |m| {
            matches!(m, ServerMessage::ReportTakers { .. })
        })
        .await;
    let ServerMessage::ReportTakers { takers } = m else {
        unreachable!()
    };
    assert_eq!(takers.len(), 1, "{takers:?}");
    assert_eq!(takers[0].name, "ann");
    direct(&mut bob, id_of(&state, ai.id)).await;
    ann.expect("the report", |m| {
        matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
    })
    .await;
}

#[tokio::test]
async fn the_new_member_wait_refuses_direct_messages_and_kept_direct_copies() {
    let (state, _db) = waiting(60).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let conv = voipc_protocol::conv::dm_conv(&ai.id, &bi.id);
    direct(&mut bob, id_of(&state, ai.id)).await;
    assert_eq!(channel_error(&mut bob).await, restrict::DIRECT_HELD);
    let seen = drained(&mut ann).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })),
        "{seen:?}"
    );
    epoch_put(&mut bob, &conv, 1, &[ai.id, bi.id]).await;
    let AccountReply::Error { reason, .. } = append_raw(&mut bob, &conv, 16).await else {
        panic!("a kept copy got past the wait")
    };
    assert_eq!(reason, restrict::DIRECT_HELD);
    // Past the wait, both go through: the same steps are the control
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        &format!(
            "UPDATE acct_users SET created_at = created_at - 7200 WHERE id = x'{}'",
            hex::encode(bi.id)
        ),
    )
    .await
    .unwrap();
    let mut again = login(&state, "bob", &IDENTITY, false).await;
    again
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
    direct(&mut again, id_of(&state, ai.id)).await;
    ann.expect("the message", |m| {
        matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
    })
    .await;
    let kept = append_raw(&mut again, &conv, 16).await;
    assert!(matches!(kept, AccountReply::LogAppended { .. }), "{kept:?}");
}

async fn answer(c: &mut Client, request: AccountRequest) -> AccountReply {
    c.send(&ClientMessage::Account(request)).await;
    let ServerMessage::Account(r) = c.expect("the answer", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    r
}

#[tokio::test]
async fn pokes_invites_new_channels_and_setting_a_name_or_picture_are_refused_while_text_is_held_and_clearing_ones_own_is_not(
) {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let (mut cat, ci) = signed_up(&state, "cat").await;
    let (b, c) = (id_of(&state, bi.id), id_of(&state, ci.id));
    let picture = b"\x89PNG\r\n\x1a\nnot a real one".to_vec();
    let room = create(&mut bob, "room", false).await;
    ann.send(&ask(b, false, true, 600)).await;
    row_of(&mut bob, b).await;

    let poke = ClientMessage::SendPoke {
        target_user_id: c,
        ciphertext: vec![1],
        message_type: 2,
    };
    bob.send(&poke).await;
    assert_eq!(channel_error(&mut bob).await, TEXT_HELD);
    let invite = ClientMessage::SendInvite {
        channel_id: room,
        target_user_id: c,
    };
    bob.send(&invite).await;
    assert_eq!(channel_error(&mut bob).await, TEXT_HELD);
    let made = ClientMessage::CreateChannel {
        name: "loud".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: true,
    };
    bob.send(&made).await;
    assert_eq!(channel_error(&mut bob).await, TEXT_HELD);
    let name = AccountRequest::ProfileSet {
        name: Some("Bobby".into()),
    };
    let image = AccountRequest::ProfilePictureSet {
        image: Some(picture),
    };
    for request in [name.clone(), image.clone()] {
        let r = answer(&mut bob, request).await;
        assert!(
            matches!(&r, AccountReply::Error { reason, .. } if reason.contains("for now")),
            "{r:?}"
        );
    }
    for request in [
        AccountRequest::ProfileSet { name: None },
        AccountRequest::ProfilePictureSet { image: None },
    ] {
        let r = answer(&mut bob, request).await;
        assert!(matches!(r, AccountReply::ProfileDone), "{r:?}");
    }
    let seen = drained(&mut cat).await;
    assert!(
        !seen.iter().any(|m| matches!(
            m,
            ServerMessage::PokeReceived { .. } | ServerMessage::InviteReceived { .. }
        )),
        "{seen:?}"
    );

    // Lifted, the same steps go through: the control
    ann.send(&lift(b)).await;
    row_of(&mut bob, b).await;
    bob.send(&poke).await;
    cat.expect("the poke", |m| {
        matches!(m, ServerMessage::PokeReceived { .. })
    })
    .await;
    bob.send(&invite).await;
    cat.expect("the invite", |m| {
        matches!(m, ServerMessage::InviteReceived { .. })
    })
    .await;
    assert!(matches!(
        answer(&mut bob, name).await,
        AccountReply::ProfileDone
    ));
}

#[tokio::test]
async fn history_hand_off_is_dropped_and_a_held_member_is_not_asked() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut alice = arrive(&state, "alice", FAR).await;
    let mut bob = arrive(&state, "bob", FARTHER).await;
    let (a, b) = (named(&state, "alice"), named(&state, "bob"));
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;
    bob.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    bob.expect("our own flag", |m| {
        matches!(m, ServerMessage::UserHistorySharing { enabled: true, .. })
    })
    .await;
    ann.send(&ask(b, false, true, 600)).await;
    row_of(&mut bob, b).await;
    let request = ClientMessage::RequestChannelHistory {
        channel_id,
        target_user_id: b,
    };
    let hand_off = ClientMessage::SendChannelHistory {
        channel_id,
        target_user_id: a,
        ciphertext: vec![1],
        message_type: 2,
    };

    alice.send(&request).await;
    drained(&mut alice).await;
    let seen = drained(&mut bob).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::ChannelHistoryRequested { .. })),
        "{seen:?}"
    );
    bob.send(&hand_off).await;
    drained(&mut bob).await;
    let seen = drained(&mut alice).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::ChannelHistoryReceived { .. })),
        "{seen:?}"
    );

    ann.send(&lift(b)).await;
    row_of(&mut bob, b).await;
    alice.send(&request).await;
    bob.expect("asked now", |m| {
        matches!(m, ServerMessage::ChannelHistoryRequested { .. })
    })
    .await;
    bob.send(&hand_off).await;
    alice
        .expect("handed over now", |m| {
            matches!(m, ServerMessage::ChannelHistoryReceived { .. })
        })
        .await;
}

#[tokio::test]
async fn key_relays_still_pass_while_restricted() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut alice = arrive(&state, "alice", FAR).await;
    let mut bob = arrive(&state, "bob", FARTHER).await;
    let (a, b) = (named(&state, "alice"), named(&state, "bob"));
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;
    ann.send(&ask(a, true, true, 600)).await;
    row_of(&mut alice, a).await;
    alice
        .send(&ClientMessage::DistributeSenderKey {
            channel_id,
            target_user_id: b,
            distribution_message: vec![1],
            message_type: 2,
        })
        .await;
    bob.expect("the sender key", |m| {
        matches!(m, ServerMessage::SenderKeyReceived { .. })
    })
    .await;
    alice
        .send(&ClientMessage::DistributeMediaKey {
            channel_id,
            target_user_id: b,
            encrypted_media_key: vec![1],
            message_type: 2,
        })
        .await;
    bob.expect("the media key", |m| {
        matches!(m, ServerMessage::MediaKeyReceived { .. })
    })
    .await;
}

/// A voice channel of `owner`'s with `others` in it.
async fn voice_room(owner: &mut Client, others: &mut [&mut Client]) -> ChannelId {
    let room = create(owner, "room", false).await;
    for c in others.iter_mut() {
        c.send(&ClientMessage::JoinChannel {
            channel_id: room,
            password: None,
        })
        .await;
        c.expect(
            "UserList",
            |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
        )
        .await;
    }
    room
}

#[tokio::test]
async fn a_running_share_stops_and_the_sharer_is_told_and_a_new_one_is_refused() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let mut carol = arrive(&state, "carol", FARTHER).await;
    let mut dan = arrive(&state, "dan", "10.0.0.9".parse().unwrap()).await;
    let (b, d) = (named(&state, "bob"), named(&state, "dan"));
    let room = voice_room(&mut bob, &mut [&mut carol, &mut dan]).await;
    let share = ClientMessage::StartScreenShare {
        source: "portal".into(),
        resolution: 720,
        codec: VideoCodec::H264,
        same_clock: false,
    };
    for c in [&mut bob, &mut dan] {
        c.send(&share).await;
        c.expect("ScreenShareStarted", |m| {
            matches!(m, ServerMessage::ScreenShareStarted { .. })
        })
        .await;
    }
    let watching = |m: &ServerMessage| matches!(m, ServerMessage::WatchingScreenShare { .. });
    carol
        .send(&ClientMessage::WatchScreenShare {
            sharer_user_id: b,
            decodes: 0,
        })
        .await;
    carol.expect("watching bob", watching).await;
    bob.send(&ClientMessage::WatchScreenShare {
        sharer_user_id: d,
        decodes: 0,
    })
    .await;
    bob.expect("watching dan", watching).await;

    // A text-only restriction leaves the share: the control
    ann.send(&ask(b, false, true, 600)).await;
    row_of(&mut bob, b).await;
    assert!(state.sessions.get(&b).unwrap().is_screen_sharing);

    ann.send(&ask(b, true, true, 600)).await;
    let m = bob
        .expect("ScreenShareError", |m| {
            matches!(m, ServerMessage::ScreenShareError { .. })
        })
        .await;
    let ServerMessage::ScreenShareError { reason } = m else {
        unreachable!()
    };
    assert!(reason.contains("for now"), "{reason}");
    carol
        .expect("the watch ends", |m| {
            matches!(m, ServerMessage::StoppedWatchingScreenShare { .. })
        })
        .await;
    carol
        .expect(
            "the share ends",
            |m| matches!(m, ServerMessage::ScreenShareStopped { user_id } if *user_id == b),
        )
        .await;
    {
        let s = state.sessions.get(&b).unwrap();
        assert!(!s.is_screen_sharing);
        assert_eq!(s.watching_screenshare, Some(d), "what bob watches goes on");
    }
    assert!(!state.channels.read().await[&room]
        .screen_shares
        .contains_key(&b));

    bob.send(&share).await;
    bob.expect(
        "refused",
        |m| matches!(m, ServerMessage::ScreenShareError { reason } if reason.contains("for now")),
    )
    .await;
    assert!(!state.sessions.get(&b).unwrap().is_screen_sharing);

    ann.send(&lift(b)).await;
    row_of(&mut bob, b).await;
    bob.send(&share).await;
    bob.expect("sharing again", |m| {
        matches!(m, ServerMessage::ScreenShareStarted { .. })
    })
    .await;
}

// ── Who may act ──

#[tokio::test]
async fn only_a_holder_of_restrict_may_restrict() {
    let state = admin_state();
    let mut kim = arrive(&state, "kim", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let (k, b) = (named(&state, "kim"), named(&state, "bob"));
    grant(&state, k, &["voipc:kick"]);
    kim.send(&ask(b, true, true, 600)).await;
    assert_eq!(admin_error(&mut kim).await, "not an admin");
    assert_eq!(held(&state, b), FREE);
    grant(&state, k, &["voipc:restrict"]);
    kim.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;
    assert_eq!(held(&state, b), (true, true, false));
}

#[tokio::test]
async fn only_someone_holding_at_least_as_much_acts_on_a_holder() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "limiters", None, &["voipc:restrict"]).await;
    group(&state, "wider", None, &["voipc:kick", "voipc:restrict"]).await;
    group(&state, "callers", None, &["voipc:mention_all"]).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let member = |name: &'static str, in_group: &'static str| {
        let state = state.clone();
        async move {
            let (mut c, i) = signed_up(&state, name).await;
            totp_on(&mut c).await;
            give(&state, i.id, in_group, true).await;
            let id = id_of(&state, i.id);
            (c, id)
        }
    };
    let (mut lim, l) = member("lim", "limiters").await;
    let (mut peer, p) = member("peer", "limiters").await;
    let (_wide, w) = member("wide", "wider").await;
    let (_caller, c) = member("caller", "callers").await;
    let a = id_of(&state, ai.id);

    // Who holds more, an admin, and oneself: refused
    lim.send(&ask(w, true, false, 600)).await;
    assert!(admin_error(&mut lim).await.contains("at least as much"));
    assert_eq!(held(&state, w), FREE);
    lim.send(&ask(a, true, false, 600)).await;
    assert!(admin_error(&mut lim).await.contains("at least as much"));
    assert_eq!(held(&state, a), FREE);
    lim.send(&ask(l, true, false, 600)).await;
    assert!(admin_error(&mut lim).await.contains("yourself"));
    assert_eq!(held(&state, l), FREE);
    // Who holds no more, and who holds only what acts on nobody
    lim.send(&ask(p, true, false, 600)).await;
    row_of(&mut peer, p).await;
    assert_eq!(held(&state, p), (true, false, false));
    lim.send(&ask(c, true, false, 600)).await;
    row_of(&mut lim, c).await;
    assert_eq!(held(&state, c), (true, false, false));
    // `*` acts on anyone, itself too
    ann.send(&ask(w, true, false, 600)).await;
    row_of(&mut ann, w).await;
    assert_eq!(held(&state, w), (true, false, false));
    ann.send(&ask(a, true, false, 600)).await;
    row_of(&mut ann, a).await;
    assert_eq!(held(&state, a), (true, false, false));
}

#[tokio::test]
async fn a_token_admin_is_spared_from_a_moderator() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut kim = arrive(&state, "kim", FAR).await;
    let (a, k) = (named(&state, "ann"), named(&state, "kim"));
    grant(&state, k, &["voipc:restrict"]);
    kim.send(&ask(a, true, false, 600)).await;
    assert!(admin_error(&mut kim).await.contains("at least as much"));
    ann.send(&ask(k, true, false, 600)).await;
    row_of(&mut kim, k).await;
    assert_eq!(held(&state, k), (true, false, false));
}

#[tokio::test]
async fn a_held_moderator_cannot_lift_their_own_restriction() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut kim = arrive(&state, "kim", FAR).await;
    let k = named(&state, "kim");
    grant(&state, k, &["voipc:restrict"]);
    ann.send(&ask(k, true, true, 600)).await;
    row_of(&mut kim, k).await;
    kim.send(&lift(k)).await;
    assert!(admin_error(&mut kim).await.contains("yourself"));
    assert_eq!(held(&state, k), (true, true, false));
    assert!(state.restrictions.len() == 1);
}

#[tokio::test]
async fn lifting_what_no_moderator_set_is_refused_and_the_wait_stays() {
    let (state, _db) = waiting(60).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    assert_eq!(held(&state, b), (true, true, true));
    ann.send(&lift(b)).await;
    assert!(admin_error(&mut ann).await.contains("no moderator"));
    assert_eq!(held(&state, b), (true, true, true));
}

// ── Reconnecting, and the order of things ──

/// Signs `name` in again, and returns as soon as media may flow, having read
/// nothing from the connection.
async fn signed_in_again(
    state: &Arc<ServerState>,
    name: &str,
) -> (Client, oneshot::Receiver<SessionId>) {
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        name.into(),
        LO,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    c.send(&ClientMessage::Authenticate {
        username: name.into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: Some(AccountStart::Login),
    })
    .await;
    password_answer(&mut c, state, name).await;
    c.send(&keys(&IDENTITY, false)).await;
    (c, sid_rx)
}

/// Whether what `sid` says reaches someone standing beside them.
async fn is_heard(state: &Arc<ServerState>, sid: SessionId, listener_name: &str) -> bool {
    let mut heard = listener(state, 50, listener_name, sid).await;
    handle_packet(sid, voice_of(sid), state).await;
    heard.try_recv().is_ok()
}

#[tokio::test]
async fn an_accounts_restriction_holds_from_the_first_packet_after_a_reconnect() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let (cat, _) = signed_up(&state, "cat").await;
    drop(cat);
    ann.send(&ask(id_of(&state, bi.id), true, true, 600)).await;
    row_of(&mut bob, id_of(&state, bi.id)).await;

    let (_bob_again, sid) = signed_in_again(&state, "bob").await;
    let sid = sid.await.unwrap();
    assert_eq!(held(&state, sid), (true, true, false));
    assert!(
        !is_heard(&state, sid, "lis").await,
        "a first packet got through"
    );
    // The same steps for someone free, or it proves nothing
    let (_cat_again, sid) = signed_in_again(&state, "cat").await;
    let sid = sid.await.unwrap();
    assert!(is_heard(&state, sid, "lena").await);
}

#[tokio::test]
async fn a_restriction_landing_during_sign_in_still_applies() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (bob, bi) = signed_up(&state, "bob").await;
    drop(bob);
    // What the handler does first; it then walked the sessions and found no session
    state.restrictions.insert(
        Key::Account(bi.id),
        Held {
            voice: true,
            text: true,
            by: "ann".into(),
            reason: "too loud".into(),
            expires_at: None,
        },
    );
    let (mut again, sid) = signed_in_again(&state, "bob").await;
    let sid = sid.await.unwrap();
    assert_eq!(held(&state, sid), (true, true, false));
    let row = row_of(&mut again, sid).await;
    assert_eq!(row.expires_in_secs, None, "until someone lifts it");
    assert_eq!((row.by.as_str(), row.reason.as_str()), ("ann", "too loud"));
}

#[tokio::test]
async fn a_guests_restriction_follows_the_address_not_the_name() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let v6: IpAddr = "2001:db8:1:2::77".parse().unwrap();
    let mut gee = arrive(&state, "gee#1234", v6).await;
    let g = named(&state, "gee#1234");
    ann.send(&ask(g, true, true, 600)).await;
    let row = row_of(&mut gee, g).await;
    assert!(row.voice && row.text && !row.direct, "{row:?}");

    // Under any name: off posts, it is not the one they asked for
    let hal = arrive(&state, "hal#0001", "2001:db8:1:2:ffff::1".parse().unwrap()).await;
    assert_eq!(
        held(&state, named(&state, "guest#0001")),
        (true, true, false)
    );
    drop(hal);
    let ida = arrive(&state, "ida#1234", "2001:db8:1:3::77".parse().unwrap()).await;
    assert_eq!(held(&state, named(&state, "ida#1234")), FREE);
    drop(ida);

    // Accounts at that address are not touched, signing in from it or there already
    let mut lo_guest = arrive(&state, "lou#1234", LO).await;
    let l = named(&state, "lou#1234");
    ann.send(&ask(l, true, true, 600)).await;
    row_of(&mut lo_guest, l).await;
    assert_eq!(held(&state, l), (true, true, false));
    assert_eq!(
        held(&state, id_of(&state, ai.id)),
        FREE,
        "ann, on that address"
    );
    let (_kim, ki) = signed_up(&state, "kim").await;
    assert_eq!(held(&state, id_of(&state, ki.id)), FREE);
    // A lift goes for everyone at that address, and tells of each
    let mia = arrive(&state, "mia#0002", LO).await;
    let m = named(&state, "guest#0002");
    assert_eq!(held(&state, m), (true, true, false));
    ann.send(&lift(m)).await;
    assert!(!row_of(&mut lo_guest, l).await.voice);
    drop(mia);
    assert_eq!(held(&state, l), FREE);
    assert_eq!(held(&state, m), FREE);
}

#[tokio::test]
async fn a_guests_restriction_is_capped_and_needs_an_end() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_kim, ki) = signed_up(&state, "kim").await;
    let mut gee = arrive(&state, "gee#1234", FAR).await;
    let g = named(&state, "gee#1234");
    ann.send(&ask(g, true, true, 0)).await;
    assert!(admin_error(&mut ann).await.contains("needs an end"));
    assert_eq!(held(&state, g), FREE);
    ann.send(&ask(g, true, true, 7 * 86_400)).await;
    let row = row_of(&mut gee, g).await;
    assert!(
        row.expires_in_secs
            .is_some_and(|s| s <= restrict::GUEST_MAX_SECS),
        "{row:?}"
    );
    // An account's goes as asked: the control
    let k = id_of(&state, ki.id);
    ann.send(&ask(k, true, true, 7 * 86_400)).await;
    let row = row_of(&mut ann, k).await;
    assert!(
        row.expires_in_secs
            .is_some_and(|s| s > restrict::GUEST_MAX_SECS),
        "{row:?}"
    );
    ann.send(&ask(k, true, true, 0)).await;
    let row = row_of(&mut ann, k).await;
    assert_eq!(row.expires_in_secs, None);
}

// ── Expiry ──

async fn kept_rows(state: &ServerState) -> i64 {
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_restrictions",
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn expiry_stops_the_drop_at_until_before_the_tick_runs_and_the_tick_tells_everyone_and_deletes_the_row(
) {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let (mut cat, _) = signed_up(&state, "cat").await;
    let b = id_of(&state, bi.id);
    ann.send(&ask(b, true, true, 600)).await;
    for c in [&mut ann, &mut bob, &mut cat] {
        row_of(c, b).await;
    }
    assert_eq!(kept_rows(&state).await, 1);
    assert_eq!(state.restrictions.len(), 1);

    // A tick before the end changes nothing, and tells nobody
    restrict::tick(&state, now_secs()).await;
    assert!(!told_of(&drained(&mut cat).await, b));
    assert_eq!(held(&state, b), (true, true, false));

    // Their `until` is now: the relay stops at once, with no tick
    let mut heard = listener(&state, 5, "lis", b).await;
    {
        let mut s = state.sessions.get_mut(&b).unwrap();
        s.silence.voice_until = now_secs();
        s.silence.text_until = now_secs();
    }
    assert_eq!(held(&state, b), FREE);
    handle_packet(b, voice_of(b), &state).await;
    assert!(heard.try_recv().is_ok());
    assert!(state.post_rules(b, b, 5, PostStamp::Live).await.is_ok());
    assert_eq!(kept_rows(&state).await, 1, "the tick has not been");
    assert!(!told_of(&drained(&mut cat).await, b), "nor told anyone");

    // Past the row's end: everyone is told, once, and it is gone
    let later = now_secs() + 601;
    restrict::tick(&state, later).await;
    for c in [&mut ann, &mut bob, &mut cat] {
        let row = row_of(c, b).await;
        assert!(!row.voice && !row.text && !row.direct, "{row:?}");
        assert!(row.by.is_empty() && row.reason.is_empty());
    }
    assert_eq!(kept_rows(&state).await, 0);
    assert!(state.restrictions.is_empty());
    restrict::tick(&state, later).await;
    assert!(!told_of(&drained(&mut cat).await, b), "told twice");
}

// ── Telling people ──

#[tokio::test]
async fn a_relay_without_accounts_restricts_by_token_admin_in_memory() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let b = named(&state, "bob");
    ann.send(&ask(b, true, true, 600)).await;
    let row = row_of(&mut bob, b).await;
    assert_eq!(row.by, "admin token");
    assert_eq!(state.restrictions.len(), 1, "in memory");
    // A reconnect keeps it: a guest goes by address
    drop(bob);
    let mut back = connect(&state, "bob2", FAR).await;
    let b2 = named(&state, "guest");
    assert_eq!(held(&state, b2), (true, true, false));
    row_of(&mut back, b2).await;
    // ... and a restart does not (say the docs): there is nowhere to read it from
    let again = admin_state();
    restrict::load(&again).await.unwrap();
    assert!(again.restrictions.is_empty());
}

#[tokio::test]
async fn everyone_is_told_without_the_reason_but_target_and_holders_get_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "limiters", None, &["voipc:restrict"]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut lim, li) = signed_up(&state, "lim").await;
    totp_on(&mut lim).await;
    give(&state, li.id, "limiters", true).await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let (mut cat, _) = signed_up(&state, "cat").await;
    let b = id_of(&state, bi.id);
    lim.send(&ask(b, false, true, 600)).await;

    for (who, c) in [("ann", &mut ann), ("lim", &mut lim), ("bob", &mut bob)] {
        let row = row_of(c, b).await;
        assert_eq!(row.reason, "too loud", "{who}");
        assert_eq!(row.by, "lim", "{who}");
    }
    let row = row_of(&mut cat, b).await;
    assert_eq!(row.reason, "", "the reason reached a bystander");
    assert_eq!(row.by, "lim", "who and until when are for everyone");
    assert!(row.expires_in_secs.is_some());

    // At connect as well: a newcomer gets the row plain, and the one held their
    // own; the others hear of them again as above
    let mut guest = connect(&state, "gee#1234", FAR).await;
    assert_eq!(row_of(&mut guest, b).await.reason, "");
    let mut bob_again = login(&state, "bob", &IDENTITY, false).await;
    bob_again
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
    let b2 = id_of(&state, bi.id);
    let own = row_of(&mut bob_again, b2).await;
    assert_eq!((own.reason.as_str(), own.text), ("too loud", true));
    assert_eq!(row_of(&mut cat, b2).await.reason, "");
    assert_eq!(row_of(&mut lim, b2).await.reason, "too loud");
}

#[tokio::test]
async fn a_newcomer_gets_everyone_held_in_frames_under_the_limit() {
    let state = admin_state();
    // As long as a row can be: names and reasons of the most bytes they may hold
    for i in 0..200 {
        let (_, sid) = add_user(&state, &format!("u{i}"));
        state.sessions.get_mut(&sid).unwrap().silence = Silence {
            voice_until: i64::MAX,
            text_until: now_secs() + 600,
            by: "\u{1F600}".repeat(64),
            reason: "\u{1F600}".repeat(200),
            ..Default::default()
        };
    }
    let (holder, holder_sid) = add_user(&state, "holder");
    grant(&state, holder_sid, &["voipc:restrict"]);
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    restrict::at_connect(&state, holder_sid, holder, &tx);
    drop(tx);
    let (mut frames, mut rows) = (0, std::collections::HashSet::new());
    while let Some(frame) = rx.recv().await {
        assert!(frame.len() <= voipc_protocol::codec::MAX_MSG_SIZE as usize);
        let mut buf = BytesMut::from(&frame[..]);
        let payload = try_decode_frame(&mut buf).unwrap().unwrap();
        let ServerMessage::Restrictions { list } = decode_server_msg(&payload).unwrap() else {
            panic!("only rows go out here")
        };
        assert!(list.len() <= 50);
        for r in list {
            assert_eq!(r.reason.chars().count(), 200);
            assert!(rows.insert(r.user_id), "a repeated row");
        }
        frames += 1;
    }
    assert_eq!(rows.len(), 200);
    assert_eq!(frames, 4);
}

#[tokio::test]
async fn a_row_says_the_nearest_end_and_nothing_held_sends_nothing() {
    let state = admin_state();
    let (a, sid) = add_user(&state, "a");
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    restrict::at_connect(&state, sid, a, &tx);
    drop(tx);
    assert!(rx.recv().await.is_none(), "nobody held, nothing sent");

    let now = now_secs();
    state.sessions.get_mut(&sid).unwrap().silence = Silence {
        voice_until: i64::MAX,
        text_until: now + 600,
        direct_until: now + 60,
        ..Default::default()
    };
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    restrict::at_connect(&state, sid, a, &tx);
    drop(tx);
    let frame = rx.recv().await.unwrap();
    let mut buf = BytesMut::from(&frame[..]);
    let payload = try_decode_frame(&mut buf).unwrap().unwrap();
    let ServerMessage::Restrictions { list } = decode_server_msg(&payload).unwrap() else {
        panic!()
    };
    assert!(list[0].voice && list[0].text && list[0].direct);
    assert!(list[0]
        .expires_in_secs
        .is_some_and(|s| (55..=60).contains(&s)));
}

// ── Keeping them ──

#[tokio::test]
async fn a_restriction_keeps_across_a_restart() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let mut guest = arrive(&state, "gee#1234", FAR).await;
    let g = named(&state, "gee#1234");
    ann.send(&ask(g, true, false, 600)).await;
    row_of(&mut guest, g).await;
    let b = id_of(&state, bi.id);
    ann.send(&ask(b, false, true, 3600)).await;
    row_of(&mut bob, b).await;
    drop(bob);

    // A reopened relay, as a restart makes one
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let mut restarted =
        ServerState::new(&config, ServerSettings::default(), Vec::new(), "t".into());
    restarted.accounts = Some(Arc::new(relay));
    let restarted = Arc::new(restarted);
    restrict::load(&restarted).await.unwrap();
    assert_eq!(restarted.restrictions.len(), 2);

    let mut bob = login(&restarted, "bob", &IDENTITY, false).await;
    let b = {
        bob.expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
        id_of(&restarted, bi.id)
    };
    assert_eq!(held(&restarted, b), (false, true, false));
    let row = row_of(&mut bob, b).await;
    assert_eq!(row.by, "ann");
    assert_eq!(row.reason, "too loud");
    assert!(row.expires_in_secs.is_some_and(|s| s <= 3600 && s > 3500));
    // The address's key is the same after a restart
    let guest = arrive(&restarted, "new#1234", FAR).await;
    assert_eq!(
        held(&restarted, named(&restarted, "new#1234")),
        (true, false, false)
    );
    drop(guest);

    // And the same list read at a later `now` loses what ran out, there too
    let rows = restarted
        .accounts
        .as_ref()
        .unwrap()
        .restriction_rows(now_secs() + 700)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the guest's is gone, the account's stays");
    assert_eq!(kept_rows(&restarted).await, 1);
}

#[tokio::test]
async fn deleting_an_account_deletes_its_row() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let (mut cat, ci) = signed_up(&state, "cat").await;
    ann.send(&ask(id_of(&state, bi.id), true, true, 600)).await;
    row_of(&mut bob, id_of(&state, bi.id)).await;
    ann.send(&ask(id_of(&state, ci.id), true, true, 600)).await;
    row_of(&mut cat, id_of(&state, ci.id)).await;
    assert_eq!(kept_rows(&state).await, 2);
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        &format!(
            "DELETE FROM acct_users WHERE id = x'{}'",
            hex::encode(bi.id)
        ),
    )
    .await
    .unwrap();
    assert_eq!(kept_rows(&state).await, 1, "cat's stays: the control");
}

#[tokio::test]
async fn what_cannot_be_kept_does_not_happen() {
    for table in ["voipc_modlog", "voipc_restrictions"] {
        let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
        let (mut ann, _, _) = admin_account(&state, "ann").await;
        let (_bob, bi) = signed_up(&state, "bob").await;
        let b = id_of(&state, bi.id);
        crate::accounts::raw(
            state.accounts.as_ref().unwrap(),
            &format!("DROP TABLE {table}"),
        )
        .await
        .unwrap();
        ann.send(&ask(b, true, true, 600)).await;
        assert!(
            admin_error(&mut ann).await.contains("could not be kept"),
            "{table}"
        );
        assert_eq!(held(&state, b), FREE, "{table}");
        assert!(state.restrictions.is_empty(), "{table}");
    }
}

/// One page of the log, as `c` may read it.
async fn log_rows(c: &mut Client) -> Vec<ModRow> {
    c.send(&admin_op(AdminOp::ModLog { before: 0 }, None)).await;
    match c.expect("the log", admin_answer).await {
        ServerMessage::Account(AccountReply::Admin(AdminReply::ModLog { rows, .. })) => rows,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn set_and_lift_write_rows_and_expiry_the_wait_and_a_refusal_do_not() {
    let (state, _db) = waiting(60).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    assert!(log_rows(&mut ann).await.is_empty(), "the wait wrote a row");

    // A lift with nothing to lift, and a guest's without an end
    ann.send(&lift(b)).await;
    admin_error(&mut ann).await;
    let gee = arrive(&state, "gee#1234", FAR).await;
    ann.send(&ask(named(&state, "gee#1234"), true, true, 0))
        .await;
    admin_error(&mut ann).await;
    drop(gee);
    assert!(log_rows(&mut ann).await.is_empty(), "a refusal wrote a row");

    ann.send(&ask(b, true, true, 3600)).await;
    row_of(&mut bob, b).await;
    let rows = log_rows(&mut ann).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].actor.as_str(),
            rows[0].target.as_str()
        ),
        ("restrict", "ann", "bob")
    );
    assert_eq!(rows[0].reason, "too loud");
    assert_eq!(rows[0].detail, "voice and posts, 1 hour");

    ann.send(&lift(b)).await;
    row_of(&mut bob, b).await;
    let rows = log_rows(&mut ann).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].actor.as_str(),
            rows[0].target.as_str()
        ),
        ("unrestrict", "ann", "bob")
    );
    assert_eq!(rows[0].reason, "");

    ann.send(&ask(b, false, true, 60)).await;
    row_of(&mut bob, b).await;
    restrict::tick(&state, now_secs() + 61).await;
    let rows = log_rows(&mut ann).await;
    assert_eq!(rows.len(), 3, "the expiry wrote a row: {rows:?}");
    assert_eq!(rows[0].detail, "posts, 1 minute");
}

// ── The new-member wait ──

async fn waiting(mins: u32) -> (Arc<ServerState>, TempDb) {
    relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        s.settings.new_member_wait_mins = mins;
    })
    .await
}

fn waiting_without_accounts(mins: u32) -> Arc<ServerState> {
    Arc::new(ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            new_member_wait_mins: mins,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ))
}

#[tokio::test]
async fn the_wait_counts_from_created_at() {
    let (state, _db) = waiting(60).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    assert_eq!(held(&state, b), (true, true, true));
    let row = row_of(&mut ann, b).await;
    assert!(row.voice && row.text && row.direct, "{row:?}");
    assert_eq!(row.by, "", "only the wait applies");
    assert!(row
        .expires_in_secs
        .is_some_and(|s| (3500..=3600).contains(&s)));

    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        &format!(
            "UPDATE acct_users SET created_at = created_at - 3601 WHERE id = x'{}'",
            hex::encode(bi.id)
        ),
    )
    .await
    .unwrap();
    let mut aged = login(&state, "bob", &IDENTITY, false).await;
    let seen = {
        aged.expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
        drained(&mut aged).await
    };
    let b2 = id_of(&state, bi.id);
    assert_eq!(held(&state, b2), FREE);
    assert!(!told_of(&seen, b2), "{seen:?}");
}

#[tokio::test]
async fn the_built_in_user_group_does_not_exempt_and_any_other_group_or_privilege_or_admin_does() {
    let (state, _db) = waiting(60).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "helpers", None, &["voipc:kick"]).await;
    let (_ann, ai, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = register(&state, "bob").await;
    let b = id_of(&state, bi.id);
    {
        let s = state.sessions.get(&b).unwrap();
        assert_eq!(
            s.account.as_ref().unwrap().standing.groups,
            ["user"],
            "the wait's negative control is this group"
        );
    }
    assert_eq!(held(&state, b), (true, true, true));
    assert_eq!(held(&state, id_of(&state, ai.id)), FREE, "an admin");

    let (mut cat, ci) = signed_up(&state, "cat").await;
    let c = id_of(&state, ci.id);
    assert_eq!(held(&state, c), (true, true, true));
    give(&state, ci.id, "crew", true).await;
    assert_eq!(held(&state, c), FREE, "a group without privileges");
    give(&state, ci.id, "crew", false).await;
    assert_eq!(held(&state, c), (true, true, true), "it counts again");

    // A privilege that waits for codes does not count until they are on
    give(&state, ci.id, "helpers", true).await;
    assert_eq!(held(&state, c), (true, true, true));
    drained(&mut cat).await;
    totp_on(&mut cat).await;
    assert!(!row_of(&mut cat, c).await.voice);
    assert_eq!(held(&state, c), FREE, "a privilege");
}

#[tokio::test]
async fn a_group_given_during_the_wait_lifts_it_at_once_and_the_first_admin_bootstrap_lifts_it() {
    let (state, _db) = waiting(60).await;
    group(&state, "crew", None, &[]).await;
    let (mut kim, ki) = signed_up(&state, "kim").await;
    let k = id_of(&state, ki.id);
    assert_eq!(held(&state, k), (true, true, true));
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    assert!(row_of(&mut kim, b).await.voice);

    give(&state, bi.id, "crew", true).await;
    for c in [&mut bob, &mut kim] {
        let row = row_of(c, b).await;
        assert!(!row.voice && !row.text && !row.direct, "{row:?}");
    }

    kim.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    kim.expect("Info", |m| reply(m).is_some()).await;
    assert_eq!(held(&state, k), (true, true, true), "rights wait for codes");
    totp_on(&mut kim).await;
    let row = row_of(&mut kim, k).await;
    assert!(!row.voice && !row.text && !row.direct, "{row:?}");
    assert_eq!(held(&state, k), FREE);
}

#[tokio::test]
async fn a_token_admin_login_lifts_the_wait() {
    let state = waiting_without_accounts(60);
    let mut ann = connect(&state, "ann", LO).await;
    let a = named(&state, "ann");
    assert_eq!(held(&state, a), (true, true, true), "everyone is a guest");
    assert!(row_of(&mut ann, a).await.direct);
    ann.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let row = row_of(&mut ann, a).await;
    assert!(!row.voice && !row.text && !row.direct, "{row:?}");
    assert_eq!(held(&state, a), FREE);
}

#[tokio::test]
async fn a_guests_wait_does_not_restart_on_reconnect_and_a_second_address_has_its_own_clock() {
    let state = waiting_without_accounts(60);
    let first = arrive(&state, "gee", FAR).await;
    let until = |state: &ServerState, name: &str| {
        state
            .sessions
            .get(&named(state, name))
            .unwrap()
            .silence
            .text_until
    };
    assert_eq!(held(&state, named(&state, "gee")), (true, true, true));
    // They have been here half the wait
    let then = now_secs() - 1800;
    state.guest_clocks.insert(FAR, clock(then, then));
    drop(first);

    let second = arrive(&state, "hal", FAR).await;
    assert_eq!(until(&state, "hal"), then + 3600, "a reload restarted it");
    let other = arrive(&state, "ida", FARTHER).await;
    assert!(
        until(&state, "ida") > then + 3600,
        "another address's clock"
    );
    assert_eq!(state.guest_clocks.len(), 2);
    drop((second, other));
}

/// A day past the wait since they were last seen, whenever they first came.
#[tokio::test]
async fn a_guest_counts_as_new_again_a_day_after_their_last_visit() {
    let state = waiting_without_accounts(10);
    let now = now_secs();
    let wait = 600;
    let long_ago = now - 30 * 86_400;

    // Comes back daily: long past the first visit, and the clock is still there
    state
        .guest_clocks
        .insert(FAR, clock(long_ago, now - wait - 86_399));
    restrict::prune_clocks(&state, now);
    assert!(state.guest_clocks.contains_key(&FAR));
    let gee = arrive(&state, "gee", FAR).await;
    assert_eq!(held(&state, named(&state, "gee")), FREE, "they do not wait");
    let seen = *state.guest_clocks.get(&FAR).unwrap();
    assert_eq!(seen.first, long_ago, "a visit does not move the first");
    assert!(seen.last >= now, "it moves the last");
    drop(gee);

    // Stayed away: the clock goes, and they are new
    state
        .guest_clocks
        .insert(FARTHER, clock(long_ago, now - wait - 86_400));
    restrict::prune_clocks(&state, now);
    assert!(!state.guest_clocks.contains_key(&FARTHER));
    let _hal = arrive(&state, "hal", FARTHER).await;
    assert_eq!(held(&state, named(&state, "hal")), (true, true, true));
}

/// Only a visit starts a clock: without one, a mute is all that holds them, and a
/// lift or a mute running out cannot hold them more than the row said.
#[tokio::test]
async fn working_out_who_is_held_starts_no_clock() {
    let state = waiting_without_accounts(60);
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut gee = arrive(&state, "gee", FAR).await;
    let g = named(&state, "gee");
    // Past the wait, and pruned
    state
        .guest_clocks
        .insert(FAR, clock(now_secs() - 3601, now_secs() - 3601));
    restrict::settle(&state, g).await;
    assert_eq!(held(&state, g), FREE);
    row_of(&mut gee, g).await;
    state.guest_clocks.remove(&FAR);

    ann.send(&ask(g, true, false, 60)).await;
    row_of(&mut gee, g).await;
    assert_eq!(held(&state, g), (true, false, false));
    assert!(!state.guest_clocks.contains_key(&FAR));
    restrict::tick(&state, now_secs() + 61).await;
    row_of(&mut gee, g).await;
    assert_eq!(state.sessions.get(&g).unwrap().silence.direct_until, 0);
    assert!(!state.guest_clocks.contains_key(&FAR));

    ann.send(&ask(g, true, false, 600)).await;
    row_of(&mut gee, g).await;
    ann.send(&lift(g)).await;
    row_of(&mut gee, g).await;
    assert_eq!(held(&state, g), FREE);
    assert!(!state.guest_clocks.contains_key(&FAR));

    // The control: with a clock inside the wait, the same reading finds it
    state
        .guest_clocks
        .insert(FAR, clock(now_secs(), now_secs()));
    restrict::settle(&state, g).await;
    assert_eq!(held(&state, g), (true, true, true));
}

/// Someone online is seen now, for as long as they stay. An address with nobody
/// on it is not, and neither is one with only an account: a clock is a guest's.
#[tokio::test]
async fn a_guest_online_keeps_their_clock_for_as_long_as_they_stay() {
    let (state, _db) = waiting(60).await;
    let mut gee = arrive(&state, "gee#0001", FAR).await;
    let g = named(&state, "gee#0001");
    let (_kim, ki) = signed_up(&state, "kim").await;
    assert_eq!(state.guest_clocks.len(), 1, "an account starts none");
    const AT_KIM: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    state
        .sessions
        .get_mut(&id_of(&state, ki.id))
        .unwrap()
        .peer_ip = AT_KIM;
    let now = now_secs();
    let old = now - 30 * 86_400;
    for ip in [FAR, FARTHER, AT_KIM] {
        state.guest_clocks.insert(ip, clock(old, old));
    }
    restrict::prune_clocks(&state, now);
    let kept = *state.guest_clocks.get(&FAR).unwrap();
    assert_eq!((kept.first, kept.last), (old, now));
    assert!(!state.guest_clocks.contains_key(&FARTHER));
    assert!(!state.guest_clocks.contains_key(&AT_KIM));

    // A finished wait stays finished, for a moderator's word and a reconnect alike
    restrict::settle(&state, g).await;
    row_of(&mut gee, g).await;
    assert_eq!(held(&state, g), FREE);
    drop(gee);
    let _again = arrive(&state, "gee#0002", FAR).await;
    assert_eq!(held(&state, named(&state, "gee#0002")), FREE);
}

#[tokio::test]
async fn the_guest_clocks_stop_at_their_cap() {
    let state = waiting_without_accounts(60);
    let now = now_secs();
    let fill = |state: &ServerState, n: usize| {
        for i in 0..n as u32 {
            state.guest_clocks.insert(
                IpAddr::V4(Ipv4Addr::from(0x0B00_0000 + i)),
                clock(now - 2 * 3600, now),
            );
        }
    };
    // Full: all past their wait and seen today, but for one inside it
    const INSIDE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    fill(&state, CLOCKS_MAX - 1);
    state.guest_clocks.insert(INSIDE, clock(now - 60, now - 60));
    assert_eq!(state.guest_clocks.len(), CLOCKS_MAX);

    // A newcomer finds no room, and waits from now all the same
    let gee = arrive(&state, "gee", FAR).await;
    let g = named(&state, "gee");
    assert_eq!(state.guest_clocks.len(), CLOCKS_MAX);
    assert!(!state.guest_clocks.contains_key(&FAR));
    assert_eq!(held(&state, g), (true, true, true));
    let until = state.sessions.get(&g).unwrap().silence.direct_until;
    assert!(until >= now + 3600, "{until}");
    // A moderator's word does not end it
    restrict::settle(&state, g).await;
    assert_eq!(held(&state, g), (true, true, true));
    // Someone with a clock already still counts it
    let _ida = arrive(&state, "ida", INSIDE).await;
    assert_eq!(state.guest_clocks.len(), CLOCKS_MAX);
    assert!(state.guest_clocks.get(&INSIDE).unwrap().last >= now);
    // It runs out like any other wait
    restrict::tick(&state, until + 1).await;
    assert_eq!(state.sessions.get(&g).unwrap().silence, Silence::default());

    // Only what is still inside the wait outlasts a prune of a full list, and there
    // is room again
    restrict::prune_clocks(&state, now);
    assert_eq!(state.guest_clocks.len(), 1);
    assert!(state.guest_clocks.contains_key(&INSIDE));
    let _hal = arrive(&state, "hal", FARTHER).await;
    assert!(state.guest_clocks.contains_key(&FARTHER));
    drop(gee);

    // The control: below the cap, the same clocks all stay
    let roomy = waiting_without_accounts(60);
    fill(&roomy, CLOCKS_MAX - 1);
    restrict::prune_clocks(&roomy, now);
    assert_eq!(roomy.guest_clocks.len(), CLOCKS_MAX - 1);
}

// ── Who hears why, and an admin at a guest's address ──

#[tokio::test]
async fn a_token_admin_hears_why_of_what_was_running_when_they_logged_in() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut bob = arrive(&state, "bob", FAR).await;
    let b = named(&state, "bob");
    ann.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;

    let mut ops = connect(&state, "ops", FARTHER).await;
    assert_eq!(row_of(&mut ops, b).await.reason, "", "the control");
    drained(&mut ops).await;
    ops.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    assert_eq!(row_of(&mut ops, b).await.reason, "too loud");
}

#[tokio::test]
async fn whoever_comes_to_hold_restrict_hears_why_of_what_is_running() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "limiters", None, &["voipc:restrict"]).await;
    group(&state, "callers", None, &["voipc:mention_all"]).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    let (mut kim, ki) = signed_up(&state, "kim").await;
    totp_on(&mut kim).await;
    boss.send(&ask(b, true, true, 600)).await;
    row_of(&mut bob, b).await;
    assert_eq!(row_of(&mut kim, b).await.reason, "");

    // A privilege that reads no reasons brings none
    give(&state, ki.id, "callers", true).await;
    assert!(!told_of(&drained(&mut kim).await, b));
    give(&state, ki.id, "limiters", true).await;
    assert_eq!(row_of(&mut kim, b).await.reason, "too loud");
    // Once, on the change
    drained(&mut kim).await;
    give(&state, ki.id, "callers", false).await;
    assert!(!told_of(&drained(&mut kim).await, b));
}

#[tokio::test]
async fn a_token_admin_is_not_held_by_a_row_on_their_address() {
    let state = admin_state();
    let mut tess = token_admin(&state, "tess", FAR).await;
    let mut gee = arrive(&state, "gee", FAR).await;
    let mut kim = arrive(&state, "kim", FARTHER).await;
    let (t, g, k) = (
        named(&state, "tess"),
        named(&state, "gee"),
        named(&state, "kim"),
    );
    grant(&state, k, &["voipc:restrict"]);
    drained(&mut tess).await;
    kim.send(&ask(g, true, true, 600)).await;
    row_of(&mut gee, g).await;
    assert_eq!(
        held(&state, g),
        (true, true, false),
        "the guest beside them"
    );
    assert_eq!(held(&state, t), FREE);
    assert!(!told_of(&drained(&mut tess).await, t));

    // Someone a row held as a guest, logging in: the wait is off, and it still goes
    let mut ops = arrive(&state, "ops", FAR).await;
    let o = named(&state, "guest");
    assert_eq!(held(&state, o), (true, true, false));
    ops.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let row = row_of(&mut ops, o).await;
    assert!(!row.voice && !row.text, "{row:?}");
    assert_eq!(held(&state, o), FREE);
    assert_eq!(held(&state, g), (true, true, false));
}

// ── A name is public text ──

#[tokio::test]
async fn a_guest_off_posts_does_not_choose_a_new_name() {
    let state = admin_state();
    let mut ann = token_admin(&state, "ann", LO).await;
    let mut gee = arrive(&state, "gee#0001", FAR).await;
    let g = named(&state, "gee#0001");
    let rename = |state: &ServerState, name: &str| state.username_to_session.contains_key(name);
    ann.send(&ask(g, false, true, 600)).await;
    row_of(&mut gee, g).await;

    let _spam = arrive(&state, "visit evil dot com#1234", FAR).await;
    assert!(rename(&state, "guest#1234"));
    assert!(!rename(&state, "visit evil dot com#1234"));
    // The name part only: everyone at that address is still told apart
    let _spam2 = arrive(&state, "more of it#5678", FAR).await;
    assert!(rename(&state, "guest#5678"));

    // The controls: at another address, or held on voice alone, or lifted
    let _far = arrive(&state, "own name#0002", FARTHER).await;
    assert!(rename(&state, "own name#0002"));
    ann.send(&ask(g, true, false, 600)).await;
    row_of(&mut gee, g).await;
    let _voice = arrive(&state, "mute only#0003", FAR).await;
    assert!(rename(&state, "mute only#0003"));
    ann.send(&ask(g, false, true, 600)).await;
    row_of(&mut gee, g).await;
    ann.send(&lift(g)).await;
    row_of(&mut gee, g).await;
    let _lifted = arrive(&state, "lifted#0004", FAR).await;
    assert!(rename(&state, "lifted#0004"));

    // A row that ran out, though not yet swept
    state.restrictions.insert(
        Key::Addr(crate::bans::addr_key(&state, FAR)),
        Held {
            voice: false,
            text: true,
            by: "ann".into(),
            reason: String::new(),
            expires_at: Some(now_secs() - 1),
        },
    );
    let _ran_out = arrive(&state, "ran out#0005", FAR).await;
    assert!(rename(&state, "ran out#0005"));

    // Nor the wait, which would rename any guest who reloads
    let waiting = waiting_without_accounts(60);
    let _first = arrive(&waiting, "first#0006", FAR).await;
    assert_eq!(
        held(&waiting, named(&waiting, "first#0006")),
        (true, true, true)
    );
    let _reload = arrive(&waiting, "second#0007", FAR).await;
    assert!(rename(&waiting, "second#0007"));
}

#[tokio::test]
async fn an_account_keeps_its_name_at_an_address_off_posts() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let mut gee = arrive(&state, "gee#0001", LO).await;
    let g = named(&state, "gee#0001");
    ann.send(&ask(g, false, true, 600)).await;
    row_of(&mut gee, g).await;
    let (_kim, ki) = signed_up(&state, "kim").await;
    assert_eq!(
        state.sessions.get(&id_of(&state, ki.id)).unwrap().username,
        "kim"
    );
}

#[tokio::test]
async fn a_moderators_row_ending_during_the_wait_leaves_the_wait() {
    let (state, _db) = waiting(60).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = signed_up(&state, "bob").await;
    let b = id_of(&state, bi.id);
    assert_eq!(row_of(&mut ann, b).await.by, "");
    ann.send(&ask(b, false, true, 60)).await;
    assert_eq!(row_of(&mut ann, b).await.by, "ann");
    // Its end is earlier than the wait's, so nothing of it has lapsed but the row
    restrict::tick(&state, now_secs() + 61).await;
    let row = row_of(&mut ann, b).await;
    assert_eq!((row.by.as_str(), row.reason.as_str()), ("", ""));
    assert!(row.voice && row.text && row.direct, "{row:?}");
    assert_eq!(kept_rows(&state).await, 0);
}

#[tokio::test]
async fn the_wait_runs_out_like_any_other_row() {
    let state = waiting_without_accounts(60);
    let mut watcher = token_admin(&state, "ann", LO).await;
    let gee = arrive(&state, "gee", FAR).await;
    let g = named(&state, "gee");
    let row = row_of(&mut watcher, g).await;
    assert!(row.voice && row.text && row.direct, "{row:?}");
    restrict::tick(&state, now_secs() + 3601).await;
    let row = row_of(&mut watcher, g).await;
    assert!(!row.voice && !row.text && !row.direct, "{row:?}");
    drop(gee);
}

#[tokio::test]
async fn wait_0_sends_nothing_and_keeps_no_guest_clock() {
    let state = admin_state();
    let mut gee = connect(&state, "gee", FAR).await;
    let g = named(&state, "gee");
    assert_eq!(held(&state, g), FREE);
    assert!(state.guest_clocks.is_empty());
    let seen = drained(&mut gee).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::Restrictions { .. })),
        "{seen:?}"
    );
    restrict::tick(&state, now_secs() + 86_400).await;
    assert!(state.guest_clocks.is_empty());
    assert!(drained(&mut gee).await.is_empty());
    // Nor with a moderator's row running
    state.restrictions.insert(
        Key::Addr(crate::bans::addr_key(&state, FAR)),
        Held {
            voice: true,
            text: false,
            by: "ann".into(),
            reason: String::new(),
            expires_at: None,
        },
    );
    let _hal = arrive(&state, "hal", FAR).await;
    assert_eq!(held(&state, named(&state, "hal")), (true, false, false));
    assert!(state.guest_clocks.is_empty());

    // The same session with the wait on: the control
    let on = waiting_without_accounts(60);
    let mut gee = connect(&on, "gee", FAR).await;
    assert_eq!(on.guest_clocks.len(), 1);
    assert!(told_of(&drained(&mut gee).await, named(&on, "gee")));
}

/// From the taking of a name to the session's place in the list nothing waits: a connection that
/// ended there left its name and its account held, with nobody behind them.
#[tokio::test]
async fn an_account_is_never_held_by_a_session_that_is_not_there() {
    let (state, _db) = waiting(60).await;
    let (bob, bi) = signed_up(&state, "bob").await;
    drop(bob);
    everyone_gone(&state).await;
    let watch = tokio::spawn({
        let state = state.clone();
        async move {
            loop {
                let holder = state.account_sessions.get(&bi.id).map(|sid| *sid);
                if let Some(sid) = holder {
                    return state.sessions.contains_key(&sid);
                }
                tokio::task::yield_now().await;
            }
        }
    });
    let _bob = login(&state, "bob", &IDENTITY, false).await;
    let there = tokio::time::timeout(Duration::from_secs(10), watch).await;
    assert!(there.expect("bob signs in").unwrap());
}
