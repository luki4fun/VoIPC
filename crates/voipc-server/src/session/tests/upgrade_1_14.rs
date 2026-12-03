use super::*;
use voipc_crypto::group_key::{GroupKind, SignedHeader};
use voipc_protocol::gk::EpochRef;

/// Each table migrations 0013 and 0014 made, with rows in the 1.14.0 fixture.
const FIXTURE_1_14_TABLES: &[&str] = &[
    "voipc_gk_groups",
    "voipc_gk_gens",
    "voipc_gk_headers",
    "voipc_gk_seats",
    "voipc_gk_lists",
    "voipc_gk_vids",
    "voipc_gk_names",
    "voipc_gk_welcomes",
    "voipc_gk_rows",
    "voipc_gk_seals",
    "voipc_gk_keyring",
    "voipc_gk_krk",
    "voipc_gk_pending",
    "voipc_gk_exits",
    "voipc_gk_holders",
    "voipc_gk_chains",
    "voipc_log_kems",
    "voipc_gk_self",
    "voipc_gk_seatkeys",
    "voipc_gk_eager",
    "voipc_gk_exit_asks",
];

async fn count(relay: &crate::accounts::Relay, sql: &str) -> i64 {
    crate::accounts::raw(relay, sql).await.unwrap()
}

fn rows(state: &ServerState) -> &crate::accounts::Relay {
    state.accounts.as_ref().unwrap()
}

fn unhex<const N: usize>(v: &serde_json::Value) -> [u8; N] {
    hex::decode(v.as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

async fn ask(c: &mut Client, r: AccountRequest) -> AccountReply {
    c.send(&ClientMessage::Account(r)).await;
    let m = c
        .expect("an answer", |m| {
            matches!(m, ServerMessage::Account(r) if !matches!(
                r,
                AccountReply::LogNews { .. } | AccountReply::LogPending { .. } | AccountReply::Info(_)
            ))
        })
        .await;
    let ServerMessage::Account(r) = m else {
        unreachable!()
    };
    r
}

/// An accounts database as 1.14.0 left it (tests/fixtures/1.14.0, written once by 1.14's
/// own code, see its README): it opens at migration 0014 with nothing to apply, every table
/// 0013 and 0014 made keeps its rows, and the group key starts on the same incarnation.
/// bob signs in with his password: his vault's seat keys and kept key are the ones the
/// relay holds, and the relay serves him the channel's kept posts on their gk chains, the
/// chains' seals, his self-rows and a past epoch he sat in. The group's actor, started by
/// his follow, sweeps the commit a stop left begun and enters the exit asked ahead of it.
#[tokio::test]
async fn a_1_14_accounts_database_opens_signs_in_and_serves_what_the_group_key_keeps() {
    use voipc_crypto::group_key::{Endorsement, MemberId, Origin, SeatKeys, ITEM_SEAT_KEM};
    use voipc_crypto::log::{kem_endorsed, KeptKeys};
    use voipc_crypto::sync::ITEM_KEPT;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/1.14.0");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("accounts.json")).unwrap()).unwrap();
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-upgrade-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    std::fs::copy(dir.join("voipc.db"), &db.0).unwrap();
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    config.group_key = true;
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    assert_eq!(hex::encode(relay.relay_id), meta["relay_id"]);
    // At 0014, nothing applied by this start
    let applied = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_migrations WHERE success";
    assert_eq!(count(&relay, applied).await, 14);
    let newest = "SELECT CAST(MAX(version) AS BIGINT) FROM voipc_migrations";
    assert_eq!(count(&relay, newest).await, 14);
    for t in FIXTURE_1_14_TABLES {
        let n = count(&relay, &format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {t}")).await;
        assert_eq!(Some(n), meta["tables"][t].as_i64(), "{t}");
    }
    // 0014's columns, as 1.14 left them
    let forced = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_holders WHERE NOT forced";
    assert_eq!(
        Some(count(&relay, forced).await),
        meta["tables"]["voipc_gk_holders"].as_i64()
    );
    let back = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_groups WHERE moved_back IS NULL AND eager_after IS NULL";
    assert_eq!(count(&relay, back).await, 1);
    let owed = "SELECT CAST(COALESCE(SUM(gk_rows), 0) AS BIGINT) FROM voipc_pending";
    assert!(count(&relay, owed).await >= 0);
    let inc = crate::accounts::gk::gk_start(&store, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        hex::encode(inc),
        meta["gk_incarnation"],
        "the same incarnation"
    );

    // The channel, as channels.json names it; the key on
    let hall = crate::channels::ChannelEntry {
        name: "hall".into(),
        text: true,
        uid: Some("k2hall".into()),
        ..Default::default()
    };
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        vec![hall],
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);
    state.gk.attach(store, inc);
    let conv = meta["conv"].as_str().unwrap().to_string();
    let channel = {
        let channels = state.channels.read().await;
        let (id, c) = channels
            .iter()
            .find(|(_, c)| c.info.name == "hall")
            .unwrap();
        assert_eq!(c.log_conv, conv);
        *id
    };

    // bob signs in: his vault's keys are the ones the relay holds
    let (mut bob, b, signed) = sign_in_password(&state, "bob").await;
    assert_eq!(hex::encode(b.id), meta["bob"]);
    assert_eq!(
        hex::encode(signed.identity.public_key().serialize()),
        meta["bob_identity"]
    );
    let seat = signed
        .vault
        .open_item(&signed.blobs, ITEM_SEAT_KEM)
        .unwrap();
    let seat = SeatKeys::from_bytes(&seat.payload).expect("item.seat_kem reads");
    let kept = signed.vault.open_item(&signed.blobs, ITEM_KEPT).unwrap();
    let kept = KeptKeys::from_bytes(&kept.payload).expect("item.kept reads");
    let public = seat.pair.public();
    let e = Endorsement::sign(
        &signed.identity,
        Origin::VaultSeat,
        MemberId::Account(b.id),
        seat.n,
        seat.made,
        &public,
    )
    .unwrap();
    let again = AccountRequest::SeatKeysPublish {
        kem: public.kem_bytes().into(),
        dh: public.dh_bytes().into(),
        n: seat.n,
        made: seat.made,
        sig: e.sig.to_vec(),
    };
    let r = ask(&mut bob, again).await;
    assert!(
        matches!(r, AccountReply::SeatKeysStored { n } if n == seat.n),
        "the relay holds these seat keys already: {r:?}"
    );
    let alice: [u8; 16] = unhex(&meta["alice"]);
    bob.send(&ClientMessage::Account(AccountRequest::LogKeys {
        accounts: vec![alice, b.id],
    }))
    .await;
    let ServerMessage::Account(AccountReply::KeptKems { keys: kems }) =
        bob.expect("kems", |m| reply(m).is_some()).await
    else {
        panic!("the kept keys first")
    };
    let ServerMessage::Account(AccountReply::LogKeysFound { keys: found }) =
        bob.expect("keys", |m| reply(m).is_some()).await
    else {
        panic!("then the log keys")
    };
    assert_eq!(kems.len(), 2);
    for k in &kems {
        let f = found.iter().find(|f| f.account == k.account).unwrap();
        assert!(kem_endorsed(&f.identity, &k.account, &k.kem, &k.sig));
    }
    let mine = kems.iter().find(|k| k.account == b.id).unwrap();
    assert_eq!(
        mine.kem,
        kept.kem_public(),
        "item.kept is the kept key the relay holds"
    );

    // The channel's kept posts, their gk chains' seals, bob's self-rows
    let AccountReply::ChainPage { entries, .. } = ask(
        &mut bob,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await
    else {
        panic!("no chain page")
    };
    let want = meta["entries"].as_array().unwrap();
    assert_eq!(entries.len(), want.len());
    for (e, w) in entries.iter().zip(want) {
        assert_eq!(Some(e.seq), w["seq"].as_i64());
        assert_eq!(hex::encode(e.sender), w["sender"]);
        assert_eq!(Some(e.epoch as u64), w["epoch"].as_u64());
        assert_eq!(hex::encode(&e.ct), w["ct"]);
    }
    let chains = entries.iter().map(|e| (e.sender, e.epoch >> 1)).collect();
    let AccountReply::EpochChainKeys { keys, .. } = ask(
        &mut bob,
        AccountRequest::EpochChainKeys {
            conv: conv.clone(),
            chains,
        },
    )
    .await
    else {
        panic!("no seals")
    };
    let want = meta["chain_keys"].as_array().unwrap();
    assert_eq!(keys.len(), want.len());
    for (k, w) in keys.iter().zip(want) {
        assert_eq!(hex::encode(k.owner), w["owner"]);
        assert_eq!(Some(k.chain as u64), w["chain"].as_u64());
        assert_eq!(Some(k.index as u64), w["index"].as_u64());
        assert_eq!(k.group, w["group"]);
        assert_eq!(hex::encode(k.gen), w["gen"]);
        assert_eq!(Some(k.epoch as u64), w["epoch"].as_u64());
        assert_eq!(hex::encode(&k.sealed), w["sealed"]);
    }
    let AccountReply::SelfRows { rows: got, .. } = ask(
        &mut bob,
        AccountRequest::SelfRowsList {
            after: None,
            limit: 500,
        },
    )
    .await
    else {
        panic!("no self-rows")
    };
    let want = meta["bob_self_rows"].as_array().unwrap();
    assert_eq!(got.len(), want.len());
    for (r, w) in got.iter().zip(want) {
        assert_eq!(r.group, w["group"]);
        assert_eq!(hex::encode(r.gen), w["gen"]);
        assert_eq!(Some(r.seed as u64), w["seed"].as_u64());
        assert_eq!(hex::encode(r.sk), w["sk"]);
        assert_eq!(hex::encode(r.sx), w["sx"]);
        assert_eq!(Some(r.kind as u64), w["kind"].as_u64());
        assert_eq!(hex::encode(&r.sealed), w["sealed"]);
    }

    // bob follows the channel: the group starts from its store, and answers a past epoch
    // he sat in from its headers and his seat's rows
    bob.send(&ClientMessage::JoinTextChannels {
        channels: vec![channel],
        quiet: vec![],
    })
    .await;
    bob.expect("TextJoined", text_joined(channel)).await;
    let gen: [u8; 16] = unhex(&meta["gen"]);
    let epoch = meta["epoch"].as_u64().unwrap() as u32;
    bob.send(&ClientMessage::EpochFetch {
        group: conv.clone(),
        have: None,
        at: vec![EpochRef { gen, epoch }],
        seat: None,
    })
    .await;
    let mut past = None;
    while past.is_none() {
        let m = bob
            .expect("the past answer", |m| {
                matches!(
                    m,
                    ServerMessage::EpochIn { .. } | ServerMessage::EpochRefused { .. }
                )
            })
            .await;
        match m {
            ServerMessage::EpochIn { piece, .. } if piece.past.is_some() => past = Some(piece),
            ServerMessage::EpochIn { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    let past = past.unwrap();
    assert_eq!(past.past, Some(EpochRef { gen, epoch }));
    // Every header it carries is the group's, signed, of the generation, and one is the epoch's
    let headers: Vec<_> = past
        .chain
        .iter()
        .chain(past.walk.iter().chain(&past.head).map(|l| &l.header))
        .chain(&past.opening)
        .chain(&past.own_join)
        .map(|h| {
            SignedHeader::decode(&h.body, &h.sig, GroupKind::Text, &conv)
                .expect("a header the group signed")
                .header()
                .clone()
        })
        .collect();
    assert!(headers.iter().all(|h| h.gen == gen));
    assert!(headers.iter().any(|h| h.epoch == epoch), "{headers:?}");
    assert!(
        past.seat.is_some() || past.seal.is_some(),
        "his seat's way to the epoch's key"
    );

    // The commit a stop left begun is swept, and the exit asked ahead is entered
    let exits = meta["tables"]["voipc_gk_exits"].as_i64().unwrap();
    let mut settled = false;
    for _ in 0..500 {
        let pending = count(
            rows(&state),
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_pending",
        )
        .await;
        let asks = count(
            rows(&state),
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_exit_asks",
        )
        .await;
        let now = count(
            rows(&state),
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_exits",
        )
        .await;
        if pending == 0 && asks == 0 && now == exits + 1 {
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(settled, "the orphan swept, the exit ask entered");
}
