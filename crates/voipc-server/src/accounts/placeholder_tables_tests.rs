//! The move's tables (`voipc_relay_accounts::placeholder`) against the relay: its state, its
//! layout and its moderation log around them.

use crate::accounts::db::placeholder::dashboard::{move_accounts, move_status, waiting_page};
use crate::accounts::db::placeholder::frames::{bans, members, roles};
use crate::accounts::db::placeholder::left_out::{exclude_refusal, excluded_page};
use crate::accounts::db::placeholder::*;
use crate::accounts::db::relay::SLOT_LEN;
use crate::accounts::db::{log, Relay};
use crate::accounts::left_out::exclude;
use l4f_accounts::model::{AccountId, NewUser, UserStatus};
use l4f_accounts::oauth::Kind;
use l4f_accounts::service::{Actor, Ctx};
use l4f_accounts::store::Store;
use l4f_accounts::util;
use voipc_protocol::discord;
use voipc_protocol::messages::{AccountReply, AdminReply};
use voipc_protocol::types::{
    GroupInfo, ImportBan, ImportMember, ImportRole, MoveFilter, MoveState,
};

const ID: u64 = 175_928_847_299_117_063;

#[test]
fn a_discord_name_becomes_an_account_name() {
    let reserved = ["voipc", "guest", "moderator", "general", "everyone", "here"];
    let top = |raw: &str| username_candidates(raw, ID, &reserved).remove(0);
    for (raw, want) in [
        ("alice", "alice"),
        ("Alice.B", "alice_b"),
        ("a.b", "a_b"),
        ("ab", "member-117063"),
        ("___x", "member-117063"),
        // Cleaning took something away: not `xyz`, which is someone else's
        ("__xyz", "xyz-117063"),
        (".xyz", "xyz-117063"),
        ("-xyz", "xyz-117063"),
        ("xy\u{e9}z", "xyz-117063"),
        ("管理", "member-117063"),
        ("admin", "member-117063"),
        ("1uki", "member-117063"),
        ("moderator", "member-117063"),
        ("general", "member-117063"),
        ("12345", "member-117063"),
        ("", "member-117063"),
    ] {
        assert_eq!(top(raw), want, "{raw}");
    }
    // Never a staff-looking name with a number on it
    assert!(!username_candidates("admin", ID, &reserved)
        .iter()
        .any(|n| n.starts_with("admin")));
    let long = "a".repeat(32);
    let tries = username_candidates(&long, ID, &reserved);
    assert_eq!(tries[0], "a".repeat(32));
    assert_eq!(tries[1], format!("{}-117063", "a".repeat(25)));
    assert_eq!(tries[2], format!("{}-7299117063", "a".repeat(21)));
    assert_eq!(tries[3], format!("dc-{ID}"));
    // Past what a name holds, some of it is gone
    let cut = username_candidates(&"a".repeat(40), ID, &reserved);
    assert_eq!(cut[0], format!("{}-117063", "a".repeat(25)));
    for name in &tries {
        assert!(name.len() <= 32, "{name}");
    }
    // A short id: nothing to cut, and still legal
    let short = username_candidates("admin", 1001, &reserved);
    assert_eq!(short, ["member-1001", "dc-1001"]);
}

#[test]
fn group_base_leaves_room_for_power() {
    assert_eq!(group_base("Team Lead", ID), "teamlead");
    assert_eq!(group_base("a.b", ID), "a_b");
    // Nothing left, or too little: a name that says so
    assert_eq!(group_base("管理", ID), "role-117063");
    assert_eq!(group_base("-", ID), "role-117063");
    assert_eq!(group_base("x", ID), "role-117063");
    let long = group_base(&"a".repeat(100), ID);
    assert_eq!(long.len(), 26);
    for name in twin_names(&long, ID) {
        assert!(name.len() <= 32, "{name}");
        assert!(name.ends_with("-power"));
    }
    // The built-in groups are never adopted by name
    assert_eq!(group_names("admin", ID), ["admin-117063"]);
    assert_eq!(group_names("user", ID), ["user-117063"]);
    assert_eq!(group_names("moderator", ID), ["moderator-117063"]);
    assert_eq!(group_names("crew", ID), ["crew", "crew-117063"]);
}

#[test]
fn the_wait_starts_as_it_should() {
    const WAIT: i64 = 7 * 86_400;
    let (imported, claimed) = (100 * 86_400, 200 * 86_400);
    // Years in the Discord: served it
    assert_eq!(wait_start(Some(0), imported, claimed, WAIT), 0);
    // In for exactly the wait, when the import ran
    assert_eq!(
        wait_start(Some(imported - WAIT), imported, claimed, WAIT),
        0
    );
    // A second short of it
    assert_eq!(
        wait_start(Some(imported - WAIT + 1), imported, claimed, WAIT),
        claimed
    );
    // Discord gave no date, or they left and came back after the run
    assert_eq!(wait_start(None, imported, claimed, WAIT), claimed);
    assert_eq!(
        wait_start(Some(imported + 1), imported, claimed, WAIT),
        claimed
    );
    // A row made long ago says nothing of whoever opens it now
    assert_eq!(
        wait_start(Some(imported - 1), imported, claimed, WAIT),
        claimed
    );
}

#[test]
fn a_badge_is_what_can_show_as_one() {
    assert_eq!(badge_of("Admin").as_deref(), Some("Admin"));
    assert_eq!(badge_of(&"x".repeat(100)).unwrap().len(), 32);
    assert_eq!(badge_of("a\u{202e}b"), None, "turns text around");
    assert_eq!(badge_of("   "), None);
}

/// New databases: a SQLite file, and with `VOIPC_TEST_POSTGRES` also one on that
/// server, a throwaway (`postgres://user@host:port/postgres`). No CI job runs one, so
/// this is the only check of this SQL there.
struct Databases {
    stores: Vec<Store>,
    file: std::path::PathBuf,
}

impl Drop for Databases {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", ".lock"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.file.display()));
        }
    }
}

async fn databases() -> Databases {
    let id = rand::random::<u32>();
    let file = std::env::temp_dir().join(format!("voipc-placeholder-{id:08x}.db"));
    let url = format!("sqlite://{}?mode=rwc", file.display());
    let mut stores = vec![Store::connect(&url).await.unwrap()];
    if let Ok(server) = std::env::var("VOIPC_TEST_POSTGRES") {
        let name = format!("voipc_placeholder_{id:08x}");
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
    Databases { stores, file }
}

struct Scene {
    relay: Relay,
    ctx: Ctx,
    admin: l4f_accounts::model::User,
    scopes: Vec<String>,
    run: i64,
}

const GUILD: i64 = 81_384_788_765_712_384;

/// A relay with an admin account, and a run of `GUILD`.
async fn scene(store: &Store) -> Scene {
    let cfg = crate::config::AccountsConfig {
        mode: crate::config::AccountsMode::Optional,
        ..Default::default()
    };
    let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    let id = AccountId::new();
    let new = NewUser {
        id,
        username: "ann".into(),
        display_name: "ann".into(),
        email_pending: None,
        password_hash: None,
        created_at: util::now(),
    };
    store.create_user(&new, Some("user")).await.unwrap();
    let admin = store.user_by_id(id).await.unwrap().unwrap();
    let ctx = relay.ctx("127.0.0.1".parse().unwrap(), "test");
    let run = relay.run_new(GUILD, "ann", "{}").await.unwrap();
    Scene {
        relay,
        ctx,
        admin,
        scopes: vec!["*".to_string()],
        run,
    }
}

impl Scene {
    fn actor(&self) -> Actor<'_> {
        Actor {
            user: &self.admin,
            scopes: &self.scopes,
        }
    }
}

fn a_member(dc_id: u64, username: &str, roles: &[u64]) -> ImportMember {
    ImportMember {
        dc_id,
        username: username.into(),
        shown_as: "Shown".into(),
        joined_at: 1_400_000_000,
        roles: roles.to_vec(),
    }
}

fn a_role(dc_id: u64, name: &str, permissions: u64) -> ImportRole {
    ImportRole {
        dc_id,
        name: name.into(),
        color: 5,
        position: 3,
        hoist: true,
        permissions,
    }
}

/// Someone signs up with that Discord in the instant after the lookup: their account
/// stays, ours goes, and their groups land on theirs.
#[tokio::test]
async fn a_signup_racing_the_import_keeps_the_signup() {
    let dbs = databases().await;
    for store in &dbs.stores {
        let s = scene(store).await;
        let r = &s.relay;
        let ours = r.placeholder_id(2002);
        assert!(r.discord_link(s.admin.id, 2002, "theirs").await.unwrap());
        let made = r
            .make_account(2002, "wendy", Some(1), s.run, false)
            .await
            .unwrap();
        assert!(matches!(made, Made::Lost));
        assert!(store.user_by_id(ours).await.unwrap().is_none(), "ours went");
        assert!(store.user_by_id(s.admin.id).await.unwrap().is_some());
        assert!(r.place_of(2002).await.unwrap().is_none());

        let reply = roles(
            r,
            &s.ctx,
            s.actor(),
            s.run,
            GUILD,
            vec![a_role(11, "Crew", 0)],
        );
        reply.await.unwrap();
        let done = members(
            r,
            s.admin.id,
            s.run,
            GUILD,
            &[a_member(2002, "wendy", &[11])],
        )
        .await
        .unwrap();
        let AdminReply::ImportMembersDone { made, failed, .. } = done else {
            panic!("{done:?}")
        };
        assert_eq!((made, failed.len()), (0, 0));
        let held = store.user_roles(s.admin.id).await.unwrap();
        assert!(held.iter().any(|r| r.name == "crew"), "on theirs");
        // ... and it counts as opened
        assert!(!r.placeholder_open(s.admin.id).await.unwrap());
        assert!(r.place_of(2002).await.unwrap().is_some());
    }
}

/// All this file's statements, and `import.rs`'s, on every database a relay can run on.
#[tokio::test]
async fn the_moves_statements_run_on_both_backends() {
    let dbs = databases().await;
    for store in &dbs.stores {
        let s = scene(store).await;
        let r = &s.relay;

        // A run's row
        assert!(!r.run_clearing(GUILD).await.unwrap());
        assert_eq!(r.run_unfinished(GUILD).await.unwrap(), Some((s.run, None)));
        r.run_options_put(s.run, r#"{"x":1}"#).await.unwrap();
        assert_eq!(r.run_open_guild(s.run).await.unwrap(), Some(GUILD));
        let (open, options) = r.runs_for_facts().await.unwrap();
        assert_eq!(open, Some((s.run, GUILD)));
        assert_eq!(options.as_deref(), Some(r#"{"x":1}"#));

        // Roles, members, bans
        let rows = vec![
            a_role(11, "Mods", discord::KICK_MEMBERS | discord::BAN_MEMBERS),
            a_role(12, "Crew", 0),
        ];
        let done = roles(r, &s.ctx, s.actor(), s.run, GUILD, rows)
            .await
            .unwrap();
        let AdminReply::ImportRolesDone { made, .. } = done else {
            panic!("{done:?}")
        };
        assert_eq!(made, 3);
        assert!(r.imported_groups.contains_key("crew"));
        assert!(
            !r.imported_groups.contains_key("mods-power"),
            "a twin vouches"
        );
        let ledger = r.ledger(GUILD).await.unwrap();
        assert_eq!((ledger.plain.len(), ledger.twin.len()), (2, 1));
        let twin = ledger.twin[&11];
        assert_eq!(ledger.of.get(&twin), Some(&(11, true)));

        let rows = [
            a_member(1001, "dee", &[11, 12]),
            a_member(1002, "eve", &[11]),
        ];
        let done = members(r, s.admin.id, s.run, GUILD, &rows).await.unwrap();
        let AdminReply::ImportMembersDone { made, .. } = done else {
            panic!("{done:?}")
        };
        assert_eq!(made, 2);
        let dee = r.placeholder_id(1001);
        let eve = r.placeholder_id(1002);
        assert!(r.placeholder_open(dee).await.unwrap());
        assert!(r.power_would_wait(dee).await.unwrap());
        assert_eq!(
            r.profiles(&[dee.0]).await.unwrap()[0].name.as_deref(),
            Some("Shown")
        );
        // What an account's export says of it
        let said = discord_member(r.store(), dee).await.unwrap().unwrap();
        assert_eq!(said["dc_id"], "1001");
        assert!(said["imported_at"].as_i64().unwrap() > 0);
        assert!(said["joined_at"].is_i64() && said["claimed_at"].is_null());
        assert_eq!(discord_member(r.store(), s.admin.id).await.unwrap(), None);
        assert_eq!(r.excluded_own(1001).await.unwrap(), None);

        let done = bans(
            r,
            &s.ctx,
            s.run,
            &[ImportBan { dc_id: 1003 }, ImportBan { dc_id: 1002 }],
        )
        .await
        .unwrap();
        let AdminReply::ImportBansDone {
            made, converted, ..
        } = done
        else {
            panic!("{done:?}")
        };
        assert_eq!((made, converted), (1, 1));
        let banned = store.user_by_id(eve).await.unwrap().unwrap();
        assert_eq!(banned.status, UserStatus::Disabled);
        assert_eq!(r.run_counts(s.run).await.unwrap(), (1, 2, 2));

        // The OK list, and an answer's rows
        let page = waiting_page(r, 0).await.unwrap();
        let AccountReply::Admin(AdminReply::PowerWaiting { total, rows, .. }) = page else {
            panic!("{page:?}")
        };
        assert_eq!((total, rows.len()), (1, 1));
        assert!(!rows[0].claimed);
        assert_eq!(rows[0].badge, "Mods");
        assert_eq!(rows[0].scopes, ["voipc:ban", "voipc:bans", "voipc:kick"]);
        let (role, name) = r.waiting_row(dee, "mods-power").await.unwrap().unwrap();
        assert_eq!((role, name.as_str()), (twin, "dee"));
        assert!(r.waiting_row(dee, "crew").await.unwrap().is_none());

        // A claim, the wait, and the marks
        r.claim_done(dee, &[5; 33]).await.unwrap();
        assert!(!r.placeholder_open(dee).await.unwrap());
        assert!(!r.power_would_wait(dee).await.unwrap());
        assert_eq!(
            r.wait_from(dee, 60).await.unwrap(),
            Some(0),
            "joined long ago"
        );
        assert_eq!(r.wait_from(s.admin.id, 60).await.unwrap(), None);
        let page = waiting_page(r, 0).await.unwrap();
        let AccountReply::Admin(AdminReply::PowerWaiting { rows, .. }) = page else {
            panic!("{page:?}")
        };
        assert!(rows[0].claimed);
        r.waiting_drop(dee, twin).await.unwrap();
        store.grant_role(dee, twin, None).await.unwrap();
        assert!(r.waiting_row(dee, "mods-power").await.unwrap().is_none());

        // A delta: plain groups follow, what the owner gave stays
        let done = members(r, s.admin.id, s.run, GUILD, &[a_member(1001, "dee", &[])])
            .await
            .unwrap();
        let AdminReply::ImportMembersDone { kept_power, .. } = done else {
            panic!("{done:?}")
        };
        assert_eq!(kept_power, 1);
        let held: Vec<String> = store
            .user_roles(dee)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert!(held.contains(&"mods-power".to_string()) && !held.contains(&"crew".to_string()));

        // A reclaim: back to waiting, a claim still sticks
        r.power_back_to_waiting(dee).await.unwrap();
        assert!(r.waiting_row(dee, "mods-power").await.unwrap().is_some());
        assert!(!store
            .user_roles(dee)
            .await
            .unwrap()
            .iter()
            .any(|r| r.name == "mods-power"));
        db!(store, pool => {
            sqlx::query("DELETE FROM voipc_identity WHERE account = $1")
                .bind(&dee.0[..])
                .execute(pool)
                .await
                .unwrap();
        });
        assert!(!r.placeholder_open(dee).await.unwrap());
        assert!(r.power_would_wait(dee).await.unwrap());

        // The sweep, and what it spares
        db!(store, pool => {
            sqlx::query("UPDATE voipc_placeholders SET imported_at = imported_at - $1")
                .bind(100 * 86_400i64)
                .execute(pool)
                .await
                .unwrap();
        });
        members(r, s.admin.id, s.run, GUILD, &[a_member(1004, "fay", &[])])
            .await
            .unwrap();
        let fay = r.placeholder_id(1004);
        assert!(r
            .unclaimed_past(util::now() - 90 * 86_400)
            .await
            .unwrap()
            .is_empty());
        db!(store, pool => {
            sqlx::query("UPDATE voipc_placeholders SET imported_at = imported_at - $1 WHERE dc_id = $2")
                .bind(100 * 86_400i64)
                .bind(1004i64)
                .execute(pool)
                .await
                .unwrap();
        });
        assert_eq!(sweep(r).await.unwrap(), 1);
        assert!(store.user_by_id(fay).await.unwrap().is_none());
        assert!(
            store.user_by_id(dee).await.unwrap().is_some(),
            "it was opened once"
        );
        assert!(
            store.user_by_username("dc-1003").await.unwrap().is_some(),
            "banned"
        );
        assert_eq!(r.excluded_own(1004).await.unwrap(), None, "nobody asked");

        // Someone leaving, by either road
        let dee_user = store.user_by_id(dee).await.unwrap().unwrap();
        let by_self = Actor {
            user: &dee_user,
            scopes: &[],
        };
        r.accounts
            .delete_account(&s.ctx, by_self, dee, false)
            .await
            .unwrap();
        assert_eq!(r.excluded_own(1001).await.unwrap(), Some(true));
        let linked = NewUser {
            id: AccountId::new(),
            username: "linked".into(),
            display_name: "linked".into(),
            email_pending: None,
            password_hash: None,
            created_at: util::now(),
        };
        store.create_user(&linked, Some("user")).await.unwrap();
        assert!(r.discord_link(linked.id, 2002, "x").await.unwrap());
        let linked_user = store.user_by_id(linked.id).await.unwrap().unwrap();
        let by_self = Actor {
            user: &linked_user,
            scopes: &[],
        };
        r.accounts
            .delete_account(&s.ctx, by_self, linked.id, false)
            .await
            .unwrap();
        assert_eq!(r.excluded_own(2002).await.unwrap(), Some(true));
        // Asked again, it holds
        members(
            r,
            s.admin.id,
            s.run,
            GUILD,
            &[a_member(2002, "linked", &[])],
        )
        .await
        .unwrap();
        assert!(store.user_by_username("linked").await.unwrap().is_none());

        // The end of a run, and an undo's mark
        assert!(r.run_finish(s.run, "{}").await.unwrap());
        let kept = crate::accounts::db::import::report(r, s.run).await.unwrap();
        assert!(
            matches!(kept, AccountReply::Admin(AdminReply::ImportReport { ref report, .. }) if report == "{}"),
            "{kept:?}"
        );
        assert!(!r.run_finish(s.run, "{}").await.unwrap(), "once");
        assert_eq!(r.run_open_guild(s.run).await.unwrap(), None);
        db!(store, pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = $1 WHERE id = $2")
                .bind(5i64)
                .bind(s.run)
                .execute(pool)
                .await
                .unwrap();
        });
        assert!(r.run_clearing(GUILD).await.unwrap());
        load(r).await.unwrap();
    }
}

/// What reads the archive, what takes rows away, the dashboard and a whole undo, on every
/// database a relay can run on.
#[tokio::test]
async fn the_archives_reads_the_dashboard_and_an_undo_run_on_both_backends() {
    use crate::accounts::archive;
    use crate::accounts::db::archive::reading::Viewer;
    use crate::accounts::db::archive::search::{Budget, SearchAt};
    use crate::accounts::db::archive::Wish;
    use crate::accounts::import;
    use crate::settings::ServerSettings;
    use crate::state::ServerState;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use voipc_protocol::types::{
        ImportCategory, ImportChannel, ImportGate, ImportMessage, ImportReaction, ImportThread,
    };

    let dbs = databases().await;
    for store in &dbs.stores {
        let s = scene(store).await;
        let rows = vec![
            a_role(11, "Mods", discord::KICK_MEMBERS),
            a_role(12, "Crew", 0),
        ];
        roles(&s.relay, &s.ctx, s.actor(), s.run, GUILD, rows)
            .await
            .unwrap();
        let run = s.run;
        let actor = Actor {
            user: &s.admin,
            scopes: &s.scopes,
        };
        let relay = Arc::new(s.relay);
        let mut config = crate::config::ServerConfig::default();
        config.accounts.mode = crate::config::AccountsMode::Optional;
        let mut state = ServerState::new(
            &config,
            ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        );
        state.accounts = Some(relay.clone());
        let state = Arc::new(state);
        let r = &*relay;

        members(
            r,
            s.admin.id,
            run,
            GUILD,
            &[
                a_member(1001, "dee", &[11, 12]),
                a_member(1002, "eve", &[12]),
            ],
        )
        .await
        .unwrap();
        bans(r, &s.ctx, run, &[ImportBan { dc_id: 1003 }])
            .await
            .unwrap();
        let opened = store.user_by_username("dee").await.unwrap().unwrap().id;
        r.claim_done(opened, &[7u8; 32]).await.unwrap();

        let cats = [ImportCategory {
            dc_id: 501,
            name: "Rooms".into(),
        }];
        crate::layout::import_categories(&state, r, run, &cats)
            .await
            .unwrap();
        let channel = |dc_id, name: &str, see| ImportChannel {
            dc_id,
            name: name.into(),
            description: String::new(),
            text: true,
            category: Some(501),
            max_users: 0,
            slow_mode_secs: 0,
            nsfw: false,
            announce: false,
            screen_share: false,
            see,
            speak: ImportGate::Open,
        };
        const TOP: u64 = 1_454_987_148_113_234_751;
        let (a, b) = (TOP, TOP + 1);
        let left = crate::layout::import_channels(
            &state,
            r,
            run,
            &[
                channel(a, "open", ImportGate::Open),
                channel(b, "shut", ImportGate::Roles(vec![12])),
            ],
        )
        .await
        .unwrap();
        assert!(left.is_empty(), "{left:?}");
        crate::accounts::db::import::emote(r, run, 701, "wave")
            .await
            .unwrap();

        let row = |id: u64, author: u64, body: &str, pinned| ImportMessage {
            id,
            author: Some(author),
            author_name: "Dan\u{E9}".into(),
            body: body.into(),
            reply_to: Some(id - 1),
            pinned,
            reactions: vec![ImportReaction {
                emoji: ":wave:".into(),
                count: 2,
            }],
            attachments: vec![],
        };
        let (ca, cb) = (a as i64, b as i64);
        let (top, thread) = (TOP + 100, TOP + 50);
        crate::accounts::db::archive::filing::archive_threads(
            r,
            run,
            &[ImportThread {
                id: thread,
                parent: a,
                owner: None,
                name: "Talk".into(),
                replies: 1,
            }],
        )
        .await
        .unwrap();
        let flow = [
            row(top, 1001, "Caf\u{E9} needle", true),
            row(top + 1, 1002, "hay", false),
        ];
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            ca,
            0,
            &flow,
            (ca, top as i64 + 1),
        )
        .await
        .unwrap();
        let replies = [row(top + 2, 1002, "needle in a thread", true)];
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            ca,
            thread as i64,
            &replies,
            (thread as i64, top as i64 + 2),
        )
        .await
        .unwrap();
        let other = [row(top + 3, 1001, "in the other channel", false)];
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            cb,
            0,
            &other,
            (cb, top as i64 + 3),
        )
        .await
        .unwrap();

        // Reading, in each of its shapes
        let ids_of = |rows: &[crate::accounts::db::archive::ReadRow]| {
            rows.iter().map(|r| r.1).collect::<Vec<_>>()
        };
        let t = top as i64;
        let page = crate::accounts::db::archive::reading::read_page(r, ca, 0, i64::MAX, false)
            .await
            .unwrap();
        assert_eq!(ids_of(&page), [t + 1, t, thread as i64]);
        assert_eq!(page[1].4, "Caf\u{E9} needle");
        assert_eq!(page[1].5, Some(t - 1));
        assert!(page[1].9);
        assert_eq!(page[2].7.as_deref(), Some("Talk"));
        assert_eq!(page[2].8, 1);
        let page =
            crate::accounts::db::archive::reading::read_page(r, ca, thread as i64, i64::MAX, false)
                .await
                .unwrap();
        assert_eq!(ids_of(&page), [t + 2]);
        let page = crate::accounts::db::archive::reading::read_page(r, ca, 0, i64::MAX, true)
            .await
            .unwrap();
        assert_eq!(ids_of(&page), [t + 2, t], "pins, across threads");
        let page = crate::accounts::db::archive::reading::read_page(r, ca, 0, t, false)
            .await
            .unwrap();
        assert_eq!(ids_of(&page), [thread as i64]);

        // A search, flow and threads, and its row comes out whole
        let viewer = Viewer {
            ids: vec![1002],
            star: true,
        };
        let budget = || Budget {
            hits: 50,
            bytes: 1 << 20,
            until: Instant::now() + Duration::from_secs(60),
        };
        let words = vec!["needle".to_string()];
        let (hits, next, scanned) = crate::accounts::db::archive::search::scan(
            r,
            ca,
            &words,
            &viewer,
            SearchAt::Flow(i64::MAX),
            budget(),
        )
        .await
        .unwrap();
        assert_eq!(next, None);
        assert_eq!(scanned, 4);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].body, "Caf\u{E9} needle");
        assert_eq!(hits[0].author_id, "1001");
        assert_eq!(hits[0].reactions[0].emoji, ":wave:");
        assert!(!hits[0].mine && hits[1].mine);
        assert_eq!(hits[1].thread, thread.to_string());
        let (hits, _, _) = crate::accounts::db::archive::search::scan(
            r,
            ca,
            &words,
            &viewer,
            SearchAt::Threads(thread as i64, i64::MAX),
            budget(),
        )
        .await
        .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "the row-value comparison, past a thread's top"
        );

        // Wishes: counted, kept, softened by nothing, and a hide taken back
        let hide = Wish {
            channel: ca,
            low: t,
            high: t,
            erase: false,
        };
        assert_eq!(
            crate::accounts::db::archive::wishes::rows_under(r, Some(1001), &hide)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            crate::accounts::db::archive::wishes::rows_under(r, None, &hide)
                .await
                .unwrap(),
            1
        );
        crate::accounts::db::archive::wishes::wish_put(r, &[1001], &hide)
            .await
            .unwrap();
        assert_eq!(
            crate::accounts::db::archive::wishes::wishes_of(r, 1001)
                .await
                .unwrap(),
            1
        );
        crate::accounts::db::archive::wishes::hides_drop(r, &[1001], &hide)
            .await
            .unwrap();
        assert_eq!(
            crate::accounts::db::archive::wishes::wishes_of(r, 1001)
                .await
                .unwrap(),
            0
        );
        crate::accounts::db::archive::wishes::wish_put(
            r,
            &[1001],
            &Wish {
                erase: true,
                ..hide.clone()
            },
        )
        .await
        .unwrap();
        crate::accounts::db::archive::wishes::wish_put(r, &[1001], &hide)
            .await
            .unwrap();
        crate::accounts::db::archive::wishes::hides_drop(r, &[1001], &hide)
            .await
            .unwrap();
        assert_eq!(
            crate::accounts::db::archive::wishes::wishes_of(r, 1001)
                .await
                .unwrap(),
            1,
            "an erase stays"
        );
        crate::accounts::db::archive::load(r).await.unwrap();
        assert_eq!(archive::worker::tidy(&state, r).await.unwrap(), 1);
        assert_eq!(
            crate::accounts::db::archive::wishes::rows_under(r, Some(1001), &hide)
                .await
                .unwrap(),
            0
        );

        // Whoever wrote it: one message, and who may be left out
        let one = Wish {
            channel: ca,
            low: t + 1,
            high: t + 1,
            erase: true,
        };
        crate::accounts::db::archive::wishes::wish_put(r, &[0], &one)
            .await
            .unwrap();
        crate::accounts::db::archive::load(r).await.unwrap();
        assert_eq!(archive::worker::tidy(&state, r).await.unwrap(), 1);
        let flow_left = crate::accounts::db::archive::reading::read_page(r, ca, 0, i64::MAX, false)
            .await
            .unwrap();
        assert_eq!(ids_of(&flow_left), [thread as i64]);

        // Past a retention, on a relay that has one, and a channel with no row or memory
        let cfg = crate::config::AccountsConfig {
            mode: crate::config::AccountsMode::Optional,
            archive_days: 1,
            ..Default::default()
        };
        let aged = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
            .await
            .unwrap();
        let old = discord::snowflake_floor(1_500_000_000_000) as u64;
        let frame = [row(old, 1002, "from long ago", false)];
        crate::accounts::db::archive::filing::archive_put(r, run, cb, 0, &frame, (cb, old as i64))
            .await
            .unwrap();
        let frame = [row(old + 5, 1002, "in nothing", false)];
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            42,
            0,
            &frame,
            (42, old as i64 + 5),
        )
        .await
        .unwrap();
        let young = discord::snowflake_floor(log::now_ms()) as u64;
        let frame = [row(young, 1002, "from today", false)];
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            cb,
            0,
            &frame,
            (cb, young as i64),
        )
        .await
        .unwrap();
        // The root and its reply, the other channel's old two, and the one in nothing
        assert_eq!(archive::worker::tidy(&state, &aged).await.unwrap(), 5);
        let today = crate::accounts::db::archive::reading::read_page(r, cb, 0, i64::MAX, false)
            .await
            .unwrap();
        assert_eq!(ids_of(&today), [young as i64]);

        // Who is left out, both ways, and the list of them
        exclude_refusal(r, 1001, true).await.unwrap().unwrap();
        assert!(exclude_refusal(r, 1002, true).await.unwrap().is_none());
        // Banned here by name (W1-32): leaving out could not take the account, so it says
        // so rather than answering done. Without the ban, the control, it goes ahead.
        let eve = store.user_by_username("eve").await.unwrap().unwrap().id;
        let ban = |sql: &'static str| async move {
            db!(store, pool => {
                sqlx::query(sql).bind(&eve.0[..]).execute(pool).await.unwrap();
            });
        };
        ban(
            "INSERT INTO voipc_bans (id, account, label, reason, by_name, created_at)
                 VALUES (77, $1, 'eve', '', 'mod', 1)",
        )
        .await;
        let why = exclude_refusal(r, 1002, true).await.unwrap().unwrap();
        assert!(why.contains("banned here"), "{why}");
        assert!(exclude_refusal(r, 1002, false).await.unwrap().is_none());
        ban("DELETE FROM voipc_bans WHERE account = $1").await;
        assert!(exclude_refusal(r, 1002, true).await.unwrap().is_none());
        let page = exclude(&state, r, 0, 2222, true, true).await.unwrap();
        assert!(
            matches!(page, AccountReply::Admin(AdminReply::MoveExcluded { ref ids, more: false }) if ids.len() == 1),
            "{page:?}"
        );
        assert_eq!(r.excluded_own(2222).await.unwrap(), Some(false));
        // Holding afterwards softens nothing
        exclude(&state, r, 0, 2222, true, false).await.unwrap();
        let held: bool = db!(store, pool => {
            sqlx::query_scalar("SELECT erase FROM voipc_import_excluded WHERE dc_id = $1")
                .bind(2222i64)
                .fetch_one(pool)
                .await
                .unwrap()
        });
        assert!(held);
        exclude(&state, r, 0, 2222, false, false).await.unwrap();
        assert_eq!(r.excluded_own(2222).await.unwrap(), None);
        assert_eq!(
            crate::accounts::db::archive::wishes::wishes_of(r, 2222)
                .await
                .unwrap(),
            1,
            "what went stays gone"
        );
        exclude(&state, r, 0, 3333, true, false).await.unwrap();
        let AccountReply::Admin(AdminReply::MoveExcluded { ids, more }) =
            excluded_page(r, 0).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (ids.len(), more, ids[0].0.as_str(), ids[0].1, ids[0].2),
            (1, false, "3333", false, false)
        );
        let AccountReply::Admin(AdminReply::MoveExcluded { ids, .. }) =
            excluded_page(r, 3333).await.unwrap()
        else {
            panic!()
        };
        assert!(ids.is_empty());

        // The dashboard: each filter, the search, the counts
        for (filter, want) in [
            (MoveFilter::All, 4),
            (MoveFilter::Waiting, 1),
            (MoveFilter::Claimed, 1),
            (MoveFilter::Banned, 1),
        ] {
            let got = move_accounts(r, true, String::new(), 0, filter)
                .await
                .unwrap();
            let AccountReply::Admin(AdminReply::MoveAccounts { total, rows, .. }) = got else {
                panic!("{got:?}")
            };
            assert_eq!((total, rows.len()), (want, want as usize), "{filter:?}");
        }
        let got = move_accounts(r, false, "D_E!%".into(), 0, MoveFilter::All)
            .await
            .unwrap();
        assert!(
            matches!(
                got,
                AccountReply::Admin(AdminReply::MoveAccounts { total: 0, .. })
            ),
            "{got:?}"
        );
        let got = move_accounts(r, true, "DE".into(), 0, MoveFilter::All)
            .await
            .unwrap();
        let AccountReply::Admin(AdminReply::MoveAccounts { rows, .. }) = got else {
            panic!("{got:?}")
        };
        assert_eq!(rows[0].user.name, "dee");
        assert_eq!(rows[0].state, MoveState::Claimed);
        assert_eq!(rows[0].dc_id, "1001");
        assert!(!rows[0].user.totp);

        let got = move_status(r).await.unwrap();
        let AccountReply::Admin(AdminReply::MoveStatus {
            claimed,
            waiting,
            banned,
            excluded,
            runs,
            ..
        }) = got
        else {
            panic!("{got:?}")
        };
        assert_eq!((claimed, waiting, banned, excluded), (1, 1, 1, 1));
        assert_eq!(
            (
                runs[0].id,
                runs[0].accounts,
                runs[0].groups,
                runs[0].clearing
            ),
            (run, 2, 2, false)
        );
        assert_eq!(runs[0].guild_id, GUILD.to_string());

        // The preview, and a whole undo, a call at a time
        assert!(r.run_finish(run, "{}").await.unwrap());
        let got = crate::accounts::db::import::undo_preview(r, run)
            .await
            .unwrap();
        let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, .. }) = got else {
            panic!("{got:?}")
        };
        assert_eq!(
            (
                counts.channels,
                counts.groups,
                counts.placeholders,
                counts.claimed_kept,
                counts.emotes,
                counts.later_runs
            ),
            (2, 2, 2, 1, 1, 0)
        );
        assert_eq!(
            counts.archive_rows, 7,
            "all it filed, whatever has gone since"
        );
        assert_eq!(counts.live_posts, 0);
        let later = r.run_new(GUILD, "ann", "{}").await.unwrap();
        let active = state.import.lock().await;
        assert!(import::undo_refusal(&state, r, 0, &active, run)
            .await
            .unwrap()
            .is_some());
        drop(active);
        db!(store, pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = $1, archive_done_at = $1 WHERE id = $2")
                .bind(5i64)
                .bind(later)
                .execute(pool)
                .await
                .unwrap();
        });
        let mut calls = 0;
        loop {
            let active = state.import.lock().await;
            assert!(import::undo_refusal(&state, r, 0, &active, run)
                .await
                .unwrap()
                .is_none());
            let got = import::undo(&state, r, 0, &s.ctx, actor, active, run)
                .await
                .unwrap();
            calls += 1;
            let AccountReply::Admin(AdminReply::ImportUndone { more, .. }) = got else {
                panic!("{got:?}")
            };
            if !more {
                break;
            }
            assert!(calls < 10);
        }
        assert!(r.run_clearing(GUILD).await.unwrap());
        archive::worker::tidy(&state, r).await.unwrap();
        assert!(!r.run_clearing(GUILD).await.unwrap());
        let left: i64 = db!(store, pool => {
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive")
                .fetch_one(pool)
                .await
                .unwrap()
        });
        assert_eq!(left, 0);
        assert!(store.user_by_username("eve").await.unwrap().is_none());
        assert!(store.user_by_username("dee").await.unwrap().is_some());
        assert!(store.role_by_name("crew").await.unwrap().is_none());
        let imported = |c: &crate::state::Channel| c.gate_key.starts_with("c:dc-");
        assert!(!state.channels.read().await.values().any(imported));

        // A run that left rows in a channel still here: the walk by key, and the rest stay
        let run2 = r.run_new(GUILD + 1, "ann", "{}").await.unwrap();
        let run3 = r.run_new(GUILD + 1, "ann", "{}").await.unwrap();
        crate::layout::import_channels(&state, r, run2, &[channel(a, "open", ImportGate::Open)])
            .await
            .unwrap();
        let frame = [
            row(top + 10, 7, "kept", false),
            row(top + 11, 7, "kept too", false),
        ];
        crate::accounts::db::archive::filing::archive_put(r, run2, ca, 0, &frame, (ca, t + 11))
            .await
            .unwrap();
        let frame = [row(top + 12, 7, "taken", false)];
        crate::accounts::db::archive::filing::archive_put(r, run3, ca, 0, &frame, (ca, t + 12))
            .await
            .unwrap();
        crate::accounts::db::archive::filing::archive_put(r, run3, ca, 9, &frame, (9, t + 12))
            .await
            .unwrap();
        db!(store, pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = $1 WHERE id = $2")
                .bind(5i64)
                .bind(run3)
                .execute(pool)
                .await
                .unwrap();
        });
        assert_eq!(archive::worker::tidy(&state, r).await.unwrap(), 2);
        assert_eq!(r.runs_with_rows_to_go().await.unwrap(), Vec::<i64>::new());
        let page = crate::accounts::db::archive::reading::read_page(r, ca, 0, i64::MAX, false)
            .await
            .unwrap();
        assert_eq!(ids_of(&page), [t + 11, t + 10]);

        // The ledger follows an emote's new name, or its removal
        crate::accounts::db::import::emote(r, run2, 702, "hey")
            .await
            .unwrap();
        r.emote_item_moved("hey", "hello").await.unwrap();
        let got = r.import_items(3).await.unwrap();
        assert_eq!(got[&702], "hello");
        r.emote_item_moved("hello", "").await.unwrap();
        assert_eq!(r.import_items(3).await.unwrap()[&702], "");
        load(r).await.unwrap();
    }
}

/// What the review of the move changed, on every database a relay can run on.
#[tokio::test]
async fn the_review_fixes_statements_run_on_both_backends() {
    use crate::accounts::archive;
    use crate::settings::ServerSettings;
    use crate::state::ServerState;
    use std::sync::Arc;
    use voipc_protocol::types::{
        ArchiveWish, ImportChannel, ImportGate, ImportMessage, ImportThread, THREAD_TAKEN_BACK,
    };

    const TOP: u64 = 1_454_987_148_113_234_751;
    let dbs = databases().await;
    for store in &dbs.stores {
        let s = scene(store).await;
        let run = s.run;
        let actor = Actor {
            user: &s.admin,
            scopes: &s.scopes,
        };
        let rows = vec![
            a_role(11, "Mods", discord::KICK_MEMBERS),
            a_role(12, "Crew", 0),
        ];
        let relay = Arc::new(s.relay);
        let r = &*relay;
        roles(r, &s.ctx, actor, run, GUILD, rows.clone())
            .await
            .unwrap();
        let mut config = crate::config::ServerConfig::default();
        config.accounts.mode = crate::config::AccountsMode::Optional;
        let mut state = ServerState::new(
            &config,
            ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        );
        state.accounts = Some(relay.clone());
        let state = Arc::new(state);

        // A role's group removed here, and what the next frame makes of that
        for (name, want) in [("crew", (12, false, run)), ("mods-power", (11, true, run))] {
            let row = r.group_ledger_row(name).await.unwrap().unwrap();
            assert_eq!(row, want);
            r.group_deleted_here(row).await.unwrap();
            r.group_deleted_here(row).await.unwrap();
        }
        assert_eq!(r.group_ledger_row("no such").await.unwrap(), None);
        for (kind, id) in [
            (crate::accounts::db::import::KIND_GROUP_DELETED, 12),
            (crate::accounts::db::import::KIND_TWIN_DELETED, 11),
        ] {
            assert_eq!(r.import_items(kind).await.unwrap()[&id], "");
        }

        // Who came, who took Discord off, who holds a banned row's name
        let rows = [
            a_member(1001, "dee", &[]),
            a_member(1002, "eve", &[]),
            a_member(1003, "mal", &[]),
            a_member(1004, "nan", &[]),
        ];
        members(r, s.admin.id, run, GUILD, &rows).await.unwrap();
        let (dee, eve) = (r.placeholder_id(1001), r.placeholder_id(1002));
        r.claim_done(dee, &[5; 33]).await.unwrap();
        r.claim_done(eve, &[6; 33]).await.unwrap();
        let kind = Kind::Discord.credential_kind();
        assert!(store.delete_credential(dee, &kind, b"1001").await.unwrap());
        assert_eq!(r.placeholder_dc_id(dee).await.unwrap(), Some(1001));
        assert_eq!(r.placeholder_dc_id(s.admin.id).await.unwrap(), None);

        // A waiting row turns out banned, in a later run
        let later = r.run_new(GUILD, "ann", "{}").await.unwrap();
        let done = bans(r, &s.ctx, later, &[ImportBan { dc_id: 1003 }])
            .await
            .unwrap();
        assert!(matches!(
            done,
            AdminReply::ImportBansDone { converted: 1, .. }
        ));
        let mal = store.user_by_username("dc-1003").await.unwrap().unwrap();
        assert_eq!(mal.display_name, "dc-1003");
        assert_eq!(mal.status, UserStatus::Disabled);
        let held = store.credential(&kind, b"1003").await.unwrap().unwrap();
        assert_eq!(held.name, "dc-1003");
        let at: i64 = db!(store, pool => {
            sqlx::query_scalar(
                "SELECT CAST(import_id AS BIGINT) FROM voipc_placeholders WHERE dc_id = $1",
            )
            .bind(1003i64)
            .fetch_one(pool)
            .await
            .unwrap()
        });
        assert_eq!(at, later);
        assert!(r
            .banned_rename(&s.ctx, r.placeholder_id(1004), 1004)
            .await
            .unwrap());
        assert_eq!(
            store.user_by_username("dc-1004").await.unwrap().unwrap().id,
            r.placeholder_id(1004)
        );

        // Everyone keeps the mark, and all of them count
        assert_eq!(r.undo_claimed(run).await.unwrap(), 2);
        assert!(r.place_of(1001).await.unwrap().is_some());
        assert!(r.place_of(1002).await.unwrap().is_some());
        // However it went, an account someone opened is not adopted
        let made = r.make_account(1001, "dee", Some(1), run, false).await;
        assert!(matches!(made.unwrap(), Made::Opened(name) if name == "dee"));

        // A group an undo kept, which a later run takes up, and only that
        let kept = r.group_ledger_row("mods").await.unwrap().unwrap();
        assert_eq!(kept, (11, false, run));
        r.ledger_take_up(11, later).await.unwrap();
        assert_eq!(r.group_ledger_row("mods").await.unwrap(), Some(kept));
        db!(store, pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = $1 WHERE id = $2")
                .bind(1i64)
                .bind(run)
                .execute(pool)
                .await
                .unwrap();
        });
        assert_eq!(r.group_ledger_row("mods").await.unwrap(), None);
        r.ledger_take_up(11, later).await.unwrap();
        let moved = r.group_ledger_row("mods").await.unwrap();
        assert_eq!(moved, Some((11, false, later)));
        assert_eq!(
            r.group_ledger_row("mods-power").await.unwrap(),
            Some((11, true, later)),
            "its twin too"
        );
        assert_eq!(
            r.group_ledger_row("crew").await.unwrap(),
            None,
            "the control"
        );
        db!(store, pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = NULL WHERE id = $1")
                .bind(run)
                .execute(pool)
                .await
                .unwrap();
        });

        // A thread's owner, and the worker on an opening row
        let channel = ImportChannel {
            dc_id: TOP,
            name: "open".into(),
            description: String::new(),
            text: true,
            category: None,
            max_users: 0,
            slow_mode_secs: 0,
            nsfw: false,
            announce: false,
            screen_share: false,
            see: ImportGate::Open,
            speak: ImportGate::Open,
        };
        let left = crate::layout::import_channels(&state, r, run, std::slice::from_ref(&channel))
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        let closed = ImportChannel {
            see: ImportGate::Closed,
            ..channel
        };
        let left = crate::layout::import_channels(&state, r, run, &[closed])
            .await
            .unwrap();
        assert_eq!(left.len(), 1, "open here, and closed there");
        let c = TOP as i64;
        let thread = |id: u64, owner: Option<u64>, name: &str| ImportThread {
            id,
            parent: TOP,
            owner,
            name: name.into(),
            replies: 2,
        };
        let row = ImportMessage {
            id: TOP + 3,
            author: Some(55),
            author_name: "x".into(),
            body: "y".into(),
            reply_to: Some(TOP + 1),
            pinned: true,
            reactions: vec![],
            attachments: vec![],
        };
        crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            c,
            0,
            std::slice::from_ref(&row),
            (c, c + 3),
        )
        .await
        .unwrap();
        let threads = [
            thread(TOP + 1, Some(55), "by the owner"),
            thread(TOP + 2, None, "nobody's"),
            thread(TOP + 3, Some(66), "on someone's row"),
        ];
        crate::accounts::db::archive::filing::archive_threads(r, run, &threads)
            .await
            .unwrap();
        let got = |id: u64| archive::archived_row(r, c, 0, id as i64);
        assert_eq!(got(TOP + 1).await.unwrap().unwrap().author, Some(55));
        assert_eq!(got(TOP + 2).await.unwrap().unwrap().author, None);
        assert_eq!(
            got(TOP + 3).await.unwrap().unwrap().author,
            Some(55),
            "its own"
        );

        let everything = crate::accounts::db::archive::Wish {
            channel: 0,
            low: 0,
            high: i64::MAX,
            erase: true,
        };
        crate::accounts::db::archive::wishes::wish_put(r, &[55], &everything)
            .await
            .unwrap();
        let one = crate::accounts::db::archive::Wish {
            channel: c,
            low: c + 2,
            high: c + 2,
            erase: true,
        };
        crate::accounts::db::archive::wishes::wish_put(r, &[0], &one)
            .await
            .unwrap();
        let hide = crate::accounts::db::archive::Wish {
            channel: c,
            low: 1,
            high: 2,
            erase: false,
        };
        crate::accounts::db::archive::wishes::wish_put(r, &[77], &hide)
            .await
            .unwrap();
        assert_eq!(
            crate::accounts::db::archive::wishes::hides_drop(r, &[77], &hide)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            crate::accounts::db::archive::wishes::hides_drop(r, &[77], &hide)
                .await
                .unwrap(),
            0
        );
        crate::accounts::db::archive::load(r).await.unwrap();
        let plain = ImportMessage {
            id: TOP + 4,
            ..row.clone()
        };
        crate::accounts::db::archive::wishes::wish_put(r, &[88], &everything)
            .await
            .unwrap();
        let by_88 = ImportMessage {
            author: Some(88),
            ..plain
        };
        crate::accounts::db::archive::filing::archive_put(r, run, c, 0, &[by_88], (c, c + 4))
            .await
            .unwrap();
        crate::accounts::db::archive::load(r).await.unwrap();
        assert_eq!(
            archive::worker::tidy(&state, r).await.unwrap(),
            1,
            "a plain row goes"
        );
        for id in [TOP + 1, TOP + 2, TOP + 3] {
            let row = got(id).await.unwrap().unwrap();
            assert_eq!(row.thread_name.as_deref(), Some(THREAD_TAKEN_BACK), "{id}");
            assert_eq!(
                (row.author, row.name.as_str(), row.body.as_str()),
                (None, "", "")
            );
            assert_eq!(
                (row.reply_to, row.reactions, row.pinned),
                (None, None, false)
            );
            assert_eq!(row.replies, 2);
        }
        assert_eq!(
            archive::worker::tidy(&state, r).await.unwrap(),
            0,
            "settled"
        );

        let neutral = |row: archive::ArchivedRow, replies: i32| {
            assert_eq!(row.thread_name.as_deref(), Some(THREAD_TAKEN_BACK));
            assert_eq!(
                (
                    row.author,
                    row.name.as_str(),
                    row.body.as_str(),
                    row.replies
                ),
                (None, "", "", replies)
            );
        };
        // Neutral stays so whoever a later run names, and only the count moves
        let again = ImportThread {
            replies: 9,
            ..thread(TOP + 1, Some(66), "back again")
        };
        crate::accounts::db::archive::filing::archive_threads(r, run, &[again])
            .await
            .unwrap();
        neutral(got(TOP + 1).await.unwrap().unwrap(), 9);
        // Words with no id on them are nobody's to take
        let no_id = ImportMessage {
            id: TOP + 5,
            author: None,
            ..row.clone()
        };
        crate::accounts::db::archive::filing::archive_put(r, run, c, 0, &[no_id], (c, c + 5))
            .await
            .unwrap();
        crate::accounts::db::archive::filing::archive_threads(
            r,
            run,
            &[thread(TOP + 5, Some(66), "a title")],
        )
        .await
        .unwrap();
        let got_row = got(TOP + 5).await.unwrap().unwrap();
        assert_eq!((got_row.author, got_row.body.as_str()), (None, "y"));
        assert_eq!(got_row.thread_name.as_deref(), Some("a title"));
        // A root with no words, filed neutral, is that from then on
        crate::accounts::db::archive::filing::archive_threads(
            r,
            run,
            &[thread(TOP + 6, Some(66), "a title")],
        )
        .await
        .unwrap();
        assert_eq!(got(TOP + 6).await.unwrap().unwrap().author, Some(66));
        let taken = [
            thread(TOP + 6, None, THREAD_TAKEN_BACK),
            thread(TOP + 6, Some(66), "a title"),
        ];
        crate::accounts::db::archive::filing::archive_threads(r, run, &taken[..1])
            .await
            .unwrap();
        crate::accounts::db::archive::filing::archive_threads(r, run, &taken[1..])
            .await
            .unwrap();
        neutral(got(TOP + 6).await.unwrap().unwrap(), 2);
        // A frame's dropped row takes the thread's name with it
        crate::accounts::db::archive::filing::archive_threads(
            r,
            run,
            &[thread(TOP + 7, Some(66), "his words")],
        )
        .await
        .unwrap();
        let dropped = ImportMessage {
            id: TOP + 7,
            author: Some(88),
            ..row.clone()
        };
        crate::accounts::db::archive::filing::archive_put(r, run, c, 0, &[dropped], (c, c + 7))
            .await
            .unwrap();
        neutral(got(TOP + 7).await.unwrap().unwrap(), 2);

        // The wishes, a page at a time, on the whole key
        let AccountReply::Admin(AdminReply::ArchiveWishes { rows, more }) =
            crate::accounts::db::archive::wishes::wishes_page(r, None)
                .await
                .unwrap()
        else {
            panic!()
        };
        assert!(!more);
        let all_of = |author| ArchiveWish {
            author,
            channel: 0,
            low: 0,
            high: i64::MAX as u64,
            erase: true,
        };
        assert_eq!(rows, [all_of(55), all_of(88)], "not whoever-wrote-it's");
        let AccountReply::Admin(AdminReply::ArchiveWishes { rows, .. }) =
            crate::accounts::db::archive::wishes::wishes_page(r, Some(all_of(55)))
                .await
                .unwrap()
        else {
            panic!()
        };
        assert_eq!(rows, [all_of(88)]);
    }
}

/// What a run files, on every database a relay can run on: `layout.rs`'s frames,
/// `archive.rs`'s, and `import.rs`'s ledger and cursors.
#[tokio::test]
async fn the_archives_statements_run_on_both_backends() {
    use crate::accounts::archive;
    use crate::settings::ServerSettings;
    use crate::state::ServerState;
    use std::sync::Arc;
    use voipc_protocol::types::{
        ImportAttachment, ImportCategory, ImportChannel, ImportGate, ImportMessage, ImportOptions,
        ImportReaction, ImportThread, IMPORT_BODY_BYTES,
    };

    let dbs = databases().await;
    for store in &dbs.stores {
        let s = scene(store).await;
        let rows = vec![
            a_role(11, "Mods", discord::KICK_MEMBERS),
            a_role(12, "Crew", 0),
        ];
        roles(&s.relay, &s.ctx, s.actor(), s.run, GUILD, rows)
            .await
            .unwrap();
        let run = s.run;
        let relay = Arc::new(s.relay);
        let mut config = crate::config::ServerConfig::default();
        config.accounts.mode = crate::config::AccountsMode::Optional;
        let mut state = ServerState::new(
            &config,
            ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        );
        state.accounts = Some(relay.clone());
        let r = &*relay;

        // The options a frame is held to
        assert!(!r.run_takes_messages(run).await.unwrap());
        let options = ImportOptions {
            channels: true,
            roles: true,
            permissions: true,
            members: true,
            bans: true,
            emotes: true,
            messages: true,
            threads: true,
            pins: true,
            reactions: true,
            anonymise: true,
            acknowledged: true,
        };
        let text = serde_json::to_string(&options).unwrap();
        r.run_options_put(run, &text).await.unwrap();
        assert!(r.run_takes_messages(run).await.unwrap());

        // Groups by Discord's id, and only those holding nothing
        assert_eq!(r.zero_group_of(11).await.unwrap().as_deref(), Some("mods"));
        assert_eq!(r.zero_group_of(12).await.unwrap().as_deref(), Some("crew"));
        assert_eq!(r.zero_group_of(99).await.unwrap(), None);
        let info = GroupInfo {
            name: "another".into(),
            description: String::new(),
            badge: String::new(),
            scopes: vec![],
            builtin: false,
        };
        assert!(r.group_save_fits(true, &info).await.unwrap());

        // Categories and channels: what the ledger holds is left alone
        let wide = "\u{1F600}";
        let cats = [
            ImportCategory {
                dc_id: 501,
                name: wide.repeat(16),
            },
            ImportCategory {
                dc_id: 502,
                name: "Rooms".into(),
            },
        ];
        let left = crate::layout::import_categories(&state, r, run, &cats)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        let left = crate::layout::import_categories(&state, r, run, &cats)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(state.layout.read().await.categories.len(), 2);
        assert_eq!(
            r.import_items(crate::accounts::db::import::KIND_CATEGORY)
                .await
                .unwrap()
                .len(),
            2
        );

        let channel = |dc_id, name: &str, see, category| ImportChannel {
            dc_id,
            name: name.into(),
            description: wide.repeat(64),
            text: true,
            category,
            max_users: 3,
            slow_mode_secs: 21_600,
            nsfw: true,
            announce: true,
            screen_share: false,
            see,
            speak: ImportGate::Roles(vec![12]),
        };
        const TOP: u64 = 1_454_987_148_113_234_751;
        let rows = [
            channel(TOP, &wide.repeat(16), ImportGate::Open, Some(501)),
            channel(TOP + 1, "gated", ImportGate::Roles(vec![11, 12]), Some(502)),
            channel(TOP + 2, "closed", ImportGate::Closed, None),
        ];
        // One has a place already, as a channel from a file can: its row stays one row
        r.layout_put::<crate::channels::ChannelEntry>(&format!("c:dc-{}", TOP + 2), None, 0, None)
            .await
            .unwrap();
        let left = crate::layout::import_channels(&state, r, run, &rows)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        let left = crate::layout::import_channels(&state, r, run, &rows)
            .await
            .unwrap();
        assert!(left.is_empty(), "{left:?}");
        let items = r
            .import_items(crate::accounts::db::import::KIND_CHANNEL)
            .await
            .unwrap();
        assert_eq!(items[&(TOP as i64)], format!("c:dc-{TOP}"));
        let rows_read = r.layout_rows().await.unwrap();
        assert_eq!(rows_read.rows.len(), 3);
        assert_eq!(rows_read.rows[0].category, Some(1));
        assert!(rows_read.rows[0].entry.is_some());
        let gates = r.gates().await.unwrap();
        let of = |key: String| {
            gates
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, g)| g.clone())
        };
        let gated = of(format!("c:dc-{}", TOP + 1)).unwrap();
        assert_eq!(gated.groups, ["crew", "mods"]);
        assert_eq!(gated.speakers, ["crew"]);
        assert_eq!(of(format!("c:dc-{}", TOP + 2)).unwrap().groups, ["admin"]);

        // A new order is one transaction, rows and categories together (W2-14)
        let one = voipc_protocol::types::ChannelCategory {
            id: 1,
            name: "first".into(),
        };
        r.layout_write::<crate::channels::ChannelEntry>(
            &[(format!("c:dc-{}", TOP + 2), None, -5, Some(1))],
            &[(one.clone(), 7)],
        )
        .await
        .unwrap();
        let back = r.layout_rows().await.unwrap();
        assert_eq!(back.rows[0].conv, format!("c:dc-{}", TOP + 2));
        assert_eq!(back.rows[0].category, Some(1));
        assert_eq!(back.categories.last().map(|c| c.id), Some(1));

        // A category gone by hand: the ledger keeps its row, naming nothing, and the rest
        // take the places the list gives them
        r.category_delete(2, std::slice::from_ref(&one))
            .await
            .unwrap();
        let held = r
            .import_items(crate::accounts::db::import::KIND_CATEGORY)
            .await
            .unwrap();
        assert_eq!((held[&501].as_str(), held[&502].as_str()), ("1", ""));
        let back = r.layout_rows().await.unwrap();
        assert_eq!(back.categories, [one]);

        // A private channel with its gate opened takes nothing; one that was open does
        let top = TOP as i64;
        assert_eq!(
            archive::filing::may_file(&state, r, top).await.unwrap(),
            Ok(())
        );
        assert_eq!(
            archive::filing::may_file(&state, r, top + 1).await.unwrap(),
            Ok(())
        );
        {
            let mut channels = state.channels.write().await;
            let key = format!("c:dc-{}", TOP + 1);
            let c = channels.values_mut().find(|c| c.gate_key == key).unwrap();
            c.gate.groups.clear();
        }
        let said = archive::filing::may_file(&state, r, top + 1).await.unwrap();
        assert!(said.unwrap_err().contains("private"));
        let said = archive::filing::may_file(&state, r, top + 9).await.unwrap();
        assert!(said.unwrap_err().contains("removed"));

        // The longest row there is, in characters: VARCHAR counts those on Postgres
        let body = format!("a\nb\u{0}c{}", "b".repeat(IMPORT_BODY_BYTES - 6));
        let longest = ImportMessage {
            id: TOP + 10,
            author: Some(TOP),
            author_name: wide.repeat(80),
            body,
            reply_to: Some(TOP),
            pinned: true,
            reactions: vec![ImportReaction {
                emoji: wide.repeat(70),
                count: u32::MAX,
            }],
            attachments: vec![ImportAttachment {
                id: u64::MAX,
                name: wide.repeat(130),
                bytes: u64::MAX,
                mime: wide.repeat(70),
            }],
        };
        let high = top + 10;
        let got = crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            top,
            0,
            &[longest],
            (top, high),
        )
        .await
        .unwrap();
        assert_eq!(got, (1, 0));
        let row = archive::archived_row(r, top, 0, high)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.name, wide.repeat(64));
        assert!(
            row.body.starts_with("a\nbc"),
            "a NUL would not get this far"
        );
        assert_eq!(
            (row.author, row.reply_to, row.pinned),
            (Some(top), Some(top), true)
        );
        assert_eq!(row.import_id, run);
        assert!(row.reactions.is_some() && row.attachments.is_some());

        // A thread on that row, and one with no message; a thread's first message
        let threads = [
            ImportThread {
                id: TOP + 10,
                parent: TOP,
                owner: None,
                name: wide.repeat(120),
                replies: u32::MAX,
            },
            ImportThread {
                id: TOP + 11,
                parent: TOP,
                owner: None,
                name: "lone".into(),
                replies: 0,
            },
        ];
        crate::accounts::db::archive::filing::archive_threads(r, run, &threads)
            .await
            .unwrap();
        let root = archive::archived_row(r, top, 0, high)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(root.body, row.body, "only its name and count");
        assert_eq!(root.thread_name, Some(wide.repeat(100)));
        assert_eq!(root.replies, i32::MAX);
        let lone = archive::archived_row(r, top, 0, top + 11).await.unwrap();
        assert_eq!(lone.unwrap().author, None);
        let plain = ImportMessage {
            id: TOP + 11,
            author: None,
            author_name: "Former member".into(),
            body: "first".into(),
            reply_to: None,
            pinned: false,
            reactions: vec![],
            attachments: vec![],
        };
        let reply = ImportMessage {
            id: TOP + 12,
            ..plain.clone()
        };
        let got = crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            top,
            top + 11,
            &[plain, reply],
            (top + 11, top + 12),
        )
        .await
        .unwrap();
        assert_eq!(got, (2, 0));
        let lone = archive::archived_row(r, top, 0, top + 11)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((lone.body.as_str(), lone.replies), ("first", 0));
        assert!(lone.thread_name.is_some(), "kept by the upsert");
        assert!(archive::archived_row(r, top, top + 11, top + 12)
            .await
            .unwrap()
            .is_some());

        // Wishes: from their table and from who asked to be out, and a frame obeys them
        db!(store, pool => {
            sqlx::query(
                "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at)
                     VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(55i64)
            .bind(0i64)
            .bind(0i64)
            .bind(i64::MAX)
            .bind(true)
            .bind(1i64)
            .execute(pool)
            .await
            .unwrap();
            for (id, erase) in [(66i64, true), (77i64, false)] {
                sqlx::query(
                    "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ($1, $2, $3, $4)",
                )
                .bind(id)
                .bind(false)
                .bind(erase)
                .bind(1i64)
                .execute(pool)
                .await
                .unwrap();
            }
        });
        crate::accounts::db::archive::load(r).await.unwrap();
        let by = |id: u64, author: u64| ImportMessage {
            id,
            author: Some(author),
            author_name: "x".into(),
            body: "y".into(),
            reply_to: None,
            pinned: false,
            reactions: vec![],
            attachments: vec![],
        };
        let frame = [
            by(TOP + 20, 55),
            by(TOP + 21, 66),
            by(TOP + 22, 77),
            by(TOP + 23, 88),
        ];
        let got = crate::accounts::db::archive::filing::archive_put(
            r,
            run,
            top,
            0,
            &frame,
            (top, top + 23),
        )
        .await
        .unwrap();
        assert_eq!(got, (2, 2), "the one held stays");

        // An emote, and how far everything is
        let emote = crate::accounts::db::import::emote(r, run, 701, "wave")
            .await
            .unwrap();
        assert!(matches!(
            emote,
            AccountReply::Admin(AdminReply::ImportAcked {
                stored: 1,
                skipped: 0
            })
        ));
        let emote = crate::accounts::db::import::emote(r, run, 701, "wave")
            .await
            .unwrap();
        assert!(matches!(
            emote,
            AccountReply::Admin(AdminReply::ImportAcked {
                stored: 0,
                skipped: 1
            })
        ));
        let AccountReply::Admin(AdminReply::ImportCursors { rows, more }) =
            crate::accounts::db::import::cursors(r, 0).await.unwrap()
        else {
            panic!()
        };
        assert!(!more);
        assert_eq!(
            rows,
            [
                (701, 1),
                (TOP, TOP + 23),
                (TOP + 1, 0),
                (TOP + 2, 0),
                (TOP + 11, TOP + 12),
            ]
        );
        let (counted,): (i64,) = db!(store, pool => {
            sqlx::query_as("SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = $1")
                .bind(run)
                .fetch_one(pool)
                .await
                .unwrap()
        });
        assert_eq!(counted, 5);
    }
}

#[test]
fn the_decoy_lengths_match_a_real_vault() {
    use voipc_crypto::account::{Vault, ITEM_IDENTITY};
    let vault = Vault::create([7; 16], "alice");
    let identity = voipc_crypto::generate_identity_key_pair();
    let item = vault.seal_item(ITEM_IDENTITY, 1, &identity.serialize());
    assert_eq!(item.v.len(), ITEM_IDENTITY_LEN);
    assert_eq!(vault.recovery_slot(&[3; 32]).v.len(), SLOT_LEN);
}
