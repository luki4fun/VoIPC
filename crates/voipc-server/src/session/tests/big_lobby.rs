use super::*;

/// What came before a ping's answer: all a client was sent until then.
async fn until_pong(c: &mut Client) -> Vec<ServerMessage> {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await {
            Some(ServerMessage::Pong { timestamp }) if timestamp == stamp => return seen,
            Some(m) => seen.push(m),
            None => panic!("the connection ended"),
        }
    }
}

fn joins(seen: &[ServerMessage]) -> Vec<String> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::UserJoined { user } if user.channel_id == 0 => {
                Some(user.username.clone())
            }
            _ => None,
        })
        .collect()
}

/// A join in the lobby reaches who shows its list, while it is small; nobody else, and
/// nobody past `live_lobby`.
#[tokio::test]
async fn a_lobby_join_reaches_its_watchers_while_it_is_small() {
    let state = Arc::new(ServerState::new(
        &ServerConfig {
            live_lobby: 3,
            ..ServerConfig::default()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut watcher = connect(&state, "watcher", lo).await;
    let mut other = connect(&state, "other", lo).await;
    watcher.send(&ClientMessage::WatchLobby { on: true }).await;
    until_pong(&mut watcher).await;
    until_pong(&mut other).await;
    let _amy = connect(&state, "amy", lo).await;
    assert_eq!(joins(&until_pong(&mut watcher).await), ["amy"]);
    assert!(joins(&until_pong(&mut other).await).is_empty());
    // Four in the lobby is past three: counts only
    let _ben = connect(&state, "ben", lo).await;
    assert!(joins(&until_pong(&mut watcher).await).is_empty());
    // And no watching once it is off
    watcher.send(&ClientMessage::WatchLobby { on: false }).await;
    until_pong(&mut watcher).await;
    assert!(!state.lobby.watchers.contains(&1));
}

/// Exact matches by id, name and account, one row each; ids not online come back `gone`.
#[tokio::test]
async fn people_are_looked_up_by_id_name_and_account() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _) = register(&state, "ann").await;
    let (_bob, bob_info) = register(&state, "bob").await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let _cat = connect(&state, "cat#0001", lo).await;
    let cat_id = *state.username_to_session.get("cat#0001").unwrap();
    settled(&mut ann).await;
    ann.send(&ClientMessage::LookupUsers {
        ids: vec![cat_id, 999_999],
        names: vec!["BOB".into()],
        accounts: vec![bob_info.id],
    })
    .await;
    let got = ann
        .expect("Users", |m| matches!(m, ServerMessage::Users { .. }))
        .await;
    let ServerMessage::Users { rows, gone } = got else {
        unreachable!()
    };
    let mut named: Vec<_> = rows
        .iter()
        .map(|r| (r.username.as_str(), r.account))
        .collect();
    named.sort_unstable();
    assert_eq!(named, [("bob", Some(bob_info.id)), ("cat#0001", None)]);
    assert_eq!(gone, [999_999]);
}

/// Each second, the channels whose count changed, and only those; the lobby's too.
#[tokio::test]
async fn counts_go_out_for_what_changed() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = connect(&state, "ann", lo).await;
    let mut last = std::collections::HashMap::new();
    crate::lobby::send_counts(&state, &mut last).await;
    let counts = |seen: Vec<ServerMessage>| -> Vec<(ChannelId, u32)> {
        seen.into_iter()
            .filter_map(|m| match m {
                ServerMessage::ChannelCounts { counts } => Some(counts),
                _ => None,
            })
            .flatten()
            .collect()
    };
    assert_eq!(counts(until_pong(&mut ann).await), [(0, 1)]);
    crate::lobby::send_counts(&state, &mut last).await;
    assert!(
        counts(until_pong(&mut ann).await).is_empty(),
        "nothing changed"
    );
    let _bob = connect(&state, "bob", lo).await;
    crate::lobby::send_counts(&state, &mut last).await;
    assert_eq!(counts(until_pong(&mut ann).await), [(0, 2)]);
}

/// A direct message and a poke name their sender's account, as a roster row would:
/// an app may hold no row for them since 25.
#[tokio::test]
async fn a_direct_message_and_a_poke_name_the_senders_account() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ann_info) = register(&state, "ann").await;
    let (mut bob, _) = register(&state, "bob").await;
    settled(&mut ann).await;
    settled(&mut bob).await;
    let bob_id = *state.username_to_session.get("bob").unwrap();
    ann.send(&ClientMessage::SendEncryptedDirectMessage {
        target_user_id: bob_id,
        ciphertext: vec![1, 2, 3],
        message_type: 1,
    })
    .await;
    let dm = bob
        .expect("a direct message", |m| {
            matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
        })
        .await;
    assert!(
        matches!(dm, ServerMessage::EncryptedDirectChatMessage { account: Some(a), .. } if a == ann_info.id),
        "{dm:?}"
    );
    ann.send(&ClientMessage::SendPoke {
        target_user_id: bob_id,
        ciphertext: vec![4],
        message_type: 1,
    })
    .await;
    let poke = bob
        .expect("a poke", |m| {
            matches!(m, ServerMessage::PokeReceived { .. })
        })
        .await;
    assert!(
        matches!(poke, ServerMessage::PokeReceived { account: Some(a), .. } if a == ann_info.id),
        "{poke:?}"
    );
}

/// Kicked out of a voice room, a person stands in the lobby and gets one row, their own, as
/// anyone who joins it does: on a big relay the whole lobby is 700 KB, once for each person a
/// gate change puts out.
#[tokio::test]
async fn a_kicked_person_gets_their_own_lobby_row_and_not_everyones() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    let mut bob = connect(&state, "bob", lo).await;
    let _carol = connect(&state, "carol", lo).await;
    let room = create(&mut alice, "room", false).await;
    bob.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: None,
    })
    .await;
    bob.expect(
        "the room's list",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
    )
    .await;
    alice
        .send(&ClientMessage::KickUser {
            channel_id: room,
            user_id: 2,
        })
        .await;
    let ServerMessage::UserList { users, .. } = bob
        .expect("the lobby's list", |m| {
            matches!(m, ServerMessage::UserList { channel_id: 0, .. })
        })
        .await
    else {
        unreachable!()
    };
    let names: Vec<_> = users.iter().map(|u| u.username.as_str()).collect();
    assert_eq!(names, ["bob"]);
}
