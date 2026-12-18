use super::*;
use voipc_crypto::log::{OWN_ROW_BYTES, ROW_BYTES};
use voipc_protocol::messages::{
    BucketIn, ChainAsk, ChainKeys, ChainRow, ChainSeal, OwnBucket, WrapIn,
};

const HOUR: i64 = 3600;
const DAY_MS: i64 = 86_400_000;

async fn relay_kept(window: u32, seats: u32) -> (Arc<ServerState>, TempDb, String) {
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    config.accounts.kept_window = window;
    config.accounts.kept_seats = seats;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let lounge = crate::channels::ChannelEntry {
        name: "lounge".into(),
        text: true,
        ..Default::default()
    };
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        vec![lounge],
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let log = state.channels.get_mut()[&1].info.log.clone();
    (Arc::new(state), db, log)
}

/// The wait for a seat stops someone walking out and back at will. Put out by a gate they
/// did neither, whether they were here or away, and a group restored costs nobody a thing.
#[tokio::test]
async fn a_gate_lost_and_won_back_leaves_no_wait_for_a_seat() {
    let (state, _db, log) = relay_kept(10, 256).await;
    group(&state, "crew", None, &[]).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    give(&state, aid, "crew", true).await;
    give(&state, bid, "crew", true).await;
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    let rejoin = AccountRequest::LogJoin { conv: log.clone() };

    // Online: evicted
    give(&state, bid, "crew", false).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_members").await, 1);
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_left").await, 0);
    give(&state, bid, "crew", true).await;
    lounge(&state, &mut b, &bid).await;
    let out = ask(&mut b, rejoin.clone()).await;
    assert!(matches!(out, AccountReply::LogJoined { .. }), "{out:?}");

    // Away: the pass
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .revoke_role_as_host(&ctx, AccountId(bid), "crew")
        .await
        .unwrap();
    crate::gates::prune_logs(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_members").await, 1);
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_left").await, 0);
    give(&state, bid, "crew", true).await;
    lounge(&state, &mut b, &bid).await;
    let out = ask(&mut b, rejoin).await;
    assert!(matches!(out, AccountReply::LogJoined { .. }), "{out:?}");
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_reseats").await, 0);
}

/// Signed up and holding a seat in the lounge's log.
async fn seated(state: &Arc<ServerState>, log: &str, name: &str) -> (Client, [u8; 16]) {
    let (mut c, info) = register(state, name).await;
    lounge(state, &mut c, &info.id).await;
    let out = ask(
        &mut c,
        AccountRequest::LogJoin {
            conv: log.to_string(),
        },
    )
    .await;
    assert!(matches!(out, AccountReply::LogJoined { .. }), "{out:?}");
    (c, info.id)
}

/// In the lounge, once a sign-in has done with where it puts a session: the handler
/// reaches an answer only after that.
async fn lounge(state: &Arc<ServerState>, c: &mut Client, id: &[u8; 16]) {
    ask(c, AccountRequest::LogKeys { accounts: vec![] }).await;
    into_lounge(state, id).await;
}

/// The next answer, past pushes that come whenever.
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

fn row() -> Vec<u8> {
    vec![0xAB; ROW_BYTES]
}

/// A frame at `(chain, index)`, for a test to fill in.
#[derive(Default)]
struct Frame {
    chain: u32,
    index: u32,
    self_wrap: Option<Vec<u8>>,
    step: Option<Vec<u8>>,
    link: Option<(u32, Vec<u8>)>,
    wraps: Vec<ChainRow>,
    buckets: Vec<BucketIn>,
    seals: Vec<ChainSeal>,
    last: bool,
}

impl Frame {
    fn on(chain: u32, index: u32) -> Frame {
        Frame {
            chain,
            index,
            ..Default::default()
        }
    }

    /// The first frame of a chain, which is also the last.
    fn start(chain: u32) -> Frame {
        Frame {
            chain,
            self_wrap: Some(row()),
            last: true,
            ..Default::default()
        }
    }

    fn request(self, conv: &str) -> AccountRequest {
        AccountRequest::ChainPut {
            conv: conv.to_string(),
            epoch: self.chain << 12 | self.index,
            self_wrap: self.self_wrap,
            step: self.step,
            link: self.link,
            wraps: self.wraps,
            buckets: self.buckets,
            seals: self.seals,
            last: self.last,
        }
    }
}

fn direct(recipient: [u8; 16], index: u32) -> ChainRow {
    ChainRow {
        recipient,
        index,
        wrapped: row(),
    }
}

/// A version of a bucket with `seats`, and the writer's own row.
fn bucket(id: u64, version: u32, me: [u8; 16], seats: &[[u8; 16]]) -> BucketIn {
    let mut rows = vec![WrapIn {
        recipient: me,
        wrapped: vec![0xEE; OWN_ROW_BYTES],
    }];
    rows.extend(seats.iter().map(|r| WrapIn {
        recipient: *r,
        wrapped: row(),
    }));
    BucketIn {
        bucket: id,
        version,
        list: vec![0x11; 28 + 24 * seats.len()],
        seats: rows,
        down: None,
    }
}

fn rotated(id: u64, version: u32, me: [u8; 16], seats: &[[u8; 16]], old: u32) -> BucketIn {
    BucketIn {
        down: Some((old, row())),
        ..bucket(id, version, me, seats)
    }
}

fn seal(id: u64, version: u32, index: u32) -> ChainSeal {
    ChainSeal {
        bucket: id,
        version,
        index,
        sealed: row(),
    }
}

async fn put(c: &mut Client, conv: &str, f: Frame) -> AccountReply {
    ask(c, f.request(conv)).await
}

fn stored(r: &AccountReply) -> bool {
    matches!(r, AccountReply::ChainStored { behind: false, .. })
}

fn behind(r: &AccountReply) -> bool {
    matches!(r, AccountReply::ChainStored { behind: true, .. })
}

fn refused_put(r: &AccountReply, why: &str) -> bool {
    matches!(r, AccountReply::Error { request, reason } if request == "ChainPut" && reason.contains(why))
}

async fn post(c: &mut Client, conv: &str, chain: u32, index: u32) -> AccountReply {
    ask(
        c,
        AccountRequest::LogAppend {
            conv: conv.to_string(),
            epoch: chain << 12 | index,
            ct: vec![0x55; 64],
            ttl_secs: None,
        },
    )
    .await
}

fn filed(r: &AccountReply) -> bool {
    matches!(r, AccountReply::LogAppended { .. })
}

async fn count(state: &Arc<ServerState>, sql: &str) -> i64 {
    crate::accounts::raw(state.accounts.as_ref().unwrap(), sql)
        .await
        .unwrap()
}

/// A statement that returns nothing, for a test that ages rows.
async fn run(state: &Arc<ServerState>, sql: &str) {
    crate::accounts::raw(state.accounts.as_ref().unwrap(), sql)
        .await
        .unwrap();
}

async fn sweep(state: &Arc<ServerState>) {
    crate::accounts::log::sweep::sweep(state.accounts.as_ref().unwrap())
        .await
        .unwrap();
}

/// Chain 1 sealed to one bucket holding `seats`: `alice` is ready to post at (1, 0).
async fn sealed_chain(c: &mut Client, log: &str, me: [u8; 16], seats: &[[u8; 16]]) {
    let f = Frame {
        buckets: vec![bucket(7, 0, me, seats)],
        seals: vec![seal(7, 0, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(c, log, f).await));
}

#[tokio::test]
async fn a_low_order_log_key_is_refused_at_publish() {
    use voipc_crypto::log::LogKey;
    let (state, _db, _log) = relay_kept(10, 256).await;
    let (mut c, _, signed) = register_with(&state, "alice").await;
    let publish = |logkey: Vec<u8>, sig: Vec<u8>| AccountRequest::LogKeyPublish { logkey, sig };
    let refused = |r: &AccountReply| matches!(r, AccountReply::Error { request, .. } if request == "LogKeyPublish");

    // Low order, each encoding, signed by the very identity
    let mut signing = voipc_crypto::rng();
    for u in [[0u8; 32], {
        let mut one = [0u8; 32];
        one[0] = 1;
        one
    }] {
        let mut logkey = vec![0x05];
        logkey.extend_from_slice(&u);
        let mut msg = b"voipc-logkey/v1|".to_vec();
        msg.extend_from_slice(&logkey);
        let sig = signed
            .identity
            .private_key()
            .calculate_signature(&msg, &mut signing)
            .unwrap()
            .to_vec();
        assert!(refused(&ask(&mut c, publish(logkey, sig)).await));
    }
    // Junk, and a good key with the signature of another identity
    assert!(refused(
        &ask(&mut c, publish(vec![1; 33], vec![2; 64])).await
    ));
    let key = LogKey::generate();
    let other = voipc_crypto::generate_identity_key_pair();
    assert!(refused(
        &ask(&mut c, publish(key.public(), key.endorse(&other))).await
    ));
    // The control: its own identity's
    let good = ask(&mut c, publish(key.public(), key.endorse(&signed.identity))).await;
    assert!(matches!(good, AccountReply::LogKeyStored), "{good:?}");
}

/// `publish` with a new key walks; a modified member cannot publish, leave and keep what
/// they held with nothing to say so.
#[tokio::test]
async fn a_new_log_key_and_a_leave_still_end_the_chain() {
    use voipc_crypto::log::LogKey;
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut m, info, signed) = register_with(&state, "mallory").await;
    lounge(&state, &mut m, &info.id).await;
    ask(&mut m, AccountRequest::LogJoin { conv: log.clone() }).await;
    let publish = |k: &LogKey| AccountRequest::LogKeyPublish {
        logkey: k.public(),
        sig: k.endorse(&signed.identity),
    };
    let first = LogKey::generate();
    assert!(matches!(
        ask(&mut m, publish(&first)).await,
        AccountReply::LogKeyStored
    ));
    sealed_chain(&mut a, &log, aid, &[info.id]).await;

    // A second change within the minute: each change walks every writer
    let second = LogKey::generate();
    assert!(matches!(
        ask(&mut m, publish(&second)).await,
        AccountReply::Error { .. }
    ));
    run(&state, "UPDATE voipc_logkeys SET updated_at = 0").await;
    assert!(matches!(
        ask(&mut m, publish(&second)).await,
        AccountReply::LogKeyStored
    ));
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_seats WHERE dead = TRUE").await,
        1,
        "marked, not deleted"
    );
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_seats WHERE dead = TRUE AND LENGTH(wrapped) = 0"
        )
        .await,
        1,
        "and emptied: it opens for nobody they are now"
    );

    ask(&mut m, AccountRequest::LogLeave { conv: log.clone() }).await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone == &[(info.id, 7)]),
        "{r:?}"
    );
}

/// R2 F7: a change every minute kept the whole relay walking and every writer stepping.
#[tokio::test]
async fn each_log_key_change_waits_twice_as_long_as_the_one_before() {
    use voipc_crypto::log::LogKey;
    let (state, _db, _log) = relay_kept(10, 256).await;
    let (mut m, _info, signed) = register_with(&state, "mallory").await;
    let publish = |k: &LogKey| AccountRequest::LogKeyPublish {
        logkey: k.public(),
        sig: k.endorse(&signed.identity),
    };
    assert!(matches!(
        ask(&mut m, publish(&LogKey::generate())).await,
        AccountReply::LogKeyStored
    ));
    let ago = |secs: i64| {
        format!(
            "UPDATE voipc_logkeys SET updated_at = {}",
            l4f_accounts::util::now() - secs
        )
    };
    for wait in [60, 120, 240, 480] {
        let next = LogKey::generate();
        run(&state, &ago(wait - 5)).await;
        assert!(
            matches!(
                ask(&mut m, publish(&next)).await,
                AccountReply::Error { .. }
            ),
            "{wait} s: too soon"
        );
        run(&state, &ago(wait + 5)).await;
        assert!(
            matches!(
                ask(&mut m, publish(&next)).await,
                AccountReply::LogKeyStored
            ),
            "{wait} s: long enough"
        );
    }
    // A day with no change starts it over
    for mut e in state.accounts.as_ref().unwrap().logkey_changes.iter_mut() {
        e.1 -= 86_401;
    }
    run(&state, &ago(65)).await;
    assert!(matches!(
        ask(&mut m, publish(&LogKey::generate())).await,
        AccountReply::LogKeyStored
    ));
}

#[tokio::test]
async fn a_new_log_key_brings_a_wrap_at_the_next_post() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    crate::accounts::log::walk(state.accounts.as_ref().unwrap().store(), &bid)
        .await
        .unwrap();
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: false, missing, gone, .. } if missing == &[bid] && gone.is_empty()),
        "{r:?}"
    );
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(bid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 1).await));
    // And the next new chain must rotate them out, for whoever holds the old key
    let f = Frame {
        seals: vec![seal(7, 0, 0)],
        ..Frame::start(2)
    };
    let r = put(&mut a, &log, f).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone == &[(bid, 7)]),
        "a chain sealed to a bucket someone's old key opens: {r:?}"
    );
}

#[tokio::test]
async fn a_rekey_says_new_chain_on_a_leavers_row() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let (_d, did) = seated(&state, &log, "dan").await;
    let r = post(&mut a, &log, 1, 0).await;
    let AccountReply::ChainRekey {
        new_chain: true,
        missing,
        gone,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert_eq!(gone, vec![(bid, 7)], "only that list needs reading");
    assert_eq!(missing, vec![did], "and who needs a seat");
}

/// A channel's keys go through `ChainPut` alone, and a post under an epoch is told to
/// re-read. One with no chain yet is told to start one.
#[tokio::test]
async fn a_writer_is_on_chains_from_the_first_post() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let r = post(&mut a, &log, 0, 999).await;
    assert!(
        matches!(
            &r,
            AccountReply::ChainRekey {
                new_chain: true,
                ..
            }
        ),
        "{r:?}"
    );
    let wraps = vec![WrapIn {
        recipient: aid,
        wrapped: vec![0xAB; 92],
    }];
    let r = ask(
        &mut a,
        AccountRequest::EpochPut {
            conv: log.clone(),
            epoch: 999,
            wraps,
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let r = post(&mut a, &log, 0, 999).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: false, missing, gone, .. } if missing.is_empty() && gone.is_empty()),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_direct_rows_leaver_ends_the_chain_too() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let f = Frame {
        wraps: vec![direct(bid, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone == &[(bid, 0)]),
        "named, at no bucket, so its writer forgets it named them: {r:?}"
    );
}

/// A step made an arrival's row. At the next new chain they need a seat, and so does
/// someone whose only seat is under an old key: both are said, by id.
#[tokio::test]
async fn a_new_chain_names_whoever_has_no_seat_yet() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    let (_d, did) = seated(&state, &log, "dan").await;
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid, cid])],
        seals: vec![seal(7, 0, 0)],
        wraps: vec![direct(did, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    crate::accounts::log::walk(state.accounts.as_ref().unwrap().store(), &cid)
        .await
        .unwrap();
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let r = post(&mut a, &log, 1, 0).await;
    let AccountReply::ChainRekey {
        new_chain: true,
        mut missing,
        mut gone,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    missing.sort_unstable();
    let mut want = vec![cid, did];
    want.sort_unstable();
    assert_eq!(missing, want);
    gone.sort_unstable();
    let mut want = vec![(bid, 7), (cid, 7)];
    want.sort_unstable();
    assert_eq!(gone, want);
}

/// A dead row is out of everything a reader is served.
#[tokio::test]
async fn a_dead_row_opens_nothing_and_is_served_to_nobody() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (mut c, cid) = seated(&state, &log, "cat").await;
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid])],
        seals: vec![seal(7, 0, 0)],
        wraps: vec![direct(cid, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    for who in [bid, cid] {
        crate::accounts::log::walk(state.accounts.as_ref().unwrap().store(), &who)
            .await
            .unwrap();
    }
    for reader in [&mut b, &mut c] {
        let r = ask(
            reader,
            AccountRequest::ChainFetch {
                conv: log.clone(),
                after: 0,
            },
        )
        .await;
        assert!(
            matches!(&r, AccountReply::ChainPage { entries, skipped: 1, .. } if entries.is_empty()),
            "{r:?}"
        );
        let k = &keys_of(reader, &log, aid, 1, None).await[0];
        assert!(k.direct.is_none() && k.seal.is_none() && k.seat.is_none());
    }
}

#[tokio::test]
async fn a_rejoiner_with_no_post_between_needs_no_rekey() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    run(&state, "UPDATE voipc_left SET left_at = 0").await;
    assert!(matches!(
        ask(&mut b, AccountRequest::LogJoin { conv: log.clone() }).await,
        AccountReply::LogJoined { .. }
    ));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
}

#[tokio::test]
async fn a_second_step_at_one_index_is_behind() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let step = |who: [u8; 16], index: u32| Frame {
        step: Some(row()),
        wraps: vec![direct(who, index)],
        ..Frame::on(1, index)
    };
    assert!(stored(&put(&mut a, &log, step(bid, 1)).await));
    assert!(
        behind(&put(&mut a, &log, step(cid, 1)).await),
        "insert only"
    );
    assert!(
        behind(&put(&mut a, &log, step(cid, 3)).await),
        "only top + 1"
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chain_steps").await,
        1
    );
    // And a post anywhere but the top is told to re-read
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: false, missing, gone, .. } if missing.is_empty() && gone.is_empty()),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_chain_has_at_most_128_steps() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    run(&state, "UPDATE voipc_chains SET top = 128").await;
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(bid, 129)],
        ..Frame::on(1, 129)
    };
    let r = put(&mut a, &log, f).await;
    assert!(
        refused_put(&r, "malformed") || behind(&r),
        "a writer starts a new chain here: {r:?}"
    );
}

#[tokio::test]
async fn a_lower_index_wrap_replaces_and_a_higher_one_does_not() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let idx = || "SELECT idx FROM voipc_chain_wraps";
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(bid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, idx()).await, 1);
    // No right to share, but they hold 1 already: 1 again changes nothing
    let f = Frame {
        wraps: vec![direct(bid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // With the right, a lower one replaces it
    run(&state, "UPDATE voipc_chain_wraps SET idx = 1").await;
    let sid = *state
        .account_sessions
        .get(&a_id(&state, "alice").await)
        .unwrap();
    grant_share(&state, sid).await;
    let f = Frame {
        wraps: vec![direct(bid, 0)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, idx()).await, 0, "the lowest they ever held");
    // A step later, a higher row does not undo it
    let (_c, cid) = seated(&state, &log, "cat").await;
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(bid, 2), direct(cid, 2)],
        ..Frame::on(1, 2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(
        count(
            &state,
            &format!(
                "SELECT idx FROM voipc_chain_wraps WHERE recipient = x'{}'",
                hex::encode(bid)
            )
        )
        .await,
        0
    );
}

async fn a_id(state: &Arc<ServerState>, name: &str) -> [u8; 16] {
    let relay = state.accounts.as_ref().unwrap();
    relay
        .store()
        .user_by_username(name)
        .await
        .unwrap()
        .unwrap()
        .id
        .0
}

/// As if an admin gave this session's account the privilege, in the session.
async fn grant_share(state: &Arc<ServerState>, sid: u32) {
    let mut s = state.sessions.get_mut(&sid).unwrap();
    let a = s.account.as_mut().unwrap();
    a.scopes
        .push(voipc_protocol::types::SHARE_HISTORY.to_string());
}

#[tokio::test]
async fn a_step_with_no_new_reader_is_refused() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    // Nobody at all, then someone who already holds it by a seat
    let f = Frame {
        step: Some(row()),
        ..Frame::on(1, 1)
    };
    assert!(refused_put(&put(&mut a, &log, f).await, "someone new"));
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(bid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(refused_put(&put(&mut a, &log, f).await, "someone new"));
    // The control
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(cid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
}

#[tokio::test]
async fn a_chain_is_not_newest_until_its_last_frame() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    // The first frame of a chain of several: posts stay on the old one
    let f = Frame {
        seals: vec![seal(7, 0, 0)],
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    let r = post(&mut a, &log, 2, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: false, missing, .. } if missing.is_empty()),
        "{r:?}"
    );
    // Its last frame
    let f = Frame {
        last: true,
        ..Frame::on(2, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 2, 0).await));
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(
            &r,
            AccountReply::ChainRekey {
                new_chain: false,
                ..
            }
        ),
        "the old chain takes no more: {r:?}"
    );
    // A chain number only goes up, also past one the sweep took
    assert!(behind(&put(&mut a, &log, Frame::start(2)).await));
    assert!(behind(&put(&mut a, &log, Frame::start(1)).await));
    run(&state, "DELETE FROM voipc_chains WHERE chain = 1").await;
    assert!(behind(&put(&mut a, &log, Frame::start(1)).await));
    let f = Frame {
        last: false,
        ..Frame::start(1)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    // And once finished, it takes neither bucket nor seal
    let f = Frame {
        seals: vec![seal(7, 0, 0)],
        ..Frame::on(2, 0)
    };
    assert!(behind(&put(&mut a, &log, f).await));
}

#[tokio::test]
async fn a_crash_between_rotation_and_chain_still_ends_the_chain() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    // The rotation frame lands, and the app dies before the chain's last frame
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0)],
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // Seats are at 1, the newest chain still sealed at 0, and bob's row at 0 counts
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone.contains(&(bid, 7))),
        "{r:?}"
    );
    // cat, in version 1 too, is not "missing": a row at or above the seal's version counts,
    // whichever of her rows is still there
    let AccountReply::ChainRekey { missing, .. } = r else {
        unreachable!()
    };
    assert!(missing.is_empty(), "{missing:?}");
    run(
        &state,
        &format!(
            "DELETE FROM voipc_seats WHERE version = 0 AND recipient = x'{}'",
            hex::encode(cid)
        ),
    )
    .await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, missing, .. } if missing.is_empty()),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_seal_to_an_old_version_is_behind() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0)],
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let f = Frame {
        seals: vec![seal(7, 0, 0)],
        ..Frame::on(2, 0)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    // Nor a bucket that is not there, nor above where the chain stands
    let f = Frame {
        seals: vec![seal(9, 0, 0)],
        ..Frame::on(2, 0)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    let f = Frame {
        seals: vec![seal(7, 1, 1)],
        ..Frame::on(2, 0)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    let f = Frame {
        seals: vec![seal(7, 1, 0)],
        last: true,
        ..Frame::on(2, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
}

#[tokio::test]
async fn a_new_version_must_be_a_strict_subset_of_the_last() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    let (_d, did) = seated(&state, &log, "dan").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    let mut try_version = async |f: BucketIn, chain: u32| {
        let frame = Frame {
            buckets: vec![f],
            last: false,
            ..Frame::start(chain)
        };
        put(&mut a, &log, frame).await
    };
    // The same people: version spam
    let r = try_version(rotated(7, 1, aid, &[bid, cid], 0), 2).await;
    assert!(refused_put(&r, "loses people"), "{r:?}");
    // Someone added: a bucket never grows
    let r = try_version(rotated(7, 1, aid, &[bid, did], 0), 2).await;
    assert!(refused_put(&r, "loses people"), "{r:?}");
    let r = try_version(rotated(7, 1, aid, &[bid, cid, did], 0), 2).await;
    assert!(refused_put(&r, "loses people"), "{r:?}");
    // No way down, or down to some other version
    let mut no_link = rotated(7, 1, aid, &[bid], 0);
    no_link.down = None;
    let r = try_version(no_link, 2).await;
    assert!(refused_put(&r, "way down"), "{r:?}");
    let r = try_version(rotated(7, 1, aid, &[bid], 5), 2).await;
    assert!(refused_put(&r, "way down"), "{r:?}");
    // At or below the newest
    let r = try_version(rotated(7, 0, aid, &[bid], 0), 2).await;
    assert!(behind(&r), "{r:?}");
    // The control
    let r = try_version(rotated(7, 1, aid, &[bid], 0), 2).await;
    assert!(stored(&r), "{r:?}");
    // A version comes whole: no later row in it
    let r = try_version(rotated(7, 1, aid, &[cid], 0), 2).await;
    assert!(behind(&r), "{r:?}");
}

#[tokio::test]
async fn at_most_three_new_buckets_in_a_put_unless_none_is_live() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    // A first post is all new buckets, frame after frame, none live yet
    let many = |from: u64| -> Vec<BucketIn> {
        (from..from + 4)
            .map(|i| bucket(i, 0, aid, &[bid]))
            .collect()
    };
    let f = Frame {
        buckets: many(100),
        last: false,
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let f = Frame {
        buckets: many(200),
        seals: vec![seal(100, 0, 0), seal(200, 0, 0)],
        last: true,
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // Now live: at most three
    let f = Frame {
        buckets: many(300),
        last: false,
        ..Frame::start(2)
    };
    assert!(refused_put(&put(&mut a, &log, f).await, "new buckets"));
    let f = Frame {
        buckets: (300..303).map(|i| bucket(i, 0, aid, &[bid])).collect(),
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
}

/// The attack's raid: buckets aimed at one reader, a whole quota of them. What it may
/// fetch for what it reads stays a chain's worth, whatever is in the tables.
#[tokio::test]
async fn a_writers_bucket_spam_costs_a_reader_only_the_entries_it_reads() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut w, wid) = seated(&state, &log, "wendy").await;
    let (mut v, vid) = seated(&state, &log, "victor").await;
    // A first post sealed to 40 one-seat buckets at victor, all at index 0
    let ids: Vec<u64> = (1..=40).collect();
    for part in ids.chunks(10) {
        let f = Frame {
            buckets: part.iter().map(|i| bucket(*i, 0, wid, &[vid])).collect(),
            seals: part.iter().map(|i| seal(*i, 0, 0)).collect(),
            last: false,
            self_wrap: (part[0] == 1).then(row),
            chain: 1,
            ..Default::default()
        };
        assert!(stored(&put(&mut w, &log, f).await));
    }
    let f = Frame {
        last: true,
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut w, &log, f).await));
    // More of them on a chain that holds no entry of what victor reads
    let f = Frame {
        buckets: (50..53).map(|i| bucket(i, 0, wid, &[vid])).collect(),
        seals: (50..53).map(|i| seal(i, 0, 0)).collect(),
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut w, &log, f).await));
    run(&state, "UPDATE voipc_writers SET newest_chain = 1").await;
    assert!(filed(&post(&mut w, &log, 1, 0).await));

    let page = ask(
        &mut v,
        AccountRequest::ChainFetch {
            conv: log.clone(),
            after: 0,
        },
    )
    .await;
    let AccountReply::ChainPage {
        entries, skipped, ..
    } = page
    else {
        panic!("{page:?}")
    };
    assert_eq!((entries.len(), skipped), (1, 0));
    let keys = keys_of(&mut v, &log, wid, 1, None).await;
    assert_eq!(keys.len(), 1, "one chain asked, one chain served");
    assert!(keys[0].seal.is_some() && keys[0].seat.is_some());
    let bytes = encode_server_msg(&ServerMessage::Account(AccountReply::WrapsPage {
        conv: log.clone(),
        keys,
        served: 1,
    }))
    .unwrap();
    assert!(
        bytes.len() < 512,
        "one seal and one seat, not 43: {}",
        bytes.len()
    );
}

async fn keys_of(
    c: &mut Client,
    log: &str,
    owner: [u8; 16],
    chain: u32,
    from: Option<u32>,
) -> Vec<ChainKeys> {
    let r = ask(
        c,
        AccountRequest::WrapsPage {
            conv: log.to_string(),
            asks: vec![ChainAsk { owner, chain, from }],
        },
    )
    .await;
    let AccountReply::WrapsPage {
        keys, served: 1, ..
    } = r
    else {
        panic!("{r:?}")
    };
    keys
}

#[tokio::test]
async fn rows_are_served_only_to_whom_they_were_made_for() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (mut c, cid) = seated(&state, &log, "cat").await;
    let (mut d, _) = seated(&state, &log, "dan").await;
    // bob by a seat, cat by a row of her own, dan by nothing
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid])],
        seals: vec![seal(7, 0, 0)],
        wraps: vec![direct(cid, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let k = &keys_of(&mut b, &log, aid, 1, None).await[0];
    assert!(k.seal.is_some() && k.seat.is_some() && k.direct.is_none() && k.self_wrap.is_none());
    let k = &keys_of(&mut c, &log, aid, 1, None).await[0];
    assert!(k.direct.is_some() && k.seal.is_none() && k.seat.is_none() && k.self_wrap.is_none());
    let k = &keys_of(&mut d, &log, aid, 1, None).await[0];
    assert!(k.direct.is_none() && k.seal.is_none() && k.seat.is_none() && k.self_wrap.is_none());
    let k = &keys_of(&mut a, &log, aid, 1, None).await[0];
    assert!(k.self_wrap.is_some(), "and the start to its own writer");
    // Someone who left gets nothing at all
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let r = ask(
        &mut b,
        AccountRequest::WrapsPage {
            conv: log.clone(),
            asks: vec![ChainAsk {
                owner: aid,
                chain: 1,
                from: None,
            }],
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
}

#[tokio::test]
async fn a_reader_through_a_rotation_reads_by_the_link_and_only_a_leavers_row_stays() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (mut c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0)],
        seals: vec![seal(7, 1, 0)],
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 2, 0).await));
    let rows = |who: [u8; 16], v: i32| {
        format!(
            "SELECT COUNT(*) FROM voipc_seats WHERE recipient = x'{}' AND version = {v}",
            hex::encode(who)
        )
    };
    assert_eq!(count(&state, &rows(bid, 0)).await, 1, "bob's frozen row");
    assert_eq!(count(&state, &rows(cid, 0)).await, 0, "cat's is replaced");
    assert_eq!(count(&state, &rows(cid, 1)).await, 1);
    assert_eq!(count(&state, &rows(aid, 0)).await, 0);
    // cat reads chain 1 at version 0 with her row at 1 and the link
    let k = &keys_of(&mut c, &log, aid, 1, None).await[0];
    let (seal, seat) = (k.seal.as_ref().unwrap(), k.seat.as_ref().unwrap());
    assert_eq!((seal.version, seat.0), (0, 1));
    assert_eq!(k.down.len(), 1);
    assert_eq!((k.down[0].0, k.down[0].1), (1, 0));
    // And of chain 2: nothing to walk
    let k = &keys_of(&mut c, &log, aid, 2, None).await[0];
    assert_eq!(k.seal.as_ref().unwrap().version, 1);
    assert!(k.down.is_empty());
    // A list of an older version goes with the rotation
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_bucket_lists").await,
        1
    );
    // bob, back with his old row: what he held opens, what was sealed after him does not
    run(&state, "UPDATE voipc_left SET left_at = 0").await;
    ask(&mut b, AccountRequest::LogJoin { conv: log.clone() }).await;
    let k = &keys_of(&mut b, &log, aid, 1, None).await[0];
    assert_eq!(k.seat.as_ref().map(|s| s.0), Some(0));
    let k = &keys_of(&mut b, &log, aid, 2, None).await[0];
    assert!(k.seal.is_none() && k.seat.is_none());
    let r = ask(
        &mut b,
        AccountRequest::ChainFetch {
            conv: log.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 1, .. } if entries.len() == 1),
        "{r:?}"
    );
}

/// Two ways into one chain: the one that reaches furthest down, whichever came first.
#[tokio::test]
async fn a_reader_is_served_its_lowest_index() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let f = Frame {
        step: Some(row()),
        buckets: vec![bucket(7, 0, aid, &[bid]), bucket(8, 0, aid, &[bid])],
        seals: vec![seal(7, 0, 1), seal(8, 0, 0)],
        wraps: vec![direct(bid, 1)],
        ..Frame {
            index: 1,
            ..Frame::start(1)
        }
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let k = &keys_of(&mut b, &log, aid, 1, None).await[0];
    assert_eq!(k.seal.as_ref().map(|s| (s.bucket, s.index)), Some((8, 0)));
    assert_eq!(k.steps.len(), 1, "and the walk from there");
}

/// A count reads every entry the writer kept: far from the quota, a post is not worth one.
#[tokio::test]
async fn a_post_far_from_the_quota_goes_on_the_last_count_and_a_key_write_counts_again() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    // Past the quota behind the count's back, which only a test can do
    run(&state, "UPDATE voipc_writers SET key_bytes = 1048576000").await;
    assert!(filed(&post(&mut a, &log, 1, 0).await), "no second count");
    let r = put(&mut a, &log, Frame::start(2)).await;
    assert!(refused_put(&r, "limit"), "{r:?}");
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. } if reason.contains("limit")),
        "and what follows goes by the new count: {r:?}"
    );
}

#[tokio::test]
async fn near_the_quota_every_post_is_counted() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    // 50 MB less half a megabyte, inside the margin
    run(&state, "UPDATE voipc_writers SET key_bytes = 51904512").await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    run(&state, "UPDATE voipc_writers SET key_bytes = 52428800").await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. } if reason.contains("limit")),
        "{r:?}"
    );
}

#[tokio::test]
async fn seat_rows_count_at_half_weight_and_unfinished_chains_in_full() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    let key_bytes = "SELECT key_bytes FROM voipc_writers";
    let open_bytes = "SELECT open_bytes FROM voipc_writers";
    let seats = (ROW_BYTES * 2 + OWN_ROW_BYTES) as i64;
    let list = (28 + 48) as i64;
    let rest = 2 * ROW_BYTES as i64 + list;
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid, cid])],
        seals: vec![seal(7, 0, 0)],
        last: false,
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(
        count(&state, key_bytes).await + count(&state, open_bytes).await,
        seats + rest,
        "in full while it is not finished"
    );
    let f = Frame {
        last: true,
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, key_bytes).await, seats / 2 + rest, "at half");
    assert_eq!(count(&state, open_bytes).await, 0);

    // It counts: at the quota a post and a put are refused
    run(&state, "UPDATE voipc_writers SET key_bytes = 52428800").await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. } if reason.contains("limit")),
        "{r:?}"
    );
    let r = put(&mut a, &log, Frame::start(2)).await;
    assert!(refused_put(&r, "limit"), "{r:?}");
    // The sweep brings a count back to what is there
    run(
        &state,
        "UPDATE voipc_chains SET created_at = 0 WHERE chain = 1",
    )
    .await;
    run(&state, "UPDATE voipc_writers SET last_post_hour = 0").await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 0);
    assert_eq!(
        count(
            &state,
            "SELECT COALESCE(SUM(key_bytes), 0) FROM voipc_writers"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_unfinished_chain_goes_after_an_hour() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (mut c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0), bucket(8, 0, aid, &[cid])],
        seals: vec![seal(7, 1, 0)],
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // Within the hour it is spared
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 2);
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_seats WHERE version = 1").await,
        2
    );
    assert!(count(&state, "SELECT open_bytes FROM voipc_writers").await > 0);

    run(
        &state,
        &format!(
            "UPDATE voipc_chains SET created_at = created_at - {} WHERE chain = 2",
            2 * HOUR
        ),
    )
    .await;
    run(
        &state,
        &format!("UPDATE voipc_bucket_lists SET created_at = created_at - {} WHERE version = 1 OR bucket = 8", 2 * HOUR),
    )
    .await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 1);
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_seals").await, 1);
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_seats WHERE version = 1 OR bucket = 8"
        )
        .await,
        0
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_bucket_links").await,
        0
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_bucket_lists").await,
        1
    );
    assert_eq!(
        count(&state, "SELECT open_bytes FROM voipc_writers").await,
        0
    );
    // cat's way in stayed: a chain never finished replaced nobody's row
    let k = &keys_of(&mut c, &log, aid, 1, None).await[0];
    assert!(k.seal.is_some() && k.seat.is_some());
}

#[tokio::test]
async fn leaving_and_rejoining_does_not_force_chains_faster_than_the_wait() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    let rejoin = AccountRequest::LogJoin { conv: log.clone() };
    let waits = |r: &AccountReply| matches!(r, AccountReply::Error { request, reason } if request == "LogJoin" && reason.contains("later"));

    // Holding a key: leave, and the seat waits 10 minutes
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    assert!(waits(&ask(&mut b, rejoin.clone()).await));
    run(
        &state,
        &format!("UPDATE voipc_left SET left_at = left_at - {}", 9 * 60),
    )
    .await;
    assert!(waits(&ask(&mut b, rejoin.clone()).await));
    run(
        &state,
        &format!("UPDATE voipc_left SET left_at = left_at - {}", 61),
    )
    .await;
    assert!(matches!(
        ask(&mut b, rejoin.clone()).await,
        AccountReply::LogJoined { .. }
    ));
    // Again, doubled
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    run(
        &state,
        &format!("UPDATE voipc_left SET left_at = left_at - {}", 11 * 60),
    )
    .await;
    assert!(waits(&ask(&mut b, rejoin.clone()).await), "20 minutes now");
    run(
        &state,
        &format!("UPDATE voipc_left SET left_at = left_at - {}", 10 * 60),
    )
    .await;
    assert!(matches!(
        ask(&mut b, rejoin.clone()).await,
        AccountReply::LogJoined { .. }
    ));
    // Per account, across logs
    assert_eq!(count(&state, "SELECT strikes FROM voipc_reseats").await, 2);
    // A silent follow waits the same
    ask(&mut b, AccountRequest::LogLeave { conv: log.clone() }).await;
    let r = ask(
        &mut b,
        AccountRequest::LogJoinMany {
            convs: vec![log.clone()],
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { joined, refused } if joined.is_empty() && *refused == [log.clone()]),
        "{r:?}"
    );
    // A person who left holding nothing never waits
    let (mut c, _) = seated(&state, &log, "cat").await;
    ask(&mut c, AccountRequest::LogLeave { conv: log.clone() }).await;
    assert!(matches!(
        ask(&mut c, rejoin.clone()).await,
        AccountReply::LogJoined { .. }
    ));
}

#[tokio::test]
async fn a_deleted_accounts_chain_ends_at_the_next_post() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut d, info, _) = register_with(&state, "dora").await;
    lounge(&state, &mut d, &info.id).await;
    ask(&mut d, AccountRequest::LogJoin { conv: log.clone() }).await;
    sealed_chain(&mut a, &log, aid, &[info.id]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    password_again(&mut d, &state, "dora").await;
    d.send(&ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: Vec::new(),
        totp: None,
        recovery_code: None,
    }))
    .await;
    d.expect("deleted", |m| {
        matches!(m, ServerMessage::Account(AccountReply::AccountDeleted))
    })
    .await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_tombstones").await,
        1
    );
    // The row stays, marked: nothing else says this chain has to end
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_seats WHERE dead = TRUE AND LENGTH(wrapped) = 0"
        )
        .await,
        1
    );
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone == &[(info.id, 7)]),
        "{r:?}"
    );
    // A sweep before that post changes nothing
    sweep(&state).await;
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(
            &r,
            AccountReply::ChainRekey {
                new_chain: true,
                ..
            }
        ),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_deleted_accounts_frozen_rows_go_with_the_sweep() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut d, did) = seated(&state, &log, "dora").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[did, cid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    // dora leaves, and alice's next chain leaves a frozen row naming her
    ask(&mut d, AccountRequest::LogLeave { conv: log.clone() }).await;
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0)],
        seals: vec![seal(7, 1, 0)],
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let frozen = format!(
        "SELECT COUNT(*) FROM voipc_seats WHERE recipient = x'{}'",
        hex::encode(did)
    );
    assert_eq!(count(&state, &frozen).await, 1);

    // Her account goes while chain 1 still holds its entry, and only a tombstone finds it
    run(
        &state,
        &format!(
            "INSERT INTO voipc_tombstones (account, at) VALUES (x'{}', 1)",
            hex::encode(did)
        ),
    )
    .await;
    sweep(&state).await;
    assert_eq!(count(&state, &frozen).await, 0, "out of a copy from now on");
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_tombstones").await,
        0,
        "no row names it now"
    );
}

#[tokio::test]
async fn a_tombstone_waits_for_a_chain_that_still_says_to_end() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_d, did) = seated(&state, &log, "dora").await;
    sealed_chain(&mut a, &log, aid, &[did]).await;
    let stone = format!(
        "INSERT INTO voipc_tombstones (account, at) VALUES (x'{}', 1)",
        hex::encode(did)
    );
    run(&state, &stone).await;
    sweep(&state).await;
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_seats WHERE version = 0 AND LENGTH(wrapped) = 60"
        )
        .await,
        1,
        "the newest chain's row stays until it has done its work"
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_tombstones").await,
        1
    );
}

/// Entries aged by hand: `(server_at, keep_until)` in ms from now.
async fn entry(
    state: &Arc<ServerState>,
    conv: &str,
    who: [u8; 16],
    epoch: u32,
    at: i64,
    until: i64,
) {
    let now = l4f_accounts::util::now() * 1000;
    run(
        state,
        &format!(
            "INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct)
                 VALUES ('{conv}', x'{}', {epoch}, {}, {}, x'00')",
            hex::encode(who),
            now + at,
            now + until
        ),
    )
    .await;
}

#[tokio::test]
async fn a_flood_that_expires_leaves_older_posts_open() {
    let (state, _db, log) = relay_kept(3, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut f, fid) = seated(&state, &log, "flo").await;
    // Alice's chain: three posts well past the grace, a full window of them
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    for _ in 0..3 {
        entry(&state, &log, aid, 1 << 12, -10 * DAY_MS, 300 * DAY_MS).await;
    }
    assert!(stored(&put(&mut f, &log, Frame::start(1)).await));
    // A flood past the grace and alive now, on timers: settled, and gone within it
    for _ in 0..6 {
        entry(&state, &log, fid, 1 << 12, -5 * DAY_MS, HOUR * 1000).await;
    }
    // A timer of 25 h, posted just over the grace ago
    for _ in 0..6 {
        entry(&state, &log, fid, 1 << 12, -4 * DAY_MS, 25 * HOUR * 1000).await;
    }
    // And a flood standing less than the grace, with no timer
    for _ in 0..6 {
        entry(&state, &log, fid, 1 << 12, -DAY_MS, 300 * DAY_MS).await;
    }
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    sweep(&state).await;
    let older = format!(
        "SELECT COUNT(*) FROM voipc_log WHERE sender = x'{}'",
        hex::encode(aid)
    );
    assert_eq!(count(&state, &older).await, 3, "no flood took them");
    assert_eq!(
        count(&state, &format!("SELECT COUNT(*) FROM voipc_chains c JOIN voipc_writers w ON w.id = c.writer WHERE w.owner = x'{}'", hex::encode(aid))).await,
        1,
        "nor their keys"
    );
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_log_floors WHERE floor > 1"
        )
        .await,
        0
    );

    // The control: a flood that stands the grace does take them
    for _ in 0..3 {
        entry(&state, &log, fid, 1 << 12, -4 * DAY_MS, 300 * DAY_MS).await;
    }
    sweep(&state).await;
    assert_eq!(count(&state, &older).await, 0, "the price of any window");
}

#[tokio::test]
async fn text_below_the_floor_goes_and_a_read_starts_at_the_stored_floor() {
    let (state, _db, log) = relay_kept(2, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    for _ in 0..5 {
        entry(&state, &log, aid, 1 << 12, -10 * DAY_MS, 300 * DAY_MS).await;
    }
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_log").await, 2);
    let floor = count(&state, "SELECT floor FROM voipc_log_floors").await;
    assert_eq!(floor, count(&state, "SELECT MIN(seq) FROM voipc_log").await);

    // A cursor below it is moved up, and said to be
    let r = ask(
        &mut a,
        AccountRequest::ChainFetch {
            conv: log.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, floor: f, .. } if entries.len() == 2 && *f == floor),
        "{r:?}"
    );
    // The stored floor, not a count at each read: what a sweep left below it never shows
    run(
        &state,
        &format!(
            "INSERT INTO voipc_log (conv, seq, sender, epoch, server_at, keep_until, ct)
                 VALUES ('{log}', 1, x'{}', 4096, 0, 9000000000000, x'00')",
            hex::encode(aid)
        ),
    )
    .await;
    let r = ask(
        &mut a,
        AccountRequest::LogFetch {
            conv: log.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::LogPage { entries, .. } if entries.iter().all(|e| e.seq >= floor)),
        "{r:?}"
    );
    // A floor never moves back: with what was above it gone, the window would reach
    // down to a row left below it
    run(
        &state,
        &format!(
            "INSERT INTO voipc_log (conv, seq, sender, epoch, server_at, keep_until, ct)
                 VALUES ('{log}', 2, x'{}', 4096, 0, 9000000000000, x'00')",
            hex::encode(aid)
        ),
    )
    .await;
    run(
        &state,
        &format!("DELETE FROM voipc_log WHERE seq >= {floor}"),
    )
    .await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT floor FROM voipc_log_floors").await,
        floor
    );
}

#[tokio::test]
async fn direct_conversations_are_exempt_from_the_floor_and_the_sweep() {
    let (state, _db, log) = relay_kept(2, 256).await;
    let (_a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let dm = voipc_protocol::conv::dm_conv(&aid, &bid);
    for _ in 0..6 {
        entry(&state, &dm, aid, 1, -10 * DAY_MS, 300 * DAY_MS).await;
    }
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_log").await, 6);
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_log_floors").await,
        0
    );
    // Not even if a floor were somehow there
    run(
        &state,
        &format!("INSERT INTO voipc_log_floors (conv, floor) VALUES ('{dm}', 9000000000000)"),
    )
    .await;
    let r = ask(
        &mut b,
        AccountRequest::LogFetch {
            conv: dm.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::LogPage { entries, .. } if entries.len() == 6),
        "{r:?}"
    );
    // And no filtered read of them: a page there is only `LogPage`
    let r = ask(&mut b, AccountRequest::ChainFetch { conv: dm, after: 0 }).await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
}

/// `kept_window`: the setting is what a tail read may reach; a browser asks for 500.
#[tokio::test]
async fn a_tail_reaches_back_to_the_window() {
    let (state, _db, log) = relay_kept(10_000, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    for _ in 0..6000 {
        entry(&state, &log, aid, 1 << 12, -DAY_MS, 300 * DAY_MS).await;
    }
    let first = count(&state, "SELECT MIN(seq) FROM voipc_log").await;
    let r = ask(
        &mut a,
        AccountRequest::LogFetch {
            conv: log.clone(),
            after: -6000,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::LogPage { entries, .. } if entries[0].seq == first),
        "past the old 5000: {r:?}"
    );
}

#[tokio::test]
async fn the_sweep_keeps_a_chain_with_one_entry_in_the_window() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    let f = Frame {
        seals: vec![seal(7, 0, 0)],
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // Old enough to go, and each with one entry
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    entry(&state, &log, aid, 1 << 12, -DAY_MS, 300 * DAY_MS).await;
    entry(&state, &log, aid, 2 << 12, -DAY_MS, 300 * DAY_MS).await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains").await,
        2,
        "one entry keeps a chain"
    );
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_seals").await, 2);
    // Chain 1's entry is gone: its keys go; the newest stays
    run(&state, "DELETE FROM voipc_log WHERE epoch = 4096").await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain = 1").await,
        0
    );
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_seals").await, 1);
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain = 2").await,
        1
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_seats").await,
        2,
        "still sealed to"
    );
}

#[tokio::test]
async fn an_expired_chain_goes_with_the_sweep() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    assert!(stored(&put(&mut a, &log, Frame::start(2)).await));
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    entry(&state, &log, aid, 1 << 12, -DAY_MS, 1000).await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain = 1").await,
        1
    );
    run(&state, "UPDATE voipc_log SET keep_until = 1").await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_log").await, 0);
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain = 1").await,
        0
    );
}

#[tokio::test]
async fn a_writers_newest_chain_outlasts_its_entries_for_thirty_days() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains").await,
        1,
        "posted lately"
    );
    let hour = l4f_accounts::util::now() / 3600;
    run(
        &state,
        &format!(
            "UPDATE voipc_writers SET last_post_hour = {}",
            hour - 31 * 24
        ),
    )
    .await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 0);
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_seats").await,
        0,
        "and its rows"
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_bucket_lists").await,
        0
    );
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_writers").await,
        0,
        "as if it never wrote"
    );
}

#[tokio::test]
async fn chains_made_in_the_last_hour_are_spared() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    run(&state, "UPDATE voipc_writers SET last_post_hour = 0").await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 1);
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    sweep(&state).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 0);
}

#[tokio::test]
async fn a_link_stays_while_a_chain_below_it_is_alive() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let sid = *state.account_sessions.get(&aid).unwrap();
    grant_share(&state, sid).await;
    // 1 <- 2 <- 3, with an entry on 1 only, and 4 unlinked and newest
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    for (chain, older) in [(2, 1), (3, 2)] {
        let f = Frame {
            link: Some((older, row())),
            ..Frame::start(chain)
        };
        assert!(stored(&put(&mut a, &log, f).await));
    }
    assert!(stored(&put(&mut a, &log, Frame::start(4)).await));
    run(&state, "UPDATE voipc_chains SET created_at = 0").await;
    entry(&state, &log, aid, 1 << 12, -DAY_MS, 300 * DAY_MS).await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain <= 3").await,
        3,
        "2 and 3 have no entry, and a reader walks through them"
    );
    // Below it dead too: they all go
    run(&state, "DELETE FROM voipc_log").await;
    sweep(&state).await;
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains WHERE chain <= 3").await,
        0
    );
}

#[tokio::test]
async fn a_deleted_chain_id_is_never_reused() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let id = count(&state, "SELECT id FROM voipc_chains").await;
    run(&state, "DELETE FROM voipc_chains").await;
    assert!(stored(&put(&mut a, &log, Frame::start(2)).await));
    assert!(count(&state, "SELECT id FROM voipc_chains").await > id);
}

#[tokio::test]
async fn a_link_or_a_low_index_wrap_takes_the_right() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let linked = |chain: u32| Frame {
        link: Some((1, row())),
        ..Frame::start(chain)
    };
    let low = || Frame {
        wraps: vec![direct(bid, 0)],
        ..Frame::on(1, 0)
    };
    let privilege = "privilege";
    assert!(refused_put(&put(&mut a, &log, linked(2)).await, privilege));
    assert!(refused_put(&put(&mut a, &log, low()).await, privilege));
    // A new chain with no link gives nothing older: index 0 is nobody's privilege
    let f = Frame {
        wraps: vec![direct(cid, 0)],
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    // With it, both go
    let sid = *state.account_sessions.get(&aid).unwrap();
    grant_share(&state, sid).await;
    assert!(stored(&put(&mut a, &log, linked(3)).await));
    let f = Frame {
        wraps: vec![direct(bid, 0)],
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
}

#[tokio::test]
async fn non_sharers_get_no_pending() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut s, sid_acc) = seated(&state, &log, "sam").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let session = *state.account_sessions.get(&sid_acc).unwrap();
    grant_share(&state, session).await;
    s.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    assert!(stored(&put(&mut s, &log, Frame::start(1)).await));
    // non_sharers_get_no_pending: alice is told nothing, sam is
    let (mut j, jid) = register(&state, "joan").await;
    lounge(&state, &mut j, &jid.id).await;
    ask(&mut j, AccountRequest::LogJoin { conv: log.clone() }).await;
    let pending = |owner: [u8; 16]| {
        format!(
            "SELECT COUNT(*) FROM voipc_pending WHERE owner = x'{}'",
            hex::encode(owner)
        )
    };
    assert_eq!(count(&state, &pending(aid)).await, 0);
    assert_eq!(count(&state, &pending(sid_acc)).await, 1);
    s.expect("LogPending", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LogPending { .. }))
    })
    .await;
    // The flag at rest goes with the switch, and with the right while away
    s.send(&ClientMessage::SetHistorySharing { enabled: false })
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_writers WHERE shares = TRUE"
        )
        .await,
        0
    );
    // A switch turned off on a device away from here: this session never said `true`,
    // and its `false` at connect still reaches what is at rest
    run(
        &state,
        &format!(
            "UPDATE voipc_writers SET shares = TRUE WHERE owner = x'{}'",
            hex::encode(sid_acc)
        ),
    )
    .await;
    s.send(&ClientMessage::SetHistorySharing { enabled: false })
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_writers WHERE shares = TRUE"
        )
        .await,
        0
    );
    run(&state, "UPDATE voipc_writers SET shares = TRUE").await;
    crate::accounts::log::chains::recheck_shares(state.accounts.as_ref().unwrap())
        .await
        .unwrap();
    assert_eq!(
        count(
            &state,
            "SELECT COUNT(*) FROM voipc_writers WHERE shares = TRUE"
        )
        .await,
        0,
        "no database row holds the privilege here"
    );
}

#[tokio::test]
async fn a_newcomer_is_sent_no_entry_it_cannot_open() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    let conv = log.clone();
    let mut last = 0;
    for _ in 0..3 {
        let AccountReply::LogAppended { seq, .. } = post(&mut a, &log, 1, 0).await else {
            panic!()
        };
        last = seq;
    }
    let (mut c, cid) = seated(&state, &log, "cat").await;
    // cat holds nothing: three looked at, none sent, and the cursor moves past them
    let r = ask(
        &mut c,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 3, upto, more: false, .. } if entries.is_empty() && *upto == last),
        "{r:?}"
    );
    // cat gets a row at index 1: entries at 0 are below it, one at 1 is sent
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(cid, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    let AccountReply::LogAppended { seq, .. } = post(&mut a, &log, 1, 1).await else {
        panic!()
    };
    let r = ask(
        &mut c,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 3, upto, .. } if entries.len() == 1 && entries[0].seq == seq && *upto == seq),
        "{r:?}"
    );
    // bob holds index 0 by a seat: everything
    let r = ask(
        &mut b,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 0, .. } if entries.len() == 4),
        "{r:?}"
    );
    // Her own, always
    let r = ask(
        &mut a,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 0, .. } if entries.len() == 4),
        "{r:?}"
    );
    // A writer's owed answer keeps its entries coming: its key may yet arrive
    let (mut j, jid) = seated(&state, &log, "joan").await;
    run(
        &state,
        &format!(
            "INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('{log}', x'{}', x'{}', 1)",
            hex::encode(aid),
            hex::encode(jid)
        ),
    )
    .await;
    let r = ask(
        &mut j,
        AccountRequest::ChainFetch {
            conv: conv.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 0, owed, .. } if entries.len() == 4 && owed == &[aid]),
        "{r:?}"
    );
}

/// The attack on scope's low: only a row at index 0 on a chain of the run passes.
#[tokio::test]
async fn a_run_of_links_opens_for_a_start_and_never_for_a_later_state() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut z, zid) = seated(&state, &log, "zoe").await;
    let (mut f, fid) = seated(&state, &log, "fred").await;
    let (mut g, gid) = seated(&state, &log, "gina").await;
    let sid = *state.account_sessions.get(&aid).unwrap();
    grant_share(&state, sid).await;
    // Chains 1, 2, 3 linked down. Entries on 1 and 2.
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    entry(&state, &log, aid, 1 << 12, -DAY_MS, 300 * DAY_MS).await;
    let linked = Frame {
        link: Some((1, row())),
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, linked).await));
    entry(&state, &log, aid, 2 << 12, -DAY_MS, 300 * DAY_MS).await;
    // On 3: zoe holds the start by a seal; fred holds index 1 of it by a row, gina by a seal
    let f3 = Frame {
        link: Some((2, row())),
        step: Some(row()),
        buckets: vec![bucket(7, 0, aid, &[zid]), bucket(8, 0, aid, &[gid])],
        seals: vec![seal(7, 0, 0), seal(8, 0, 1)],
        wraps: vec![direct(fid, 1)],
        ..Frame {
            index: 1,
            ..Frame::start(3)
        }
    };
    assert!(stored(&put(&mut a, &log, f3).await));
    let r = ask(
        &mut z,
        AccountRequest::ChainFetch {
            conv: log.clone(),
            after: 0,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::ChainPage { entries, skipped: 0, .. } if entries.len() == 2),
        "{r:?}"
    );
    for later in [&mut f, &mut g] {
        let r = ask(
            later,
            AccountRequest::ChainFetch {
                conv: log.clone(),
                after: 0,
            },
        )
        .await;
        assert!(
            matches!(&r, AccountReply::ChainPage { entries, skipped: 2, .. } if entries.is_empty()),
            "{r:?}"
        );
    }

    // What zoe asks for chain 1 brings the way down: from the chain she holds the start of
    let keys = keys_of(&mut z, &log, aid, 1, None).await;
    let chains: Vec<u32> = keys.iter().map(|k| k.chain).collect();
    assert_eq!(chains, vec![3, 2, 1]);
    assert!(keys[0].seal.is_some() && keys[0].link.as_ref().is_some_and(|l| l.0 == 2));
    assert!(keys[1].seal.is_none() && keys[1].link.as_ref().is_some_and(|l| l.0 == 1));
    assert!(keys[2].seal.is_none() && keys[2].link.is_none());
    // fred's ask for it: nothing
    let keys = keys_of(&mut f, &log, aid, 1, None).await;
    assert_eq!(keys.len(), 1);
    assert!(keys[0].direct.is_none() && keys[0].seal.is_none());
    // With a state in hand, zoe walks on from it: steps and the link, nothing of hers
    let keys = keys_of(&mut z, &log, aid, 3, Some(0)).await;
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].steps.len(), 1);
    assert!(keys[0].link.is_some() && keys[0].seal.is_none() && keys[0].seat.is_none());
    let keys = keys_of(&mut z, &log, aid, 3, Some(1)).await;
    assert!(keys[0].steps.is_empty());
}

/// A quiet channel's run is a thousand chains: past a frame it comes in several asks,
/// and the answer is never too big for one.
#[tokio::test]
async fn a_long_run_of_links_comes_in_several_answers() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut z, zid) = seated(&state, &log, "zoe").await;
    let sid = *state.account_sessions.get(&aid).unwrap();
    grant_share(&state, sid).await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    run(&state, "UPDATE voipc_writers SET hour = 0").await;
    let writer = count(&state, "SELECT id FROM voipc_writers").await;
    for c in 2..=600 {
        run(
            &state,
            &format!(
                "INSERT INTO voipc_chains (writer, chain, top, done, self_wrap, older, link, created_at)
                     VALUES ({writer}, {c}, 0, TRUE, x'00', {}, zeroblob(60), 1)",
                c - 1
            ),
        )
        .await;
    }
    run(&state, "UPDATE voipc_writers SET newest_chain = 600").await;
    run(
        &state,
        &format!(
            "INSERT INTO voipc_chain_wraps (writer, recipient, chain_id, idx, wrapped)
                 SELECT {writer}, x'{}', id, 0, zeroblob(60) FROM voipc_chains WHERE chain = 600",
            hex::encode(zid)
        ),
    )
    .await;
    let keys = keys_of(&mut z, &log, aid, 1, None).await;
    assert_eq!(keys.len(), 256, "the top of it");
    assert_eq!(keys[0].chain, 600);
    assert!(keys[0].direct.is_some());
    assert_eq!(keys[255].chain, 345);
    assert!(keys.iter().all(|k| k.link.is_some()));
    // And on from the last: the rest of the way is an ask a chain at a time
    let keys = keys_of(&mut z, &log, aid, 344, Some(0)).await;
    assert_eq!(keys[0].link.as_ref().map(|l| l.0), Some(343));
}

#[tokio::test]
async fn seats_by_following_stop_at_half_and_a_returning_account_writes_nothing() {
    let (state, _db, log) = relay_kept(10, 4).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (mut b, bid) = register(&state, "bob").await;
    let (mut c, cid) = register(&state, "cat").await;
    let (mut d, did) = register(&state, "dan").await;
    let many = |conv: &str| AccountRequest::LogJoinMany {
        convs: vec![conv.to_string()],
    };
    // Not standing there, or no such log
    let r = ask(&mut b, many(&log)).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { joined, .. } if joined.is_empty()),
        "{r:?}"
    );
    let r = ask(&mut b, many("c:nothing")).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { refused, .. } if refused.len() == 1),
        "{r:?}"
    );
    // Up to half of 4, alice included
    lounge(&state, &mut b, &bid.id).await;
    let r = ask(&mut b, many(&log)).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { joined, .. } if *joined == [log.clone()]),
        "{r:?}"
    );
    lounge(&state, &mut c, &cid.id).await;
    let r = ask(&mut c, many(&log)).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { refused, .. } if *refused == [log.clone()]),
        "{r:?}"
    );
    // Asking takes it to the whole number
    let r = ask(&mut c, AccountRequest::LogJoin { conv: log.clone() }).await;
    assert!(matches!(r, AccountReply::LogJoined { .. }), "{r:?}");
    lounge(&state, &mut d, &did.id).await;
    let r = ask(&mut d, AccountRequest::LogJoin { conv: log.clone() }).await;
    assert!(matches!(r, AccountReply::LogJoined { .. }), "{r:?}");
    let (mut e, eid) = register(&state, "eve").await;
    lounge(&state, &mut e, &eid.id).await;
    let r = ask(&mut e, AccountRequest::LogJoin { conv: log.clone() }).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. } if reason.contains("as many")),
        "{r:?}"
    );
    // Seated already: joined, whatever the numbers
    let r = ask(&mut a, many(&log)).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { joined, .. } if *joined == [log.clone()]),
        "{r:?}"
    );
    // 0 is no limit
    let (state, _db, log) = relay_kept(10, 0).await;
    let (mut z, zid) = register(&state, "zoe").await;
    lounge(&state, &mut z, &zid.id).await;
    let r = ask(&mut z, many(&log)).await;
    assert!(
        matches!(&r, AccountReply::LogJoinedMany { joined, .. } if *joined == [log.clone()]),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_writer_reads_back_what_it_goes_on_from() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_c, cid) = seated(&state, &log, "cat").await;
    sealed_chain(&mut a, &log, aid, &[bid, cid]).await;
    let f = Frame {
        step: Some(row()),
        wraps: vec![],
        ..Frame::on(1, 1)
    };
    assert!(refused_put(&put(&mut a, &log, f).await, "someone new"));
    // Mid-rotation, on a chain not finished
    let f = Frame {
        buckets: vec![rotated(7, 1, aid, &[cid], 0)],
        seals: vec![seal(7, 1, 0)],
        last: false,
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));

    let r = ask(
        &mut a,
        AccountRequest::OwnChains {
            conv: log.clone(),
            before: None,
        },
    )
    .await;
    let AccountReply::OwnChains {
        newest,
        chains,
        more,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert_eq!(newest, Some(1), "not until its last frame");
    assert!(!more);
    assert_eq!(
        chains.iter().map(|c| (c.chain, c.done)).collect::<Vec<_>>(),
        vec![(2, false), (1, true)]
    );
    assert_eq!(chains[1].self_wrap.len(), ROW_BYTES);

    let r = ask(
        &mut a,
        AccountRequest::OwnBuckets {
            conv: log.clone(),
            after: None,
        },
    )
    .await;
    let AccountReply::OwnBuckets {
        buckets,
        more: false,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    let [OwnBucket {
        bucket: 7,
        version: 1,
        seats: 1,
        sealed: true,
        own_row,
    }] = &buckets[..]
    else {
        panic!("{buckets:?}")
    };
    assert_eq!(own_row.len(), OWN_ROW_BYTES);

    let r = ask(
        &mut a,
        AccountRequest::BucketLists {
            conv: log.clone(),
            wanted: vec![(7, 0), (7, 1), (9, 0)],
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::BucketLists { lists, .. } if lists.len() == 2),
        "{r:?}"
    );
    let r = ask(
        &mut a,
        AccountRequest::BucketLists {
            conv: log.clone(),
            wanted: vec![(7, 0); 33],
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");

    // The proof of who held a chain's start: its seals, the links down to them, its rows
    let r = ask(
        &mut a,
        AccountRequest::OwnChainRows {
            conv: log.clone(),
            chain: 1,
            after: None,
        },
    )
    .await;
    let AccountReply::OwnChainRows {
        seals,
        direct,
        links,
        more: false,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    assert_eq!(seals.len(), 1);
    assert!(direct.is_empty());
    assert_eq!(
        links.iter().map(|l| (l.0, l.1, l.2)).collect::<Vec<_>>(),
        vec![(7, 1, 0)]
    );

    // None of it for anyone else's writer
    let (mut d, _) = seated(&state, &log, "dan").await;
    let r = ask(
        &mut d,
        AccountRequest::OwnChains {
            conv: log.clone(),
            before: None,
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::OwnChains { chains, .. } if chains.is_empty()),
        "{r:?}"
    );
}

#[tokio::test]
async fn member_ids_come_a_page_at_a_time() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let r = ask(
        &mut a,
        AccountRequest::LogMemberIds {
            conv: log.clone(),
            after: None,
        },
    )
    .await;
    let AccountReply::LogMemberIdsFound {
        mut ids,
        more: false,
        ..
    } = r
    else {
        panic!("{r:?}")
    };
    ids.sort_unstable();
    let mut want = vec![aid, bid];
    want.sort_unstable();
    assert_eq!(ids, want);
    let r = ask(
        &mut a,
        AccountRequest::LogMemberIds {
            conv: log.clone(),
            after: Some(want[0]),
        },
    )
    .await;
    assert!(
        matches!(&r, AccountReply::LogMemberIdsFound { ids, .. } if ids == &[want[1]]),
        "{r:?}"
    );
    let (mut c, _) = register(&state, "cat").await;
    let r = ask(
        &mut c,
        AccountRequest::LogMemberIds {
            conv: log.clone(),
            after: None,
        },
    )
    .await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
}

#[tokio::test]
async fn a_row_of_any_other_length_is_refused() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let ecies = || vec![0xAB; 93];
    let cases = [
        Frame {
            self_wrap: Some(ecies()),
            ..Frame::start(1)
        },
        Frame {
            step: Some(ecies()),
            ..Frame::on(1, 1)
        },
        Frame {
            link: Some((1, ecies())),
            ..Frame::start(1)
        },
        Frame {
            wraps: vec![ChainRow {
                recipient: bid,
                index: 0,
                wrapped: ecies(),
            }],
            ..Frame::start(1)
        },
        Frame {
            buckets: vec![BucketIn {
                seats: vec![
                    WrapIn {
                        recipient: aid,
                        wrapped: vec![0xEE; OWN_ROW_BYTES],
                    },
                    WrapIn {
                        recipient: bid,
                        wrapped: ecies(),
                    },
                ],
                ..bucket(7, 0, aid, &[])
            }],
            ..Frame::start(1)
        },
        // The own row is the one that may be longer, and only it
        Frame {
            buckets: vec![BucketIn {
                seats: vec![
                    WrapIn {
                        recipient: aid,
                        wrapped: row(),
                    },
                    WrapIn {
                        recipient: bid,
                        wrapped: row(),
                    },
                ],
                ..bucket(7, 0, aid, &[])
            }],
            ..Frame::start(1)
        },
        // Without the writer's own row a device never gets the key back
        Frame {
            buckets: vec![BucketIn {
                seats: vec![WrapIn {
                    recipient: bid,
                    wrapped: row(),
                }],
                ..bucket(7, 0, aid, &[])
            }],
            ..Frame::start(1)
        },
        Frame {
            seals: vec![ChainSeal {
                sealed: ecies(),
                ..seal(7, 0, 0)
            }],
            ..Frame::start(1)
        },
        // A wrap to ourselves is a self-wrap, or it is a state we did not wrap for us
        Frame {
            wraps: vec![direct(aid, 0)],
            ..Frame::start(1)
        },
        // A list past what 64 seats seal to
        Frame {
            buckets: vec![BucketIn {
                list: vec![0; 28 + 24 * 65],
                ..bucket(7, 0, aid, &[])
            }],
            ..Frame::start(1)
        },
    ];
    for f in cases {
        assert!(refused_put(&put(&mut a, &log, f).await, "malformed"));
    }
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_chains").await, 0);
}

#[tokio::test]
async fn rows_reach_only_members() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_x, xid) = register(&state, "xavier").await;
    let f = Frame {
        wraps: vec![direct(xid.id, 0)],
        ..Frame::start(1)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[xid.id])],
        ..Frame::start(1)
    };
    assert!(behind(&put(&mut a, &log, f).await));
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chains").await,
        0,
        "all or nothing"
    );
    // A non-member's frame gets nothing filed, and a direct conversation has no chains
    let (mut x, _) = register(&state, "xena").await;
    let r = put(&mut x, &log, Frame::start(1)).await;
    assert!(refused_put(&r, "not a conversation"), "{r:?}");
    let dm = voipc_protocol::conv::dm_conv(&aid, &bid);
    let r = put(&mut a, &dm, Frame::start(1)).await;
    assert!(refused_put(&r, "not a channel"), "{r:?}");
}

#[tokio::test]
async fn a_purge_takes_chains_buckets_and_rows() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    sealed_chain(&mut a, &log, aid, &[bid]).await;
    assert!(filed(&post(&mut a, &log, 1, 0).await));
    let r = ask(
        &mut a,
        AccountRequest::LogPurge {
            conv: Some(log.clone()),
        },
    )
    .await;
    assert!(
        matches!(r, AccountReply::LogPurged { entries: 1, .. }),
        "{r:?}"
    );
    for table in [
        "voipc_writers",
        "voipc_chains",
        "voipc_seats",
        "voipc_seals",
        "voipc_bucket_lists",
    ] {
        assert_eq!(
            count(&state, &format!("SELECT COUNT(*) FROM {table}")).await,
            0,
            "{table}"
        );
    }
}

#[tokio::test]
async fn a_new_chain_is_held_to_the_hours_budget() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    let hour = l4f_accounts::util::now() / 3600;
    run(
        &state,
        &format!("UPDATE voipc_writers SET hour = {hour}, new_this_hour = 60"),
    )
    .await;
    let r = put(&mut a, &log, Frame::start(2)).await;
    assert!(refused_put(&r, "Too many new keys"), "{r:?}");
    run(
        &state,
        &format!("UPDATE voipc_writers SET hour = {}", hour - 1),
    )
    .await;
    assert!(stored(&put(&mut a, &log, Frame::start(2)).await));
    assert_eq!(
        count(&state, "SELECT new_this_hour FROM voipc_writers").await,
        1
    );
}

#[tokio::test]
async fn a_joiner_answered_is_told_and_a_rotation_tells_nobody() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (mut c, cid) = seated(&state, &log, "cat").await;
    run(
        &state,
        &format!(
            "INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('{log}', x'{}', x'{}', 1)",
            hex::encode(aid),
            hex::encode(bid)
        ),
    )
    .await;
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid, cid])],
        seals: vec![seal(7, 0, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    b.expect("news", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LogNews { .. }))
    })
    .await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_pending").await, 0);
    let quiet = tokio::time::timeout(Duration::from_millis(200), c.next()).await;
    assert!(
        !matches!(
            quiet,
            Ok(Some(ServerMessage::Account(AccountReply::LogNews { .. })))
        ),
        "{quiet:?}"
    );
}

fn wait_of(owner: [u8; 16], who: [u8; 16], log: &str) -> String {
    format!(
        "INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('{log}', x'{}', x'{}', 1)",
        hex::encode(owner),
        hex::encode(who)
    )
}

/// A session that shares history.
async fn sharing(state: &Arc<ServerState>, c: &mut Client, id: [u8; 16]) {
    let session = *state.account_sessions.get(&id).unwrap();
    grant_share(state, session).await;
    c.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn no_news(c: &mut Client) {
    let quiet = tokio::time::timeout(Duration::from_millis(200), c.next()).await;
    assert!(
        !matches!(
            quiet,
            Ok(Some(ServerMessage::Account(AccountReply::LogNews { .. })))
        ),
        "{quiet:?}"
    );
}

/// A sharer's answer comes in frames, one per chain. The wait ends at the last: a reader
/// told at the first reads past the chains with no row yet, and is told nothing again;
/// and a wait still on means the next `LogIndex` answers it again.
#[tokio::test]
async fn a_sharers_answer_ends_a_wait_only_at_its_last_frame() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    sharing(&state, &mut a, aid).await;
    run(&state, &wait_of(aid, bid, &log)).await;
    let waits = "SELECT COUNT(*) FROM voipc_pending";

    let f = Frame {
        wraps: vec![direct(bid, 0)],
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, waits).await, 1, "a frame short of the last");
    no_news(&mut b).await;
    // Seated on a new chain, which is no answer from someone who shares: it owes what
    // came before as well
    let f = Frame {
        buckets: vec![bucket(7, 0, aid, &[bid])],
        seals: vec![seal(7, 0, 0)],
        ..Frame::start(2)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, waits).await, 1, "a seat");
    no_news(&mut b).await;

    let f = Frame {
        wraps: vec![direct(bid, 0)],
        last: true,
        ..Frame::on(2, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(count(&state, waits).await, 0);
    b.expect("news", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LogNews { .. }))
    })
    .await;
}

/// Someone leaves while an answer goes out. That is not the writer's mistake to read
/// back from, and four of those gave up on everyone else's answer and on its posts.
#[tokio::test]
async fn rows_alone_to_someone_gone_are_dropped_and_the_rest_filed() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let (_x, xid) = register(&state, "xavier").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    sharing(&state, &mut a, aid).await;
    let f = Frame {
        wraps: vec![direct(xid.id, 0), direct(bid, 0)],
        ..Frame::on(1, 0)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert_eq!(
        count(&state, "SELECT COUNT(*) FROM voipc_chain_wraps").await,
        1,
        "a row reaches only members"
    );
    // A step is another matter: it is held to who is new
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(xid.id, 1)],
        ..Frame::on(1, 1)
    };
    assert!(behind(&put(&mut a, &log, f).await));
}

/// Rows made while someone had no log key were blanks, however they look. A first key
/// makes them missing, or that writer's chain never gives them a real one.
#[tokio::test]
async fn a_first_log_key_makes_rows_under_none_missing() {
    use voipc_crypto::log::LogKey;
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, _) = seated(&state, &log, "alice").await;
    let (mut m, info, signed) = register_with(&state, "mallory").await;
    lounge(&state, &mut m, &info.id).await;
    ask(&mut m, AccountRequest::LogJoin { conv: log.clone() }).await;
    let f = Frame {
        wraps: vec![direct(info.id, 0)],
        ..Frame::start(1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(filed(&post(&mut a, &log, 1, 0).await));

    let key = LogKey::generate();
    let publish = AccountRequest::LogKeyPublish {
        logkey: key.public(),
        sig: key.endorse(&signed.identity),
    };
    assert!(matches!(
        ask(&mut m, publish.clone()).await,
        AccountReply::LogKeyStored
    ));
    let r = post(&mut a, &log, 1, 0).await;
    assert!(
        matches!(&r, AccountReply::ChainRekey { new_chain: false, missing, .. } if missing == &[info.id]),
        "{r:?}"
    );
    // The same key again changes nothing, and a real row stays
    let f = Frame {
        step: Some(row()),
        wraps: vec![direct(info.id, 1)],
        ..Frame::on(1, 1)
    };
    assert!(stored(&put(&mut a, &log, f).await));
    assert!(matches!(
        ask(&mut m, publish).await,
        AccountReply::LogKeyStored
    ));
    assert!(filed(&post(&mut a, &log, 1, 1).await));
}

/// A writer who has switched sharing off will not answer: nobody waits on them.
#[tokio::test]
async fn a_switch_turned_off_ends_every_wait_on_that_writer() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    assert!(stored(&put(&mut a, &log, Frame::start(1)).await));
    sharing(&state, &mut a, aid).await;
    run(&state, &wait_of(aid, bid, &log)).await;
    a.send(&ClientMessage::SetHistorySharing { enabled: false })
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_pending").await, 0);
}

/// An old key on a channel is part of an answer to joiners, so it ends no wait and tells
/// nobody, and someone who left since is out of it.
#[tokio::test]
async fn an_old_key_on_a_channel_ends_no_wait() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (mut b, bid) = seated(&state, &log, "bob").await;
    let (_x, xid) = register(&state, "xavier").await;
    run(
        &state,
        &format!(
            "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at)
                   VALUES ('{log}', x'{}', 5, x'{}', x'01', 1)",
            hex::encode(aid),
            hex::encode(aid)
        ),
    )
    .await;
    run(&state, &wait_of(aid, bid, &log)).await;
    let wrap = |recipient: [u8; 16]| WrapIn {
        recipient,
        wrapped: vec![1; 93],
    };
    let r = ask(
        &mut a,
        AccountRequest::EpochPut {
            conv: log.clone(),
            epoch: 5,
            wraps: vec![wrap(bid), wrap(xid.id)],
        },
    )
    .await;
    assert!(matches!(r, AccountReply::EpochStored { .. }), "{r:?}");
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_wraps").await, 2);
    assert_eq!(count(&state, "SELECT COUNT(*) FROM voipc_pending").await, 1);
    no_news(&mut b).await;
}

#[tokio::test]
async fn direct_conversations_come_first_in_the_index_and_nothing_crowds_them_out() {
    let (state, _db, log) = relay_kept(10, 256).await;
    let (mut a, aid) = seated(&state, &log, "alice").await;
    let (_b, bid) = seated(&state, &log, "bob").await;
    let dm = voipc_protocol::conv::dm_conv(&aid, &bid);
    entry(&state, &log, bid, 1, -1000, 300 * DAY_MS).await;
    entry(&state, &dm, bid, 1, -1000, 300 * DAY_MS).await;
    // Past the old limit of 512, in channels this account keeps
    for i in 0..520 {
        let conv = format!("c:{i:032x}");
        run(
            &state,
            &format!(
                "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', x'{}', 1)",
                hex::encode(aid)
            ),
        )
        .await;
        entry(&state, &conv, bid, 1, -1000, 300 * DAY_MS).await;
    }
    a.send(&ClientMessage::Account(AccountRequest::LogIndex))
        .await;
    let mut pages = Vec::new();
    for _ in 0..2 {
        let m = a
            .expect("LogConvs", |m| {
                matches!(m, ServerMessage::Account(AccountReply::LogConvs { .. }))
            })
            .await;
        let ServerMessage::Account(AccountReply::LogConvs { convs }) = m else {
            unreachable!()
        };
        pages.push(convs);
    }
    assert_eq!(pages[0][0].0, dm, "first");
    assert_eq!(pages[0].len(), 512);
    assert_eq!(pages[1].len(), 10, "all of them, in several answers");
}
