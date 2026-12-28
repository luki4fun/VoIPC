//! A channel's log on the relay: who reads it, what it keeps, its purge.

use super::*;

/// The password again on a signed-in connection of a keyed account (protocol v22): a
/// challenge, the login key's answer, and the second factor where there is one. The next
/// request that wants the password takes it.
async fn step_up(c: &mut Client, state: &Arc<ServerState>, name: &str, totp: Option<String>) {
    let r = step_up_with(c, state, name, &test_key(), totp).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::SteppedUp)),
        "{r:?}"
    );
}

// ── channel logs ──

/// The names in each `Readers` event, and whether it came with history.
fn readers(events: &[voipc_crypto::sync::Event]) -> Vec<(Vec<String>, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            voipc_crypto::sync::Event::Readers {
                accounts, history, ..
            } => Some((accounts.iter().map(|(_, n)| n.clone()).collect(), *history)),
            _ => None,
        })
        .collect()
}

/// The channel-log tests here and the layouts' restarts are the kept path before the group key
/// (0010 chains): they hold to it whatever `group_key`'s default is (plan part 7, K2), and
/// passing on with the key on would no longer test it. `mod kept_group_key` has it on.
#[tokio::test]
async fn the_kept_log_tests_run_with_the_group_key_off() {
    let (state, _db, _) = relay_with_log().await;
    assert!(!state.gk.on, "relay_with_log");
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    assert!(!state.gk.on, "relay_state");
    let state = layouts::restart(&db, Vec::new()).await;
    assert!(!state.gk.on, "layouts::restart");
}

#[tokio::test]
async fn a_channel_log_is_read_by_members_who_were_away() {
    use voipc_crypto::sync::{AccountSync, Event};
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (bob, b, _) = member(&state, &log, "bob", true).await;
    drop(bob);

    // Nobody else is here: alice writes for whoever reads it later, and is
    // told who that is.
    let out = sa.send_channel(&log, say("m1", "for later"), 1_700_000_000_000, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    assert_eq!(readers(&events), vec![(vec!["bob".to_string()], false)]);

    // Bob, on another device and not in the channel: it is there for him.
    let (mut bob2, _, signed) = sign_in_password(&state, "bob").await;
    let (mut sb2, first) = AccountSync::start(&signed, b.id, Default::default(), true);
    sb2.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut bob2, &mut sb2, first).await;
    assert_eq!(
        channel_texts(&events),
        vec![("alice".to_string(), "for later".to_string())]
    );
    // Read once.
    let memory = sb2.memory();
    drop(bob2);
    let (mut bob3, _, signed) = sign_in_password(&state, "bob").await;
    let (mut sb3, first) = AccountSync::start(&signed, b.id, memory, true);
    sb3.set_protocol(PROTOCOL_VERSION);
    assert!(channel_texts(&pump(&mut bob3, &mut sb3, first).await).is_empty());

    // Somebody who never kept the channel reads nothing of it, and cannot
    // start keeping it from outside.
    let (mut carol, _, _) = register_with(&state, "carol").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    carol
        .send(&ask(AccountRequest::LogFetch {
            conv: log.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        carol.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    carol
        .send(&ask(AccountRequest::LogJoin { conv: log.clone() }))
        .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        carol.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(reason.contains("Join the channel"), "{reason}");
}

/// The shell is another process: what it ends in the database reaches a
/// connection that is already open at the next check.
#[tokio::test]
async fn a_session_ended_from_the_shell_ends_the_connection_too() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "sam").await;
    crate::accounts::revalidate(&state).await;
    assert!(
        state.account_sessions.contains_key(&info.id),
        "nothing changed, nothing ends"
    );
    // What `voipc-server admin reset-2fa` does to the account's sessions.
    let relay = state.accounts.clone().unwrap();
    relay
        .store()
        .delete_sessions_of(l4f_accounts::model::AccountId(info.id), None)
        .await
        .unwrap();
    crate::accounts::revalidate(&state).await;
    let msg = c
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
    assert!(matches!(msg, ServerMessage::Disconnected { reason } if reason.contains("signed out")));
}

/// A role given from the shell to an account without codes changes none of
/// its rights yet, so no scope changes; the account is still asked to set
/// codes up at the next check, not at its next sign-in.
#[tokio::test]
async fn a_role_given_from_the_shell_asks_for_codes_at_the_next_check() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "rita").await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, l4f_accounts::model::AccountId(info.id), "moderator")
        .await
        .unwrap();
    crate::accounts::revalidate(&state).await;
    let ServerMessage::Account(AccountReply::Info(now)) = c
        .expect("Info", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Info(_)))
        })
        .await
    else {
        unreachable!()
    };
    assert!(now.needs_2fa && now.scopes.is_empty(), "{now:?}");
    // Told once: the next check finds nothing new.
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::LogKeys {
        accounts: Vec::new(),
    }))
    .await;
    let msg = c.expect("a reply", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            msg,
            ServerMessage::Account(AccountReply::LogKeysFound { .. })
        ),
        "{msg:?}"
    );
}

/// Codes are the account's first second factor: l4f ends its other
/// sessions and gives this one a new token, which the connection keeps.
#[tokio::test]
async fn turning_codes_on_keeps_the_connection_signed_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _) = register(&state, "tess").await;
    totp_on(&mut c).await;
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::LogKeys {
        accounts: Vec::new(),
    }))
    .await;
    let msg = c
        .expect("a reply", |m| {
            matches!(
                m,
                ServerMessage::Account(AccountReply::LogKeysFound { .. })
                    | ServerMessage::Disconnected { .. }
            )
        })
        .await;
    assert!(matches!(msg, ServerMessage::Account(_)), "{msg:?}");
}

/// An account id is as good as the name (any account can look the name
/// up), so it goes where the name goes and no further.
#[tokio::test]
async fn an_account_goes_only_where_the_name_goes() {
    let (state, _db, _log) = relay_with_log().await;
    let (mut out, _) = register(&state, "outsider").await;
    let (mut inside, i) = register(&state, "insider").await;
    let (_joiner, j) = register(&state, "joiner").await;
    // Past the auto-join, which would take the insider back out of the channel
    settled(&mut inside).await;
    let sid = |a: &[u8; 16]| *state.account_sessions.get(a).unwrap();
    let uid = |s: u32| state.sessions.get(&s).unwrap().user_id;
    let (si, sj) = (sid(&i.id), sid(&j.id));
    crate::state::test_support::put_in_channel(&state, 1, &[(uid(si), si)]).await;
    let joined_one =
        |m: &ServerMessage| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == 1);
    for hide in [false, true] {
        state
            .channels
            .write()
            .await
            .get_mut(&1)
            .unwrap()
            .info
            .hide_members = hide;
        broadcast_user_joined(&state, user_info_for(&state, uid(sj), sj, 1)).await;
        let ServerMessage::UserJoined { user } = out.expect("UserJoined", joined_one).await else {
            unreachable!()
        };
        assert_eq!(
            (user.account, user.username.as_str()),
            (None, ""),
            "an outsider gets the count, no account (hide_members={hide})"
        );
        let ServerMessage::UserJoined { user } = inside.expect("UserJoined", joined_one).await
        else {
            unreachable!()
        };
        assert_eq!(
            user.account,
            Some(j.id),
            "a member sees who joined (hide_members={hide})"
        );
    }
}

#[tokio::test]
async fn one_address_holds_only_a_few_of_the_sign_in_slots() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let a: IpAddr = "203.0.113.5".parse().unwrap();
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(relay.pending_slot(a).await.expect("a share"));
    }
    assert!(
        relay.pending_slot(a).await.is_none(),
        "that address's share is used up"
    );
    assert!(
        relay
            .pending_slot("203.0.113.6".parse().unwrap())
            .await
            .is_some(),
        "another address still gets in"
    );
    let mut v6 = Vec::new();
    for i in 0..4 {
        let ip = format!("2001:db8::{i}").parse().unwrap();
        v6.push(relay.pending_slot(ip).await.expect("a share"));
    }
    assert!(
        relay
            .pending_slot("2001:db8::99".parse().unwrap())
            .await
            .is_none(),
        "one /64 is one address"
    );
    drop((held, v6));
    assert!(
        relay.pending_slot(a).await.is_some(),
        "given back when they end"
    );
}

#[tokio::test]
async fn a_sign_in_waits_its_turn_on_a_busy_relay_and_only_so_long() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    // Every slot in use, from addresses of their own
    let mut held = Vec::new();
    for i in 0..32 {
        let ip = format!("198.51.100.{i}").parse().unwrap();
        held.push(relay.pending_slot(ip).await.expect("a slot"));
    }
    let waiter = {
        let relay = relay.clone();
        tokio::spawn(async move { relay.pending_slot("203.0.113.9".parse().unwrap()).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !waiter.is_finished(),
        "it waits rather than being told the relay is busy"
    );
    held.pop();
    let slot = waiter.await.unwrap();
    assert!(slot.is_some(), "and takes the slot that comes free");
    // Nothing comes free: told so after the wait (300 ms in tests), not held for good
    assert!(relay
        .pending_slot("203.0.113.10".parse().unwrap())
        .await
        .is_none());
}

#[tokio::test]
async fn an_open_sign_up_needs_its_puzzle_solved() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut c = open_account(&state, "gus", AccountStart::Register { invite: None }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("an open relay hands out a proof of work");
    };
    let register = AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: pow.ts,
        vault: vec![reset_slot()],
    };
    c.send(&ClientMessage::AuthContinue(register)).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("puzzle"))
    );
}

/// 1.0 (A5): bans with accounts. The account goes wherever it signs in
/// from; the address keeps out guests and accounts without a role, but
/// not someone holding one there (H1-07). The list names no address and
/// lives in the database.
#[tokio::test]
async fn account_bans_follow_the_account_and_roles_pass_address_bans() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    gina.expect("Info", |m| reply(m).is_some()).await;
    let secret = totp_on(&mut gina).await;
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    let (mut hank, hi) = register(&state, "hank").await;
    let hank_uid = state
        .sessions
        .get(&*state.account_sessions.get(&hi.id).unwrap())
        .unwrap()
        .user_id;
    let bans_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
        )
    };

    gina.send(&ClientMessage::AdminBan {
        user_id: hank_uid,
        reason: "spam".into(),
        duration_secs: 0,
        account: true,
    })
    .await;
    hank.expect(
        "Disconnected",
        |m| matches!(m, ServerMessage::Disconnected { reason } if reason.contains("spam")),
    )
    .await;
    let ServerMessage::AdminBansPaged { bans, .. } = gina.expect("the list", bans_reply).await
    else {
        panic!("refused")
    };
    assert_eq!(bans.len(), 2, "{bans:?}");
    assert!(
        bans[0].account
            && bans[0].label == "hank"
            && bans[0].by == "gina"
            && bans[0].expires_in_secs.is_none(),
        "accounts first: {bans:?}"
    );
    assert!(!bans[1].account && bans[1].label == "hank", "{bans:?}");
    let gina_sid = *state
        .account_sessions
        .get(
            &state
                .sessions
                .iter()
                .find(|e| e.value().username == "gina")
                .unwrap()
                .account
                .as_ref()
                .unwrap()
                .user
                .id
                .0,
        )
        .unwrap();
    assert!(
        state.sessions.contains_key(&gina_sid),
        "the admin on the same address stays"
    );
    assert!(
        refusal(&state, "lee#1234").await.contains("You are banned"),
        "a guest from the address is kept out"
    );

    // The admin signs in again from the banned address: password, code, in.
    let mut c = open_account(&state, "gina", AccountStart::Login).await;
    password_answer(&mut c, &state, "gina").await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
    ));
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp { code }))
        .await;
    c.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    // The address lifted, the account still goes, from anywhere.
    c.send(&ClientMessage::AdminUnban { id: bans[1].id }).await;
    let ServerMessage::AdminBansPaged { bans: left, .. } = c.expect("the list", bans_reply).await
    else {
        panic!("refused")
    };
    assert_eq!(left.len(), 1);
    let mut again = login(&state, "hank", &IDENTITY, false).await;
    let ServerMessage::AuthError { reason } = again
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(
        reason.contains("This account is banned") && reason.contains("spam"),
        "{reason}"
    );
    drop(connect(&state, "lee#1234", lo).await); // guests are back

    // Kept in the database: a restarted relay reads it back.
    let mut restarted = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "t".into(),
    );
    restarted.accounts = state.accounts.clone();
    crate::bans::load(&restarted).await.unwrap();
    assert!(crate::bans::refusal(
        &restarted,
        "198.51.100.1".parse().unwrap(),
        Some((hi.id, false))
    )
    .is_some());

    // An account that is not here, by name.
    let (ivy, _) = register(&state, "ivy").await;
    drop(ivy);
    c.send(&ClientMessage::AdminBanAccount {
        name: "Ivy".into(),
        reason: "later".into(),
        duration_secs: 3600,
    })
    .await;
    let ServerMessage::AdminBansPaged { bans, .. } = c.expect("the list", bans_reply).await else {
        panic!("refused")
    };
    assert!(
        bans.iter()
            .any(|b| b.account && b.label == "ivy" && b.expires_in_secs.is_some_and(|s| s <= 3600)),
        "{bans:?}"
    );
    c.send(&ClientMessage::AdminBanAccount {
        name: "nobody".into(),
        reason: String::new(),
        duration_secs: 0,
    })
    .await;
    assert!(matches!(
        c.expect("refused", bans_reply).await,
        ServerMessage::AdminError { .. }
    ));
}

/// A ban by name spares whom a kick spares, online or not.
#[tokio::test]
async fn a_ban_by_name_spares_those_with_privileges() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut molly, mi) = register(&state, "molly").await;
    let (_vic, vi) = register(&state, "vic").await;
    let (_ivy, _) = register(&state, "ivy").await;
    give(&state, vi.id, "mods", true).await;
    let molly_sid = *state.account_sessions.get(&mi.id).unwrap();
    grant(&state, molly_sid, &["voipc:bans"]);
    let reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };
    let ban = |name: &str| ClientMessage::AdminBanAccount {
        name: name.into(),
        reason: String::new(),
        duration_secs: 0,
    };

    for name in ["boss", "vic"] {
        molly.send(&ban(name)).await;
        let r = molly.expect("refused", reply).await;
        assert!(
            matches!(r, ServerMessage::AdminError { .. }),
            "{name}: {r:?}"
        );
    }
    assert!(crate::bans::list(&state).is_empty());

    // Someone without any is banned as before, and an admin may ban the moderator
    molly.send(&ban("ivy")).await;
    let r = molly.expect("the list", reply).await;
    assert!(
        matches!(&r, ServerMessage::AdminBansPaged { bans, .. } if bans.iter().any(|b| b.label == "ivy")),
        "{r:?}"
    );
    boss.send(&ban("vic")).await;
    let r = boss.expect("the list", reply).await;
    assert!(
        matches!(&r, ServerMessage::AdminBansPaged { bans, .. } if bans.iter().any(|b| b.label == "vic")),
        "{r:?}"
    );
}

/// A kick and a ban by id spare them too while their privileges wait for two-factor codes, and
/// so does a ban of the address they share.
#[tokio::test]
async fn a_ban_by_id_spares_those_whose_privileges_wait_for_codes() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let (mut molly, mi) = register(&state, "molly").await;
    let (_vic, vi) = register(&state, "vic").await;
    let (_ivy, ii) = register(&state, "ivy").await;
    give(&state, vi.id, "mods", true).await;
    let sid = |id: &[u8; 16]| *state.account_sessions.get(id).unwrap();
    let (molly_sid, vic, ivy) = (sid(&mi.id), sid(&vi.id), sid(&ii.id));
    assert!(!state.sessions.get(&vic).unwrap().is_moderator, "no codes");
    grant(&state, molly_sid, &["voipc:kick", "voipc:ban"]);
    // Elsewhere, or banning an address here would shut molly out as well
    state.sessions.get_mut(&molly_sid).unwrap().peer_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));
    let ban = |user_id| ClientMessage::AdminBan {
        user_id,
        reason: String::new(),
        duration_secs: 0,
        account: true,
    };
    for ask in [
        ban(vic),
        ClientMessage::AdminKick {
            user_id: vic,
            reason: String::new(),
        },
    ] {
        molly.send(&ask).await;
        molly
            .expect("refused", |m| matches!(m, ServerMessage::AdminError { .. }))
            .await;
    }
    assert!(crate::bans::list(&state).is_empty());

    // The control: someone without is banned, and that address's ban leaves vic alone
    molly.send(&ban(ivy)).await;
    tokio::time::timeout(HANG, async {
        while state.sessions.contains_key(&ivy) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ivy is put out");
    settled(&mut molly).await;
    assert!(!state.is_closing(vic), "shut out by the shared address");
}

/// What a moderator's ban keeps is the name they may see: whoever reads the ban
/// list next must not learn who a pseudonym was. An admin sees both anyway.
#[tokio::test]
async fn a_moderators_ban_keeps_the_pseudonym() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut masked = connect(&state, "masked", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))).await; // 2
    let mut second = connect(&state, "second", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))).await; // 3
    let mut banner = connect(&state, "banner", lo).await; // 4
    grant(&state, 1, &["*"]);
    grant(&state, 4, &["voipc:ban"]);
    owner
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = owner
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let channel_id = channel.channel_id;
    for member in [&mut masked, &mut second] {
        member
            .send(&ClientMessage::JoinChannel {
                channel_id,
                password: None,
            })
            .await;
        member
            .expect(
                "UserList",
                |m| matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id),
            )
            .await;
    }
    let gone = |m: &ServerMessage| matches!(m, ServerMessage::Disconnected { .. });

    banner
        .send(&ClientMessage::AdminBan {
            user_id: 2,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    masked.expect("Disconnected", gone).await;
    let bans = crate::bans::list(&state);
    assert_eq!(bans.len(), 1, "{bans:?}");
    assert!(bans[0].label.starts_with("Guest-"), "{bans:?}");

    owner
        .send(&ClientMessage::AdminBan {
            user_id: 3,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    second.expect("Disconnected", gone).await;
    let bans = crate::bans::list(&state);
    assert!(bans.iter().any(|b| b.label == "second"), "{bans:?}");

    // To anyone but an admin that ban goes by the pseudonym, as its log row does
    grant(&state, 4, &["voipc:ban", "voipc:bans"]);
    banner.send(&ClientMessage::AdminListBans).await;
    let ServerMessage::AdminBansPaged { bans, .. } = banner
        .expect("the list", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(bans.len(), 2, "{bans:?}");
    assert!(
        bans.iter().all(|b| b.label.starts_with("Guest-")),
        "{bans:?}"
    );
}

/// A banned account is out of every channel's log, so the writers stop wrapping
/// new keys to it. Nobody else's place changes, and an address ban moves nobody.
#[tokio::test]
async fn an_account_ban_takes_it_out_of_the_channel_logs() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    let (_dan, di) = register(&state, "dan").await;
    let relay = state.accounts.clone().unwrap();
    let (bob, cat, dan) = (hex::encode(bi.id), hex::encode(ci.id), hex::encode(di.id));
    for sql in [
        format!("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{bob}', 1)"),
        format!("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{cat}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{bob}', X'{cat}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{dan}', X'{bob}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{cat}', X'{dan}', 1)"),
    ] {
        crate::accounts::raw(&relay, &sql).await.unwrap();
    }
    let count = |sql: &'static str| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, sql).await.unwrap() }
    };
    let members = "SELECT COUNT(*) FROM voipc_members";
    let pending = "SELECT COUNT(*) FROM voipc_pending";

    crate::bans::add(
        &state,
        crate::bans::Target::Addr("203.0.113.9".parse().unwrap()),
        "somebody",
        "spam",
        "admin",
        None,
    )
    .await
    .unwrap();
    assert_eq!((count(members).await, count(pending).await), (2, 3));

    crate::bans::add(
        &state,
        crate::bans::Target::Account(bi.id),
        "bob",
        "spam",
        "admin",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (count(members).await, count(pending).await),
        (1, 1),
        "bob's rows went, and cat's and dan's stayed"
    );
}

/// Moderators moderate people: not admins, not each other, and never with
/// the addresses the ban list is made of.
#[tokio::test]
async fn a_moderator_cannot_touch_admins_or_see_addresses() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut m, mi) = register(&state, "molly").await;
    let (mut boss, bi) = register(&state, "boss").await;
    let sid = |a: &[u8; 16]| *state.account_sessions.get(a).unwrap();
    {
        let mut molly = state.sessions.get_mut(&sid(&mi.id)).unwrap();
        molly.is_moderator = true;
        molly.powers = crate::accounts::Powers::of(&[
            "voipc:ban".into(),
            "voipc:channels".into(),
            "voipc:kick".into(),
        ]);
    }
    state.sessions.get_mut(&sid(&bi.id)).unwrap().is_admin = true;
    let boss_uid = state.sessions.get(&sid(&bi.id)).unwrap().user_id;
    let admin_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };
    m.send(&ClientMessage::AdminKick {
        user_id: boss_uid,
        reason: String::new(),
    })
    .await;
    let ServerMessage::AdminError { reason } = m.expect("refused", admin_reply).await else {
        panic!("refused")
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(state.sessions.contains_key(&sid(&bi.id)), "the admin stays");
    m.send(&ClientMessage::AdminListBans).await;
    assert!(
        matches!(
            m.expect("refused", admin_reply).await,
            ServerMessage::AdminError { .. }
        ),
        "no addresses for a moderator"
    );
    // A guest from elsewhere: banned, and the moderator is told no address.
    let mut pat = connect(&state, "pat#1234", "203.0.113.9".parse().unwrap()).await;
    let pat_uid = state
        .sessions
        .iter()
        .find(|e| e.value().username == "pat#1234")
        .map(|e| e.value().user_id)
        .unwrap();
    // Out of a channel, too: the admin stays, the guest goes. Both past their
    // auto-join first, which would take them back out of the channel.
    settled(&mut boss).await;
    settled(&mut pat).await;
    let uid = |a: &[u8; 16]| state.sessions.get(&sid(a)).unwrap().user_id;
    let pat_sid = pat_uid;
    crate::state::test_support::put_in_channel(
        &state,
        1,
        &[
            (uid(&mi.id), sid(&mi.id)),
            (boss_uid, sid(&bi.id)),
            (pat_uid, pat_sid),
        ],
    )
    .await;
    m.send(&ClientMessage::KickUser {
        channel_id: 1,
        user_id: boss_uid,
    })
    .await;
    let ServerMessage::ChannelError { reason } = m
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(
        state.channels.read().await[&1].members.contains(&boss_uid),
        "the admin stays in the channel"
    );
    m.send(&ClientMessage::KickUser {
        channel_id: 1,
        user_id: pat_uid,
    })
    .await;
    let ServerMessage::Kicked { reason, .. } = pat
        .expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("by a moderator"), "{reason}");
    m.send(&ClientMessage::AdminBan {
        user_id: pat_uid,
        reason: String::new(),
        duration_secs: 60,
        account: true,
    })
    .await;
    m.send(&ClientMessage::AdminListBans).await;
    assert!(
        matches!(
            m.expect("refused", admin_reply).await,
            ServerMessage::AdminError { .. }
        ),
        "the ban came back without the list"
    );
    assert!(crate::bans::refusal(&state, "203.0.113.9".parse().unwrap(), None).is_some());
    drop(pat);
}

/// At boot, a channel that was locked in channels.json while the relay was
/// down keeps none of the members its log had.
#[tokio::test]
async fn a_channel_locked_while_the_relay_was_down_starts_its_log_members_over() {
    let (state, _db, log) = relay_with_log().await;
    let (_alice, _, _) = member(&state, &log, "alice", true).await;
    let relay = state.accounts.clone().unwrap();
    let members = || async {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(members().await, 1, "an open channel keeps its members");
    state.channels.write().await.get_mut(&1).unwrap().password = Some(zeroize::Zeroizing::new(
        crate::channels::hash_password("s3cret").unwrap(),
    ));
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(
        members().await,
        0,
        "nobody showed they know the new password"
    );
    let (_bob, _, _) = member(&state, &log, "bob", true).await;
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(
        members().await,
        1,
        "the same password again changes nothing"
    );
}

/// The stored copy of a channel post keeps to the channel's rules, as the
/// post does: a log member could otherwise announce, flood a slow channel,
/// or write from outside it.
#[tokio::test]
async fn a_channels_stored_copy_keeps_to_its_announce_and_slow_mode_rules() {
    use crate::state::{PostStamp, Poster};
    use voipc_crypto::sync::Event;
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (_bob, _, _) = member(&state, &log, "bob", true).await;
    let not_kept = |events: &[Event]| {
        events.iter().find_map(|e| match e {
            Event::NotKept { reason } => Some(reason.clone()),
            _ => None,
        })
    };
    // Alice manages nothing here: in an announcement channel her copy is
    // refused like her post would be.
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .announce = true;
    let out = sa.send_channel(&log, say("a1", "not an announcement"), 1, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("refused");
    assert!(reason.contains("only moderators"), "{reason}");

    // Slow mode: one stored copy per interval, on a clock of its own.
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&1).unwrap();
        c.info.announce = false;
        c.info.slow_mode_secs = 60;
    }
    let out = sa.send_channel(&log, say("s1", "first"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    let out = sa.send_channel(&log, say("s2", "too soon"), 3, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("held back");
    assert!(reason.contains("slow mode"), "{reason}");
    let sid = *state.account_sessions.get(&a.id).unwrap();
    let uid = state.sessions.get(&sid).unwrap().user_id;
    assert!(
        state.post_rules(sid, uid, 1, PostStamp::Live).await.is_ok(),
        "the post itself is not held back by its copy"
    );
    assert!(state
        .post_rules(sid, uid, 1, PostStamp::Live)
        .await
        .is_err());
    assert!(
        state
            .post_marks
            .contains_key(&(1, Poster::Account(a.id), PostStamp::Live)),
        "an account's clock, which a reconnect does not reset"
    );

    // From outside the channel: refused too.
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .slow_mode_secs = 0;
    state.leave_text_channel(uid, 1).await;
    let out = sa.send_channel(&log, say("o1", "from outside"), 4, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("refused");
    assert!(reason.contains("not in that channel"), "{reason}");
}

/// A copy answered with a rekey files nothing and comes straight back: the clock starts with
/// what was filed, or a busy slow channel loses a copy for every arrival.
#[tokio::test]
async fn a_copy_that_needed_a_rekey_is_not_held_back_by_slow_mode() {
    use voipc_crypto::sync::Event;
    let (state, _db, log) = relay_with_log().await;
    // Not sharing, so nothing tells her of a joiner but the answer to her post
    let (mut alice, _, mut sa) = member(&state, &log, "alice", false).await;
    let (_bob, _, _) = member(&state, &log, "bob", false).await;
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .slow_mode_secs = 60;
    let out = sa.send_channel(&log, say("s1", "first"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    state.post_marks.clear();
    let relay = state.accounts.clone().unwrap();
    let steps = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_chain_steps")
            .await
            .unwrap()
    };
    assert_eq!(steps().await, 0);

    let (_cat, _, _) = member(&state, &log, "cat", false).await;
    let out = sa.send_channel(&log, say("s2", "to the newcomer too"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    assert_eq!(steps().await, 1, "it did take a rekey");

    let out = sa.send_channel(&log, say("s3", "too soon"), 3, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::NotKept { reason } if reason.contains("slow mode"))),
        "what was filed started it: {events:?}"
    );
}

#[tokio::test]
async fn joiners_read_older_messages_only_from_writers_who_share() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, _, mut sb) = member(&state, &log, "bob", false).await;
    let out = sa.send_channel(&log, say("a1", "from alice, before"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    let out = sb.send_channel(&log, say("b1", "from bob, before"), 2, None);
    pump(&mut bob, &mut sb, out).await;

    // Carol joins: both writers are here and answer her.
    let (mut carol, _, mut sc) = member(&state, &log, "carol", true).await;
    let from_alice = pump(&mut alice, &mut sa, Vec::new()).await;
    assert_eq!(
        readers(&from_alice),
        vec![(vec!["carol".to_string()], true)],
        "alice shares what she wrote before"
    );
    let from_bob = pump(&mut bob, &mut sb, Vec::new()).await;
    assert!(readers(&from_bob).is_empty(), "bob is told nothing yet");
    let got = channel_texts(&pump(&mut carol, &mut sc, Vec::new()).await);
    assert_eq!(
        got,
        vec![("alice".to_string(), "from alice, before".to_string())],
        "bob's earlier message stays closed to her"
    );

    // What bob writes now, she reads, and that is when he names her.
    let out = sb.send_channel(&log, say("b2", "from bob, after"), 3, None);
    let from_bob = pump(&mut bob, &mut sb, out).await;
    assert_eq!(
        readers(&from_bob),
        vec![(vec!["carol".to_string()], false)],
        "bob only lets her read what comes next"
    );
    let out = sc.enter(&log);
    let got = channel_texts(&pump(&mut carol, &mut sc, out).await);
    assert_eq!(
        got,
        vec![("bob".to_string(), "from bob, after".to_string())]
    );
}

#[tokio::test]
async fn who_leaves_reads_nothing_after_and_every_new_reader_is_named() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, b, _) = member(&state, &log, "bob", true).await;
    let out = sa.send_channel(&log, say("m1", "both of us"), 1, None);
    pump(&mut alice, &mut sa, out).await;

    // Bob leaves: alice's next message needs a key he does not have.
    bob.send(&ClientMessage::Account(AccountRequest::LogLeave {
        conv: log.clone(),
    }))
    .await;
    // (Past the news of alice's key for him, which came first.)
    bob.expect("left", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LogLeft { .. }))
    })
    .await;
    let out = sa.send_channel(&log, say("m2", "just me"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, voipc_crypto::sync::Event::Kept { .. })),
        "kept after a new key: {events:?}"
    );
    let relay = state.accounts.clone().unwrap();
    let bobs = crate::accounts::raw(
            &relay,
            &format!("SELECT COUNT(*) FROM voipc_seats t JOIN voipc_seals s ON s.bucket = t.bucket AND t.version >= s.version WHERE t.recipient = x'{}' AND s.chain_id = (SELECT MAX(id) FROM voipc_chains)", hex::encode(b.id)),
        )
        .await
        .unwrap();
    assert_eq!(
        bobs, 0,
        "the key of what came after he left is not wrapped to him"
    );
    bob.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    }))
    .await;
    bob.expect("refused", |m| matches!(m, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "LogFetch")).await;

    // A relay that makes up a member (eve, never in the channel) cannot
    // slip her in unseen: alice's client names her before her key is used.
    let (_eve, e, eve_signed) = register_with(&state, "eve").await;
    let (mut se, first) =
        voipc_crypto::sync::AccountSync::start(&eve_signed, e.id, Default::default(), true);
    let mut eve = _eve;
    pump(&mut eve, &mut se, first).await; // publishes her log key
    crate::accounts::log::join(&relay, l4f_accounts::model::AccountId(e.id), &log, true)
        .await
        .unwrap();
    let out = sa.send_channel(&log, say("m3", "who reads this?"), 3, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        readers(&events)
            .iter()
            .any(|(names, _)| names.contains(&"eve".to_string())),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_new_password_keeps_only_who_is_there_and_a_kick_removes_one() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, _) = member(&state, &log, "alice", true).await;
    let (mut bob, b, _) = member(&state, &log, "bob", true).await;
    // Bob steps out; the channel gets a password.
    let uid = state
        .sessions
        .get(&*state.account_sessions.get(&b.id).unwrap())
        .unwrap()
        .user_id;
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .members
        .remove(&uid);
    crate::accounts::locked_log(&state, 1).await;
    let fetch = ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    });
    bob.send(&fetch).await;
    assert!(matches!(
        bob.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    alice.send(&fetch).await;
    assert!(matches!(
        alice.expect("page", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::LogPage { .. })
    ));
    // Alice is kicked from it.
    let sid = *state
        .account_sessions
        .get(
            &state
                .sessions
                .iter()
                .find(|s| s.username == "alice")
                .unwrap()
                .account
                .as_ref()
                .unwrap()
                .user
                .id
                .0,
        )
        .unwrap();
    crate::accounts::out_of_log(&state, 1, sid).await;
    alice.send(&fetch).await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

/// 1.0 (D10): leaving a text channel takes its account out of the log
/// there, the relay doing it; a rejoin keeps it again.
#[tokio::test]
async fn leaving_a_text_channel_ends_its_readership() {
    let (state, _db, log) = relay_with_log().await;
    let (_alice, _, _) = member(&state, &log, "alice", true).await;
    let (mut bob, b, mut sb) = member(&state, &log, "bob", true).await;
    let fetch = ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    });
    bob.send(&ClientMessage::LeaveChannel { channel_id: 1 })
        .await;
    bob.expect("left", |m| {
        matches!(m, ServerMessage::UserLeft { channel_id: 1, .. })
    })
    .await;
    bob.send(&fetch).await;
    assert!(
        matches!(
            bob.expect("refused", |m| reply(m).is_some()).await,
            ServerMessage::Account(AccountReply::Error { .. })
        ),
        "no reader any more"
    );
    // His client forgets what this run knew of it, so a rejoin asks again.
    assert!(
        sb.leave(&log, false).is_empty(),
        "the relay did it: nothing to send"
    );
    into_lounge(&state, &b.id).await;
    let out = sb.enter(&log);
    assert!(
        out.iter()
            .any(|m| matches!(m, ClientMessage::Account(AccountRequest::LogJoin { .. }))),
        "{out:?}"
    );
    pump(&mut bob, &mut sb, out).await;
    bob.send(&fetch).await;
    assert!(matches!(
        bob.expect("page", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::LogPage { .. })
    ));
}

/// 1.0 (A6): a writer deletes what they kept in a conversation; a
/// tombstone tells the readers' devices to drop their copies too.
#[tokio::test]
async fn a_purge_deletes_what_i_wrote_and_a_tombstone_tells_the_readers() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, _, mut sb) = member(&state, &log, "bob", true).await;
    for (id, text) in [("m1", "one"), ("m2", "two")] {
        let out = sa.send_channel(&log, say(id, text), 1, None);
        pump(&mut alice, &mut sa, out).await;
    }
    let out = sb.send_channel(&log, say("b1", "bob's"), 2, None);
    pump(&mut bob, &mut sb, out).await;
    let relay = state.accounts.clone().unwrap();
    let mine = format!(
        "SELECT COUNT(*) FROM voipc_log WHERE sender = x'{}'",
        hex::encode(a.id)
    );
    assert_eq!(crate::accounts::raw(&relay, &mine).await.unwrap(), 2);

    alice
        .send(&ClientMessage::Account(AccountRequest::LogPurge {
            conv: Some(log.clone()),
        }))
        .await;
    let ServerMessage::Account(r) = alice
        .expect("purged", |m| {
            matches!(reply(m), Some(AccountReply::LogPurged { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        matches!(&r, AccountReply::LogPurged { entries: 2, .. }),
        "{r:?}"
    );
    assert_eq!(
        crate::accounts::raw(&relay, &mine).await.unwrap(),
        0,
        "hers are gone"
    );
    assert_eq!(
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_log")
            .await
            .unwrap(),
        1,
        "bob's stays: it is his"
    );
    assert!(sa.on_reply(&r).is_none(), "the front end hears of it too");
    // The tombstone, on a new key (the old one went with the purge).
    let out = sa.send_channel(
        &log,
        voipc_crypto::envelope::purge_envelope("t1", 9_000_000_000_000),
        9,
        None,
    );
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, voipc_crypto::sync::Event::Kept { .. })
                || matches!(e, voipc_crypto::sync::Event::Readers { .. })),
        "{events:?}"
    );
    // Bob's device fetches it: a purge for alice, never past when the relay filed it.
    let out = sb.enter(&log);
    let events = pump(&mut bob, &mut sb, out).await;
    let wire: Vec<_> = events
        .iter()
        .filter_map(|e| e.to_wire())
        .filter(|(n, _)| *n == "stored-purge")
        .collect();
    assert_eq!(wire.len(), 1, "{events:?}");
    assert_eq!(wire[0].1["account"], hex::encode(a.id));
    assert!(
        wire[0].1["before"].as_u64().unwrap() < 9_000_000_000_000,
        "clamped to the relay's time"
    );
}

/// 1.0 (A6): an account deletes itself with its password; its rows go
/// with it and its name is free again. The last admin cannot.
#[tokio::test]
async fn an_account_deletes_itself_and_its_name_is_free() {
    let (state, _db, log) = relay_with_log().await;
    let (mut dora, d, mut sd) = member(&state, &log, "dora", true).await;
    let out = sd.send_channel(&log, say("d1", "bye"), 1, None);
    pump(&mut dora, &mut sd, out).await;
    let relay = state.accounts.clone().unwrap();
    let key = |pw: &str| {
        voipc_crypto::account::LoginKey::from_master(&voipc_crypto::account::stretch(
            pw,
            &relay.relay_id,
            "dora",
        ))
    };
    let delete = ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: Vec::new(),
        totp: None,
        recovery_code: None,
    });
    let msg = step_up_with(&mut dora, &state, "dora", &key("not her password"), None).await;
    assert!(
        matches!(&msg, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "KeyStepUp"),
        "{msg:?}"
    );
    dora.send(&delete).await;
    let msg = dora.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&msg, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "DeleteAccount"),
        "{msg:?}"
    );
    dora.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "pins.0".into(),
        v: b"who she met".to_vec(),
        expect: 0,
    }))
    .await;
    dora.expect("stored", |m| reply(m).is_some()).await;
    let msg = step_up_with(
        &mut dora,
        &state,
        "dora",
        &key("correct horse battery"),
        None,
    )
    .await;
    assert!(
        matches!(msg, ServerMessage::Account(AccountReply::SteppedUp)),
        "{msg:?}"
    );
    dora.send(&delete).await;
    assert!(matches!(
        dora.expect("deleted", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::AccountDeleted)
    ));
    dora.expect("closed", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    let id = hex::encode(d.id);
    for table in [
        "voipc_identity WHERE account",
        "voipc_logkeys WHERE account",
        "voipc_members WHERE account",
        "voipc_log WHERE sender",
        "voipc_wraps WHERE owner",
        "acct_blobs WHERE user_id",
    ] {
        assert_eq!(
            crate::accounts::raw(&relay, &format!("SELECT COUNT(*) FROM {table} = x'{id}'"))
                .await
                .unwrap(),
            0,
            "{table}"
        );
    }
    let (_again, d2, _) = register_with(&state, "dora").await;
    assert_ne!(d2.id, d.id, "the name is free: a new account under it");

    // The only admin stays.
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    gina.expect("Info", |m| reply(m).is_some()).await;
    let secret = totp_on(&mut gina).await;
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    step_up(&mut gina, &state, "gina", Some(code)).await;
    gina.send(&ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: Vec::new(),
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        gina.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("deleted the last admin")
    };
    assert!(reason.contains("last admin"), "{reason}");
}

#[tokio::test]
async fn the_sweep_drops_keys_nothing_uses_any_more() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (_bob, b, _) = member(&state, &log, "bob", true).await;
    let out = sa.send_dm(b.id, say("m1", "kept"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    let relay = state.accounts.clone().unwrap();
    let me = hex::encode(a.id);
    // A key minted long ago that no entry uses, beside one that is used.
    crate::accounts::raw(&relay, &format!("INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{log}', x'{me}', 99, x'{me}', x'00', 0)")).await.unwrap();
    crate::accounts::raw(&relay, "UPDATE voipc_wraps SET created_at = 0")
        .await
        .unwrap();
    crate::accounts::log::sweep::sweep(&relay).await.unwrap();
    let count = |sql: String| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, &sql).await.unwrap() }
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM voipc_wraps WHERE epoch = 99".into()).await,
        0,
        "the unused key went"
    );
    assert!(
        count("SELECT COUNT(*) FROM voipc_wraps".into()).await > 0,
        "the used one stayed"
    );
    assert_eq!(count("SELECT COUNT(*) FROM voipc_log".into()).await, 1);
}

/// `db backup` with a newer binary, before the relay restarts into it: the copy is for going
/// back, so neither it nor the database is migrated on the way.
#[tokio::test]
async fn a_backup_leaves_the_database_and_its_copy_at_the_version_they_have() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/0.12.0");
    let tmp = std::env::temp_dir().join(format!(
        "voipc-backup-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    for f in ["voipc.db", "accounts.key"] {
        std::fs::copy(dir.join(f), tmp.join(f)).unwrap();
    }
    let at = |f: &str| {
        let mut config = ServerConfig::default();
        config.accounts.mode = AccountsMode::Optional;
        config.accounts.database = format!("sqlite://{}", tmp.join(f).display());
        config.accounts.key_file = tmp.join("accounts.key").display().to_string();
        config
    };
    let migrations = |f: &'static str| {
        let config = at(f).accounts;
        async move {
            let store = crate::accounts::connect(&config).await.unwrap();
            crate::accounts::relay_migrations(&store).await.unwrap()
        }
    };
    let backup = |to: &str| {
        let path = tmp.join(to).display().to_string();
        crate::cli::Command::Db(crate::cli::DbCommand::Backup { path })
    };
    let before = migrations("voipc.db").await;
    let config = at("voipc.db");
    // What broke off earlier is no obstacle
    std::fs::write(tmp.join("copy.db.part"), "half").unwrap();
    crate::cli::run_command(&config, backup("copy.db"))
        .await
        .unwrap();
    assert_eq!(migrations("voipc.db").await, before);
    assert_eq!(migrations("copy.db").await, before);
    assert!(!tmp.join("copy.db.part").exists());
    let again = crate::cli::run_command(&config, backup("copy.db")).await;
    assert!(again.unwrap_err().to_string().contains("there already"));

    // Control: this version would migrate it, and does for what a restore needs
    let new = crate::cli::Command::Db(crate::cli::DbCommand::NewIncarnation);
    crate::cli::run_command(&at("copy.db"), new).await.unwrap();
    assert!(migrations("copy.db").await.len() > before.len());
    std::fs::remove_dir_all(tmp).unwrap();
}

/// An accounts database as 0.12.0 left it (tests/fixtures/0.12.0, written
/// once by 0.12.0's own code, see its README): this version opens it with
/// its key file and migrates it, bob signs in with his password, and he
/// still reads the DM alice kept for him then.
#[tokio::test]
async fn a_0_12_accounts_database_opens_signs_in_and_keeps_its_messages() {
    use voipc_crypto::log::{open_entry, unwrap, LogKey};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/0.12.0");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("accounts.json")).unwrap()).unwrap();
    let tmp = std::env::temp_dir().join(format!(
        "voipc-upgrade-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    for f in ["voipc.db", "accounts.key"] {
        std::fs::copy(dir.join(f), tmp.join(f)).unwrap();
    }
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    config.accounts.database = format!("sqlite://{}", tmp.join("voipc.db").display());
    config.accounts.key_file = tmp.join("accounts.key").display().to_string();
    let relay = crate::accounts::Relay::open(&config.accounts)
        .await
        .unwrap();
    assert_eq!(hex::encode(relay.relay_id), meta["relay_id"]);
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);

    let (mut bob, b, _) = sign_in_password(&state, "bob").await;
    assert_eq!(hex::encode(b.id), meta["bob"]);
    let conv = meta["conv"].as_str().unwrap().to_string();
    bob.send(&ClientMessage::Account(AccountRequest::WrapsFetch {
        conv: conv.clone(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) =
        bob.expect("wraps", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    let bob_lk =
        LogKey::from_bytes(&hex::decode(meta["bob_logkey"].as_str().unwrap()).unwrap()).unwrap();
    let key = unwrap(
        &bob_lk,
        &wraps[0].wrapped,
        &conv,
        &wraps[0].owner,
        wraps[0].epoch,
        &b.id,
    )
    .unwrap();
    bob.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: conv.clone(),
        after: 0,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, .. }) =
        bob.expect("page", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    let alice_lk = hex::decode(meta["alice_logkey_public"].as_str().unwrap()).unwrap();
    let (envelope, _) = open_entry(
        &key,
        &conv,
        &entries[0].sender,
        entries[0].epoch,
        &alice_lk,
        &entries[0].ct,
    )
    .unwrap();
    assert_eq!(
        voipc_crypto::envelope::open_envelope(&envelope).text,
        meta["text"]
    );
    drop(bob);
    drop(state);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// W2-17: a deleted channel goes at once, its rows a batch at a time; a purge a stop cut
/// short is finished at the next start, and one whose channel is back stops and keeps its rows.
#[tokio::test]
async fn a_channel_purge_goes_in_batches_and_a_restart_finishes_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (reader_c, info) = register(&state, "owner").await;
    let relay = state.accounts.clone().unwrap();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("SQLite"),
    };
    let count = |conv: &'static str| {
        let pool = pool.clone();
        async move {
            let mut n = 0i64;
            for t in ["voipc_log", "voipc_writers", "voipc_purging"] {
                n += sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {t} WHERE conv = $1"
                )))
                .bind(conv)
                .fetch_one(&pool)
                .await
                .unwrap();
            }
            n += sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM voipc_chain_steps s JOIN voipc_chains c ON c.id = s.chain_id
                 JOIN voipc_writers w ON w.id = c.writer WHERE w.conv = $1",
            )
            .bind(conv)
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };
    let fill = |conv: &'static str, rows: i64| {
        let (pool, owner) = (pool.clone(), info.id);
        async move {
            sqlx::query("INSERT INTO voipc_writers (conv, owner) VALUES ($1, $2)")
                .bind(conv)
                .bind(&owner[..])
                .execute(&pool)
                .await
                .unwrap();
            let writer: i64 = sqlx::query_scalar("SELECT id FROM voipc_writers WHERE conv = $1")
                .bind(conv)
                .fetch_one(&pool)
                .await
                .unwrap();
            for c in 0..rows / 100 {
                sqlx::query("INSERT INTO voipc_chains (writer, chain, top, self_wrap, created_at) VALUES ($1, $2, 99, x'00', 0)")
                    .bind(writer).bind(c).execute(&pool).await.unwrap();
                let id: i64 = sqlx::query_scalar(
                    "SELECT id FROM voipc_chains WHERE writer = $1 AND chain = $2",
                )
                .bind(writer)
                .bind(c)
                .fetch_one(&pool)
                .await
                .unwrap();
                for i in 0..100i16 {
                    sqlx::query("INSERT INTO voipc_chain_steps (chain_id, idx, sealed) VALUES ($1, $2, x'01')")
                        .bind(id).bind(i).execute(&pool).await.unwrap();
                }
            }
            for i in 0..rows {
                sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, ct, server_at, keep_until) VALUES ($1, $2, 0, x'02', $3, 9999999999999)")
                    .bind(conv).bind(&owner[..]).bind(i).execute(&pool).await.unwrap();
            }
        }
    };
    // More than a batch of each, and another channel's rows beside them
    fill("c:gone", 4500).await;
    fill("c:stays", 300).await;
    relay.channel_purge("c:gone").await.unwrap();
    assert_eq!(
        count("c:gone").await,
        0,
        "every row, and the purge's own note"
    );
    assert_eq!(count("c:stays").await, 300 + 1 + 300);

    // Its readers are out with the channel, before the first row goes: nobody reads what is
    // left of it while the rows go
    fill("c:read", 300).await;
    sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:read', $1, 1)")
        .bind(&info.id[..])
        .execute(&pool)
        .await
        .unwrap();
    relay.purge_begin("c:read").await.unwrap();
    let members: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM voipc_members WHERE conv = 'c:read'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(members, 0);
    assert!(count("c:read").await > 300, "the rows are still to go");
    let mut reader = reader_c;
    reader
        .send(&ClientMessage::Account(AccountRequest::LogFetch {
            conv: "c:read".into(),
            after: 0,
        }))
        .await;
    let r = reader.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "LogFetch"),
        "{r:?}"
    );
    assert_eq!(relay.purge_unfinished().await.unwrap(), 1);
    assert_eq!(count("c:read").await, 0);

    // A stop after the channel went: its note and rows are there at the next start
    fill("c:cut", 2500).await;
    sqlx::query("INSERT INTO voipc_purging (conv, at) VALUES ('c:cut', 1)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(relay.purge_unfinished().await.unwrap(), 1);
    assert_eq!(count("c:cut").await, 0);
    // A channel of that log back before the purge ran: what is there is its own
    fill("c:back", 200).await;
    sqlx::query("INSERT INTO voipc_purging (conv, at) VALUES ('c:back', 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO voipc_channels (conv, entry, position) VALUES ('c:back', '{}', 0)")
        .execute(&pool)
        .await
        .unwrap();
    relay.purge_unfinished().await.unwrap();
    assert_eq!(
        count("c:back").await,
        200 + 1 + 200,
        "kept, and the note gone"
    );
}

/// A ban is written down before the relay holds to it and the connection ends: a seat the
/// banned one's app takes back in between goes again, and none is given after.
#[tokio::test]
async fn a_seat_taken_back_while_a_ban_is_under_way_goes_again() {
    let (state, _db, log) = relay_with_log().await;
    let (mut bob, b, _) = member(&state, &log, "bob", true).await;
    let relay = state.accounts.clone().unwrap();
    let seats = || {
        let relay = relay.clone();
        async move {
            crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
                .await
                .unwrap()
        }
    };
    assert_eq!(seats().await, 1, "the control");
    let ban = crate::bans::Ban {
        id: 0,
        label: "bob".into(),
        reason: "spam".into(),
        by: "admin".into(),
        created_at: crate::bans::now_secs(),
        expires_at: None,
        addr: None,
        alias: None,
    };
    relay
        .ban_put(&crate::bans::Key::Account(b.id), &ban)
        .await
        .unwrap();
    assert_eq!(seats().await, 0);
    let one = AccountRequest::LogJoin { conv: log.clone() };
    let many = AccountRequest::LogJoinMany { convs: vec![log] };
    bob.send(&ClientMessage::Account(one.clone())).await;
    let m = bob.expect("an answer", |m| reply(m).is_some()).await;
    assert!(
        matches!(reply(&m), Some(AccountReply::LogJoined { .. })),
        "{m:?}"
    );
    assert_eq!(seats().await, 1, "back before the relay holds to the ban");

    crate::bans::load(&state).await.unwrap();
    assert_eq!(seats().await, 0);
    for ask in [one, many] {
        bob.send(&ClientMessage::Account(ask)).await;
        let m = bob.expect("an answer", |m| reply(m).is_some()).await;
        assert!(
            matches!(reply(&m), Some(AccountReply::Error { .. })),
            "{m:?}"
        );
        assert_eq!(seats().await, 0);
    }
}
