//! Server administration (`session/admin.rs`): the admin sign-in, bans and the ban pages.

use super::*;

/// H1-09: wrong admin tokens are counted per address, not per session, so
/// reconnecting does not buy more guesses; once spent, even the right
/// token is refused for a while.
#[tokio::test]
async fn wrong_admin_tokens_are_counted_per_address() {
    let state = admin_state();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    for round in 0..4 {
        let mut c = connect(&state, &format!("g{round}"), ip).await;
        for _ in 0..3 {
            c.send(&ClientMessage::AdminLogin {
                token: "wrong-wrong-wrong".into(),
            })
            .await;
            c.expect("AdminError", |m| {
                matches!(m, ServerMessage::AdminError { .. })
            })
            .await;
        }
    }
    let mut c = connect(&state, "last", ip).await;
    c.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::AdminError { reason } = c
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("too many wrong"), "{reason}");
    // Somebody else's address has its own budget
    let mut other = connect(&state, "other", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 10))).await;
    other
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    other
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
        })
        .await;
}

#[tokio::test]
async fn admin_login_ban_and_unban() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let far = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", far).await; // user 2

    // Not an admin: refused
    bob.send(&ClientMessage::AdminKick {
        user_id: 1,
        reason: String::new(),
    })
    .await;
    bob.expect("AdminError", |m| {
        matches!(m, ServerMessage::AdminError { .. })
    })
    .await;

    // Wrong token, then the right one; everyone learns about the login
    alice
        .send(&ClientMessage::AdminLogin {
            token: "nope".into(),
        })
        .await;
    alice
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    alice
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    let is_login = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminStatus {
                user_id: 1,
                is_admin: true
            }
        )
    };
    alice.expect("AdminStatus", is_login).await;
    bob.expect("AdminStatus broadcast", is_login).await;
    assert!(state.is_admin(1));

    // Ban bob: he gets the reason, his stream closes, his IP is blocked,
    // alice gets the updated ban list
    alice
        .send(&ClientMessage::AdminBan {
            user_id: 2,
            reason: "spam".into(),
            duration_secs: 60,
            account: true,
        })
        .await;
    let gone = bob
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
    assert!(matches!(gone, ServerMessage::Disconnected { reason } if reason.contains("spam")));
    bob.assert_closed().await;
    assert!(crate::bans::refused_at_accept(&state, far));
    assert!(!crate::bans::refused_at_accept(&state, lo));
    assert_eq!(state.sessions.len(), 1);
    let bans = alice
        .expect("AdminBansPaged", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await;
    let ServerMessage::AdminBansPaged { bans, .. } = bans else {
        unreachable!()
    };
    assert_eq!(bans.len(), 1, "a guest has no account to ban");
    assert!(
        !bans[0].account
            && bans[0].label == "bob"
            && bans[0].reason == "spam"
            && bans[0].by == "admin token",
        "{bans:?}"
    );
    assert!(
        format!("{bans:?}").find("10.0.0.5").is_none(),
        "the list names no address"
    );

    // Unban
    alice
        .send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    let bans = alice
        .expect("AdminBansPaged", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await;
    assert!(matches!(&bans, ServerMessage::AdminBansPaged { bans, .. } if bans.is_empty()));
    assert!(!crate::bans::refused_at_accept(&state, far));
}

/// Without accounts nobody holds a role that gets past an address ban: one on the admin's own
/// address, or their own IPv6 /64, would drop the admin too, at every connection after it.
#[tokio::test]
async fn a_ban_that_would_lock_the_admin_out_is_refused() {
    for (admin, target) in [
        ("10.0.0.7", "10.0.0.7"),
        ("2001:db8:1:2::1", "2001:db8:1:2:aaaa::9"),
        // One IPv4 address, once as the dual-stack listener shows it
        ("10.0.0.7", "::ffff:10.0.0.7"),
    ] {
        let state = admin_state();
        let mut alice = connect(&state, "alice", admin.parse().unwrap()).await; // user 1
        let bob = connect(&state, "bob", target.parse().unwrap()).await; // user 2
        alice
            .send(&ClientMessage::AdminLogin {
                token: "test-admin-token".into(),
            })
            .await;
        alice
            .expect("AdminStatus", |m| {
                matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
            })
            .await;
        alice
            .send(&ClientMessage::AdminBan {
                user_id: 2,
                reason: "a try".into(),
                duration_secs: 60,
                account: false,
            })
            .await;
        let answer = alice
            .expect("refused", |m| {
                matches!(
                    m,
                    ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
                )
            })
            .await;
        let ServerMessage::AdminError { reason } = answer else {
            panic!("{admin} banned {target}")
        };
        assert!(
            reason.contains("same address as you") && reason.contains("Kick"),
            "{reason}"
        );
        assert!(state.bans.is_empty(), "{target}");
        assert_eq!(state.sessions.len(), 2, "both stay");
        drop(bob);
    }
}

/// Everyone holding the ban list asks with this, and any answer is a frame that arrived.
async fn bans_page(c: &mut Client, search: &str, offset: u32) -> (String, u32, u32, Vec<BanInfo>) {
    c.send(&ClientMessage::AdminBansPage {
        search: search.into(),
        offset,
    })
    .await;
    let answer = c
        .expect("a page", |m| {
            matches!(
                m,
                ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
            )
        })
        .await;
    let ServerMessage::AdminBansPaged {
        search,
        offset,
        total,
        bans,
    } = answer
    else {
        panic!("refused: {answer:?}")
    };
    (search, offset, total, bans)
}

/// What the old way could not do: past a frame's worth, its answer never came.
#[tokio::test]
async fn a_large_ban_list_arrives_in_pages() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut token = connect(&state, "token", lo).await;
    token
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    token
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { .. })
        })
        .await;
    assert!(state.is_admin(1), "a token admin, with no account");
    for n in 0..5000 {
        banned(&state, n, &format!("person-{n}"), "spam", None);
    }
    assert!(
        encode_server_msg(&ServerMessage::AdminBans {
            bans: crate::bans::list(&state)
        })
        .is_err(),
        "the old way is broken at this size"
    );

    let mut ids = Vec::new();
    let mut pages = 0;
    while ids.len() < 5000 {
        // A release build asks faster than the relay's limit on any one connection, which
        // drops what is over it without a word. A person presses a button.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (search, offset, total, rows) = bans_page(&mut token, "", ids.len() as u32).await;
        assert_eq!(
            (search.as_str(), offset, total),
            ("", ids.len() as u32, 5000)
        );
        assert!(!rows.is_empty() && rows.len() <= 100, "{}", rows.len());
        ids.extend(rows.iter().map(|b| b.id));
        pages += 1;
    }
    assert_eq!(pages, 50);
    assert!(
        ids.windows(2).all(|w| w[0] > w[1]),
        "bans of one second keep an order, or a page could lose one"
    );
    let (.., total, rows) = bans_page(&mut token, "", 5000).await;
    assert_eq!((total, rows.len()), (5000, 0), "past the end");

    // A far one, in any case
    let (search, _, total, rows) = bans_page(&mut token, "PERSON-4000", 0).await;
    assert_eq!((search.as_str(), total, rows.len()), ("PERSON-4000", 1, 1));
    assert_eq!(rows[0].label, "person-4000");
    let (.., total, rows) = bans_page(&mut token, "nobody", 0).await;
    assert_eq!((total, rows.len()), (0, 0));

    // Listing, and a change, answer with the first page rather than all of it
    token.send(&ClientMessage::AdminListBans).await;
    let first = |m: &ServerMessage| matches!(m, ServerMessage::AdminBansPaged { .. });
    let ServerMessage::AdminBansPaged {
        offset,
        total,
        bans,
        ..
    } = token.expect("the list", first).await
    else {
        unreachable!()
    };
    assert_eq!((offset, total, bans.len()), (0, 5000, 100));
    token
        .send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    let ServerMessage::AdminBansPaged {
        offset,
        total,
        bans: after,
        ..
    } = token.expect("the list", first).await
    else {
        unreachable!()
    };
    assert_eq!((offset, total, after.len()), (0, 4999, 100));
    assert!(after.iter().all(|b| b.id != bans[0].id));
}

/// Long reasons end a page early, in bytes, and lose nothing.
#[tokio::test]
async fn a_page_of_long_reasons_still_fits_a_frame() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    let reason = "x".repeat(4 * 1024);
    for n in 0..30 {
        banned(&state, n, &format!("person-{n}"), &reason, None);
    }
    assert!(
        encode_server_msg(&ServerMessage::AdminBans {
            bans: crate::bans::list(&state)
        })
        .is_err(),
        "thirty of these are over a frame"
    );
    let mut ids = Vec::new();
    let mut pages = 0;
    while ids.len() < 30 {
        let (.., rows) = bans_page(&mut lister, "", ids.len() as u32).await;
        assert!(!rows.is_empty(), "stuck at {}", ids.len());
        assert!(rows.len() <= 11, "44 KiB of 4 KiB rows: {}", rows.len());
        ids.extend(rows.iter().map(|b| b.id));
        pages += 1;
    }
    assert!(pages >= 3, "{pages}");
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 30, "each came, once");

    // One row is sent whatever its size
    state.bans.clear();
    banned(&state, 0, "one", &"x".repeat(50 * 1024), None);
    let (.., total, rows) = bans_page(&mut lister, "", 0).await;
    assert_eq!((total, rows.len()), (1, 1));
}

/// The search goes by the name the row shows: a pseudonym stays one to whoever may not see
/// behind it, who could otherwise find out by searching a name.
#[tokio::test]
async fn a_ban_search_goes_by_the_name_its_reader_sees() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    let mut token = connect(&state, "token", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    token
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    token
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { user_id: 2, .. })
        })
        .await;
    banned(&state, 1, "realname", "spam", Some("Guest-1234"));

    let (.., rows) = bans_page(&mut lister, "guest-1234", 0).await;
    assert_eq!(rows.len(), 1, "their own name for them");
    assert_eq!(rows[0].label, "Guest-1234");
    let (.., total, rows) = bans_page(&mut lister, "realname", 0).await;
    assert_eq!((total, rows.len()), (0, 0), "not the one behind it");

    let (.., rows) = bans_page(&mut token, "realname", 0).await;
    assert_eq!(rows.len(), 1, "an admin sees behind it");
    let (.., total, _) = bans_page(&mut token, "guest-1234", 0).await;
    assert_eq!(total, 0, "and the row they see says that name");
}

#[tokio::test]
async fn the_ban_pages_take_the_ban_lists_privilege() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut kicker = connect(&state, "kicker", lo).await;
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:kick"]);
    grant(&state, 2, &["voipc:bans"]);
    banned(&state, 1, "someone", "spam", None);

    kicker
        .send(&ClientMessage::AdminBansPage {
            search: String::new(),
            offset: 0,
        })
        .await;
    let answer = kicker
        .expect("refused", |m| {
            matches!(
                m,
                ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
            )
        })
        .await;
    assert!(
        matches!(answer, ServerMessage::AdminError { .. }),
        "{answer:?}"
    );
    let (.., rows) = bans_page(&mut lister, "", 0).await;
    assert_eq!(rows.len(), 1);
}

/// It comes back in the answer, so what a modified app sends cannot push that past a frame.
#[tokio::test]
async fn a_search_no_name_could_match_still_gets_an_answer() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    let reason = "x".repeat(4 * 1024);
    for n in 0..30 {
        banned(&state, n, &"ä".repeat(100), &reason, None);
    }
    let (search, .., rows) = bans_page(&mut lister, &"ä".repeat(16 * 1024), 0).await;
    assert_eq!(search.chars().count(), 128, "clipped");
    assert!(rows.is_empty(), "matching what it says it matched");
    let (search, .., rows) = bans_page(&mut lister, &"Ä".repeat(16 * 1024), 0).await;
    assert_eq!(search.chars().count(), 128);
    assert!(rows.is_empty());
    let (.., rows) = bans_page(&mut lister, &"Ä".repeat(50), 0).await;
    assert!(!rows.is_empty(), "case does not count");
}

#[tokio::test]
async fn three_failed_admin_logins_disconnect() {
    let state = admin_state();
    let mut dave = connect(&state, "dave", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    for _ in 0..3 {
        dave.send(&ClientMessage::AdminLogin {
            token: "wrong".into(),
        })
        .await;
        dave.expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    }
    dave.expect("Disconnected", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    dave.assert_closed().await;
    assert!(state.sessions.is_empty());
}

#[tokio::test]
async fn bans_expire() {
    let state = admin_state();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    crate::bans::add(
        &state,
        crate::bans::Target::Addr(ip),
        "x",
        "r",
        "admin token",
        Some(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    assert!(crate::bans::refused_at_accept(&state, ip));
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert!(!crate::bans::refused_at_accept(&state, ip));
    assert!(crate::bans::list(&state).is_empty());
    crate::bans::add(
        &state,
        crate::bans::Target::Addr(ip),
        "x",
        "r",
        "admin token",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        crate::bans::list(&state)[0].expires_in_secs,
        None,
        "permanent"
    );
}

/// A relay without accounts keeps its bans in bans.json, with the plain
/// addresses, and reads them again after a restart. An IPv6 ban covers
/// the /64.
#[tokio::test]
async fn bans_outlive_a_restart_without_accounts() {
    let path = std::env::temp_dir().join(format!(
        "voipc-bans-{}.json",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let mut first = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    first.bans_file = Some(path.clone());
    let v6: IpAddr = "2001:db8:1:2::77".parse().unwrap();
    crate::bans::add(
        &first,
        crate::bans::Target::Addr(v6),
        "eve#0001",
        "spam",
        "admin token",
        None,
    )
    .await
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let mut second = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    second.bans_file = Some(path.clone());
    crate::bans::load(&second).await.unwrap();
    assert!(
        crate::bans::refused_at_accept(&second, "2001:db8:1:2:ffff::1".parse().unwrap()),
        "the same /64"
    );
    assert!(
        !crate::bans::refused_at_accept(&second, "2001:db8:1:3::77".parse().unwrap()),
        "another /64"
    );
    let id = crate::bans::list(&second)[0].id;
    assert!(crate::bans::remove(&second, id).await.unwrap());
    crate::bans::load(&first).await.unwrap();
    assert!(
        !crate::bans::refused_at_accept(&first, v6),
        "lifted in the file, so for the other reader too"
    );
    let _ = std::fs::remove_file(&path);
}
