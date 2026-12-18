//! Files (protocol v13): puts and fetches through the relay.

use super::*;

// ── Files (protocol v13) ─────────────────────────────────────────────

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// One whole-blob `PUT` through the HTTP handler both carriers share.
async fn put_blob(state: &Arc<ServerState>, hash: &[u8; 32], ticket: &str, bytes: &[u8]) -> u16 {
    let target = format!("{}?offset=0", path_of(hash));
    let auth = format!("Bearer {ticket}");
    let body = Bytes::copy_from_slice(bytes);
    crate::files::http(state, HERE, "PUT", &target, Some(&auth), None, body)
        .await
        .status
}

async fn get_blob(state: &Arc<ServerState>, hash: &[u8; 32], ticket: &str) -> (u16, Bytes) {
    let auth = format!("Bearer {ticket}");
    let reply = crate::files::http(
        state,
        HERE,
        "GET",
        &path_of(hash),
        Some(&auth),
        None,
        Bytes::new(),
    )
    .await;
    (reply.status, reply.body)
}

async fn upload_ready(client: &mut Client) -> String {
    match client
        .expect("FileUploadReady", |m| {
            matches!(m, ServerMessage::FileUploadReady { .. })
        })
        .await
    {
        ServerMessage::FileUploadReady { ticket, .. } => ticket,
        _ => unreachable!(),
    }
}

async fn ready(client: &mut Client) -> (String, u64) {
    match client
        .expect("FileReady", |m| {
            matches!(m, ServerMessage::FileReady { .. })
        })
        .await
    {
        ServerMessage::FileReady { ticket, size, .. } => (ticket, size),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_relay_with_files_says_so_and_one_without_refuses_them() {
    let (state, _dir) = state_with_files(|c| c.max_size_mb = 3);
    let mut alice = open(&state, "alice", HERE).await;
    let ServerMessage::Authenticated { files, .. } = alice
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(files.map(|f| f.max_bytes), Some(3 * 1024 * 1024));

    let state = admin_state();
    let mut bob = open(&state, "bob", HERE).await;
    let ServerMessage::Authenticated { files, .. } = bob
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(files.is_none());
    let (_, hash) = blob(10, 1);
    bob.send(&ClientMessage::FileFetch {
        conv: FileConv::Channel(1),
        hash,
    })
    .await;
    assert!(refused(&mut bob).await.contains("keeps no files"));
}

#[tokio::test]
async fn a_file_posted_in_a_channel_reaches_its_members_only() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 2);

    // Carol is not in it: she may neither post nor fetch there
    carol
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    refused(&mut carol).await;
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    alice
        .expect("FileStored", |m| {
            matches!(m, ServerMessage::FileStored { .. })
        })
        .await;

    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    let (ticket, size) = ready(&mut bob).await;
    assert_eq!(size, 3000);
    assert_eq!(
        get_blob(&state, &hash, &ticket).await,
        (206, Bytes::from(bytes))
    );
    carol.send(&ClientMessage::FileFetch { conv, hash }).await;
    refused(&mut carol).await;
    assert_eq!(get_blob(&state, &hash, "not-a-ticket").await.0, 401);
}

/// Protocol 14: a member who is not an admin cannot add one; an admin adds
/// one and uploads its file, every member gets the new list, and fetches
/// the file with the bearer its `Authenticated` carried.
#[tokio::test]
async fn an_admin_adds_an_emote_and_every_member_gets_it() {
    use sha2::{Digest, Sha256};
    use voipc_protocol::conv::hex;
    let dir = std::env::temp_dir().join(format!(
        "voipc-emotes-tcp-{}",
        hex(&rand::random::<[u8; 8]>())
    ));
    let mut s = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    let cfg = crate::config::EmotesConfig {
        dir: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    s.emotes = Some(Arc::new(crate::emotes::EmoteStore::open(&cfg).unwrap()));
    let state = Arc::new(s);
    let mut admin = connect(&state, "admin", HERE).await;
    let mut bob = open(&state, "bob", HERE).await;
    let ServerMessage::Authenticated {
        emotes: Some(access),
        ..
    } = bob
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        panic!("no emote access in Authenticated")
    };
    bob.expect(
        "the list on join",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if emotes.is_empty()),
    )
    .await;
    let png = b"\x89PNG\r\n\x1a\nthe relay never decodes this".to_vec();
    let emote = Emote {
        name: "pog".into(),
        hash: Sha256::digest(&png).into(),
        sticker: false,
        pack: String::new(),
        len: png.len() as u32,
        w: 64,
        h: 32,
    };
    let path = format!("/e/v1/{}", hex(&emote.hash));

    bob.send(&ClientMessage::EmoteAdd {
        emote: emote.clone(),
    })
    .await;
    bob.expect("EmoteError", |m| {
        matches!(m, ServerMessage::EmoteError { .. })
    })
    .await;

    admin
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    admin
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
        })
        .await;
    admin
        .send(&ClientMessage::EmoteAdd {
            emote: emote.clone(),
        })
        .await;
    let ServerMessage::EmoteTicket { ticket, .. } = admin
        .expect("EmoteTicket", |m| {
            matches!(m, ServerMessage::EmoteTicket { .. })
        })
        .await
    else {
        unreachable!()
    };
    let auth = format!("Bearer {ticket}");
    let put = crate::files::http(
        &state,
        HERE,
        "PUT",
        &path,
        Some(&auth),
        None,
        Bytes::from(png.clone()),
    )
    .await;
    assert_eq!(put.status, 201);
    let want = vec![emote.clone()];
    bob.expect(
        "the new list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;
    let auth = format!("Bearer {}", access.token.0);
    let got = crate::files::http(&state, HERE, "GET", &path, Some(&auth), None, Bytes::new()).await;
    assert_eq!((got.status, &got.body[..]), (200, &png[..]));

    // A rename: the same file under a new name, no upload
    let renamed = Emote {
        name: "poggers".into(),
        ..emote.clone()
    };
    admin
        .send(&ClientMessage::EmoteRename {
            from: "pog".into(),
            to: "poggers".into(),
        })
        .await;
    let want = vec![renamed.clone()];
    bob.expect(
        "the renamed list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;

    // v15: many at once, one list each
    admin
        .send(&ClientMessage::EmoteMove {
            names: vec!["poggers".into()],
            pack: Some("Cats".into()),
            sticker: Some(true),
        })
        .await;
    let want = vec![Emote {
        pack: "Cats".into(),
        sticker: true,
        ..renamed
    }];
    bob.expect(
        "the moved list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;
    admin
        .send(&ClientMessage::EmoteRemove {
            names: vec!["poggers".into(), "nope".into()],
        })
        .await;
    admin
        .expect(
            "the unknown name, said",
            |m| matches!(m, ServerMessage::EmoteError { reason, .. } if reason.contains(":nope:")),
        )
        .await;
    bob.expect(
        "the emptied list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if emotes.is_empty()),
    )
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_file_in_a_direct_conversation_is_for_its_two_parties() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let id = |name: &str| *state.username_to_session.get(name).unwrap();
    let (alice_id, bob_id) = (id("alice"), id("bob"));
    let (bytes, hash) = blob(3000, 3);

    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Direct(bob_id),
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);

    // Bob names the same conversation from his end
    bob.send(&ClientMessage::FileFetch {
        conv: FileConv::Direct(alice_id),
        hash,
    })
    .await;
    ready(&mut bob).await;
    // Carol's conversation with Alice is another one: the file is sought
    // there, and Alice's app answers only for a message there that names it
    carol
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Direct(alice_id),
            hash,
        })
        .await;
    carol
        .expect("FileSeeking", |m| {
            matches!(m, ServerMessage::FileSeeking { .. })
        })
        .await;
    let carol_id = id("carol");
    alice
            .expect("FileWanted in carol's conversation", |m| {
                matches!(m, ServerMessage::FileWanted { conv: FileConv::Direct(who), .. } if *who == carol_id)
            })
            .await;
    // Nobody has a conversation with themselves
    alice
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Direct(alice_id),
            hash,
        })
        .await;
    refused(&mut alice).await;
}

/// The blob has gone: the channel's other members are asked, without a
/// word about who asked; the one who has it uploads it again, and the
/// asker is served.
#[tokio::test]
async fn a_member_who_has_the_file_brings_it_back() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 4);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    put_blob(&state, &hash, &ticket, &bytes).await;
    alice
        .expect("FileStored", |m| {
            matches!(m, ServerMessage::FileStored { .. })
        })
        .await;
    // Long enough later for the blob to have gone
    let store = state.files.clone().unwrap();
    crate::files::deliver(
        &state,
        store.sweep(Instant::now() + Duration::from_secs(25 * 3600)),
    )
    .await;

    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    bob.expect("FileSeeking", |m| {
        matches!(m, ServerMessage::FileSeeking { .. })
    })
    .await;
    let wanted = alice
        .expect("FileWanted", |m| {
            matches!(m, ServerMessage::FileWanted { .. })
        })
        .await;
    assert!(matches!(
        wanted,
        ServerMessage::FileWanted { conv: FileConv::Channel(c), hash: h } if c == channel && h == hash
    ));
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    let (ticket, _) = ready(&mut bob).await;
    assert_eq!(get_blob(&state, &hash, &ticket).await.1, Bytes::from(bytes));
}

/// An uploader who leaves hands the upload to the next member with it.
#[tokio::test]
async fn an_upload_left_behind_passes_to_the_next_member() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 5);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    upload_ready(&mut alice).await;
    bob.send(&ClientMessage::FileUpload {
        conv,
        size: 3000,
        hash,
    })
    .await;
    // A session's messages are handled in order: past the Pong, Bob is
    // queued behind Alice. Then Alice goes.
    bob.send(&ClientMessage::Ping { timestamp: 7 }).await;
    bob.expect("Pong", |m| {
        matches!(m, ServerMessage::Pong { timestamp: 7 })
    })
    .await;
    drop(alice);
    let ticket = upload_ready(&mut bob).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    bob.expect("FileStored", |m| {
        matches!(m, ServerMessage::FileStored { .. })
    })
    .await;
}

#[tokio::test]
async fn a_cancel_spends_the_ticket() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 6);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    alice.send(&ClientMessage::FileCancel { hash }).await;
    tokio::time::timeout(HANG, async {
        while put_blob(&state, &hash, &ticket, &bytes).await != 401 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the ticket is spent");
}

/// A kept conversation is between two accounts that exist: a made-up
/// one is refused, and so is a guest naming one.
#[tokio::test]
async fn a_file_for_an_away_account_needs_a_real_account() {
    let dir = crate::files::test_support::TempDir::new();
    let files = crate::files::test_support::config_in(&dir);
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        s.files = Some(Arc::new(crate::files::FileStore::open(&files).unwrap()));
    })
    .await;
    let (mut alice, _) = register(&state, "alice").await;
    let (away, bob) = register(&state, "bob").await;
    drop(away);
    let (_, hash) = blob(3000, 8);
    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Account([0x42; 16]),
            size: 3000,
            hash,
        })
        .await;
    refused(&mut alice).await;
    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Account(bob.id),
            size: 3000,
            hash,
        })
        .await;
    upload_ready(&mut alice).await;

    let mut guest = connect(&state, "dave#1234", HERE).await;
    guest
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Account(bob.id),
            hash,
        })
        .await;
    refused(&mut guest).await;
}

/// Asking for a blob that has gone reaches the channel's other members,
/// and nobody outside it.
#[tokio::test]
async fn only_members_are_asked_for_a_file() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 9);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    put_blob(&state, &hash, &ticket, &bytes).await;
    let store = state.files.clone().unwrap();
    crate::files::deliver(
        &state,
        store.sweep(Instant::now() + Duration::from_secs(25 * 3600)),
    )
    .await;
    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    bob.expect("FileSeeking", |m| {
        matches!(m, ServerMessage::FileSeeking { .. })
    })
    .await;
    alice
        .expect("FileWanted", |m| {
            matches!(m, ServerMessage::FileWanted { .. })
        })
        .await;
    // Carol's connection is in order: past her Pong, any FileWanted for
    // her would have arrived
    carol.send(&ClientMessage::Ping { timestamp: 9 }).await;
    loop {
        match carol.next().await {
            Some(ServerMessage::Pong { timestamp: 9 }) => break,
            Some(ServerMessage::FileWanted { .. }) => panic!("a non-member was asked"),
            Some(_) => {}
            None => panic!("carol's connection closed"),
        }
    }
}
