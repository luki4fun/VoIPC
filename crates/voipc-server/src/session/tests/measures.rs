//! Load measures, run by hand (`--ignored`): each says how in its doc.

use super::*;

/// Round C measurement (W2-17), not a check: how long deleting a channel holding `N` kept posts
/// takes on SQLite, and how long another writer waits meanwhile. Run on a disk:
/// `TMPDIR=target/scratch/tmpdisk ROUND_C_N=100000 cargo test -p voipc-server --bin voipc-server
/// -- --ignored measure_channel_purge --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_channel_purge() {
    let n: i64 = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info) = register(&state, "owner").await;
    let relay = state.accounts.clone().unwrap();
    let conv = "c:big";
    let filled = std::time::Instant::now();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO voipc_writers (conv, owner) VALUES ($1, $2)")
            .bind(conv)
            .bind(&info.id[..])
            .execute(&mut *tx)
            .await
            .unwrap();
        let writer: i64 = sqlx::query_scalar("SELECT id FROM voipc_writers WHERE conv = $1")
            .bind(conv)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // 200 steps a chain, as a chain's top allows
        let chains = n / 200 + 1;
        for c in 0..chains {
            sqlx::query("INSERT INTO voipc_chains (writer, chain, top, self_wrap, created_at) VALUES ($1, $2, 199, $3, 0)")
                .bind(writer).bind(c).bind(vec![1u8; 80]).execute(&mut *tx).await.unwrap();
        }
        let first: i64 = sqlx::query_scalar("SELECT MIN(id) FROM voipc_chains WHERE writer = $1")
            .bind(writer)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        for i in 0..n {
            sqlx::query(
                "INSERT INTO voipc_chain_steps (chain_id, idx, sealed) VALUES ($1, $2, $3)",
            )
            .bind(first + i / 200)
            .bind((i % 200) as i16)
            .bind(vec![7u8; 300])
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        // And as many rows kept before 1.11, in the old log
        for i in 0..n {
            sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, ct, server_at, keep_until) VALUES ($1, $2, 0, $3, $4, 9999999999999)")
                .bind(conv).bind(&info.id[..]).bind(vec![9u8; 300]).bind(i)
                .execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    eprintln!("filled {n} steps + {n} old rows in {:?}", filled.elapsed());
    // Another writer, every 50 ms, as a sign-in or a post would be
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            let mut failed = 0;
            let mut i = 0i64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    relay.channel_purge(conv).await.unwrap();
    let took = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-17 n={n}: purge {took:?}; another writer waited at most {worst:?}, {failed} failed");
}

/// Round C measurement (W2-3), not a check: a tidy pass over `ROUND_C_N` archive rows with
/// `ROUND_C_W` delete wishes already done (what every later pass repeats), and how long another
/// writer waits meanwhile. `TMPDIR=target/scratch/tmpdisk ROUND_C_N=2000000 cargo test -p
/// voipc-server --bin voipc-server -- --ignored measure_archive_tidy --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_archive_tidy() {
    let n: i64 = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000_000);
    let w: i64 = std::env::var("ROUND_C_W")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("SQLite"),
    };
    let filled = std::time::Instant::now();
    {
        let mut tx = pool.begin().await.unwrap();
        for ch in 1..=4i64 {
            sqlx::query("INSERT INTO voipc_channels (conv, entry, position) VALUES ($1, '{}', 0)")
                .bind(format!("c:dc-{ch}"))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let per = n / 4;
        for ch in 1..=4i64 {
            let mut i = 0;
            while i < per {
                let mut q = String::from("INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, import_id) VALUES ");
                let chunk = (per - i).min(500);
                for j in 0..chunk {
                    let id = 1_000_000 + ch * 10_000_000_000 + (i + j) * 1000;
                    if j > 0 {
                        q.push(',');
                    }
                    q.push_str(&format!("({ch}, 0, {id}, {}, 'name', 'some words of a message, as people write them', 1)", (i + j) % 997 + 1));
                }
                sqlx::query(sqlx::AssertSqlSafe(q))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                i += chunk;
            }
        }
        // Wishes whose rows are gone already: single messages by anyone, and spans by an author
        for k in 0..w {
            let id = 1_000_000 + 10_000_000_000 + k * 1000 + 1;
            sqlx::query("INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES (0, 1, $1, $1, TRUE, 0)")
                .bind(id).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES (5000, 0, $1, $2, TRUE, 0)")
                .bind(id).bind(id + 500).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    eprintln!(
        "filled {n} rows, {} wishes in {:?}",
        2 * w,
        filled.elapsed()
    );
    for q in crate::accounts::db::archive::PLANNED {
        let plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {q}")))
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .fetch_all(&pool)
                .await
                .unwrap_or_default();
        eprintln!(
            "PLAN {}…\n  {}",
            &q[..60.min(q.len())],
            plan.iter()
                .map(|p| p.3.clone())
                .collect::<Vec<_>>()
                .join("\n  ")
        );
    }
    crate::accounts::archive::worker::tidy(&state, &relay)
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let (mut worst, mut failed, mut i) = (std::time::Duration::ZERO, 0, 0i64);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    crate::accounts::archive::worker::tidy(&state, &relay)
        .await
        .unwrap();
    let took = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-3 n={n} wishes={}: a repeated pass {took:?}; another writer waited at most {worst:?}, {failed} failed", 2 * w);
}

/// Round C measurement (W2-1), not a check: a pass of `prune_logs` over `ROUND_C_G` gated logs
/// of 256 members each, every member another account, a quarter of them outside the gate.
/// `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_G=50 cargo test -p voipc-server --bin
/// voipc-server -- --ignored measure_gate_pass --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_gate_pass() {
    let g: usize = std::env::var("ROUND_C_G")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let per = 256usize;
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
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
    let entries: Vec<_> = (0..g)
        .map(|i| crate::channels::ChannelEntry {
            name: format!("g{i}"),
            text: true,
            ..Default::default()
        })
        .collect();
    let mut state = ServerState::new(&config, ServerSettings::default(), entries, "t".into());
    state.accounts = Some(Arc::new(relay));
    let convs: Vec<String> = state
        .channels
        .get_mut()
        .values_mut()
        .filter(|c| !c.log_conv.is_empty())
        .map(|c| {
            c.gate.groups = vec!["crew".into()];
            c.log_conv.clone()
        })
        .collect();
    assert_eq!(convs.len(), g);
    let state = Arc::new(state);
    let relay = state.accounts.clone().unwrap();
    group(&state, "crew", Some("C"), &[]).await;
    group(&state, "other", Some("O"), &[]).await;
    let crew = relay
        .store()
        .role_by_name("crew")
        .await
        .unwrap()
        .unwrap()
        .id;
    let other = relay
        .store()
        .role_by_name("other")
        .await
        .unwrap()
        .unwrap()
        .id;
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    let filled = std::time::Instant::now();
    let mut outside = 0;
    for (ci, conv) in convs.iter().enumerate() {
        for m in 0..per {
            let id = l4f_accounts::model::AccountId::new();
            let new = l4f_accounts::model::NewUser {
                id,
                username: format!("u{ci}x{m}"),
                display_name: format!("u{ci}x{m}"),
                email_pending: None,
                password_hash: None,
                created_at: 0,
            };
            relay.store().create_user(&new, Some("user")).await.unwrap();
            relay.store().grant_role(id, other, None).await.unwrap();
            if m % 4 != 0 {
                relay.store().grant_role(id, crew, None).await.unwrap();
            } else {
                outside += 1;
            }
            sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ($1, $2, 0)")
                .bind(conv)
                .bind(&id.0[..])
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    eprintln!("filled {g} logs x {per} in {:?}", filled.elapsed());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            let mut failed = 0;
            let mut i = 0i64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    crate::gates::prune_logs(&state).await;
    let first = t.elapsed();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM voipc_members")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left as usize, g * per - outside);
    let t = std::time::Instant::now();
    crate::gates::prune_logs(&state).await;
    let again = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-1 g={g} members={}: first pass {first:?} ({outside} out), a pass with nobody out {again:?}; another writer waited at most {worst:?}, {failed} failed", g * per);
}

/// Round C measurement (W2-2), not a check: a group of `ROUND_C_H` privilege holders away and
/// `ROUND_C_O` online (at most 10: sign-ups from one address) gains a scope that changes how
/// they are listed; `revalidate` as the group edit runs it, and the longest a connect waits for
/// the list (`chat_mods_at_connect`). `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_PAGE=500
/// ROUND_C_H=2990 ROUND_C_O=10 cargo test -p voipc-server --bin voipc-server -- --ignored
/// measure_group_edit --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_group_edit() {
    let var = |k: &str, d: usize| {
        std::env::var(k)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let (h, o) = (var("ROUND_C_H", 200), var("ROUND_C_O", 20));
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let relay = state.accounts.clone().unwrap();
    let mods = relay
        .store()
        .role_by_name("mods")
        .await
        .unwrap()
        .unwrap()
        .id;
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    let filled = std::time::Instant::now();
    for i in 0..h {
        let id = l4f_accounts::model::AccountId::new();
        let new = l4f_accounts::model::NewUser {
            id,
            username: format!("away{i}"),
            display_name: format!("away{i}"),
            email_pending: None,
            password_hash: None,
            created_at: 0,
        };
        relay.store().create_user(&new, Some("user")).await.unwrap();
        relay.store().grant_role(id, mods, None).await.unwrap();
        sqlx::query("UPDATE acct_users SET totp_enc = X'00' WHERE id = $1")
            .bind(&id.0[..])
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut here = Vec::new();
    for i in 0..o {
        let (mut c, info) = register(&state, &format!("here{i}")).await;
        totp_on(&mut c).await;
        give(&state, info.id, "mods", true).await;
        here.push(c);
    }
    crate::accounts::refresh_chat_mods(&state).await;
    assert_eq!(state.chat_mods.read().await.len(), h + o);
    eprintln!("{h} away, {o} here in {:?}", filled.elapsed());
    // Each of them now hides too: how every one of them is listed changes
    sqlx::query("INSERT INTO acct_role_scopes (role_id, scope) VALUES ($1, 'voipc:hide')")
        .bind(&mods.0[..])
        .execute(&pool)
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (state, stop) = (state.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                drop(state.chat_mods.read().await);
                worst = worst.max(t.elapsed());
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            worst
        })
    };
    let t = std::time::Instant::now();
    crate::accounts::revalidate(&state).await;
    let took = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst = waits.await.unwrap();
    assert!(state.chat_mods.read().await.iter().all(|m| m.hide));
    eprintln!("ROUND-C W2-2 holders={h} away + {o} here: the group edit's pass {took:?}; a connect waited at most {worst:?} for the list");
}

/// Round C measurement (W2-14), not a check: `ROUND_C_N` kept channels put in the reverse
/// order (`layout_set`), and 200 categories with the first deleted (`category_delete`); the
/// longest a connect waits for the layout meanwhile. `TMPDIR=$PWD/target/scratch/tmpdisk
/// ROUND_C_N=2000 cargo test -p voipc-server --bin voipc-server -- --ignored
/// measure_layout_moves --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_layout_moves() {
    let n: usize = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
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
    let entries: Vec<_> = (0..n)
        .map(|i| crate::channels::ChannelEntry {
            name: format!("c{i}"),
            text: true,
            ..Default::default()
        })
        .collect();
    let mut state = ServerState::new(&config, ServerSettings::default(), entries, "t".into());
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);
    let relay = state.accounts.clone().unwrap();
    let t = std::time::Instant::now();
    crate::layout::load(&state, relay.layout_rows().await.unwrap(), &[]).await;
    eprintln!("first start placed {n} in {:?}", t.elapsed());
    let mut ids: Vec<u32> = state
        .channels
        .read()
        .await
        .values()
        .filter(|c| c.persistent && c.info.channel_id != 0)
        .map(|c| c.info.channel_id)
        .collect();
    ids.sort_unstable();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiting = || {
        let (state, stop) = (state.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                drop(state.layout.read().await);
                worst = worst.max(t.elapsed());
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            worst
        })
    };
    let waits = waiting();
    let wanted: Vec<(u32, Option<u32>)> = ids.iter().rev().map(|id| (*id, None)).collect();
    let t = std::time::Instant::now();
    crate::layout::layout_set(&state, 0, &[], &wanted)
        .await
        .unwrap();
    let moved = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst_moved = waits.await.unwrap();
    for i in 0..200 {
        crate::layout::category_save(&state, 0, None, &format!("k{i}"))
            .await
            .unwrap();
    }
    stop.store(false, std::sync::atomic::Ordering::Relaxed);
    let waits = waiting();
    let first = state.layout.read().await.categories[0].id;
    let t = std::time::Instant::now();
    crate::layout::category_delete(&state, 0, first)
        .await
        .unwrap();
    let deleted = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst_deleted = waits.await.unwrap();
    let rows = relay.layout_rows().await.unwrap();
    assert_eq!(rows.categories.len(), 199);
    // The rows read back in the order the list now has
    let kept = state.layout.read().await.places.clone();
    let mut by_place: Vec<&String> = kept.keys().collect();
    by_place.sort_by_key(|c| kept[*c].position);
    let read: Vec<&String> = rows.rows.iter().map(|r| &r.conv).collect();
    assert_eq!(read, by_place);
    eprintln!("ROUND-C W2-14 n={n}: reversed in {moved:?} (a connect waited at most {worst_moved:?}); a category of 200 deleted in {deleted:?} (waited at most {worst_deleted:?})");
}

/// Round C measurement (W2-16), not a check: what a connect reads before its join (group
/// styles, the server's profile, removal marks) with 400 styled groups and 2000 marks, once
/// and for `ROUND_C_N` connects at once. `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_N=500
/// cargo test -p voipc-server --bin voipc-server -- --ignored measure_connect_reads
/// --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_connect_reads() {
    let n: usize = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    for i in 0..400 {
        group(&state, &format!("g{i}"), Some(&format!("B{i}")), &[]).await;
        let id = relay
            .store()
            .role_by_name(&format!("g{i}"))
            .await
            .unwrap()
            .unwrap()
            .id;
        relay.group_style_put(id, Some(i), true).await.unwrap();
    }
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    for i in 0..2000i64 {
        sqlx::query("INSERT INTO voipc_modlog (at, action, actor_name, target, target_name, since_ms, before_ms) VALUES ($1, 'remove_posts', 'mod', $2, 'someone', 1, 2)")
            .bind(i)
            .bind(vec![(i % 251) as u8; 16])
            .execute(&pool)
            .await
            .unwrap();
    }
    let reads = |state: Arc<ServerState>| async move {
        let (tx, _rx) = voipc_relay_control::control_queue(Arc::new(tokio::sync::Notify::new()));
        let t = std::time::Instant::now();
        crate::layout::send_styles(&state, &tx).await;
        crate::accounts::profile::send_server_profile(&state, &tx).await;
        crate::accounts::modlog::send_marks(&state, &tx).await;
        t.elapsed()
    };
    reads(state.clone()).await;
    let one = reads(state.clone()).await;
    // The crowd comes to nothing kept, as after a start
    relay.at_connect.styles.changed();
    relay.at_connect.profile.changed();
    relay.at_connect.marks.changed();
    let t = std::time::Instant::now();
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..n {
        all.spawn(reads(state.clone()));
    }
    let mut worst = std::time::Duration::ZERO;
    while let Some(r) = all.join_next().await {
        worst = worst.max(r.unwrap());
    }
    eprintln!("ROUND-C W2-16: one connect's reads {one:?}; {n} at once {:?} in all, the slowest {worst:?}", t.elapsed());
}
