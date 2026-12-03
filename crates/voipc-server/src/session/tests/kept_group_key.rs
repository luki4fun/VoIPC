use super::*;
use voipc_crypto::group_key::{SeatPair, SeatPublic};
use voipc_relay_rate::RateLimiter;

/// A relay with accounts and the group key on, its database attached as `gk_switch` does.
async fn gk_relay_state(quota_mb: Option<u32>) -> (Arc<ServerState>, TempDb) {
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    if let Some(q) = quota_mb {
        config.accounts.quota_mb = q;
    }
    config.group_key = true;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    let inc = crate::accounts::gk::gk_start(&store, true)
        .await
        .unwrap()
        .unwrap();
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);
    state.gk.attach(store, inc);
    (state, db)
}

/// `keys` at counter `n`, as `ik` endorsed them for `account`.
fn publish(
    ik: &voipc_crypto::IdentityKeyPair,
    account: [u8; 16],
    n: u32,
    made: u64,
    keys: &SeatPublic,
) -> ClientMessage {
    let e = voipc_crypto::group_key::Endorsement::sign(
        ik,
        voipc_crypto::group_key::Origin::VaultSeat,
        voipc_crypto::group_key::MemberId::Account(account),
        n,
        made,
        keys,
    )
    .unwrap();
    ClientMessage::Account(AccountRequest::SeatKeysPublish {
        kem: keys.kem_bytes().into(),
        dh: keys.dh_bytes().into(),
        n,
        made,
        sig: e.sig.to_vec(),
    })
}

/// A registered account's identity, a real key pair in place of `IDENTITY`.
async fn real_identity(state: &ServerState, account: [u8; 16]) -> voipc_crypto::IdentityKeyPair {
    let ik = voipc_crypto::generate_identity_key_pair();
    state
        .accounts
        .as_ref()
        .unwrap()
        .set_identity(
            l4f_accounts::model::AccountId(account),
            &ik.public_key().serialize(),
        )
        .await
        .unwrap();
    ik
}

async fn ask(c: &mut Client, m: ClientMessage) -> AccountReply {
    c.send(&m).await;
    reply(&c.expect("an answer", |m| reply(m).is_some()).await)
        .unwrap()
        .clone()
}

/// The keys a `SeatKeysBehind` says the relay holds, at their counter, once their
/// endorsement checks under the account's identity.
fn behind(
    out: &AccountReply,
    ik: &voipc_crypto::IdentityKeyPair,
    account: [u8; 16],
) -> Option<(u32, SeatPublic)> {
    let AccountReply::SeatKeysBehind { held } = out else {
        return None;
    };
    let m = voipc_protocol::gk::GkMember::Account(account);
    let pair = voipc_crypto::group_key::wire::pair(held, m).ok()?;
    let origin = voipc_crypto::group_key::Origin::VaultSeat;
    (pair.endorsement.origin == origin && pair.endorsement.verify(ik.identity_key(), &pair.keys))
        .then_some((held.n, pair.keys))
}

/// `SeatKeysPublish` (§5.11): held at a counter above every earlier one, current from
/// then; the same keys again (another device of the account, signed anew) are held
/// already; other keys at a counter not above it are refused with the keys held, as the
/// account's identity endorsed them (`SeatKeysBehind`), and keys that are none are refused.
#[tokio::test]
async fn seat_keys_are_held_at_a_higher_counter_and_the_same_keys_again_are_held_already() {
    let (state, _db) = gk_relay_state(None).await;
    let (mut c, info) = register(&state, "kim").await;
    let ik = real_identity(&state, info.id).await;
    let keys = SeatPair::generate().public();
    let other = SeatPair::generate().public();
    for (n, made, k, held) in [
        (1, 100, &keys, true),
        (1, 100, &keys, true),
        (1, 100, &other, false),
        (0, 100, &other, false),
        (2, 200, &other, true),
    ] {
        let out = ask(&mut c, publish(&ik, info.id, n, made, k)).await;
        match held {
            true => assert!(
                matches!(out, AccountReply::SeatKeysStored { n: got } if got == n),
                "{n}: {out:?}"
            ),
            false => assert!(
                behind(&out, &ik, info.id)
                    .is_some_and(|(n, k)| n == 1 && k.tag_kem() == keys.tag_kem()),
                "{n}: {out:?}"
            ),
        }
    }
    let relay = state.accounts.clone().unwrap();
    let now = crate::accounts::gk::seat_keys(relay.store(), &info.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((now.n, &now.kem[..]), (2, &*other.kem_bytes()));
    let none = ClientMessage::Account(AccountRequest::SeatKeysPublish {
        kem: vec![1; 5],
        dh: vec![2; 33],
        n: 3,
        made: 300,
        sig: vec![3; 64],
    });
    assert!(matches!(
        ask(&mut c, none).await,
        AccountReply::Error { reason, .. } if reason == "malformed"
    ));
}

/// RV q8-q11: the relay took any counter above the account's, so a holder of the
/// account's identity key (a lost signed-in device) could publish seat keys at
/// `u32::MAX`. Every group then seats them, and no later rotation of the account's own
/// devices could go above them: the account was locked out of its group text for good.
/// A publish moves the counter by at most `SEAT_KEYS_STEP` (from 0 for the first), and
/// one behind is told the keys held, so the app can go above them.
#[tokio::test]
async fn seat_keys_cannot_jump_the_counter_past_the_next_steps() {
    let (state, _db) = gk_relay_state(None).await;
    let (mut c, info) = register(&state, "kim").await;
    let ik = real_identity(&state, info.id).await;
    let [a, b, t, d] = [(); 4].map(|_| SeatPair::generate().public());
    let step = crate::accounts::gk::SEAT_KEYS_STEP;
    let skips = |out: &AccountReply| {
        matches!(out, AccountReply::Error { request, reason }
            if request == "SeatKeysPublish" && reason.contains("skip"))
    };
    // The first keys too: at most a step above 0
    let out = ask(&mut c, publish(&ik, info.id, u32::MAX, 100, &t)).await;
    assert!(skips(&out), "{out:?}");
    let out = ask(&mut c, publish(&ik, info.id, 1, 100, &a)).await;
    assert!(
        matches!(out, AccountReply::SeatKeysStored { n: 1 }),
        "{out:?}"
    );
    for n in [1_000_000, u32::MAX, 2 + step] {
        let out = ask(&mut c, publish(&ik, info.id, n, 200, &t)).await;
        assert!(skips(&out), "{n}: {out:?}");
    }
    let relay = state.accounts.clone().unwrap();
    let held = crate::accounts::gk::seat_keys(relay.store(), &info.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held.n, 1, "the jumps are not held");
    // A thief's keys at the most it can step: the account's own device, behind, is told
    // them, endorsed, and goes above them
    let out = ask(&mut c, publish(&ik, info.id, 1 + step, 300, &t)).await;
    assert!(
        matches!(out, AccountReply::SeatKeysStored { n } if n == 1 + step),
        "{out:?}"
    );
    let out = ask(&mut c, publish(&ik, info.id, 2, 300, &b)).await;
    assert!(
        behind(&out, &ik, info.id)
            .is_some_and(|(n, k)| n == 1 + step && k.tag_kem() == t.tag_kem()),
        "{out:?}"
    );
    let out = ask(&mut c, publish(&ik, info.id, 2 + step, 400, &d)).await;
    assert!(
        matches!(out, AccountReply::SeatKeysStored { n } if n == 2 + step),
        "{out:?}"
    );
}

/// Plan 2d: old seat keys offered again are refused. An identity reset wipes the
/// counter that rule reads, so a device still on the old identity could publish at a
/// higher one and seat the account under keys its new devices cannot open: only keys
/// the account's identity now endorsed are held, and none for another account.
#[tokio::test]
async fn seat_keys_another_identity_endorsed_are_refused_whatever_their_counter() {
    let (state, _db) = gk_relay_state(None).await;
    let (mut c, info) = register(&state, "kim").await;
    let old = real_identity(&state, info.id).await;
    let new = real_identity(&state, info.id).await;
    let keys = SeatPair::generate().public();
    for m in [
        publish(&old, info.id, 8, 100, &keys),
        publish(&new, [7; 16], 8, 100, &keys),
    ] {
        let out = ask(&mut c, m).await;
        assert!(
            matches!(&out, AccountReply::Error { request, reason }
                if request == "SeatKeysPublish" && reason.contains("not your identity's")),
            "{out:?}"
        );
    }
    let relay = state.accounts.clone().unwrap();
    assert!(crate::accounts::gk::seat_keys(relay.store(), &info.id)
        .await
        .unwrap()
        .is_none());
    let out = ask(&mut c, publish(&new, info.id, 1, 100, &keys)).await;
    assert!(
        matches!(out, AccountReply::SeatKeysStored { n: 1 }),
        "{out:?}"
    );
}

/// Plan 2g: the group key's floor pages (`gkf.N`, `gkc.N`) are a namespace of their own,
/// read one at a time and never in the sign-in frame. l4f adds up all three namespaces of
/// an account against the quota: the vault keeps its 56 KiB, the pins theirs, and the
/// floors take what is left, so a full set of either never blocks a vault write.
#[tokio::test]
async fn the_floor_pages_have_their_own_namespace_and_the_three_share_the_quota() {
    let (state, _db) = gk_relay_state(Some(3)).await;
    let (mut c, info) = register(&state, "kim").await;
    for mut s in state.sessions.iter_mut() {
        s.account_rate = RateLimiter::new(1e9, 1e9);
        s.global_rate = RateLimiter::new(1e9, 1e9);
    }
    let put = |k: &str, v: Vec<u8>, expect: i64| {
        ClientMessage::Account(AccountRequest::VaultPut {
            k: k.into(),
            v,
            expect,
        })
    };
    let full = vec![7u8; 48 * 1024];
    for n in 0..56 {
        let out = ask(&mut c, put(&format!("pins.{n}"), full.clone(), 0)).await;
        assert!(
            matches!(out, AccountReply::VaultStored { .. }),
            "{n}: {out:?}"
        );
    }
    // 3 MiB less the vault's 56 KiB and the pins' 56 pages: six pages of floors
    for k in ["gkf.0", "gkf.15", "gkc.0", "gkc.1", "gkc.2", "gkc.31"] {
        let out = ask(&mut c, put(k, full.clone(), 0)).await;
        assert!(
            matches!(out, AccountReply::VaultStored { .. }),
            "{k}: {out:?}"
        );
    }
    let out = ask(&mut c, put("gkc.3", full.clone(), 0)).await;
    assert!(
        matches!(&out, AccountReply::Error { reason, .. } if reason.contains("full")),
        "{out:?}"
    );
    let out = ask(&mut c, put("item.big", full.clone(), 0)).await;
    assert!(matches!(out, AccountReply::VaultStored { .. }), "{out:?}");
    for k in ["gkf.16", "gkc.32", "gkf.01", "gkc.x"] {
        let out = ask(&mut c, put(k, vec![1], 0)).await;
        assert!(matches!(out, AccountReply::Error { .. }), "{k}: {out:?}");
    }
    let page = ClientMessage::Account(AccountRequest::VaultPage { k: "gkc.31".into() });
    let AccountReply::VaultPageFound { blob: Some(b), .. } = ask(&mut c, page).await else {
        panic!("a page");
    };
    assert_eq!(b.v.len(), 48 * 1024);
    let relay = state.accounts.clone().unwrap();
    let id = l4f_accounts::model::AccountId(info.id);
    assert!(relay
        .vault(id)
        .await
        .unwrap()
        .iter()
        .all(|b| !b.k.starts_with("gk")));
    assert_eq!(
        relay
            .store()
            .blob_count(id, crate::accounts::GK_NS)
            .await
            .unwrap(),
        6
    );
}

/// Plan 2i/1h: with the switch off the group key's writes are refused in so many words,
/// and the kept reads are served as ever.
#[tokio::test]
async fn with_the_switch_off_only_the_kept_reads_are_served() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    assert!(!state.gk.on);
    let (mut c, _) = register(&state, "kim").await;
    let keys = SeatPair::generate().public();
    let start = AccountRequest::EpochChainStart {
        conv: "c:hall".into(),
        epoch: 1 << 22,
        self_wrap: vec![1; 80],
        link: None,
        group: "c:hall".into(),
        gen: [1; 16],
        gk_epoch: 1,
        sealed: vec![2; 80],
        last: true,
    };
    for (name, m) in [
        (
            "SeatKeysPublish",
            publish(
                &voipc_crypto::generate_identity_key_pair(),
                [1; 16],
                1,
                100,
                &keys,
            ),
        ),
        (
            "SelfRowPut",
            ClientMessage::Account(AccountRequest::SelfRowPut { rows: vec![] }),
        ),
        ("EpochChainStart", ClientMessage::Account(start)),
    ] {
        let out = ask(&mut c, m).await;
        assert!(
            matches!(&out, AccountReply::Error { request, reason }
                if request == name && reason.contains("does not use the group key")),
            "{out:?}"
        );
    }
    let keys = ClientMessage::Account(AccountRequest::EpochChainKeys {
        conv: "c:hall".into(),
        chains: vec![],
    });
    assert!(matches!(
        ask(&mut c, keys).await,
        AccountReply::Error { reason, .. } if reason == "not a conversation of yours"
    ));
    let list = ClientMessage::Account(AccountRequest::SelfRowsList {
        after: None,
        limit: 16,
    });
    assert!(matches!(
        ask(&mut c, list).await,
        AccountReply::SelfRows { rows, next: None } if rows.is_empty()
    ));
}
