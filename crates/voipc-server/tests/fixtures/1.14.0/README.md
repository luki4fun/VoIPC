# 1.14.0 relay data (upgrade fixture)

Written on 2026-11-30 by **1.14.0's own relay code**: the working tree at `8bac2ab` (tag
`v1.14.0-rc.2`) with the fixes merged after it, whose code 1.14.0 is (they change no on-disk
format). Never regenerated.

| File | Written by (1.14.0) | Checked in |
|---|---|---|
| `voipc.db` | the test below: a relay with accounts and the group key on, text channel `c:k2hall` kept under it. kim's desktop holds its keys; alice and bob sign up with a password over a real session and run the app's own `AccountSync` and `GroupKeying`; three accounts keep the log only (one leaves it: an opening). alice keeps a post on a gk chain, the channel gets a gate (an opening, then gated Joins with their names), bob keeps a post on a gk chain in the gated epoch, and a newcomer is seated by a gated Join. Then the keyholder goes: crowd1's exit waits for a head (`voipc_gk_exits`) and a newcomer's eager seat waits (`voipc_gk_eager`). Last, what a relay that stopped part way leaves: a commit begun and never finished (`voipc_gk_pending`, by `begin_commit`) and crowd2's log leave asked ahead of the group's actor (`voipc_gk_exit_asks`, by `put_exit_asks`). Then `VACUUM INTO` | `src/session_tests.rs` `upgrade_1_14::a_1_14_accounts_database_opens_signs_in_and_serves_what_the_group_key_keeps` |
| `accounts.json` | what the test needs: ids and identities, the gk incarnation, the generation and epoch bob reads, the kept entries, their chains' seals and bob's self-rows as the relay served them before the copy, and the rows of each table migrations 0013 and 0014 made | the same test |

The relay's key is the tests' fixed `[9; 32]` (`Relay::open_with`), so there is no key file; the
0.12.0 fixture covers loading one. The account password is `correct horse battery`. Every row is real
group-key state made by the relay's and the apps' own code, but two: the pending commit (a row with
no material, as a stop right after `begin_commit` leaves it) and the exit ask, both written by the
relay's own store functions rather than reached by a live run, because they last only for the
moment of a stop. The test checks that the next start sweeps the one and enters the other.

What the test checks: the database opens at migration 0014 with nothing to apply; each of the 21
tables 0013 and 0014 made holds its rows, and 0014's columns (`forced`, `eager_after`,
`moved_back`) and 0013's `voipc_pending.gk_rows` read; the group key starts on the same
incarnation (no new generation); bob signs in with his password, and his vault's `item.seat_kem`
is the seat keys the relay holds (published again, they are "held already") and his `item.kept` the
kept key it hands out (endorsed by his identity); the relay serves him both kept posts on their gk
chains byte for byte, the chains' seals, his self-rows, and, once he follows the channel, a past
epoch he sat in, with headers the group signed; and the group's actor, started by his follow,
sweeps the commit and enters the exit.

The channel is `channels.json`'s text channel with `uid = "k2hall"` (the test passes it in), as a
relay's file channel is; its log is `c:k2hall`.

## How it was made

This test was appended to `src/gk_e2e_k2.rs` (its `World`: the relay's real accounts and `gk`
code, the apps' real `voipc_crypto` code, a keyholder on a task of its own), with
`gk_e2e_tests.rs`'s `Holder::desktop` made `pub(super)` for it, run once with
`VOIPC_FIXTURE_DIR=$PWD/tests/fixtures/1.14.0 cargo test -p voipc-server --bin voipc-server write_1_14_fixture -- --ignored`,
then removed, and both files put back as they were.

```rust
/// Temporary: writes crates/voipc-server/tests/fixtures/1.14.0/ (see its README), then removed.
#[tokio::test]
#[ignore]
async fn write_1_14_fixture() {
    use crate::config::{AccountsConfig, AccountsMode, RegistrationMode, ServerConfig};
    use crate::gk::group::cause;
    use voipc_crypto::account::{Method, SignIn, Step};
    use voipc_protocol::types::{AccountInfo, PreKeyBundleData};
    let out = std::path::PathBuf::from(std::env::var("VOIPC_FIXTURE_DIR").expect("VOIPC_FIXTURE_DIR"));
    std::fs::create_dir_all(&out).unwrap();

    /// Signs `name` up with the password over a real session, as the app does (session_tests.rs
    /// `register_with`, `drive`).
    async fn sign_up(state: &Arc<ServerState>, name: &str) -> (AccountInfo, SignedIn) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let password = zeroize::Zeroizing::new("correct horse battery".to_string());
        let (mut m, first) = SignIn::start(
            name,
            Method::Register { password, invite: None },
            PROTOCOL_VERSION,
            voipc_protocol::codec::APP_VERSION,
        );
        m.bind(voipc_crypto::bind::Binding::Tls([0x5a; 32]));
        let (mut stream, server) = tokio::io::duplex(1 << 20);
        let (media_tx, _media_rx) = tokio::sync::mpsc::channel(8);
        let (sid_tx, _sid_rx) = tokio::sync::oneshot::channel();
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let handler = tokio::spawn(crate::session::handle_connection(
            server,
            "raw".into(),
            ip,
            media_tx,
            sid_tx,
            state.clone(),
            Some([0x5a; 32]),
        ));
        let wire = |m: &ClientMessage| voipc_protocol::codec::encode_client_msg(m).unwrap();
        stream.write_all(&wire(&first)).await.unwrap();
        let mut buf = bytes::BytesMut::new();
        let info = loop {
            let msg = loop {
                if let Some(p) = voipc_protocol::codec::try_decode_frame(&mut buf).unwrap() {
                    break voipc_protocol::codec::decode_server_msg(&p).unwrap();
                }
                assert!(stream.read_buf(&mut buf).await.unwrap() > 0, "closed");
            };
            if let ServerMessage::Authenticated { account: Some(info), .. } = &msg {
                break info.clone();
            }
            for step in m.on_message(&msg).unwrap() {
                match step {
                    Step::Send(out) => stream.write_all(&wire(&out)).await.unwrap(),
                    Step::Keys => {
                        let ik = m.identity().unwrap().public_key().serialize().to_vec();
                        let b = PreKeyBundleData {
                            registration_id: 1,
                            device_id: 1,
                            identity_key: ik,
                            signed_prekey_id: 1,
                            signed_prekey: vec![0u8; 33],
                            signed_prekey_signature: vec![0u8; 64],
                            prekeys: Vec::new(),
                            kyber_prekey_id: 1,
                            kyber_prekey: vec![0u8; 1569],
                            kyber_prekey_signature: vec![0u8; 64],
                        };
                        stream.write_all(&wire(&m.keys(b))).await.unwrap();
                    }
                    Step::Ignore => {}
                    _ => panic!("not a sign-up step"),
                }
            }
        };
        drop(stream);
        let _ = handler.await;
        (info, m.finish().unwrap())
    }

    /// An account that keeps the log and follows nothing live (`World::crowd`, by name).
    async fn newcomer(w: &mut World, name: &str) -> ([u8; 16], UserId) {
        let id = AccountId::new();
        w.relay()
            .store()
            .create_user(
                &NewUser {
                    id,
                    username: name.into(),
                    display_name: name.into(),
                    email_pending: None,
                    password_hash: None,
                    created_at: l4f_accounts::util::now(),
                },
                None,
            )
            .await
            .unwrap();
        let ik = generate_identity_key_pair();
        w.relay()
            .set_identity(id, &ik.public_key().serialize())
            .await
            .unwrap();
        let keys = voipc_crypto::group_key::SeatKeys::generate(1, wall_ms() / 1000);
        let public = keys.pair.public();
        let e = Endorsement::sign(&ik, Origin::VaultSeat, MemberId::Account(id.0), keys.n, keys.made, &public)
            .unwrap();
        let published = db::SeatKeys {
            n: keys.n,
            kem: public.kem_bytes().into(),
            dh: public.dh_bytes().into(),
            made: e.made,
            sig: e.sig.to_vec(),
            published: wall_ms(),
        };
        assert!(db::put_seat_keys(&w.db, &id.0, &published).await.unwrap());
        let sid = w.session(&ik, Some(id.0)).await;
        w.send(sid, ClientMessage::Account(AccountRequest::LogJoin { conv: CONV.into() }))
            .await;
        (id.0, sid)
    }

    /// `World::new`, with an account's desktop (kim's) as the keyholder in place of a guest:
    /// a gated group's seats are its accounts'.
    async fn desktop_world() -> World {
        let _ = tracing_on();
        let (db, file) = scratch_db().await;
        let inc = db::gk_start(&db, true).await.unwrap().unwrap();
        let cfg = crate::config::AccountsConfig {
            mode: crate::config::AccountsMode::Optional,
            ..Default::default()
        };
        let relay = crate::accounts::Relay::open_with(&cfg, db.clone(), &[9u8; 32])
            .await
            .unwrap();
        let mut state = ServerState::new(
            &crate::config::ServerConfig {
                group_key: true,
                ..Default::default()
            },
            crate::settings::ServerSettings::default(),
            vec![],
            "test-admin-token".into(),
        );
        state.accounts = Some(Arc::new(relay));
        let state = Arc::new(state);
        state.gk.attach(db.clone(), inc);
        crate::state::test_support::put_in_channel(&state, CHAN, &[]).await;
        {
            let mut channels = state.channels.write().await;
            let c = channels.get_mut(&CHAN).unwrap();
            c.info.text = true;
            c.info.log = CONV.into();
            c.log_conv = CONV.into();
        }
        let mut w = World {
            state,
            db,
            file,
            queues: HashMap::new(),
            holder: None,
            people: vec![],
            followers: vec![],
            last_tick: 0,
        };
        let id = AccountId::new();
        w.relay()
            .store()
            .create_user(
                &NewUser {
                    id,
                    username: "kim".into(),
                    display_name: "kim".into(),
                    email_pending: None,
                    password_hash: None,
                    created_at: l4f_accounts::util::now(),
                },
                None,
            )
            .await
            .unwrap();
        let ik = generate_identity_key_pair();
        w.relay()
            .set_identity(id, &ik.public_key().serialize())
            .await
            .unwrap();
        let keys = voipc_crypto::group_key::SeatKeys::generate(1, wall_ms() / 1000);
        let public = keys.pair.public();
        let e = Endorsement::sign(&ik, Origin::VaultSeat, MemberId::Account(id.0), keys.n, keys.made, &public)
            .unwrap();
        let published = db::SeatKeys {
            n: keys.n,
            kem: public.kem_bytes().into(),
            dh: public.dh_bytes().into(),
            made: e.made,
            sig: e.sig.to_vec(),
            published: wall_ms(),
        };
        assert!(db::put_seat_keys(&w.db, &id.0, &published).await.unwrap());
        let sid = w.session(&ik, Some(id.0)).await;
        w.follow(sid, Some(id.0));
        let h = Holder::desktop(sid, ik, id.0, 1, CONV, true);
        w.send(sid, h.volunteer()).await;
        let (tx, rx) = w.queues.get_mut(&sid).unwrap();
        let (tx, rx) = (tx.clone(), rx.take().unwrap());
        w.holder = Some(Keyholder::run(w.state.clone(), h, tx, rx));
        w
    }

    // The relay, kim's desktop the keyholder in the channel; alice and bob sign up with a
    // password on the same database (a relay with open sign-up), then their apps start on it
    let mut w = desktop_world().await;
    let cfg = AccountsConfig {
        mode: AccountsMode::Optional,
        registration: RegistrationMode::Open,
        ..Default::default()
    };
    let reg = {
        let relay = crate::accounts::Relay::open_with(&cfg, w.db.clone(), &[9u8; 32])
            .await
            .unwrap();
        let config = ServerConfig {
            group_key: false,
            accounts: cfg.clone(),
            ..Default::default()
        };
        let mut s = ServerState::new(
            &config,
            crate::settings::ServerSettings::default(),
            vec![],
            "test-admin-token".into(),
        );
        s.accounts = Some(Arc::new(relay));
        Arc::new(s)
    };
    let (ai, alice_signed) = sign_up(&reg, "alice").await;
    let (bi, bob_signed) = sign_up(&reg, "bob").await;
    let identities = (
        alice_signed.identity.public_key().serialize().to_vec(),
        bob_signed.identity.public_key().serialize().to_vec(),
    );
    let alice = w.connect(ai.id, alice_signed).await;
    w.start(alice).await;
    let bob = w.connect(bi.id, bob_signed).await;
    w.start(bob).await;
    let seated = w
        .until(20_000, |w| (0..2).all(|i| w.people[i].epoch().is_some()))
        .await;
    assert!(seated, "seated");
    w.read(alice);
    w.read(bob);
    let now = w.now();
    w.people[alice].post_live(0, "live", now);
    let crowd = w.crowd(3).await;
    assert!(w.crowd_seated(&crowd).await, "the crowd is seated by its LogJoin");
    let before = w.head();
    w.leave_log(crowd[0].1).await;
    assert!(w.opened(before, &[alice]).await, "opened by a log leave");
    w.post(alice, 1, "kept by 1.14.0", 1).await;
    // The channel gets a gate: an opening, then gated Joins with their names
    let e1 = w.head();
    w.state.gk.on_gate(CHAN, true);
    assert!(w.opened(e1, &[alice]).await, "the gate opened an epoch");
    // bob writes live first, so his app holds the head's key before his kept post
    let now = w.now();
    w.people[bob].post_live(9, "live from bob", now);
    let keyed = w.until(20_000, |w| w.people[bob].epoch() == Some(w.head())).await;
    assert!(keyed, "bob holds the head's key");
    w.post(bob, 2, "kept by 1.14.0, gated", 2).await;
    // A newcomer joins the gated group: its Join names it
    let named = newcomer(&mut w, "named").await;
    assert!(w.crowd_seated(&[named]).await, "the newcomer is seated");
    w.until(3_000, |_| false).await;
    let (gen, epoch) = {
        let e = w.people[bob].keying.current_epoch(CONV).unwrap();
        (e.gen, e.epoch)
    };

    // What the relay serves bob of it, as his app asks
    let bob_sid = w.people[bob].sid;
    let _ = w.drain(bob_sid).await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    w.send(bob_sid, ask(AccountRequest::ChainFetch { conv: CONV.into(), after: 0 }))
        .await;
    let entries = w
        .drain(bob_sid)
        .await
        .into_iter()
        .find_map(|f| match f {
            ServerMessage::Account(AccountReply::ChainPage { entries, .. }) => Some(entries),
            _ => None,
        })
        .expect("a chain page");
    assert_eq!(entries.len(), 2);
    let chains: Vec<([u8; 16], u32)> = entries
        .iter()
        // A gk chain's entries: the chain is the epoch's upper bits (sync/chains.rs `gk_parts`)
        .map(|e| (e.sender, e.epoch >> 1))
        .collect();
    w.send(bob_sid, ask(AccountRequest::EpochChainKeys { conv: CONV.into(), chains: chains.clone() }))
        .await;
    let chain_keys = w
        .drain(bob_sid)
        .await
        .into_iter()
        .find_map(|f| match f {
            ServerMessage::Account(AccountReply::EpochChainKeys { keys, .. }) => Some(keys),
            _ => None,
        })
        .expect("the chains' seals");
    assert_eq!(chain_keys.len(), 2, "{chain_keys:?}");
    w.send(bob_sid, ask(AccountRequest::SelfRowsList { after: None, limit: 500 }))
        .await;
    let self_rows = w
        .drain(bob_sid)
        .await
        .into_iter()
        .find_map(|f| match f {
            ServerMessage::Account(AccountReply::SelfRows { rows, .. }) => Some(rows),
            _ => None,
        })
        .expect("bob's self-rows");
    // The keyholder goes. What waits for one stays: crowd1's exit, a newcomer's eager seat
    let k = w.holder.take().unwrap();
    let hsid = k.holder.lock().unwrap().sid;
    k.task.abort();
    w.state.gk.on_session_end(hsid);
    w.followers.retain(|s| *s != hsid);
    w.until(1_000, |_| false).await;
    w.leave_log(crowd[1].1).await;
    let late = newcomer(&mut w, "late").await;
    w.until(2_000, |_| false).await;
    // As a relay that stopped part way leaves them: a commit begun and never finished, and
    // crowd2's log leave asked ahead of the group's actor, its exit not yet written
    db::begin_commit(&w.db, CONV).await.unwrap();
    db::put_exit_asks(&w.db, CONV, &[crowd[2].0], cause::LEAVE, w.now())
        .await
        .unwrap();

    const TABLES: &[&str] = &[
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
    let mut tables = serde_json::Map::new();
    let mut empty = vec![];
    for t in TABLES {
        let n = crate::accounts::raw(w.relay(), &format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {t}"))
            .await
            .unwrap();
        if n == 0 {
            empty.push(*t);
        }
        tables.insert(t.to_string(), n.into());
    }
    eprintln!("tables: {tables:?}");
    assert!(empty.is_empty(), "empty: {empty:?}");
    let inc = db::gk_incarnation(&w.db).await.unwrap().unwrap();
    let copy = out.join("voipc.db");
    let _ = std::fs::remove_file(&copy);
    crate::accounts::raw(w.relay(), &format!("VACUUM INTO '{}'", copy.display()))
        .await
        .unwrap();
    let meta = serde_json::json!({
        "made_by": "voipc 1.14.0 (v1.14.0-rc.2 8bac2ab with the final fixes), crates/voipc-server/src/gk_e2e_k2.rs write_1_14_fixture",
        "relay_id": hex::encode(w.relay().relay_id),
        "password": "correct horse battery",
        "gk_incarnation": hex::encode(inc),
        "conv": CONV,
        "alice": hex::encode(ai.id),
        "bob": hex::encode(bi.id),
        "alice_identity": hex::encode(&identities.0),
        "bob_identity": hex::encode(&identities.1),
        "texts": ["kept by 1.14.0", "kept by 1.14.0, gated"],
        "gen": hex::encode(gen),
        "epoch": epoch,
        "entries": entries.iter().map(|e| serde_json::json!({
            "seq": e.seq, "sender": hex::encode(e.sender), "epoch": e.epoch, "ct": hex::encode(&e.ct),
        })).collect::<Vec<_>>(),
        "chain_keys": chain_keys.iter().map(|k| serde_json::json!({
            "owner": hex::encode(k.owner), "chain": k.chain, "index": k.index, "group": k.group,
            "gen": hex::encode(k.gen), "epoch": k.epoch, "sealed": hex::encode(&k.sealed),
        })).collect::<Vec<_>>(),
        "bob_self_rows": self_rows.iter().map(|r| serde_json::json!({
            "group": r.group, "gen": hex::encode(r.gen), "seed": r.seed, "sk": hex::encode(r.sk),
            "sx": hex::encode(r.sx), "kind": r.kind, "sealed": hex::encode(&r.sealed),
        })).collect::<Vec<_>>(),
        "crowd": crowd.iter().map(|(a, _)| hex::encode(a)).collect::<Vec<_>>(),
        "named": hex::encode(named.0),
        "late": hex::encode(late.0),
        "tables": tables,
    });
    std::fs::write(out.join("accounts.json"), serde_json::to_string_pretty(&meta).unwrap() + "\n").unwrap();
}
```
