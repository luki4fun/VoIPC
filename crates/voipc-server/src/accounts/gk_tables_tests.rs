//! The group key's tables (`voipc_relay_gk::tables`) against the relay's own accounts
//! database, as `Relay::open` makes it.

use crate::accounts::Relay;
use crate::config::{AccountsConfig, AccountsMode};
use crate::gk::tables::*;
use l4f_accounts::model::{AccountId, NewUser};
use l4f_accounts::store::Store;
use voipc_crypto::group_key::{seat_record, GroupKind, Kind, MemberId, Pool, SeatRef, SeedRolls};
use voipc_protocol::gk::SelfRowIn;

/// New databases: a SQLite file, and with `VOIPC_TEST_POSTGRES` also one on that server, a
/// throwaway (`postgres://user@host:port/postgres`).
struct Databases {
    stores: Vec<Store>,
    file: std::path::PathBuf,
    id: u32,
}

impl Drop for Databases {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", ".lock"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.file.display()));
        }
        crate::gk_e2e_tests::drop_pg(&format!("voipc_gk_{:08x}", self.id));
    }
}

async fn databases() -> Databases {
    let id = rand::random::<u32>();
    let file = std::env::temp_dir().join(format!("voipc-gk-{id:08x}.db"));
    let url = format!("sqlite://{}?mode=rwc", file.display());
    let mut stores = vec![Store::connect(&url).await.unwrap()];
    if let Ok(server) = std::env::var("VOIPC_TEST_POSTGRES") {
        let name = format!("voipc_gk_{id:08x}");
        let admin = Store::connect(&server).await.unwrap();
        db!(&admin, pool => {
            sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
                .execute(pool)
                .await
                .unwrap();
        });
        let (base, _) = server.rsplit_once('/').unwrap();
        stores.push(Store::connect(&format!("{base}/{name}")).await.unwrap());
    }
    Databases { stores, file, id }
}

/// The relay's bookkeeping, as `migrate_relay` keeps it.
fn relay_migrator(mut m: sqlx::migrate::Migrator) -> sqlx::migrate::Migrator {
    m.dangerous_set_table_name("voipc_migrations");
    m.set_locking(false);
    m
}

async fn open(store: &Store) -> Relay {
    let cfg = AccountsConfig {
        mode: AccountsMode::Optional,
        ..Default::default()
    };
    Relay::open_with(&cfg, store.clone(), &[9u8; 32])
        .await
        .unwrap()
}

async fn scalar(store: &Store, sql: &'static str) -> i64 {
    db!(store, pool => {
        sqlx::query_scalar::<_, i64>(sql).fetch_one(pool).await.unwrap()
    })
}

async fn account(store: &Store, name: &str) -> [u8; 16] {
    let id = AccountId::new();
    let new = NewUser {
        id,
        username: name.into(),
        display_name: name.into(),
        email_pending: None,
        password_hash: None,
        created_at: l4f_accounts::util::now(),
    };
    store.create_user(&new, None).await.unwrap();
    id.0
}

const GRP: &str = "c:general";
const GEN: Gen = [1; 16];
const GEN2: Gen = [2; 16];
/// Ids past i64::MAX, which go in by their bits.
const B1: u64 = u64::MAX - 1;
const B2: u64 = 1 << 63;
const V1: u64 = u64::MAX;
const V2: u64 = (1 << 63) | 5;
const V3: u64 = 3;

fn rec(i: u16) -> SeatRec {
    let mut r = [0u8; 33];
    r[0] = 1;
    r[1..3].copy_from_slice(&i.to_be_bytes());
    r[17] = 0xaa;
    r
}

fn maker() -> Maker {
    [7; 49]
}

fn new_seat(i: u16, b: u64) -> Seat {
    let mut dh = [5u8; 33];
    dh[1..3].copy_from_slice(&i.to_be_bytes());
    Seat {
        seat: rec(i),
        dh,
        b,
        pool: Pool::Accounts,
        seed: 1,
        last_use: 1000,
        account: Some([i as u8; 16]),
    }
}

fn version(b: u64, v: u64, epoch: u32, seats: &[SeatRec]) -> List {
    List {
        b,
        v,
        pool: Pool::Accounts,
        via: None,
        base_v: v,
        epoch_made: epoch,
        epoch_until: None,
        seats: seats.to_vec(),
        digest: [v as u8; 32],
        current: false,
    }
}

fn row_to(b: u64, v: u64, seat: SeatRec, epoch: u32) -> BucketRow {
    BucketRow {
        b,
        v,
        seat,
        s: 1,
        maker: maker(),
        bytes: vec![0x60; 60],
        epoch_made: epoch,
    }
}

fn seat_welcome(seat: SeatRec, b: u64, v: u64) -> Welcome {
    Welcome {
        seat,
        kind: WelcomeKind::Seat,
        s: 1,
        version: Some((b, v)),
        maker: maker(),
        bytes: vec![0x17; 1694],
        made: 5,
    }
}

fn header_at(d: u8, gen: Gen, epoch: u32, j: u32, kind: Kind) -> Header {
    Header {
        d: [d; 32],
        gen,
        epoch,
        j,
        kind,
        time: 1_800_000_000 + u64::from(d),
        body: vec![d; 383],
        sig: vec![d; 64],
        keep: 1,
    }
}

fn head(d: u8, gen: Gen, epoch: u32, join: u32) -> Head {
    Head {
        kind: GroupKind::Text,
        gen,
        gen_time: 1_800_000_000,
        incarnation: [3; 16],
        d: [d; 32],
        epoch,
        join,
        exits_next: 1,
        rolls: SeedRolls {
            raised: 1_800_000_000,
            removal: false,
        },
        gated: false,
    }
}

/// A Genesis by seat 1 with `others` seated beside it in bucket B1: head `[1; 32]`.
async fn genesis(store: &Store, others: &[u16]) -> CommitId {
    let mut members = vec![rec(1)];
    members.extend(others.iter().map(|i| rec(*i)));
    let c = begin_commit(store, GRP).await.unwrap();
    assert_eq!(
        put_vids(store, GRP, c, &GEN, &[(B1, V1)]).await.unwrap(),
        None
    );
    let made = put_lists(store, GRP, c, &GEN, &[version(B1, V1, 1, &members)]).await;
    assert_eq!(made.unwrap(), None);
    let seats: Vec<Seat> = members
        .iter()
        .map(|r| new_seat(u16::from_be_bytes([r[1], r[2]]), B1))
        .collect();
    put_new_seats(store, GRP, c, &GEN, &seats).await.unwrap();
    let rows: Vec<BucketRow> = members.iter().map(|r| row_to(B1, V1, *r, 1)).collect();
    put_rows(store, GRP, c, &GEN, &rows).await.unwrap();
    put_welcomes(store, GRP, c, &GEN, &[seat_welcome(rec(1), B1, V1)])
        .await
        .unwrap();
    let seal = Seal {
        epoch: 1,
        b: B1,
        v: V1,
        bytes: vec![0x5e; 60],
    };
    put_seals(store, GRP, c, &GEN, &[seal]).await.unwrap();
    let base = KeyringPiece {
        epoch: 1,
        j: 0,
        bytes: vec![0x4b; 147],
    };
    put_keyring(store, GRP, c, &GEN, &[base]).await.unwrap();
    let k = Krk {
        epoch: 1,
        holder: [0x11; 32],
        maker: maker(),
        bytes: vec![0x4b; 1662],
    };
    put_krk(store, GRP, c, &GEN, &[k]).await.unwrap();
    let hs = [header_at(1, GEN, 1, 0, Kind::Genesis)];
    let mv = HeadMove {
        headers: &hs,
        ..Default::default()
    };
    let moved = move_head(store, GRP, c, &head(1, GEN, 1, 0), &mv)
        .await
        .unwrap();
    assert_eq!(moved, Moved::Done);
    c
}

/// An opening commit over `was` that re-versions B1 to `v` with `members`.
async fn open_epoch(
    store: &Store,
    was: u8,
    d: u8,
    epoch: u32,
    v: u64,
    members: &[SeatRec],
    mv: HeadMove<'_>,
) -> Moved {
    let c = begin_commit(store, GRP).await.unwrap();
    assert_eq!(
        put_vids(store, GRP, c, &GEN, &[(B1, v)]).await.unwrap(),
        None
    );
    let made = put_lists(store, GRP, c, &GEN, &[version(B1, v, epoch, members)]).await;
    assert_eq!(made.unwrap(), None);
    let hs = [header_at(d, GEN, epoch, 0, Kind::Fresh)];
    let mv = HeadMove {
        was: Some([was; 32]),
        headers: &hs,
        ..mv
    };
    move_head(store, GRP, c, &head(d, GEN, epoch, 0), &mv)
        .await
        .unwrap()
}

async fn pending(store: &Store) -> i64 {
    scalar(store, "SELECT COUNT(*) FROM voipc_gk_pending").await
}

#[tokio::test]
async fn migrations_13_and_14_come_once_on_top_of_todays_head() {
    // Renumber when another migration lands first (plan, open choice 20)
    let head = sqlx::migrate!("../voipc-relay-accounts/migrations/sqlite")
        .iter()
        .map(|m| m.version)
        .max();
    assert_eq!(head, Some(14));
    let dbs = databases().await;
    for store in &dbs.stores {
        // As 1.12.0 left it, then a start of this build, then another start
        l4f_accounts::migrate::run(store).await.unwrap();
        let shipped = relay_migrator(match store {
            Store::Pg(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/postgres"),
            Store::Lite(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/sqlite"),
        });
        match store {
            Store::Pg(b) => shipped.run_to(12, &b.0).await,
            Store::Lite(b) => shipped.run_to(12, &b.0).await,
        }
        .unwrap();
        let before = "SELECT MAX(version) FROM voipc_migrations";
        assert_eq!(scalar(store, before).await, 12);
        open(store).await;
        open(store).await;
        assert_eq!(scalar(store, before).await, 14);
        for v in [
            "SELECT COUNT(*) FROM voipc_migrations WHERE version = 13",
            "SELECT COUNT(*) FROM voipc_migrations WHERE version = 14",
        ] {
            assert_eq!(scalar(store, v).await, 1, "{v}");
        }
        for t in [
            "SELECT COUNT(*) FROM voipc_gk_groups",
            "SELECT COUNT(*) FROM voipc_gk_gens",
            "SELECT COUNT(*) FROM voipc_gk_headers",
            "SELECT COUNT(*) FROM voipc_gk_seats",
            "SELECT COUNT(*) FROM voipc_gk_lists",
            "SELECT COUNT(*) FROM voipc_gk_vids",
            "SELECT COUNT(*) FROM voipc_gk_names",
            "SELECT COUNT(*) FROM voipc_gk_welcomes",
            "SELECT COUNT(*) FROM voipc_gk_rows",
            "SELECT COUNT(*) FROM voipc_gk_seals",
            "SELECT COUNT(*) FROM voipc_gk_keyring",
            "SELECT COUNT(*) FROM voipc_gk_krk",
            "SELECT COUNT(*) FROM voipc_gk_pending",
            "SELECT COUNT(*) FROM voipc_gk_exits",
            "SELECT COUNT(*) FROM voipc_gk_holders",
            "SELECT COUNT(*) FROM voipc_gk_chains",
            "SELECT COUNT(*) FROM voipc_gk_self",
            "SELECT COUNT(*) FROM voipc_gk_seatkeys",
            "SELECT COUNT(*) FROM voipc_gk_eager",
            "SELECT COUNT(*) FROM voipc_gk_exit_asks",
        ] {
            assert_eq!(scalar(store, t).await, 0, "{t}");
        }
    }
}

/// 1.14's release candidates ran 0013: 0014 goes on top of it, a keyholder entry kept as it
/// was (its removal not proposed), and the eager seats asked start empty and take asks.
#[tokio::test]
async fn a_database_at_0013_upgrades_to_0014_and_keeps_its_keyholder_entries() {
    let dbs = databases().await;
    for store in &dbs.stores {
        l4f_accounts::migrate::run(store).await.unwrap();
        let shipped = relay_migrator(match store {
            Store::Pg(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/postgres"),
            Store::Lite(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/sqlite"),
        });
        match store {
            Store::Pg(b) => shipped.run_to(13, &b.0).await,
            Store::Lite(b) => shipped.run_to(13, &b.0).await,
        }
        .unwrap();
        let before = "SELECT MAX(version) FROM voipc_migrations";
        assert_eq!(scalar(store, before).await, 13);
        // An entry as rc.1 wrote it
        db!(store, pool => {
            sqlx::query("INSERT INTO voipc_gk_holders (grp, kx, m, device, rank, last_online, missed, pair) VALUES ($1, $2, $3, NULL, 0, 5, $4, NULL)")
                .bind(GRP)
                .bind(&[7u8; 32][..])
                .bind(&[1u8; 17][..])
                .bind(&postcard::to_allocvec(&Misses::default()).unwrap()[..])
                .execute(pool)
                .await
                .unwrap();
        });
        open(store).await;
        assert_eq!(scalar(store, before).await, 14);
        let kept = holders(store, GRP).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].kx, kept[0].last_online), ([7; 32], 5));
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_holders WHERE forced").await,
            0
        );
        let ask = EagerAsk {
            account: [3; 16],
            seat: [4; 33],
        };
        put_eager(store, GRP, &[ask], 9).await.unwrap();
        assert_eq!(eager_asks(store, GRP).await.unwrap(), vec![ask]);
        // Another seat of that account asked later stays when the first is settled
        let later = EagerAsk {
            seat: [5; 33],
            ..ask
        };
        put_eager(store, GRP, &[later], 10).await.unwrap();
        drop_eager(store, GRP, &[ask]).await.unwrap();
        assert_eq!(eager_asks(store, GRP).await.unwrap(), vec![later]);
        drop_eager(store, GRP, &[later]).await.unwrap();
        assert!(eager_asks(store, GRP).await.unwrap().is_empty());
        // A group from before 0014 has no eager pages left to ask
        assert_eq!(
            scalar(
                store,
                "SELECT COUNT(*) FROM voipc_gk_groups WHERE eager_after IS NOT NULL"
            )
            .await,
            0
        );
        // Nor exits asked, nor a channel moved back (d4 round 2)
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_exit_asks").await,
            0
        );
        assert_eq!(
            scalar(
                store,
                "SELECT COUNT(*) FROM voipc_gk_groups WHERE moved_back IS NOT NULL"
            )
            .await,
            0
        );
    }
}

/// Dive 4 round 2: what a restart asks again counts in a group's bytes (AdminLoad): its
/// eager seats and its exits asked.
#[tokio::test]
async fn a_groups_bytes_count_its_eager_seats_and_exits_asked() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let before = stored_bytes(store, GRP).await.unwrap();
        let ask = EagerAsk {
            account: [3; 16],
            seat: [4; 33],
        };
        put_eager(store, GRP, &[ask], 9).await.unwrap();
        put_exit_asks(store, GRP, &[[5; 16]], 1, 9).await.unwrap();
        assert_eq!(
            stored_bytes(store, GRP).await.unwrap(),
            before + 16 + 33 + 16
        );
    }
}

/// Review P3 of dive 4's fixes: a new generation's head move keeps that its eager pages
/// are all still to be asked; the pages move that on and clear it, a later head move of
/// the same generation leaves it, and a task of another generation changes nothing.
#[tokio::test]
async fn a_new_generations_eager_pages_are_kept_until_all_are_asked() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        assert_eq!(eager_after(store, GRP, &GEN).await.unwrap(), Some(None));
        assert_eq!(eager_after(store, GRP, &GEN2).await.unwrap(), None);
        eager_upto(store, GRP, &GEN, Some(&[4; 16])).await.unwrap();
        let at = Some(Some([4; 16]));
        assert_eq!(eager_after(store, GRP, &GEN).await.unwrap(), at);
        let moved = open_epoch(store, 1, 2, 2, V2, &[rec(1)], HeadMove::default()).await;
        assert_eq!(moved, Moved::Done);
        assert_eq!(
            eager_after(store, GRP, &GEN).await.unwrap(),
            at,
            "an opening keeps it"
        );
        eager_upto(store, GRP, &GEN2, None).await.unwrap();
        assert_eq!(
            eager_after(store, GRP, &GEN).await.unwrap(),
            at,
            "another generation's"
        );
        eager_upto(store, GRP, &GEN, None).await.unwrap();
        assert_eq!(eager_after(store, GRP, &GEN).await.unwrap(), None);
        eager_upto(store, GRP, &GEN, Some(&[5; 16])).await.unwrap();
        assert_eq!(
            eager_after(store, GRP, &GEN).await.unwrap(),
            None,
            "once over"
        );
        // A Regenesis: the new generation's pages are all to be asked
        let c = begin_commit(store, GRP).await.unwrap();
        let hs = [header_at(3, GEN2, 1, 0, Kind::Regenesis)];
        let mv = HeadMove {
            was: Some([2; 32]),
            headers: &hs,
            retire_all: true,
            ..Default::default()
        };
        let moved = move_head(store, GRP, c, &head(3, GEN2, 1, 0), &mv).await;
        assert_eq!(moved.unwrap(), Moved::Done);
        assert_eq!(eager_after(store, GRP, &GEN2).await.unwrap(), Some(None));
        assert_eq!(eager_after(store, GRP, &GEN).await.unwrap(), None);
    }
}

#[tokio::test]
async fn an_upgraded_database_keeps_its_rows_and_its_chains_take_group_keys() {
    let dbs = databases().await;
    for store in &dbs.stores {
        // As 1.11.0 left it: the kept log of 0010, a writer with one chain
        l4f_accounts::migrate::run(store).await.unwrap();
        let shipped = relay_migrator(match store {
            Store::Pg(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/postgres"),
            Store::Lite(_) => sqlx::migrate!("../voipc-relay-accounts/migrations/sqlite"),
        });
        match store {
            Store::Pg(b) => shipped.run_to(10, &b.0).await,
            Store::Lite(b) => shipped.run_to(10, &b.0).await,
        }
        .unwrap();
        let ann = account(store, "ann").await;
        let chain: i32 = db!(store, pool => {
            let writer: i32 = sqlx::query_scalar("INSERT INTO voipc_writers (conv, owner) VALUES ($1, $2) RETURNING id")
                .bind(GRP)
                .bind(&ann[..])
                .fetch_one(pool)
                .await
                .unwrap();
            sqlx::query_scalar(
                "INSERT INTO voipc_chains (writer, chain, top, self_wrap, created_at) VALUES ($1, 1, 0, $2, 0) RETURNING id",
            )
            .bind(writer)
            .bind(&[1u8; 40][..])
            .fetch_one(pool)
            .await
            .unwrap()
        });
        // Then every release to today's head, 0013 included
        open(store).await;
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_chains").await, 1);
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_writers").await, 1);
        db!(store, pool => {
            sqlx::query("INSERT INTO voipc_gk_chains (chain_id, grp, gen, epoch, idx, sealed) VALUES ($1, $2, $3, 4, 0, $4)")
                .bind(chain)
                .bind(GRP)
                .bind(&GEN[..])
                .bind(&[2u8; 80][..])
                .execute(pool)
                .await
                .unwrap();
        });
        let keys = SeatKeys {
            n: 1,
            kem: vec![1; 1569],
            dh: vec![2; 33],
            made: 10,
            sig: vec![3; 64],
            published: 11,
        };
        assert!(put_seat_keys(store, &ann, &keys).await.unwrap());
        // A gk chain goes with its chain, seat keys with their account
        db!(store, pool => {
            sqlx::query("DELETE FROM voipc_chains WHERE id = $1").bind(chain).execute(pool).await.unwrap();
            sqlx::query("DELETE FROM acct_users WHERE id = $1").bind(&ann[..]).execute(pool).await.unwrap();
        });
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_chains").await,
            0
        );
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_seatkeys").await,
            0
        );
    }
}

#[tokio::test]
async fn the_switch_and_restores_decide_the_incarnation() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        assert_eq!(gk_incarnation(store).await.unwrap(), None);
        assert_eq!(gk_switch(store).await.unwrap(), None);
        // Off: nothing made
        assert_eq!(gk_start(store, false).await.unwrap(), None);
        assert_eq!(gk_switch(store).await.unwrap(), Some(false));
        assert_eq!(gk_incarnation(store).await.unwrap(), None);
        // The first start with it on makes one, which the next keeps
        let a = gk_start(store, true).await.unwrap().unwrap();
        assert_eq!(gk_switch(store).await.unwrap(), Some(true));
        assert_eq!(gk_start(store, true).await.unwrap(), Some(a));
        // Off keeps it; back on is a new one (exits of the off run reached nobody)
        assert_eq!(gk_start(store, false).await.unwrap(), None);
        assert_eq!(gk_incarnation(store).await.unwrap(), Some(a));
        let b = gk_start(store, true).await.unwrap().unwrap();
        assert_ne!(a, b);
        // A restore's command
        let c = new_incarnation(store).await.unwrap();
        assert_ne!(b, c);
        assert_eq!(gk_start(store, true).await.unwrap(), Some(c));
    }
}

/// DEV-3: a restore takes the entries' numbers back with it. A device that had read further
/// asks past its own mark, and what was written to it while it was away got numbers below that:
/// it never showed them, with nothing to say so.
#[tokio::test]
async fn a_device_that_read_past_a_restore_gets_what_is_written_after_it() {
    use crate::accounts::db::log;
    use voipc_protocol::messages::AccountReply;
    let dbs = databases().await;
    for store in &dbs.stores {
        let relay = open(store).await;
        let ann = account(store, "ann").await;
        let bob = account(store, "bob").await;
        let conv = voipc_protocol::conv::dm_conv(&ann, &bob);
        let write = || async {
            db!(store, pool => {
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct) VALUES ($1, $2, 1, 1, 9007199254740991, $3) RETURNING seq",
                )
                .bind(&conv)
                .bind(&bob[..])
                .bind(&[7u8; 4][..])
                .fetch_one(pool)
                .await
                .unwrap()
            })
        };
        let read = |after: i64| {
            let (relay, conv) = (&relay, &conv);
            async move {
                match log::fetch(relay, AccountId(ann), conv, after)
                    .await
                    .unwrap()
                {
                    AccountReply::LogPage { entries, .. } => entries.len(),
                    other => panic!("{other:?}"),
                }
            }
        };
        // On a log nobody wrote to yet it goes as well
        log::number_past_restore(store).await.unwrap();
        for _ in 0..5 {
            write().await;
        }
        let backup = write().await;
        for _ in 0..5 {
            write().await;
        }
        let mark = write().await;
        assert_eq!(read(mark).await, 0, "ann has read everything");
        // The restore: the rows since the backup are gone, and their numbers free again
        match store {
            Store::Lite(b) => {
                sqlx::query("DELETE FROM voipc_log WHERE seq > $1")
                    .bind(backup)
                    .execute(&b.0)
                    .await
                    .unwrap();
                sqlx::query("UPDATE sqlite_sequence SET seq = $1 WHERE name = 'voipc_log'")
                    .bind(backup)
                    .execute(&b.0)
                    .await
                    .unwrap();
            }
            Store::Pg(b) => {
                sqlx::query("DELETE FROM voipc_log WHERE seq > $1")
                    .bind(backup)
                    .execute(&b.0)
                    .await
                    .unwrap();
                sqlx::query("SELECT setval(pg_get_serial_sequence('voipc_log', 'seq'), $1)")
                    .bind(backup)
                    .execute(&b.0)
                    .await
                    .unwrap();
            }
        }
        log::number_past_restore(store).await.unwrap();
        let new = write().await;
        assert_eq!(
            read(mark).await,
            1,
            "what came while ann was away: {new} past {mark}"
        );
        assert!(new < 1 << 53, "a browser counts to 2^53");
        assert_eq!(write().await, new + 1, "and on from there");
        // A second restore on top of it
        log::number_past_restore(store).await.unwrap();
        assert!(write().await > new + 1000);
    }
}

#[tokio::test]
async fn a_commit_is_read_only_once_its_head_moved() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let c = begin_commit(store, GRP).await.unwrap();
        assert_eq!(
            put_vids(store, GRP, c, &GEN, &[(B1, V1)]).await.unwrap(),
            None
        );
        let made = put_lists(store, GRP, c, &GEN, &[version(B1, V1, 1, &[rec(1)])]).await;
        assert_eq!(made.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN, &[new_seat(1, B1)])
            .await
            .unwrap();
        put_rows(store, GRP, c, &GEN, &[row_to(B1, V1, rec(1), 1)])
            .await
            .unwrap();
        put_welcomes(store, GRP, c, &GEN, &[seat_welcome(rec(1), B1, V1)])
            .await
            .unwrap();
        let seal = Seal {
            epoch: 1,
            b: B1,
            v: V1,
            bytes: vec![9; 60],
        };
        put_seals(store, GRP, c, &GEN, std::slice::from_ref(&seal))
            .await
            .unwrap();
        let base = KeyringPiece {
            epoch: 1,
            j: 0,
            bytes: vec![8; 100],
        };
        put_keyring(store, GRP, c, &GEN, std::slice::from_ref(&base))
            .await
            .unwrap();
        let k = Krk {
            epoch: 1,
            holder: [0x11; 32],
            maker: maker(),
            bytes: vec![4; 1662],
        };
        put_krk(store, GRP, c, &GEN, std::slice::from_ref(&k))
            .await
            .unwrap();
        // Written, and nothing reads it
        assert_eq!(group(store, GRP).await.unwrap(), None);
        assert!(current_lists(store, GRP, &GEN).await.unwrap().is_empty());
        assert_eq!(list(store, GRP, &GEN, B1, V1).await.unwrap(), None);
        assert!(lists_at(store, GRP, &GEN, 1).await.unwrap().is_empty());
        assert!(seats(store, GRP, &GEN).await.unwrap().is_empty());
        assert_eq!(seat(store, GRP, &GEN, &rec(1)).await.unwrap(), None);
        let w = welcome(store, GRP, &GEN, &rec(1), WelcomeKind::Seat, 1).await;
        assert_eq!(w.unwrap(), None);
        assert!(welcomes_of(store, GRP, &GEN, &rec(1))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(row(store, GRP, &GEN, B1, V1, &rec(1)).await.unwrap(), None);
        assert!(rows_of_seat(store, GRP, &GEN, &rec(1))
            .await
            .unwrap()
            .is_empty());
        assert!(seals(store, GRP, &GEN, 1).await.unwrap().is_empty());
        assert_eq!(seal_of_none(store).await, None);
        assert!(keyring(store, GRP, &GEN, 1).await.unwrap().is_empty());
        assert_eq!(krk(store, GRP, &GEN, 1, &[0x11; 32]).await.unwrap(), None);
        assert!(krks(store, GRP, &GEN, 1).await.unwrap().is_empty());
        // The head moves, and all of it is there at once
        let hs = [header_at(1, GEN, 1, 0, Kind::Genesis)];
        let mv = HeadMove {
            headers: &hs,
            ..Default::default()
        };
        let h = head(1, GEN, 1, 0);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        assert_eq!(pending(store).await, 0);
        let g = group(store, GRP).await.unwrap().unwrap();
        assert_eq!(g.head, h);
        assert_eq!(groups(store).await.unwrap(), vec![GRP.to_string()]);
        assert_eq!(gens(store, GRP).await.unwrap().len(), 1);
        let lists = current_lists(store, GRP, &GEN).await.unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!((lists[0].b, lists[0].v, lists[0].current), (B1, V1, true));
        assert_eq!(lists[0].seats, vec![rec(1)]);
        assert_eq!(
            seats(store, GRP, &GEN).await.unwrap(),
            vec![new_seat(1, B1)]
        );
        touch_seats(store, GRP, &GEN, &[rec(1)], 86_400_000)
            .await
            .unwrap();
        let used = seat(store, GRP, &GEN, &rec(1)).await.unwrap().unwrap();
        assert_eq!(used.last_use, 86_400_000);
        let w = welcome(store, GRP, &GEN, &rec(1), WelcomeKind::Seat, 1).await;
        assert_eq!(w.unwrap(), Some(seat_welcome(rec(1), B1, V1)));
        let r = row(store, GRP, &GEN, B1, V1, &rec(1)).await.unwrap();
        assert_eq!(r, Some(row_to(B1, V1, rec(1), 1)));
        assert_eq!(seals(store, GRP, &GEN, 1).await.unwrap(), vec![seal]);
        assert_eq!(keyring(store, GRP, &GEN, 1).await.unwrap(), vec![base]);
        assert_eq!(krks(store, GRP, &GEN, 1).await.unwrap(), vec![k]);
        assert_eq!(headers(store, GRP, &GEN).await.unwrap(), hs.to_vec());
        assert_eq!(
            opening(store, GRP, &GEN, 1).await.unwrap(),
            Some(hs[0].clone())
        );
        // Once is all
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::NotPending
        );
    }
}

async fn seal_of_none(store: &Store) -> Option<Seal> {
    seal(store, GRP, &GEN, 1, B1, V1).await.unwrap()
}

#[tokio::test]
async fn a_head_move_over_another_head_changes_nothing() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // Built on a head this relay never had
        let moved = open_epoch(store, 9, 2, 2, V2, &[rec(1)], HeadMove::default()).await;
        assert_eq!(moved, Moved::OtherHead);
        // Or on none, where there is one
        let c = begin_commit(store, GRP).await.unwrap();
        let h = head(3, GEN, 2, 0);
        let mv = HeadMove::default();
        let moved = move_head(store, GRP, c, &h, &mv).await.unwrap();
        assert_eq!(moved, Moved::OtherHead);
        let g = group(store, GRP).await.unwrap().unwrap();
        assert_eq!(g.head, head(1, GEN, 1, 0));
        let lists = current_lists(store, GRP, &GEN).await.unwrap();
        assert_eq!(lists.iter().map(|l| l.v).collect::<Vec<_>>(), vec![V1]);
        // Both still pending, for the sweep
        assert_eq!(pending(store).await, 2);
        assert_eq!(sweep_orphans(store, GRP, None).await.unwrap(), 2);
        assert_eq!(pending(store).await, 0);
    }
}

#[tokio::test]
async fn an_orphan_is_swept_and_what_moved_the_head_stays() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2]).await;
        let before = stored_bytes(store, GRP).await.unwrap();
        // A Join of seat 3 into B2 that also moves seat 2 there, never moved
        let c = begin_commit(store, GRP).await.unwrap();
        assert_eq!(
            put_vids(store, GRP, c, &GEN, &[(B2, V2)]).await.unwrap(),
            None
        );
        let made = put_lists(
            store,
            GRP,
            c,
            &GEN,
            &[version(B2, V2, 1, &[rec(2), rec(3)])],
        )
        .await;
        assert_eq!(made.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN, &[new_seat(3, B2)])
            .await
            .unwrap();
        put_moves(store, GRP, c, &GEN, &[(rec(2), B2)])
            .await
            .unwrap();
        put_rows(store, GRP, c, &GEN, &[row_to(B2, V2, rec(3), 1)])
            .await
            .unwrap();
        put_welcomes(store, GRP, c, &GEN, &[seat_welcome(rec(3), B2, V2)])
            .await
            .unwrap();
        let seal = Seal {
            epoch: 1,
            b: B2,
            v: V2,
            bytes: vec![1; 60],
        };
        put_seals(store, GRP, c, &GEN, &[seal]).await.unwrap();
        let delta = KeyringPiece {
            epoch: 1,
            j: 1,
            bytes: vec![2; 119],
        };
        put_keyring(store, GRP, c, &GEN, &[delta]).await.unwrap();
        let k = Krk {
            epoch: 2,
            holder: [0x11; 32],
            maker: maker(),
            bytes: vec![3; 1662],
        };
        put_krk(store, GRP, c, &GEN, &[k]).await.unwrap();
        // The one being stored is spared
        let busy = begin_commit(store, GRP).await.unwrap();
        assert_eq!(sweep_orphans(store, GRP, Some(busy)).await.unwrap(), 1);
        assert_eq!(pending(store).await, 1);
        for t in [
            "SELECT COUNT(*) FROM voipc_gk_lists WHERE seats IS NOT NULL AND epoch_until IS NULL AND NOT current",
            "SELECT COUNT(*) FROM voipc_gk_seats WHERE next_commit IS NOT NULL OR b IS NULL",
        ] {
            assert_eq!(scalar(store, t).await, 0, "{t}");
        }
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_rows").await, 2);
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_welcomes").await,
            1
        );
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_seals").await,
            1
        );
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_keyring").await,
            1
        );
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_krk").await, 1);
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_vids").await, 1);
        assert_eq!(stored_bytes(store, GRP).await.unwrap(), before);
        // Seat 2 stays where the head has it, and the orphan's version id is free again
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().b,
            B1
        );
        assert_eq!(seat(store, GRP, &GEN, &rec(3)).await.unwrap(), None);
        assert_eq!(
            put_vids(store, GRP, busy, &GEN, &[(B2, V2)]).await.unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn a_rebase_takes_over_its_stale_attempt_and_never_reads_what_it_left() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        let rows_before = scalar(store, "SELECT COUNT(*) FROM voipc_gk_rows").await;
        // A Join whose store failed: B2 v2 for seats 2 and 3
        let stale = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, stale, &GEN, &[(B2, V2)])
            .await
            .unwrap();
        let both = version(B2, V2, 1, &[rec(2), rec(3)]);
        let made = put_lists(store, GRP, stale, &GEN, std::slice::from_ref(&both)).await;
        assert_eq!(made.unwrap(), None);
        let rows = [row_to(B2, V2, rec(2), 1), row_to(B2, V2, rec(3), 1)];
        put_rows(store, GRP, stale, &GEN, &rows).await.unwrap();
        // Its rebase reuses the version, the same seats, a Join later
        let rebase = begin_commit(store, GRP).await.unwrap();
        let used = put_vids(store, GRP, rebase, &GEN, &[(B2, V2)]).await;
        assert_eq!(used.unwrap(), None);
        let again = List {
            epoch_made: 2,
            ..both
        };
        let made = put_lists(store, GRP, rebase, &GEN, &[again]).await;
        assert_eq!(made.unwrap(), None);
        // The stale attempt goes while the rebase is pending: nothing it wrote is read
        assert_eq!(sweep_orphans(store, GRP, Some(rebase)).await.unwrap(), 1);
        assert_eq!(list(store, GRP, &GEN, B2, V2).await.unwrap(), None);
        for i in [2, 3] {
            let r = row(store, GRP, &GEN, B2, V2, &rec(i)).await.unwrap();
            assert_eq!(r, None, "seat {i}");
            let mine = rows_of_seat(store, GRP, &GEN, &rec(i)).await.unwrap();
            assert!(mine.is_empty(), "seat {i}");
        }
        // Its rows replace what the stale one left in the version, here seat 2's only
        put_rows(store, GRP, rebase, &GEN, &rows[..1])
            .await
            .unwrap();
        let left = scalar(store, "SELECT COUNT(*) FROM voipc_gk_rows").await;
        assert_eq!(left, rows_before + 1);
        let hs = [header_at(2, GEN, 1, 1, Kind::Join)];
        let mv = HeadMove {
            was: Some([1; 32]),
            headers: &hs,
            ..Default::default()
        };
        let h = head(2, GEN, 1, 1);
        let moved = move_head(store, GRP, rebase, &h, &mv).await.unwrap();
        assert_eq!(moved, Moved::Done);
        let landed = list(store, GRP, &GEN, B2, V2).await.unwrap().unwrap();
        assert_eq!((landed.epoch_made, landed.current), (2, true));
        let r = row(store, GRP, &GEN, B2, V2, &rec(2)).await.unwrap();
        assert_eq!(r, Some(rows[0].clone()));
        assert_eq!(row(store, GRP, &GEN, B2, V2, &rec(3)).await.unwrap(), None);
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_vids").await, 2);
    }
}

#[tokio::test]
async fn a_rebase_reuses_a_version_only_for_its_bucket_and_seats_and_never_a_ratchet() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // A stale opening: B2 v2 for seats 2 and 3, and B1 ratcheted to v3
        let stale = begin_commit(store, GRP).await.unwrap();
        let used = put_vids(store, GRP, stale, &GEN, &[(B2, V2), (B1, V3)]).await;
        assert_eq!(used.unwrap(), None);
        let both = version(B2, V2, 2, &[rec(2), rec(3)]);
        let ratchet = List {
            via: Some(V1),
            base_v: V1,
            ..version(B1, V3, 2, &[rec(1)])
        };
        let made = put_lists(store, GRP, stale, &GEN, &[both.clone(), ratchet.clone()]).await;
        assert_eq!(made.unwrap(), None);
        let rebase = begin_commit(store, GRP).await.unwrap();
        // The id for another bucket
        let used = put_vids(store, GRP, rebase, &GEN, &[(B1, V2)]).await;
        assert_eq!(used.unwrap(), Some(V2));
        // The version with other seats
        let used = put_vids(store, GRP, rebase, &GEN, &[(B2, V2), (B1, V3)]).await;
        assert_eq!(used.unwrap(), None);
        let fewer = version(B2, V2, 2, &[rec(2)]);
        let made = put_lists(store, GRP, rebase, &GEN, &[fewer]).await;
        assert_eq!(made.unwrap(), Some((B2, V2)));
        // A ratchet, even the same one
        let made = put_lists(store, GRP, rebase, &GEN, &[ratchet]).await;
        assert_eq!(made.unwrap(), Some((B1, V3)));
        // The same seats it may
        let made = put_lists(store, GRP, rebase, &GEN, &[both]).await;
        assert_eq!(made.unwrap(), None);
        // What it was refused is still the stale attempt's, and goes with it
        assert_eq!(sweep_orphans(store, GRP, Some(rebase)).await.unwrap(), 1);
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_lists").await,
            2
        );
    }
}

#[tokio::test]
async fn material_is_stored_only_for_a_commit_pending_in_its_group() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let moved = genesis(store, &[2]).await;
        let other = begin_commit(store, "c:other").await.unwrap();
        let seal = Seal {
            epoch: 5,
            b: B2,
            v: V2,
            bytes: vec![1; 60],
        };
        let piece = KeyringPiece {
            epoch: 5,
            j: 0,
            bytes: vec![2; 100],
        };
        let k = Krk {
            epoch: 5,
            holder: [0x33; 32],
            maker: maker(),
            bytes: vec![3; 1662],
        };
        // Another group's commit, and one that moved the head already
        for c in [other, moved] {
            let lists = [version(B2, V2, 5, &[rec(2)])];
            assert!(put_vids(store, GRP, c, &GEN, &[(B2, V2)]).await.is_err());
            assert!(put_lists(store, GRP, c, &GEN, &lists).await.is_err());
            let seats = [new_seat(4, B2)];
            assert!(put_new_seats(store, GRP, c, &GEN, &seats).await.is_err());
            let moves = [(rec(2), B2)];
            assert!(put_moves(store, GRP, c, &GEN, &moves).await.is_err());
            let rows = [row_to(B1, V1, rec(1), 1)];
            assert!(put_rows(store, GRP, c, &GEN, &rows).await.is_err());
            let w = [seat_welcome(rec(4), B2, V2)];
            assert!(put_welcomes(store, GRP, c, &GEN, &w).await.is_err());
            let seals_in = std::slice::from_ref(&seal);
            assert!(put_seals(store, GRP, c, &GEN, seals_in).await.is_err());
            let ring = std::slice::from_ref(&piece);
            assert!(put_keyring(store, GRP, c, &GEN, ring).await.is_err());
            let krk_in = std::slice::from_ref(&k);
            assert!(put_krk(store, GRP, c, &GEN, krk_in).await.is_err());
        }
        // Nothing of it was written
        assert!(seals(store, GRP, &GEN, 5).await.unwrap().is_empty());
        assert!(keyring(store, GRP, &GEN, 5).await.unwrap().is_empty());
        assert_eq!(krk(store, GRP, &GEN, 5, &[0x33; 32]).await.unwrap(), None);
        assert_eq!(list(store, GRP, &GEN, B2, V2).await.unwrap(), None);
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().b,
            B1
        );
        for t in [
            "SELECT COUNT(*) FROM voipc_gk_seats",
            "SELECT COUNT(*) FROM voipc_gk_vids",
            "SELECT COUNT(*) FROM voipc_gk_lists",
            "SELECT COUNT(*) FROM voipc_gk_welcomes",
        ] {
            let genesis_wrote = if t.contains("seats") { 2 } else { 1 };
            assert_eq!(scalar(store, t).await, genesis_wrote, "{t}");
        }
    }
}

#[tokio::test]
async fn the_sweeps_spare_a_new_generation_being_stored() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // A Genesis of GEN2 stored over the old head
        let c = begin_commit(store, GRP).await.unwrap();
        assert_eq!(
            put_vids(store, GRP, c, &GEN2, &[(B2, V1)]).await.unwrap(),
            None
        );
        let lists = [version(B2, V1, 1, &[rec(1)])];
        assert_eq!(put_lists(store, GRP, c, &GEN2, &lists).await.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN2, &[new_seat(1, B2)])
            .await
            .unwrap();
        let base = KeyringPiece {
            epoch: 1,
            j: 0,
            bytes: vec![0x4b; 147],
        };
        put_keyring(store, GRP, c, &GEN2, std::slice::from_ref(&base))
            .await
            .unwrap();
        let k = Krk {
            epoch: 1,
            holder: [0x22; 32],
            maker: maker(),
            bytes: vec![0x4b; 1662],
        };
        put_krk(store, GRP, c, &GEN2, std::slice::from_ref(&k))
            .await
            .unwrap();
        // The 10-minute sweeps, by the head's generation
        crate::gk::store::sweep_keyrings(store, GRP, &GEN, 1)
            .await
            .unwrap();
        crate::gk::store::sweep_stale(store, GRP).await.unwrap();
        let hs = [header_at(5, GEN2, 1, 0, Kind::Genesis)];
        let mv = HeadMove {
            was: Some([1; 32]),
            headers: &hs,
            ..Default::default()
        };
        let h = head(5, GEN2, 1, 0);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        assert_eq!(keyring(store, GRP, &GEN2, 1).await.unwrap(), vec![base]);
        assert_eq!(
            krk(store, GRP, &GEN2, 1, &[0x22; 32]).await.unwrap(),
            Some(k)
        );
        assert_eq!(seats(store, GRP, &GEN2).await.unwrap().len(), 1);
        let later = begin_commit(store, GRP).await.unwrap();
        let used = put_vids(store, GRP, later, &GEN2, &[(B2, V1)]).await;
        assert_eq!(used.unwrap(), Some(V1));
    }
}

#[tokio::test]
async fn a_reset_leaves_the_generation_that_replaces_it() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // The new incarnation's Genesis lands before the reset of the old one is done
        let c = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, c, &GEN2, &[(B2, V1)]).await.unwrap();
        let lists = [version(B2, V1, 1, &[rec(1)])];
        assert_eq!(put_lists(store, GRP, c, &GEN2, &lists).await.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN2, &[new_seat(1, B2)])
            .await
            .unwrap();
        let w = seat_welcome(rec(1), B2, V1);
        put_welcomes(store, GRP, c, &GEN2, std::slice::from_ref(&w))
            .await
            .unwrap();
        let base = KeyringPiece {
            epoch: 1,
            j: 0,
            bytes: vec![0x4b; 147],
        };
        put_keyring(store, GRP, c, &GEN2, std::slice::from_ref(&base))
            .await
            .unwrap();
        let hs = [header_at(5, GEN2, 1, 0, Kind::Genesis)];
        let mv = HeadMove {
            was: Some([1; 32]),
            headers: &hs,
            ..Default::default()
        };
        let mut h = head(5, GEN2, 1, 0);
        h.incarnation = [4; 16];
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        while reset_step(store, GRP, &GEN).await.unwrap() > 0 {}
        assert!(keyring(store, GRP, &GEN, 1).await.unwrap().is_empty());
        assert_eq!(krk(store, GRP, &GEN, 1, &[0x11; 32]).await.unwrap(), None);
        assert_eq!(keyring(store, GRP, &GEN2, 1).await.unwrap(), vec![base]);
        let got = welcome(store, GRP, &GEN2, &rec(1), WelcomeKind::Seat, 1).await;
        assert_eq!(got.unwrap(), Some(w));
    }
}

#[tokio::test]
async fn an_accounts_seats_are_found_in_every_group() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2]).await;
        // Seat 2 also in another group, and a Join of seat 4 not yet the head
        let c = begin_commit(store, "c:other").await.unwrap();
        put_vids(store, "c:other", c, &GEN2, &[(B2, V2)])
            .await
            .unwrap();
        let lists = [version(B2, V2, 1, &[rec(2)])];
        let made = put_lists(store, "c:other", c, &GEN2, &lists).await;
        assert_eq!(made.unwrap(), None);
        put_new_seats(store, "c:other", c, &GEN2, &[new_seat(2, B2)])
            .await
            .unwrap();
        let h = head(9, GEN2, 1, 0);
        let mv = HeadMove::default();
        let moved = move_head(store, "c:other", c, &h, &mv).await.unwrap();
        assert_eq!(moved, Moved::Done);
        let join = begin_commit(store, GRP).await.unwrap();
        let lists = [version(B2, V3, 1, &[rec(4)])];
        put_vids(store, GRP, join, &GEN, &[(B2, V3)]).await.unwrap();
        assert_eq!(
            put_lists(store, GRP, join, &GEN, &lists).await.unwrap(),
            None
        );
        put_new_seats(store, GRP, join, &GEN, &[new_seat(4, B2)])
            .await
            .unwrap();
        let mut two = seats_of_account(store, &[2; 16]).await.unwrap();
        two.sort_by(|a, b| a.0.cmp(&b.0));
        let want = vec![
            ("c:general".to_string(), GEN, new_seat(2, B1)),
            ("c:other".to_string(), GEN2, new_seat(2, B2)),
        ];
        assert_eq!(two, want);
        assert_eq!(seats_of_account(store, &[1; 16]).await.unwrap().len(), 1);
        assert!(seats_of_account(store, &[4; 16]).await.unwrap().is_empty());
    }
}

/// SQLite runs without ANALYZE, so it takes the primary key's `(grp, gen)` prefix over a
/// secondary index unless a statement names its rows by key through that index.
#[tokio::test]
async fn the_big_tables_are_read_and_moved_through_their_indexes_on_sqlite() {
    let dbs = databases().await;
    let store = &dbs.stores[0];
    open(store).await;
    let plan = |sql: &'static str| async move {
        // Each `$n` bound, the values aside
        let binds = (1..10).filter(|n| sql.contains(&format!("${n}"))).count();
        let rows: Vec<(i64, i64, i64, String)> = db!(store, pool => {
            let mut q = sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")));
            for _ in 0..binds {
                q = q.bind(0i64);
            }
            q.fetch_all(pool).await.unwrap()
        });
        rows.into_iter().map(|r| r.3).collect::<Vec<_>>()
    };
    let wide = |steps: &[String]| {
        steps.iter().any(|d| {
            d.ends_with("PRIMARY KEY (grp=?)")
                || d.ends_with("PRIMARY KEY (grp=? AND gen=?)")
                || d.starts_with("SCAN")
        })
    };
    for (sql, index) in [
        (LISTS_AT, "voipc_gk_lists_until"),
        (LISTS_AT, "voipc_gk_lists_current"),
        (ROWS_READ_BY_SEAT, "voipc_gk_rows_seat"),
        (LISTS_LAND, "voipc_gk_lists_commit"),
        (SEATS_LAND, "voipc_gk_seats_next"),
        (VIDS_LAND, "voipc_gk_vids_pending"),
    ] {
        let steps = plan(sql).await;
        assert!(
            steps.iter().any(|d| d.contains(index)),
            "{index}: {steps:?}"
        );
        assert!(!wide(&steps), "{steps:?}");
    }
}

/// Writers beside the store on SQLite's 32 connections (config.rs DB_CONNECTIONS): a
/// deferred transaction that reads before it writes would fail at once (BUSY) whenever one of
/// them wrote in between; and two publishes of one account's seat keys at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_store_writes_beside_other_writers_and_waits_its_turn() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        let ann = account(store, "ann").await;
        let stop = Arc::new(AtomicBool::new(false));
        let errors = Arc::new(AtomicUsize::new(0));
        let mut others = Vec::new();
        for i in 0..3u8 {
            let (st, stop, errors) = (store.clone(), stop.clone(), errors.clone());
            others.push(tokio::spawn(async move {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let done = db!(&st, pool => {
                        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ($1, $2) ON CONFLICT (k) DO UPDATE SET v = excluded.v")
                            .bind(format!("gk-test-{i}"))
                            .bind(n.to_be_bytes().to_vec())
                            .execute(pool)
                            .await
                            .map(|_| ())
                    });
                    if done.is_err() {
                        errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }));
        }
        for round in 0..20u64 {
            let c = begin_commit(store, GRP).await.unwrap();
            // 40 versions of 25 seats: one batch of rows checks 40 lists, then writes
            let lists: Vec<List> = (0..40u64)
                .map(|i| {
                    let seats: Vec<SeatRec> =
                        (0..25u16).map(|s| rec(1000 + i as u16 * 25 + s)).collect();
                    version(
                        10_000 + round * 100 + i,
                        20_000 + round * 100 + i,
                        1,
                        &seats,
                    )
                })
                .collect();
            assert_eq!(put_lists(store, GRP, c, &GEN, &lists).await.unwrap(), None);
            let rows: Vec<BucketRow> = lists
                .iter()
                .flat_map(|l| l.seats.iter().map(move |s| row_to(l.b, l.v, *s, 1)))
                .collect();
            put_rows(store, GRP, c, &GEN, &rows).await.unwrap();
            gk_start(store, true).await.unwrap();
            // Two devices of one account publish at once: one wins, neither errs
            let keys = |n: u64| SeatKeys {
                n: n as u32,
                kem: vec![1; 1569],
                dh: vec![2; 33],
                made: 1,
                sig: vec![3; 64],
                published: 1,
            };
            let (one, two) = (keys(2 * round + 1), keys(2 * round + 2));
            let (a, b) = tokio::join!(
                put_seat_keys(store, &ann, &one),
                put_seat_keys(store, &ann, &two),
            );
            assert!(a.unwrap() | b.unwrap());
            let now = seat_keys(store, &ann).await.unwrap().unwrap();
            assert!(now.n > 2 * round as u32);
        }
        stop.store(true, Ordering::Relaxed);
        for o in others {
            o.await.unwrap();
        }
        assert_eq!(errors.load(Ordering::Relaxed), 0);
        let current = "SELECT COUNT(*) FROM voipc_gk_seatkeys WHERE current";
        assert_eq!(scalar(store, current).await, 1);
    }
}

#[tokio::test]
async fn a_version_id_is_used_once_a_generation() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        let c = begin_commit(store, GRP).await.unwrap();
        let used = put_vids(store, GRP, c, &GEN, &[(B1, V3), (B1, V1)])
            .await
            .unwrap();
        assert_eq!(used, Some(V1));
        // Another generation may draw it
        assert_eq!(
            put_vids(store, GRP, c, &GEN2, &[(B1, V1)]).await.unwrap(),
            None
        );
        // A stale attempt's id is taken over by its rebase, then used for good
        let stale = begin_commit(store, GRP).await.unwrap();
        assert_eq!(
            put_vids(store, GRP, stale, &GEN, &[(B1, V2)])
                .await
                .unwrap(),
            None
        );
        let moved = open_epoch(store, 1, 2, 2, V2, &[rec(1)], HeadMove::default()).await;
        assert_eq!(moved, Moved::Done);
        let later = begin_commit(store, GRP).await.unwrap();
        let used = put_vids(store, GRP, later, &GEN, &[(B1, V2)])
            .await
            .unwrap();
        assert_eq!(used, Some(V2));
        // So is a version already stored
        let landed = list(store, GRP, &GEN, B1, V2).await.unwrap().unwrap();
        let made = put_lists(store, GRP, later, &GEN, &[landed]).await;
        assert_eq!(made.unwrap(), Some((B1, V2)));
    }
}

/// A kept read of a seat a Join added (T1e A) is answered at its epoch's last Join: the
/// last header kept of an epoch is its last Join, or its opening while none followed.
#[tokio::test]
async fn an_epochs_last_header_is_its_last_join_or_its_opening() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        let last = |e| async move { epoch_last(store, GRP, &GEN, e).await.unwrap() };
        assert_eq!(last(1).await.map(|h| (h.d, h.j)), Some(([1; 32], 0)));
        assert_eq!(last(2).await, None);
        let mut was = [1u8; 32];
        for (d, epoch, j, kind) in [
            (2u8, 1, 1, Kind::Join),
            (3, 1, 2, Kind::Join),
            (4, 2, 0, Kind::Fresh),
        ] {
            let c = begin_commit(store, GRP).await.unwrap();
            let hs = [header_at(d, GEN, epoch, j, kind)];
            let mv = HeadMove {
                was: Some(was),
                headers: &hs,
                ..Default::default()
            };
            let h = head(d, GEN, epoch, j);
            assert_eq!(
                move_head(store, GRP, c, &h, &mv).await.unwrap(),
                Moved::Done
            );
            was = [d; 32];
        }
        let j2 = last(1).await.unwrap();
        assert_eq!((j2.d, j2.j, j2.kind), ([3; 32], 2, Kind::Join));
        let o = last(2).await.unwrap();
        assert_eq!((o.d, o.j, o.kind), ([4; 32], 0, Kind::Fresh));
        assert_eq!(
            opening(store, GRP, &GEN, 1).await.unwrap().map(|h| h.d),
            Some([1; 32])
        );
        assert_eq!(epoch_last(store, GRP, &[9; 16], 1).await.unwrap(), None);
    }
}

#[tokio::test]
async fn an_opening_retires_what_it_replaces_and_a_join_nothing() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // A Join: seat 2 in a new bucket B2
        let c = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, c, &GEN, &[(B2, V2)]).await.unwrap();
        let made = put_lists(store, GRP, c, &GEN, &[version(B2, V2, 1, &[rec(2)])]).await;
        assert_eq!(made.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN, &[new_seat(2, B2)])
            .await
            .unwrap();
        let hs = [header_at(2, GEN, 1, 1, Kind::Join)];
        let mv = HeadMove {
            was: Some([1; 32]),
            headers: &hs,
            ..Default::default()
        };
        let h = head(2, GEN, 1, 1);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        let mut vs: Vec<u64> = current_lists(store, GRP, &GEN)
            .await
            .unwrap()
            .iter()
            .map(|l| l.v)
            .collect();
        vs.sort_unstable();
        assert_eq!(vs, vec![V2, V1]);
        // An opening: B1 re-versioned with seat 2 merged in, B2 dropped
        let c = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, c, &GEN, &[(B1, V3)]).await.unwrap();
        let made = put_lists(
            store,
            GRP,
            c,
            &GEN,
            &[version(B1, V3, 2, &[rec(1), rec(2)])],
        )
        .await;
        assert_eq!(made.unwrap(), None);
        put_moves(store, GRP, c, &GEN, &[(rec(2), B1)])
            .await
            .unwrap();
        let hs = [header_at(3, GEN, 2, 0, Kind::Fresh)];
        let mv = HeadMove {
            was: Some([2; 32]),
            headers: &hs,
            drops: &[B2],
            ..Default::default()
        };
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().b,
            B2
        );
        let h = head(3, GEN, 2, 0);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        let now = current_lists(store, GRP, &GEN).await.unwrap();
        assert_eq!(
            now.iter().map(|l| (l.b, l.v)).collect::<Vec<_>>(),
            vec![(B1, V3)]
        );
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().b,
            B1
        );
        for (b, v) in [(B1, V1), (B2, V2)] {
            let old = list(store, GRP, &GEN, b, v).await.unwrap().unwrap();
            assert_eq!((old.current, old.epoch_until), (false, Some(2)));
        }
        let mut at1: Vec<u64> = lists_at(store, GRP, &GEN, 1)
            .await
            .unwrap()
            .iter()
            .map(|l| l.v)
            .collect();
        at1.sort_unstable();
        assert_eq!(at1, vec![V2, V1]);
        let at2 = lists_at(store, GRP, &GEN, 2).await.unwrap();
        assert_eq!(at2.iter().map(|l| l.v).collect::<Vec<_>>(), vec![V3]);
        // A Regenesis: the signer's new bucket alone; the others' seats are read no more
        let c = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, c, &GEN, &[(B2, 7)]).await.unwrap();
        let made = put_lists(store, GRP, c, &GEN, &[version(B2, 7, 3, &[rec(1)])]).await;
        assert_eq!(made.unwrap(), None);
        put_moves(store, GRP, c, &GEN, &[(rec(1), B2)])
            .await
            .unwrap();
        let hs = [header_at(4, GEN, 3, 0, Kind::Regenesis)];
        let mv = HeadMove {
            was: Some([3; 32]),
            headers: &hs,
            retire_all: true,
            ..Default::default()
        };
        let h = head(4, GEN, 3, 0);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        let now = current_lists(store, GRP, &GEN).await.unwrap();
        assert_eq!(
            now.iter().map(|l| (l.b, l.v)).collect::<Vec<_>>(),
            vec![(B2, 7)]
        );
        let left = seats(store, GRP, &GEN).await.unwrap();
        assert_eq!(
            left.iter().map(|s| s.seat).collect::<Vec<_>>(),
            vec![rec(1)]
        );
        assert_eq!(crate::gk::store::sweep_stale(store, GRP).await.unwrap(), 1);
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_seats").await,
            1
        );
    }
}

#[tokio::test]
async fn exits_take_their_seats_at_the_head_that_deals_with_them() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2, 3, 4]).await;
        let exit = |seq, i| Exit {
            seq,
            gen: GEN,
            seat: rec(i),
            cause: 1,
            at: 50,
        };
        add_exits(store, GRP, &[exit(1, 2), exit(2, 3), exit(3, 4)])
            .await
            .unwrap();
        assert_eq!(group(store, GRP).await.unwrap().unwrap().head.exits_next, 4);
        // Seat 4 came back before its batch closed, then left again
        drop_exits(store, GRP, &[3]).await.unwrap();
        add_exits(store, GRP, &[exit(4, 4)]).await.unwrap();
        let seqs: Vec<u64> = exits(store, GRP)
            .await
            .unwrap()
            .iter()
            .map(|e| e.seq)
            .collect();
        assert_eq!(seqs, vec![1, 2, 4]);
        // The opening that deals with 1 and 2, and removes their seats (its `removed`)
        let removed = [rec(2).to_vec(), rec(3).to_vec()];
        let mv = HeadMove {
            exits_upto: 2,
            removed: &removed,
            ..Default::default()
        };
        let moved = open_epoch(store, 1, 2, 2, V2, &[rec(1), rec(4)], mv).await;
        assert_eq!(moved, Moved::Done);
        let mut left: Vec<SeatRec> = seats(store, GRP, &GEN)
            .await
            .unwrap()
            .iter()
            .map(|s| s.seat)
            .collect();
        left.sort_unstable();
        assert_eq!(left, vec![rec(1), rec(4)]);
        assert_eq!(exits(store, GRP).await.unwrap(), vec![exit(4, 4)]);
        // A head move never lowers the count (`head()` says 1)
        assert_eq!(group(store, GRP).await.unwrap().unwrap().head.exits_next, 5);
        // Not in a group with no head
        assert!(add_exits(store, "c:other", &[exit(1, 2)]).await.is_err());
    }
}

#[tokio::test]
async fn a_new_generation_is_known_and_ends_the_old_ones() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2]).await;
        let exit = Exit {
            seq: 1,
            gen: GEN,
            seat: rec(2),
            cause: 1,
            at: 50,
        };
        add_exits(store, GRP, &[exit]).await.unwrap();
        // A Genesis of GEN2 over the old head (a restore, the switch)
        let c = begin_commit(store, GRP).await.unwrap();
        put_vids(store, GRP, c, &GEN2, &[(B2, V1)]).await.unwrap();
        let made = put_lists(store, GRP, c, &GEN2, &[version(B2, V1, 1, &[rec(1)])]).await;
        assert_eq!(made.unwrap(), None);
        put_new_seats(store, GRP, c, &GEN2, &[new_seat(1, B2)])
            .await
            .unwrap();
        let hs = [header_at(5, GEN2, 1, 0, Kind::Genesis)];
        let mv = HeadMove {
            was: Some([1; 32]),
            headers: &hs,
            ..Default::default()
        };
        let h = head(5, GEN2, 1, 0);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        let mut known: Vec<Gen> = gens(store, GRP)
            .await
            .unwrap()
            .iter()
            .map(|g| g.0)
            .collect();
        known.sort_unstable();
        assert_eq!(known, vec![GEN, GEN2]);
        assert!(current_lists(store, GRP, &GEN).await.unwrap().is_empty());
        let old = list(store, GRP, &GEN, B1, V1).await.unwrap().unwrap();
        assert_eq!(old.epoch_until, Some(2));
        assert!(exits(store, GRP).await.unwrap().is_empty());
        assert!(seats(store, GRP, &GEN).await.unwrap().is_empty());
        assert_eq!(seats(store, GRP, &GEN2).await.unwrap().len(), 1);
        // What kept history reads stays; the old seats and ids go
        assert_eq!(
            rows_of_seat(store, GRP, &GEN, &rec(2)).await.unwrap().len(),
            1
        );
        assert_eq!(crate::gk::store::sweep_stale(store, GRP).await.unwrap(), 3);
        assert_eq!(
            scalar(store, "SELECT COUNT(*) FROM voipc_gk_seats").await,
            1
        );
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_vids").await, 1);
    }
}

#[tokio::test]
async fn a_seed_welcome_page_raises_its_seats_seed() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2]).await;
        let page = |s| Welcome {
            seat: rec(2),
            kind: WelcomeKind::Seed,
            s,
            version: None,
            maker: maker(),
            bytes: vec![s as u8; 1662],
            made: 60,
        };
        put_seed_welcomes(store, GRP, &GEN, &[page(2)])
            .await
            .unwrap();
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().seed,
            2
        );
        let w = welcome(store, GRP, &GEN, &rec(2), WelcomeKind::Seed, 2).await;
        assert_eq!(w.unwrap(), Some(page(2)));
        // Never lower
        put_seed_welcomes(store, GRP, &GEN, &[page(1)])
            .await
            .unwrap();
        assert_eq!(
            seat(store, GRP, &GEN, &rec(2)).await.unwrap().unwrap().seed,
            2
        );
        // Each kind where it belongs
        let seat_kind = seat_welcome(rec(2), B1, V1);
        assert!(put_seed_welcomes(store, GRP, &GEN, &[seat_kind])
            .await
            .is_err());
        let c = begin_commit(store, GRP).await.unwrap();
        assert!(put_welcomes(store, GRP, c, &GEN, &[page(3)]).await.is_err());
    }
}

#[tokio::test]
async fn seat_keys_only_move_forward() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let ann = account(store, "ann").await;
        let bob = account(store, "bob").await;
        let keys = |n| SeatKeys {
            n,
            kem: vec![n as u8; 1569],
            dh: vec![n as u8; 33],
            made: 100 + u64::from(n),
            sig: vec![3; 64],
            published: 7,
        };
        assert!(put_seat_keys(store, &ann, &keys(2)).await.unwrap());
        assert_eq!(seat_keys(store, &ann).await.unwrap(), Some(keys(2)));
        // Old keys offered again, or the same ones, are refused
        assert!(!put_seat_keys(store, &ann, &keys(2)).await.unwrap());
        assert!(!put_seat_keys(store, &ann, &keys(1)).await.unwrap());
        assert!(put_seat_keys(store, &ann, &keys(3)).await.unwrap());
        assert_eq!(seat_keys(store, &ann).await.unwrap(), Some(keys(3)));
        assert_eq!(seat_keys_at(store, &ann, 2).await.unwrap(), Some(keys(2)));
        assert_eq!(seat_keys(store, &bob).await.unwrap(), None);
        // The eager seats of a channel: its log's members with keys, a page at a time
        assert!(put_seat_keys(store, &bob, &keys(1)).await.unwrap());
        db!(store, pool => {
            for a in [&ann, &bob] {
                sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ($1, $2, 0)")
                    .bind(GRP)
                    .bind(&a[..])
                    .execute(pool)
                    .await
                    .unwrap();
            }
        });
        let first = members_with_seat_keys(store, GRP, None, 1).await.unwrap();
        assert_eq!(first.len(), 1);
        let rest = members_with_seat_keys(store, GRP, Some(&first[0].0), 10)
            .await
            .unwrap();
        assert_eq!(rest.len(), 1);
        let mut found = [(first[0].0, first[0].1.n), (rest[0].0, rest[0].1.n)];
        found.sort_unstable();
        let mut want = [(ann, 3), (bob, 1)];
        want.sort_unstable();
        assert_eq!(found, want);
        assert!(members_with_seat_keys(store, "c:other", None, 10)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(drop_seat_keys(store, &ann).await.unwrap(), 2);
        assert_eq!(seat_keys(store, &ann).await.unwrap(), None);
    }
}

#[tokio::test]
async fn keyholders_are_found_by_member_and_device_and_keep_their_pair_in_a_column_of_its_own() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let m: MemberRec = [1; 17];
        let holder = |kx: u8, device: &[u8]| Holder {
            kx: [kx; 32],
            m,
            device: Some(device.to_vec()),
            rank: 4,
            last_online: 9,
            missed: Misses::default(),
            pair: None,
        };
        let pair = voipc_protocol::gk::EndorsedPair {
            origin: voipc_protocol::gk::origin::DESKTOP,
            u: 0,
            kem: vec![0x31; 1184],
            dh: vec![0x32; 33],
            n: 3,
            made: 1_800_000_000,
            sig: vec![0x33; 64],
        };
        let one = Holder {
            pair: Some(pair.clone()),
            ..holder(1, b"desk-one-0000000")
        };
        put_holder(store, GRP, &one).await.unwrap();
        put_holder(store, GRP, &holder(2, b"desk-two-0000000"))
            .await
            .unwrap();
        put_holder(store, "c:other", &holder(3, b"desk-one-0000000"))
            .await
            .unwrap();
        assert_eq!(holders(store, GRP).await.unwrap().len(), 2);
        assert_eq!(holders_of(store, &m, None).await.unwrap().len(), 3);
        let one = holders_of(store, &m, Some(b"desk-one-0000000"))
            .await
            .unwrap();
        let mut kx: Vec<u8> = one.iter().map(|(_, h)| h.kx[0]).collect();
        kx.sort_unstable();
        assert_eq!(kx, vec![1, 3]);
        let missed = Misses {
            missed: vec![10, 20],
            declined: vec![15],
        };
        assert!(set_holder_seen(store, GRP, &[1; 32], 99, &missed)
            .await
            .unwrap());
        let h = holders(store, GRP).await.unwrap();
        let h1 = h.iter().find(|h| h.kx == [1; 32]).unwrap();
        assert_eq!((h1.last_online, &h1.missed), (99, &missed));
        // The misses written alone leave the pair as it was
        assert_eq!(h1.pair.as_ref(), Some(&pair));
        let h2 = h.iter().find(|h| h.kx == [2; 32]).unwrap();
        assert_eq!(h2.pair, None);
        assert!(drop_holder(store, GRP, &[1; 32]).await.unwrap());
        assert!(!drop_holder(store, GRP, &[1; 32]).await.unwrap());
        assert_eq!(holders(store, GRP).await.unwrap().len(), 1);
    }
}

/// An account seat's record in `GRP`, by its tags.
fn own_seat(a: &[u8; 16], sk: u8) -> SeatRec {
    seat_record(&SeatRef {
        m: MemberId::Account(*a),
        tag_sk: [sk; 8],
        tag_sx: [2; 8],
    })
}

async fn sit(store: &Store, seat: &SeatRec, seed: i64, account: &[u8; 16]) {
    db!(store, pool => {
        sqlx::query(
            "INSERT INTO voipc_gk_seats (grp, gen, seat, dh, b, pool, seed, last_use, account)
                 VALUES ($1, $2, $3, $4, 1, 0, $5, 0, $6)",
        )
        .bind(GRP)
        .bind(&GEN[..])
        .bind(&seat[..])
        .bind(&[5u8; 33][..])
        .bind(seed)
        .bind(&account[..])
        .execute(pool)
        .await
        .unwrap();
    });
}

fn self_row(seed: u32, kind: u8, sk: u8, sealed: usize) -> SelfRowIn {
    SelfRowIn {
        group: GRP.into(),
        gen: GEN,
        seed,
        sk: [sk; 8],
        sx: [2; 8],
        kind,
        sealed: vec![9; sealed],
    }
}

/// C4 `SelfRowPut`: a row only for a seat the account holds (or a row reaches) under that
/// seed or a later one, one per key, a second replacing the first and counted all the same
/// (K1: the count is the rows sent); none for another account's seat or an `r:` group.
#[tokio::test]
async fn self_rows_are_kept_only_for_a_seat_the_account_holds_or_held_and_replace_their_own() {
    use voipc_protocol::gk::SELF_ROW_BYTES;
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let a = account(store, "ann").await;
        sit(store, &own_seat(&a, 1), 3, &a).await;
        let rows = [
            self_row(3, 0, 1, SELF_ROW_BYTES),
            self_row(2, 0, 1, SELF_ROW_BYTES),
            self_row(3, 1, 1, 300),
        ];
        assert_eq!(put_self_rows(store, &a, &rows).await.unwrap(), 3);
        let again = self_row(3, 0, 1, SELF_ROW_BYTES);
        let again = SelfRowIn {
            sealed: vec![8; SELF_ROW_BYTES],
            ..again
        };
        assert_eq!(put_self_rows(store, &a, &[again]).await.unwrap(), 1);
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_self").await, 3);
        let (held, _) = crate::gk::store::rows_of(store, &a, None, 16)
            .await
            .unwrap();
        let replaced = held.iter().find(|r| (r.seed, r.kind) == (3, 0)).unwrap();
        assert_eq!(
            replaced.sealed,
            vec![8; SELF_ROW_BYTES],
            "replaced, not added"
        );
        // A later seed than it holds, a seat of no one's, another account, an `r:` group
        let other = account(store, "bob").await;
        let r_group = SelfRowIn {
            group: "r:00:7".into(),
            ..self_row(3, 0, 1, SELF_ROW_BYTES)
        };
        assert_eq!(
            put_self_rows(
                store,
                &a,
                &[
                    self_row(4, 0, 1, SELF_ROW_BYTES),
                    self_row(3, 0, 5, SELF_ROW_BYTES),
                    r_group
                ]
            )
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            put_self_rows(store, &other, &[self_row(3, 0, 1, SELF_ROW_BYTES)])
                .await
                .unwrap(),
            0
        );
        // A seat gone that a kept row still reaches, under its seed
        db!(store, pool => {
            sqlx::query(
                "INSERT INTO voipc_gk_rows (grp, gen, b, v, seat, s, maker, bytes, epoch_made, commit_id)
                     VALUES ($1, $2, 1, 1, $3, 6, $4, $5, 1, 1)",
            )
            .bind(GRP)
            .bind(&GEN[..])
            .bind(&own_seat(&a, 7)[..])
            .bind(&maker()[..])
            .bind(&[1u8; 60][..])
            .execute(pool)
            .await
            .unwrap();
        });
        assert_eq!(
            put_self_rows(store, &a, &[self_row(6, 1, 7, 300)])
                .await
                .unwrap(),
            1
        );
        // What an identity reset leaves: nothing of the account's
        forget_account(store, &a).await.unwrap();
        assert_eq!(scalar(store, "SELECT COUNT(*) FROM voipc_gk_self").await, 0);
    }
}

/// K1 seals every row `SelfRowsList` gave again at a rotation, those of a seat gone since
/// too (it left, its rows were swept): each replaces its own and is counted, or the app
/// keeps its old seat keys a week. A new row for a seat gone is still refused.
#[tokio::test]
async fn a_rotation_sealing_again_a_row_of_a_seat_gone_since_replaces_it_and_counts() {
    use voipc_protocol::gk::SELF_ROW_BYTES;
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let a = account(store, "ann").await;
        sit(store, &own_seat(&a, 1), 3, &a).await;
        let row = self_row(3, 0, 1, SELF_ROW_BYTES);
        assert_eq!(
            put_self_rows(store, &a, std::slice::from_ref(&row))
                .await
                .unwrap(),
            1
        );
        // Its exit: the seat goes, and nothing reaches it any more
        db!(store, pool => {
            sqlx::query("DELETE FROM voipc_gk_seats").execute(pool).await.unwrap();
        });
        let again = SelfRowIn {
            sealed: vec![8; SELF_ROW_BYTES],
            ..row
        };
        assert_eq!(put_self_rows(store, &a, &[again]).await.unwrap(), 1);
        let (held, _) = crate::gk::store::rows_of(store, &a, None, 16)
            .await
            .unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].sealed, vec![8; SELF_ROW_BYTES]);
        assert_eq!(
            put_self_rows(store, &a, &[self_row(3, 1, 1, 300)])
                .await
                .unwrap(),
            0
        );
    }
}

/// `SelfRowsList` (K1): a page stays under the 64 KiB frame however big the history rows
/// in it, and its `next` goes on from its last row until every one was read.
#[tokio::test]
async fn a_self_rows_page_stays_under_a_frame_and_the_pages_read_every_row() {
    use voipc_protocol::gk::HISTORY_ROW_MAX_BYTES;
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let a = account(store, "ann").await;
        sit(store, &own_seat(&a, 1), 20, &a).await;
        let rows: Vec<SelfRowIn> = (0..10)
            .map(|seed| self_row(seed, 1, 1, HISTORY_ROW_MAX_BYTES))
            .collect();
        assert_eq!(put_self_rows(store, &a, &rows).await.unwrap(), 10);
        let (mut read, mut after) = (Vec::new(), None::<Vec<u8>>);
        loop {
            let (page, next) = crate::gk::store::rows_of(store, &a, after.as_deref(), 256)
                .await
                .unwrap();
            use voipc_protocol::messages::{AccountReply, ServerMessage};
            let frame = AccountReply::SelfRows {
                rows: page.clone(),
                next: next.clone(),
            };
            let frame =
                voipc_protocol::codec::encode_server_msg(&ServerMessage::Account(frame)).unwrap();
            assert!(frame.len() <= 64 * 1024, "a page of {} bytes", frame.len());
            read.extend(page.into_iter().map(|r| r.seed));
            match next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        assert_eq!(read, (0..10).collect::<Vec<u32>>());
    }
}

#[tokio::test]
async fn a_reset_takes_the_keys_and_leaves_what_history_reads() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[2]).await;
        // More than one batch of welcomes
        let many: Vec<Welcome> = (10..1210)
            .map(|i| Welcome {
                seat: rec(i),
                kind: WelcomeKind::Seed,
                s: 2,
                version: None,
                maker: maker(),
                bytes: vec![1; 100],
                made: 1,
            })
            .collect();
        put_seed_welcomes(store, GRP, &GEN, &many).await.unwrap();
        let mut steps = 0;
        while reset_step(store, GRP, &GEN).await.unwrap() > 0 {
            steps += 1;
        }
        assert_eq!(steps, 2);
        for t in [
            "SELECT COUNT(*) FROM voipc_gk_keyring",
            "SELECT COUNT(*) FROM voipc_gk_krk",
            "SELECT COUNT(*) FROM voipc_gk_welcomes",
        ] {
            assert_eq!(scalar(store, t).await, 0, "{t}");
        }
        assert_eq!(seals(store, GRP, &GEN, 1).await.unwrap().len(), 1);
        assert_eq!(
            rows_of_seat(store, GRP, &GEN, &rec(2)).await.unwrap().len(),
            1
        );
        assert_eq!(headers(store, GRP, &GEN).await.unwrap().len(), 1);
        assert_eq!(current_lists(store, GRP, &GEN).await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn names_come_in_order_and_a_sweep_keeps_the_step() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        let n = |epoch, j, kind| Names {
            gen: GEN,
            epoch,
            j,
            kind,
            time: 1_800_000_000 + u64::from(epoch * 10 + j),
            names_hash: [j as u8; 32],
            list: vec![kind; 40],
        };
        // One with a head move, the rest beside it
        genesis(store, &[]).await;
        let c = begin_commit(store, GRP).await.unwrap();
        let joined = [n(1, 1, 0)];
        let mv = HeadMove {
            was: Some([1; 32]),
            names: &joined,
            ..Default::default()
        };
        let h = head(2, GEN, 1, 1);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        put_names(
            store,
            GRP,
            &[n(3, 1, 0), n(1, 2, 0), n(2, 0, 1), n(2, 0, 0)],
        )
        .await
        .unwrap();
        let got = names(store, GRP, &GEN, (1, 2), (3, 0)).await.unwrap();
        let at: Vec<(u32, u32, u8)> = got.iter().map(|x| (x.epoch, x.j, x.kind)).collect();
        assert_eq!(at, vec![(1, 2, 0), (2, 0, 0), (2, 0, 1)]);
        // The step before (2, 0), then everything below it goes
        put_names(store, GRP, &[n(2, 0, 2)]).await.unwrap();
        assert_eq!(sweep_names(store, GRP, &GEN, (2, 0)).await.unwrap(), 2);
        let left = names(store, GRP, &GEN, (0, 0), (9, 9)).await.unwrap();
        let at: Vec<(u32, u32, u8)> = left.iter().map(|x| (x.epoch, x.j, x.kind)).collect();
        assert_eq!(at, vec![(2, 0, 0), (2, 0, 1), (2, 0, 2), (3, 1, 0)]);
        assert_eq!(left[3], n(3, 1, 0));
    }
}

#[tokio::test]
async fn headers_with_no_reason_left_are_swept() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        let moved = open_epoch(store, 1, 2, 2, V2, &[rec(1)], HeadMove::default()).await;
        assert_eq!(moved, Moved::Done);
        assert!(set_keep(store, GRP, &[1; 32], 0).await.unwrap());
        assert!(!set_keep(store, GRP, &[9; 32], 0).await.unwrap());
        assert_eq!(sweep_headers(store, GRP).await.unwrap(), 1);
        assert_eq!(header(store, GRP, &[1; 32]).await.unwrap(), None);
        assert!(header(store, GRP, &[2; 32]).await.unwrap().is_some());
        // And the keyrings of epochs before the head's: epoch 1's keyring goes, but the KRK
        // welcome of the head's keyholder header (made at epoch 1) stays, since a keyholder's
        // next connection reads its keyring through it (L-3)
        assert_eq!(
            crate::gk::store::sweep_keyrings(store, GRP, &GEN, 2)
                .await
                .unwrap(),
            1
        );
    }
}

#[tokio::test]
async fn a_big_commit_goes_in_batches_and_lands_whole() {
    let dbs = databases().await;
    for store in &dbs.stores {
        open(store).await;
        genesis(store, &[]).await;
        // 2500 joiners in buckets of 62: past two batches of everything
        let joiners: Vec<SeatRec> = (100..2600).map(rec).collect();
        let buckets: Vec<(u64, u64, &[SeatRec])> = joiners
            .chunks(62)
            .enumerate()
            .map(|(i, s)| (u64::MAX - 100 - i as u64, (1 << 63) | (100 + i as u64), s))
            .collect();
        let c = begin_commit(store, GRP).await.unwrap();
        let vs: Vec<(u64, u64)> = buckets.iter().map(|b| (b.0, b.1)).collect();
        assert_eq!(put_vids(store, GRP, c, &GEN, &vs).await.unwrap(), None);
        let lists: Vec<List> = buckets
            .iter()
            .map(|(b, v, s)| version(*b, *v, 1, s))
            .collect();
        assert_eq!(put_lists(store, GRP, c, &GEN, &lists).await.unwrap(), None);
        let mut seats_in = Vec::new();
        let mut rows_in = Vec::new();
        let mut welcomes_in = Vec::new();
        for (b, v, s) in &buckets {
            for r in *s {
                let i = u16::from_be_bytes([r[1], r[2]]);
                seats_in.push(new_seat(i, *b));
                rows_in.push(row_to(*b, *v, *r, 1));
                welcomes_in.push(seat_welcome(*r, *b, *v));
            }
        }
        put_new_seats(store, GRP, c, &GEN, &seats_in).await.unwrap();
        put_rows(store, GRP, c, &GEN, &rows_in).await.unwrap();
        put_welcomes(store, GRP, c, &GEN, &welcomes_in)
            .await
            .unwrap();
        let seals_in: Vec<Seal> = buckets
            .iter()
            .map(|(b, v, _)| Seal {
                epoch: 1,
                b: *b,
                v: *v,
                bytes: vec![1; 60],
            })
            .collect();
        put_seals(store, GRP, c, &GEN, &seals_in).await.unwrap();
        // A row to a version this commit did not list is refused
        let stray = [row_to(B2, V2, rec(5), 1)];
        assert!(put_rows(store, GRP, c, &GEN, &stray).await.is_err());
        let mv = HeadMove {
            was: Some([1; 32]),
            ..Default::default()
        };
        let h = head(2, GEN, 1, 1);
        assert_eq!(
            move_head(store, GRP, c, &h, &mv).await.unwrap(),
            Moved::Done
        );
        assert_eq!(
            current_lists(store, GRP, &GEN).await.unwrap().len(),
            buckets.len() + 1
        );
        assert_eq!(seats(store, GRP, &GEN).await.unwrap().len(), 2501);
        assert_eq!(
            seals(store, GRP, &GEN, 1).await.unwrap().len(),
            buckets.len() + 1
        );
        let (b, v, s) = buckets[40];
        let got = list(store, GRP, &GEN, b, v).await.unwrap().unwrap();
        assert_eq!((got.b, got.v, got.seats.as_slice()), (b, v, s));
        let mine = rows_of_seat(store, GRP, &GEN, &s[0]).await.unwrap();
        assert_eq!(mine, vec![row_to(b, v, s[0], 1)]);
        let w = welcome(store, GRP, &GEN, &s[1], WelcomeKind::Seat, 1)
            .await
            .unwrap();
        assert_eq!(w.unwrap().version, Some((b, v)));
        assert!(stored_bytes(store, GRP).await.unwrap() > 2500 * 1694);
    }
}
