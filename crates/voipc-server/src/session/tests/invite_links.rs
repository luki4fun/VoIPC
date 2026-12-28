use super::*;

async fn answer(c: &mut Client, op: AdminOp) -> AccountReply {
    c.send(&admin_op(op, None)).await;
    let ServerMessage::Account(r) = c.expect("the answer", admin_answer).await else {
        unreachable!()
    };
    r
}

async fn new_link(ann: &mut Client, max_uses: u32, days: u32, group: Option<&str>) -> String {
    let op = AdminOp::InviteLinkNew {
        max_uses,
        days,
        group: group.map(String::from),
    };
    match answer(ann, op).await {
        AccountReply::Admin(AdminReply::InviteLinkCode { code }) => code,
        other => panic!("{other:?}"),
    }
}

/// Signs up with a link, as `register` does; what the relay said if not.
async fn sign_up(
    state: &Arc<ServerState>,
    name: &str,
    code: &str,
) -> Result<(Client, AccountInfo), String> {
    let mut c = open_account(
        state,
        name,
        AccountStart::Register {
            invite: Some(code.into()),
        },
    )
    .await;
    let pow = match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) => pow,
        Some(ServerMessage::AuthError { reason }) => return Err(reason),
        other => panic!("{other:?}"),
    };
    let vault = vec![
        VaultBlob {
            k: "slot.hkdf".into(),
            v: vec![1, 2, 3],
            version: 0,
        },
        reset_slot(),
    ];
    let altcha = solve(&pow.altcha);
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha,
        ts: pow.ts,
        vault,
    }))
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    loop {
        match c.next().await {
            Some(ServerMessage::Authenticated {
                account: Some(info),
                ..
            }) => return Ok((c, info)),
            Some(ServerMessage::AuthError { reason }) => return Err(reason),
            Some(_) => {}
            None => return Err("closed".into()),
        }
    }
}

#[tokio::test]
async fn many_people_sign_up_with_one_link_where_sign_up_is_by_invite() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let code = new_link(&mut ann, 2, 7, Some("crew")).await;
    assert_eq!(code.len(), 43);
    let codes = state
        .accounts
        .as_ref()
        .unwrap()
        .store()
        .invites(l4f_accounts::util::now())
        .await
        .unwrap()
        .len();

    let (_bob, bi) = sign_up(&state, "bob", &code).await.unwrap();
    let (_cat, _) = sign_up(&state, "cat", &code).await.unwrap();
    let e = sign_up(&state, "dan", &code).await.err().unwrap();
    assert!(e.contains("not valid"), "used up: {e}");

    let relay = state.accounts.clone().unwrap();
    let bob = relay
        .store()
        .user_by_id(AccountId(bi.id))
        .await
        .unwrap()
        .unwrap();
    assert!(
        relay
            .store()
            .user_roles(bob.id)
            .await
            .unwrap()
            .iter()
            .any(|r| r.name == "crew"),
        "in its starting group"
    );
    assert_eq!(
        relay
            .store()
            .invites(l4f_accounts::util::now())
            .await
            .unwrap()
            .len(),
        codes,
        "no row left behind per sign-up"
    );
    let reply = answer(&mut ann, AdminOp::InviteLinks).await;
    let AccountReply::Admin(AdminReply::InviteLinks { links }) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!((links[0].uses, links[0].max_uses), (2, 2));
    assert_eq!(links[0].group.as_deref(), Some("crew"));
    assert_ne!(links[0].id, code, "the list never holds the code");
}

#[tokio::test]
async fn a_refused_sign_up_gives_its_use_back() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let code = new_link(&mut ann, 1, 7, None).await;
    let e = sign_up(&state, "ann", &code).await.err().unwrap();
    assert!(!e.contains("not valid"), "the name was taken: {e}");
    sign_up(&state, "bob", &code)
        .await
        .expect("its one use is still there");
}

#[tokio::test]
async fn a_taken_name_costs_neither_a_use_nor_the_limits_all_sign_up_shares() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let code = new_link(&mut ann, 5, 7, None).await;
    let relay = state.accounts.clone().unwrap();
    let hour = Duration::from_secs(3600);
    assert!(relay.accounts.limiter.peek("acct-reg:try:global", hour, 1));
    for name in ["ann", "general"] {
        assert!(sign_up(&state, name, &code).await.is_err(), "{name}");
    }
    assert!(
        relay.accounts.limiter.peek("acct-reg:try:global", hour, 1),
        "someone with the link could otherwise shut sign-up for everybody"
    );
    assert_eq!(relay.links().await.unwrap()[0].uses, 0);
}

#[tokio::test]
async fn who_made_a_link_and_who_came_through_it_is_written_down() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let (mut ann, ai, _) = admin_on_invite_relay(&state, "ann").await;
    let relay = state.accounts.clone().unwrap();
    let code = new_link(&mut ann, 5, 7, None).await;
    let (_bob, bi) = sign_up(&state, "bob", &code).await.unwrap();
    let id = relay.links().await.unwrap()[0].id.clone();
    answer(&mut ann, AdminOp::InviteLinkRevoke { id: id.clone() }).await;

    let of = |a: [u8; 16]| {
        let relay = relay.clone();
        async move { relay.store().audit_of(AccountId(a), 50).await.unwrap() }
    };
    let ann_did = of(ai.id).await;
    for event in ["invite_link_new", "invite_link_revoke"] {
        let row = ann_did
            .iter()
            .find(|e| e.event == event)
            .unwrap_or_else(|| panic!("{event}"));
        assert_eq!(row.actor_id, Some(AccountId(ai.id)), "{event}");
        assert!(row.detail.contains(&id), "{event}: {}", row.detail);
    }
    let bob_came = of(bi.id).await;
    let row = bob_came
        .iter()
        .find(|e| e.event == "invite_link_used")
        .unwrap();
    assert_eq!(row.actor_id, Some(AccountId(ai.id)), "by whose link");
    assert_eq!(row.detail, id);
}

#[tokio::test]
async fn a_link_does_not_stand_in_for_the_proof_of_work() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let code = new_link(&mut ann, 5, 7, None).await;
    let mut c = open_account(&state, "bob", AccountStart::Register { invite: Some(code) }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("a link is asked for the work too");
    };
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: pow.ts,
        vault: vec![
            VaultBlob {
                k: "slot.hkdf".into(),
                v: vec![1, 2, 3],
                version: 0,
            },
            reset_slot(),
        ],
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. }) | None
    ));
}

#[tokio::test]
async fn a_revoked_or_expired_link_or_a_made_up_one_lets_nobody_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let relay = state.accounts.clone().unwrap();

    assert!(
        sign_up(&state, "bob", &"A".repeat(43)).await.is_err(),
        "made up"
    );

    let gone = new_link(&mut ann, 5, 7, None).await;
    let id = relay.links().await.unwrap()[0].id.clone();
    let reply = answer(&mut ann, AdminOp::InviteLinkRevoke { id }).await;
    assert!(
        matches!(reply, AccountReply::Admin(AdminReply::InviteLinks { .. })),
        "{reply:?}"
    );
    assert!(sign_up(&state, "bob", &gone).await.is_err(), "revoked");

    let late = new_link(&mut ann, 5, 7, None).await;
    relay.links_all_expired().await.unwrap();
    assert!(sign_up(&state, "bob", &late).await.is_err(), "expired");
}

#[tokio::test]
async fn a_starting_group_holds_nothing_when_made_and_when_used() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    group(&state, "crew", Some("Crew"), &[]).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let relay = state.accounts.clone().unwrap();

    let op = AdminOp::InviteLinkNew {
        max_uses: 5,
        days: 7,
        group: Some("mods".into()),
    };
    assert!(matches!(
        answer(&mut ann, op).await,
        AccountReply::Error { .. }
    ));
    for bad in [
        AdminOp::InviteLinkNew {
            max_uses: 0,
            days: 7,
            group: None,
        },
        AdminOp::InviteLinkNew {
            max_uses: 5,
            days: 366,
            group: None,
        },
    ] {
        assert!(matches!(
            answer(&mut ann, bad).await,
            AccountReply::Error { .. }
        ));
    }

    let code = new_link(&mut ann, 5, 0, Some("crew")).await;
    let crew = relay.store().role_by_name("crew").await.unwrap().unwrap();
    relay
        .store()
        .set_role_scopes(crew.id, &["voipc:kick".to_string()])
        .await
        .unwrap();
    let (_bob, bi) = sign_up(&state, "bob", &code).await.unwrap();
    assert!(
        !relay
            .store()
            .user_roles(AccountId(bi.id))
            .await
            .unwrap()
            .iter()
            .any(|r| r.name == "crew"),
        "the group was given power since: the link no longer hands it out"
    );
}

/// Sharing what you hold gives power over nobody, so it does not stop a group starting a
/// link, when made or when used. The owner's ruling.
#[tokio::test]
async fn a_share_only_group_can_start_a_link() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    group(&state, "sharers", None, &[SHARE]).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "mods", None, &[SHARE, "voipc:kick"]).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    let relay = state.accounts.clone().unwrap();
    let in_group = |bi: AccountInfo, name: &'static str| {
        let relay = relay.clone();
        async move {
            relay
                .store()
                .user_roles(AccountId(bi.id))
                .await
                .unwrap()
                .iter()
                .any(|r| r.name == name)
        }
    };

    // Made, and used, and it reads the group's scopes at the use
    let code = new_link(&mut ann, 5, 0, Some("sharers")).await;
    let (_bob, bi) = sign_up(&state, "bob", &code).await.unwrap();
    assert!(in_group(bi.clone(), "sharers").await);
    assert_eq!(bi.scopes, [SHARE], "and it applies at once, with no codes");

    // A group that came to share since still goes out
    let code = new_link(&mut ann, 5, 0, Some("crew")).await;
    let crew = relay.store().role_by_name("crew").await.unwrap().unwrap();
    relay
        .store()
        .set_role_scopes(crew.id, &[SHARE.to_string()])
        .await
        .unwrap();
    let (_cat, ci) = sign_up(&state, "cat", &code).await.unwrap();
    assert!(in_group(ci, "crew").await);

    // The controls: anything more is refused when made, and when used
    let op = AdminOp::InviteLinkNew {
        max_uses: 5,
        days: 7,
        group: Some("mods".into()),
    };
    assert!(matches!(
        answer(&mut ann, op).await,
        AccountReply::Error { .. }
    ));
    relay
        .store()
        .set_role_scopes(crew.id, &[SHARE.to_string(), "voipc:kick".to_string()])
        .await
        .unwrap();
    let (_dee, di) = sign_up(&state, "dee", &code).await.unwrap();
    assert!(!in_group(di, "crew").await);
}

#[tokio::test]
async fn only_who_manages_accounts_makes_links_and_a_closed_relay_has_none() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut bob, _) = register(&state, "bob").await;
    let op = AdminOp::InviteLinkNew {
        max_uses: 5,
        days: 7,
        group: None,
    };
    assert!(matches!(
        answer(&mut bob, op.clone()).await,
        AccountReply::Error { .. }
    ));
    assert!(matches!(
        answer(&mut bob, AdminOp::InviteLinks).await,
        AccountReply::Error { .. }
    ));

    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Closed).await;
    let (mut ann, _, _) = admin_on_invite_relay(&state, "ann").await;
    assert!(matches!(
        answer(&mut ann, op).await,
        AccountReply::Error { .. }
    ));
}

/// `admin_account` on a relay where nobody signs up without a code.
async fn admin_on_invite_relay(
    state: &Arc<ServerState>,
    name: &str,
) -> (Client, AccountInfo, Vec<u8>) {
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let code = relay
        .accounts
        .invite_create_as_host(&ctx, Some(name), 1)
        .await
        .unwrap();
    let mut c = open_account(state, name, AccountStart::Register { invite: Some(code) }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { .. })) = c.next().await else {
        panic!("a code opens the door");
    };
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: String::new(),
        vault: vec![
            VaultBlob {
                k: "slot.hkdf".into(),
                v: vec![1, 2, 3],
                version: 0,
            },
            reset_slot(),
        ],
    }))
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    let ServerMessage::Authenticated {
        account: Some(info),
        ..
    } = c
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        panic!("signed in");
    };
    relay
        .accounts
        .grant_role_as_host(&ctx, AccountId(info.id), "admin")
        .await
        .unwrap();
    let secret = totp_on(&mut c).await;
    c.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    (c, info, secret)
}

/// Nobody hands out more than they hold, by a link either: they could sign up through it
/// themselves.
#[tokio::test]
async fn a_link_starts_nobody_in_a_group_its_maker_could_not_give() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    group(&state, "sharers", None, &[SHARE]).await;
    group(&state, "inviters", None, &["users:admin"]).await;
    let (mut uma, ui) = register(&state, "uma").await;
    totp_on(&mut uma).await;
    give(&state, ui.id, "inviters", true).await;
    let op = |group: &str| AdminOp::InviteLinkNew {
        max_uses: 5,
        days: 7,
        group: Some(group.into()),
    };
    let r = answer(&mut uma, op("sharers")).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. } if reason.contains("do not have yourself")),
        "{r:?}"
    );
    group(&state, "crew", None, &[]).await;
    new_link(&mut uma, 5, 0, Some("crew")).await;
    give(&state, ui.id, "sharers", true).await;
    new_link(&mut uma, 5, 0, Some("sharers")).await;
}
