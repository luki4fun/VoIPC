use super::db::bootstrap::{master_key, redact};
use super::*;
use crate::config::{AccountsConfig, AccountsMode};

/// C4 `RowMakers`: a seat's makers a page at a time, in one order whatever the database
/// gave, each once, from the `next` of the page before.
#[test]
fn row_makers_go_a_page_at_a_time_from_the_cursor_of_the_page_before() {
    use voipc_protocol::gk::{GkMember, HolderRef, RowMaker};
    let made = |i: u64| RowMaker {
        from: HolderRef {
            m: GkMember::Account([1; 16]),
            kx: [2; 32],
        },
        s: 1,
        b: u64::MAX - i % 3,
        v: i.wrapping_mul(0x9e37_79b9_7f4a_7c15),
    };
    let all: Vec<RowMaker> = (0..600).map(made).collect();
    let (mut seen, mut after) = (Vec::new(), None::<Vec<u8>>);
    loop {
        let mut shuffled = all.clone();
        shuffled.reverse();
        let (page, next) = makers_page(shuffled, after.as_deref());
        assert!(page.len() <= ROW_MAKERS_PAGE);
        seen.extend(page.iter().map(|m| (m.b, m.v)));
        match next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    let mut want: Vec<(u64, u64)> = all.iter().map(|m| (m.b, m.v)).collect();
    want.sort_unstable();
    assert_eq!(seen, want);
}

/// A device-key sign-in's device reaches its connection once that is up, and only its
/// own: its keyholder entries are that device's (`Groups::set_device`), which `DeviceForget`
/// removes.
#[tokio::test]
async fn a_device_key_sign_ins_device_is_taken_at_its_own_connection_only() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/k2-devkey-{:08x}.db",
        rand::random::<u32>()
    ));
    let store = Store::connect(&format!("sqlite://{}?mode=rwc", file.display()))
        .await
        .unwrap();
    let mut config = crate::config::ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.group_key = true;
    let relay = Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    relay.devkey_signed_in("token-a", b"device-a-0000000".to_vec());
    relay.devkey_signed_in("token-b", b"device-b-0000000".to_vec());
    let mut state = ServerState::new(
        &config,
        crate::settings::ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let (_, sid) = crate::state::test_support::add_user(&state, "kim");
    let mut a = crate::gk_e2e_tests::account_session([1; 16]);
    a.token = "token-a".into();
    state.sessions.get_mut(&sid).unwrap().account = Some(a);
    gk_device_at_connect(&state, sid);
    let left = &state.accounts.as_ref().unwrap().devkey_signins;
    assert!(!left.contains_key("token-a"));
    assert!(left.contains_key("token-b"));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", file.display()));
    }
}

#[test]
fn a_database_url_is_logged_without_its_password() {
    assert_eq!(
        redact("postgres://u:pw@db.example/voipc"),
        "postgres://…@db.example/voipc"
    );
    assert_eq!(
        redact("postgres://u@db.example/voipc?password=pw"),
        "postgres://…@db.example/voipc?…"
    );
    assert_eq!(redact("sqlite://voipc.db?mode=rwc"), "sqlite://voipc.db?…");
    assert_eq!(redact("sqlite://voipc.db"), "sqlite://voipc.db");
}

#[test]
fn a_missing_key_file_is_made_only_for_a_new_database() {
    let path = std::env::temp_dir().join(format!("voipc-key-{:08x}", rand::random::<u32>()));
    let p = path.to_str().unwrap();
    let e = master_key(p, true).unwrap_err().to_string();
    assert!(e.contains("not here"), "{e}");
    assert!(
        !path.exists(),
        "no new key next to a database made with another"
    );
    let k = master_key(p, false).unwrap();
    assert_eq!(master_key(p, true).unwrap(), k, "read back");
    std::fs::remove_file(&path).unwrap();
}

#[tokio::test]
async fn a_database_refuses_another_accounts_key() {
    let db = std::env::temp_dir().join(format!("voipc-keycheck-{:08x}.db", rand::random::<u32>()));
    let url = format!("sqlite://{}?mode=rwc", db.display());
    let cfg = AccountsConfig {
        mode: AccountsMode::Optional,
        ..Default::default()
    };
    let store = Store::connect(&url).await.unwrap();
    Relay::open_with(&cfg, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    let e = Relay::open_with(&cfg, store.clone(), &[8u8; 32])
        .await
        .err()
        .expect("refused")
        .to_string();
    assert!(e.contains("not the one this database was made with"), "{e}");
    Relay::open_with(&cfg, store, &[9u8; 32])
        .await
        .expect("its own key still opens it");
    for suffix in ["", "-wal", "-shm", ".lock"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

#[tokio::test]
async fn a_role_made_before_fine_scopes_keeps_what_it_granted() {
    let db = std::env::temp_dir().join(format!("voipc-moderate-{:08x}.db", rand::random::<u32>()));
    let url = format!("sqlite://{}?mode=rwc", db.display());
    let cfg = AccountsConfig {
        mode: AccountsMode::Optional,
        ..Default::default()
    };
    let store = Store::connect(&url).await.unwrap();
    Relay::open_with(&cfg, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    // As a 1.6 relay left them: its moderator, and a role of the owner's
    let moderator = store.role_by_name("moderator").await.unwrap().unwrap();
    store
        .set_role_scopes(moderator.id, &[MODERATE_WAS.to_string()])
        .await
        .unwrap();
    store
        .create_role_with_scopes(
            "helpers",
            "",
            None,
            &[MODERATE_WAS.to_string(), "users:read".to_string()],
        )
        .await
        .unwrap();
    Relay::open_with(&cfg, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    let scopes = |name: &'static str| {
        let store = store.clone();
        async move { store.role_by_name(name).await.unwrap().unwrap().scopes }
    };
    assert_eq!(
        scopes("moderator").await,
        ["voipc:ban", "voipc:channels", "voipc:kick"]
    );
    assert_eq!(
        scopes("helpers").await,
        ["users:read", "voipc:ban", "voipc:channels", "voipc:kick"]
    );
    let p = Powers::of(&scopes("moderator").await);
    assert!(p.has(Powers::KICK) && p.has(Powers::BAN) && p.has(Powers::CHANNELS));
    assert!(!p.has(Powers::BANS) && !p.has(Powers::EMOTES));
    for suffix in ["", "-wal", "-shm", ".lock"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

/// The relay reads the right through `scope::allowed`, the app through
/// `may_share_history`. A wildcard they disagree on is a flag the relay refuses, or one
/// the app never asks for.
#[test]
fn the_two_readings_of_the_right_agree() {
    use voipc_protocol::types::may_share_history;
    for (grant, want) in [
        ("*", true),
        ("voipc:*", true),
        (SHARE_HISTORY, true),
        ("voipc:share_historyx", false),
        ("voipcx:*", false),
        ("voipc:share_history:*", false),
        ("voipc:kick", false),
        ("users:*", false),
        ("voipc*", false),
        ("", false),
    ] {
        let held = [grant.to_string()];
        assert_eq!(scope::allowed(&held, SHARE_HISTORY), want, "relay: {grant}");
        assert_eq!(
            may_share_history(21, true, Some(&held)),
            want,
            "app: {grant}"
        );
    }
}

/// `discord::FINE_SCOPES` is what ADMINISTRATOR comes to: all of them, one by one, and
/// never `*`. A privilege added here and forgotten there fails this.
#[test]
fn the_fine_scopes_are_exactly_the_registered_privileges() {
    use std::collections::BTreeSet;
    use voipc_protocol::discord::FINE_SCOPES;
    let fine: BTreeSet<&str> = FINE_SCOPES.iter().copied().collect();
    let registered: BTreeSet<&str> = APP_SCOPES
        .iter()
        .map(|s| s.name)
        .filter(|s| *s != SHARE_HISTORY)
        .chain(["users:read", "users:admin", "roles:admin"])
        .collect();
    assert_eq!(fine, registered);
    // Only an admin applies this one: Discord's ADMINISTRATOR does not bring it
    assert!(!FINE_SCOPES.contains(&SHARE_HISTORY));
    assert_eq!(fine.len(), FINE_SCOPES.len(), "each once");
    let held: Vec<String> = FINE_SCOPES.iter().map(|s| s.to_string()).collect();
    assert!(!is_star(&held), "all of them together are not `*`");
    assert!(is_star(&["*".to_string()]));
    // ... and every privilege a session can hold is in it
    let p = Powers::of(&held);
    for one in [
        Powers::KICK,
        Powers::BAN,
        Powers::BANS,
        Powers::CHANNELS,
        Powers::EMOTES,
        Powers::USERS_READ,
        Powers::USERS_ADMIN,
        Powers::ROLES_ADMIN,
        Powers::RESTRICT,
    ] {
        assert!(p.has(one));
    }
}

#[test]
fn powers_follow_wildcards_and_nothing_else() {
    let p = |s: &[&str]| Powers::of(&s.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert!(p(&["voipc:*"]).has(Powers::EMOTES));
    assert!(!p(&["voipc:*"]).has(Powers::USERS_READ));
    assert!(p(&["*"]).has(Powers::ROLES_ADMIN));
    assert_eq!(p(&["voipc:kickx", "voipcx:kick"]), Powers::default());
    assert!(is_star(&["*".into()]) && !is_star(&["voipc:*".into()]));
    // The ninth bit, past what a byte held
    assert!(p(&["voipc:*"]).has(Powers::RESTRICT) && p(&["*"]).has(Powers::RESTRICT));
    assert!(p(&["voipc:restrict"]).has(Powers::RESTRICT));
    assert!(!p(&["voipc:restrict"]).has(Powers::KICK));
    assert!(!p(&["voipc:kick", "roles:admin"]).has(Powers::RESTRICT));
    // These three read the scopes themselves
    assert_eq!(
        p(&["voipc:hide", "voipc:reports", "voipc:modlog"]),
        Powers::default()
    );
}

/// The moderator group's rules, on every database a relay can run on.
mod moderator_group {
    use super::*;

    const OLD: [&str; 3] = ["voipc:ban", "voipc:channels", "voipc:kick"];
    const NEW: [&str; 7] = [
        "voipc:ban",
        "voipc:channels",
        "voipc:hide",
        "voipc:kick",
        "voipc:modlog",
        "voipc:reports",
        "voipc:restrict",
    ];

    /// New databases: a SQLite file, and with `VOIPC_TEST_POSTGRES` also one on
    /// that server (`postgres://user@host:port/postgres`, a throwaway; no CI
    /// job runs one, so this is the only check of that SQL).
    pub(super) struct Databases {
        pub(super) stores: Vec<Store>,
        file: std::path::PathBuf,
    }

    impl Drop for Databases {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm", ".lock"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", self.file.display()));
            }
        }
    }

    pub(super) async fn databases() -> Databases {
        let id = rand::random::<u32>();
        let file = std::env::temp_dir().join(format!("voipc-moderator-{id:08x}.db"));
        let url = format!("sqlite://{}?mode=rwc", file.display());
        let mut stores = vec![Store::connect(&url).await.unwrap()];
        if let Ok(server) = std::env::var("VOIPC_TEST_POSTGRES") {
            let name = format!("voipc_moderator_{id:08x}");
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

    async fn boot(store: &Store) {
        let cfg = AccountsConfig {
            mode: AccountsMode::Optional,
            ..Default::default()
        };
        Relay::open_with(&cfg, store.clone(), &[9u8; 32])
            .await
            .unwrap();
    }

    async fn group(store: &Store) -> l4f_accounts::model::Role {
        store.role_by_name("moderator").await.unwrap().unwrap()
    }

    async fn set(store: &Store, scopes: &[&str]) {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        let id = group(store).await.id;
        store.set_role_scopes(id, &scopes).await.unwrap();
    }

    /// As a relay before 1.10 left it: the group holding `scopes`, the old
    /// words, and the question of widening it not yet decided.
    async fn before_1_10(store: &Store, scopes: &[&str]) {
        set(store, scopes).await;
        let m = group(store).await;
        store
            .update_role(m.id, MODERATOR_SAID, m.badge.as_deref())
            .await
            .unwrap();
        db!(store, pool => {
            sqlx::query("DELETE FROM voipc_meta WHERE k = 'moderator_1_10'")
                .execute(pool)
                .await
                .unwrap();
        });
    }

    #[tokio::test]
    async fn a_new_moderator_group_has_the_new_privileges() {
        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            let m = group(store).await;
            assert_eq!(m.scopes, NEW);
            assert_eq!(m.description, MODERATOR_SAYS);
            assert_eq!(m.badge.as_deref(), Some("mod"));
            assert!(Powers::of(&m.scopes).has(Powers::RESTRICT));
            // Its very first boot decided too: trimmed before any other, it is
            // not taken for an upgrade at the next
            set(store, &OLD).await;
            boot(store).await;
            assert_eq!(group(store).await.scopes, OLD);
        }
    }

    #[tokio::test]
    async fn an_untouched_moderator_gains_them_once_on_upgrade() {
        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            before_1_10(store, &OLD).await;
            let before = group(store).await;
            assert_eq!(before.scopes, OLD, "control: nothing has widened it yet");
            boot(store).await;
            let m = group(store).await;
            assert_eq!(m.scopes, NEW);
            assert_eq!(m.id, before.id, "the same group, with its members");
            assert_eq!(m.description, MODERATOR_SAYS);
            assert_eq!(m.badge.as_deref(), Some("mod"));
            boot(store).await;
            assert_eq!(group(store).await.scopes, NEW);
        }
    }

    /// From 1.6 in one step: what the old scope became is the old default.
    /// Any other group keeps exactly what the old scope granted.
    #[tokio::test]
    async fn a_moderator_from_before_1_7_gains_them_too_and_other_groups_do_not() {
        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            before_1_10(store, &[MODERATE_WAS]).await;
            store
                .create_role_with_scopes("helpers", "", None, &[MODERATE_WAS.to_string()])
                .await
                .unwrap();
            boot(store).await;
            assert_eq!(group(store).await.scopes, NEW);
            let helpers = store.role_by_name("helpers").await.unwrap().unwrap();
            assert_eq!(helpers.scopes, OLD);
        }
    }

    #[tokio::test]
    async fn an_edited_moderator_is_left_alone() {
        let edits: [&[&str]; 4] = [
            &[],
            &["voipc:ban", "voipc:kick"],
            &["voipc:ban", "voipc:bans", "voipc:channels", "voipc:kick"],
            &["voipc:ban", "voipc:channels", "voipc:emotes"],
        ];
        for edited in edits {
            let dbs = databases().await;
            for store in &dbs.stores {
                boot(store).await;
                before_1_10(store, edited).await;
                boot(store).await;
                let m = group(store).await;
                assert_eq!(m.scopes, edited);
                assert_eq!(m.description, MODERATOR_SAID, "{edited:?}");
                // The one chance has passed: back at the old three is the owner's choice
                set(store, &OLD).await;
                boot(store).await;
                assert_eq!(group(store).await.scopes, OLD, "after {edited:?}");
            }
        }
    }

    /// The owner's own words are theirs; only the privileges were the default.
    #[tokio::test]
    async fn a_group_with_other_words_keeps_them() {
        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            before_1_10(store, &OLD).await;
            let id = group(store).await.id;
            store
                .update_role(id, "Our helpers", Some("crew"))
                .await
                .unwrap();
            boot(store).await;
            let m = group(store).await;
            assert_eq!(m.scopes, NEW);
            assert_eq!(
                (m.description.as_str(), m.badge.as_deref()),
                ("Our helpers", Some("crew"))
            );
        }
    }

    /// The log's own SQL on each database: i64 ids and times, and the longest
    /// names, which only Postgres holds to their VARCHAR limits.
    #[tokio::test]
    async fn the_restrictions_round_trip_on_both_backends() {
        use crate::bans::Key;
        use crate::restrict::Held;
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let id = AccountId([7; 16]);
            store
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id,
                        username: "kim".into(),
                        display_name: "kim".into(),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
            let wide = "\u{1F600}";
            let voice = Held {
                voice: true,
                text: false,
                by: wide.repeat(64),
                reason: wide.repeat(200),
                expires_at: None,
            };
            let posts = Held {
                voice: false,
                text: true,
                expires_at: Some(1000),
                ..voice.clone()
            };
            let (account, address) = (Key::Account(id.0), Key::Addr([9; 32]));
            relay.restriction_put(&account, &posts, 1).await.unwrap();
            relay.restriction_put(&account, &voice, 2).await.unwrap();
            relay.restriction_put(&address, &posts, 3).await.unwrap();

            let rows = relay.restriction_rows(999).await.unwrap();
            assert_eq!(rows.len(), 2, "one each: a second replaces the first");
            let (_, of_account) = rows.iter().find(|(k, _)| *k == account).unwrap();
            assert!(of_account.voice && !of_account.text);
            assert_eq!(of_account.expires_at, None);
            assert_eq!(of_account.reason.chars().count(), 200);
            let (_, of_address) = rows.iter().find(|(k, _)| *k == address).unwrap();
            assert!(!of_address.voice && of_address.text);
            assert_eq!(of_address.expires_at, Some(1000));

            // What ran out goes, and only that
            let rows = relay.restriction_rows(1000).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0, account);
            relay.restriction_put(&address, &posts, 3).await.unwrap();
            relay.restrictions_sweep(1000).await.unwrap();
            assert_eq!(relay.restriction_rows(0).await.unwrap().len(), 1);
            relay.restriction_delete(&account).await.unwrap();
            assert!(relay.restriction_rows(0).await.unwrap().is_empty());
        }
    }

    /// What says a sealed report can be kept for someone away.
    #[tokio::test]
    async fn a_log_key_is_found_on_both_backends() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let id = AccountId([7; 16]);
            store
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id,
                        username: "kim".into(),
                        display_name: "kim".into(),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
            assert!(!log::has_key(&relay, &id.0).await.unwrap());
            use voipc_crypto::log::LogKey;
            let identity = voipc_crypto::generate_identity_key_pair();
            relay
                .set_identity(id, &identity.identity_key().serialize())
                .await
                .unwrap();
            let key = LogKey::generate();
            assert!(matches!(
                log::publish(&relay, id, &key.public(), &key.endorse(&identity))
                    .await
                    .unwrap(),
                AccountReply::LogKeyStored
            ));
            assert!(log::has_key(&relay, &id.0).await.unwrap());
            assert!(!log::has_key(&relay, &[8; 16]).await.unwrap());
        }
    }

    /// A page of pins, what counts them against the vault's bound, and what pages a
    /// writer's joiners: every vault write runs through the first of these.
    #[tokio::test]
    async fn the_pin_pages_run_on_both_backends() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let id = AccountId([1; 16]);
            relay
                .store()
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id,
                        username: "kim".into(),
                        display_name: "kim".into(),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
            for k in ["pins.0", "item.prefs"] {
                assert!(matches!(
                    relay.vault_put(id, k, &[1; 100], 0).await.unwrap(),
                    AccountReply::VaultStored { version: 1, .. }
                ));
            }
            assert!(matches!(
                relay.vault_put(id, "pins.0", &[2; 100], 0).await.unwrap(),
                AccountReply::VaultConflict { blob: Some(_), .. }
            ));
            assert!(matches!(
                relay.vault_page(id, "pins.0").await.unwrap(),
                AccountReply::VaultPageFound { blob: Some(_), .. }
            ));
            assert_eq!(relay.vault(id).await.unwrap().len(), 1);
            let (convs, pending) = log::index(&relay, id).await.unwrap();
            assert!(matches!(convs, AccountReply::LogConvs { .. }));
            assert!(pending.is_empty());
            let (joined, _) = log::join(&relay, id, "c:lounge", true).await.unwrap();
            assert!(matches!(joined, AccountReply::LogJoined { .. }));
            assert!(matches!(
                log::members_of(&relay, id, "c:lounge").await.unwrap(),
                AccountReply::LogMembersFound { .. }
            ));
        }
    }

    async fn kept_relay(store: &Store, people: u8) -> Relay {
        let cfg = AccountsConfig {
            mode: AccountsMode::Optional,
            ..Default::default()
        };
        let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
            .await
            .unwrap();
        for n in 1..=people {
            store
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id: AccountId([n; 16]),
                        username: format!("kept{n}"),
                        display_name: format!("kept{n}"),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
        }
        relay
    }

    /// `writer`'s first chain in `conv`, with a seat and a row of its own to `reader`.
    async fn chain_reaching(relay: &Relay, conv: &str, writer: AccountId, reader: [u8; 16]) {
        use voipc_crypto::log::{OWN_ROW_BYTES, ROW_BYTES};
        use voipc_protocol::messages::{BucketIn, ChainRow, ChainSeal, WrapIn};
        let row = || vec![0xAB; ROW_BYTES];
        let (out, _) = log::chains::chain_put(
            relay,
            writer,
            conv,
            log::chains::ChainFrame {
                epoch: 1 << 12,
                self_wrap: Some(row()),
                step: None,
                link: None,
                wraps: vec![ChainRow {
                    recipient: reader,
                    index: 0,
                    wrapped: row(),
                }],
                buckets: vec![BucketIn {
                    bucket: 9,
                    version: 0,
                    list: vec![1; 28 + 24],
                    seats: vec![
                        WrapIn {
                            recipient: reader,
                            wrapped: row(),
                        },
                        WrapIn {
                            recipient: writer.0,
                            wrapped: vec![0xEE; OWN_ROW_BYTES],
                        },
                    ],
                    down: None,
                }],
                seals: vec![ChainSeal {
                    bucket: 9,
                    version: 0,
                    index: 0,
                    sealed: row(),
                }],
                last: true,
            },
            log::chains::Sharing {
                shares: true,
                may: true,
            },
        )
        .await
        .unwrap();
        assert!(
            matches!(out, AccountReply::ChainStored { behind: false, .. }),
            "{out:?}"
        );
    }

    /// A new log key's walk that dies leaves the key stored and rows under the old one
    /// live. They do not stay: the mark brings it back at the next publish or sweep,
    /// from where it stopped.
    #[tokio::test]
    async fn a_walk_that_died_is_finished_by_a_retry_and_by_the_sweep() {
        use voipc_crypto::log::LogKey;
        let dbs = databases().await;
        for store in &dbs.stores {
            let relay = kept_relay(store, 3).await;
            let id = |n: u8| AccountId([n; 16]);
            let (me, conv) = (id(1), "c:aa");
            let identity = voipc_crypto::generate_identity_key_pair();
            relay
                .set_identity(me, &identity.identity_key().serialize())
                .await
                .unwrap();
            let publish = async |key: &LogKey| {
                log::publish(&relay, me, &key.public(), &key.endorse(&identity)).await
            };
            let stand = async || {
                raw(&relay, "UPDATE voipc_logkeys SET updated_at = 0")
                    .await
                    .unwrap();
            };
            let count = async |sql: &str| raw(&relay, sql).await.unwrap();
            let first = LogKey::generate();
            assert!(publish(&first).await.is_ok());
            for who in [me, id(2), id(3)] {
                log::join(&relay, who, conv, true).await.unwrap();
            }
            chain_reaching(&relay, conv, id(2), me.0).await;
            chain_reaching(&relay, conv, id(3), me.0).await;
            let to_me = hex::encode(me.0);
            let live_seats = format!(
                "SELECT COUNT(*) FROM voipc_seats WHERE dead = FALSE AND {}",
                recipient_is(store, &to_me)
            );
            let live_rows = format!(
                "SELECT COUNT(*) FROM voipc_chain_wraps WHERE dead = FALSE AND {}",
                recipient_is(store, &to_me)
            );
            assert_eq!(count(&live_seats).await, 2);
            assert_eq!(count(&live_rows).await, 2);

            // The walk's first statement fails: the key is stored, and the walk is owed
            let second = LogKey::generate();
            stand().await;
            raw(&relay, "ALTER TABLE voipc_seats RENAME TO voipc_seats_away")
                .await
                .unwrap();
            assert!(publish(&second).await.is_err());
            raw(&relay, "ALTER TABLE voipc_seats_away RENAME TO voipc_seats")
                .await
                .unwrap();
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_logkeys WHERE walk_after = 0").await,
                1
            );
            assert_eq!(count(&live_seats).await, 2, "nothing done yet");

            // The app's retry names the same key, so no change: the mark is what walks
            assert!(matches!(
                publish(&second).await.unwrap(),
                AccountReply::LogKeyStored
            ));
            assert_eq!(count(&live_seats).await, 0);
            assert_eq!(count(&live_rows).await, 0);
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_logkeys WHERE walk_after IS NOT NULL").await,
                0,
                "the mark ends with the walk"
            );

            // Died past the first writer: the sweep takes it on from there, and what is
            // behind that stays, since it may be under the new key by now.
            raw(&relay, "UPDATE voipc_seats SET dead = FALSE")
                .await
                .unwrap();
            raw(&relay, "UPDATE voipc_chain_wraps SET dead = FALSE")
                .await
                .unwrap();
            let lowest = count("SELECT CAST(MIN(id) AS BIGINT) FROM voipc_writers").await;
            raw(
                &relay,
                &format!("UPDATE voipc_logkeys SET walk_after = {lowest}"),
            )
            .await
            .unwrap();
            log::sweep::sweep(&relay).await.unwrap();
            assert_eq!(count(&live_seats).await, 1);
            assert_eq!(count(&live_rows).await, 1);
            assert_eq!(
                count(&format!(
                    "SELECT COUNT(*) FROM voipc_chain_wraps WHERE dead = FALSE AND writer = {lowest}"
                ))
                .await,
                1
            );
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_logkeys WHERE walk_after IS NOT NULL").await,
                0
            );

            // An ordinary change walks all of it, and leaves no mark
            raw(&relay, "UPDATE voipc_seats SET dead = FALSE")
                .await
                .unwrap();
            raw(&relay, "UPDATE voipc_chain_wraps SET dead = FALSE")
                .await
                .unwrap();
            stand().await;
            assert!(publish(&LogKey::generate()).await.is_ok());
            assert_eq!(count(&live_seats).await, 0);
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_logkeys WHERE walk_after IS NOT NULL").await,
                0
            );
        }
    }

    fn recipient_is(store: &Store, hex: &str) -> String {
        match store {
            Store::Pg(_) => format!("recipient = '\\x{hex}'"),
            Store::Lite(_) => format!("recipient = X'{hex}'"),
        }
    }

    /// Two chains can link down to one, a chain never finished and the one its writer
    /// made instead. A reader holding the start of the second gets down past the first.
    #[tokio::test]
    async fn a_run_of_links_goes_past_a_chain_never_finished() {
        use voipc_crypto::log::ROW_BYTES;
        use voipc_protocol::messages::{ChainAsk, ChainRow};
        let dbs = databases().await;
        for store in &dbs.stores {
            let relay = kept_relay(store, 2).await;
            let (writer, reader, conv) = (AccountId([1; 16]), AccountId([2; 16]), "c:aa");
            log::join(&relay, writer, conv, true).await.unwrap();
            let row = || vec![0xAB; ROW_BYTES];
            let put = async |chain: u32, link: Option<u32>, wraps: Vec<ChainRow>, last: bool| {
                let (out, _) = log::chains::chain_put(
                    &relay,
                    writer,
                    conv,
                    log::chains::ChainFrame {
                        epoch: chain << 12,
                        self_wrap: Some(row()),
                        step: None,
                        link: link.map(|older| (older, row())),
                        wraps,
                        buckets: vec![],
                        seals: vec![],
                        last,
                    },
                    log::chains::Sharing {
                        shares: true,
                        may: true,
                    },
                )
                .await
                .unwrap();
                assert!(
                    matches!(out, AccountReply::ChainStored { behind: false, .. }),
                    "{out:?}"
                );
            };
            put(1, None, vec![], true).await;
            log::join(&relay, reader, conv, true).await.unwrap();
            // A crash: its last frame never comes, and it lasts up to the sweep's hour
            put(2, Some(1), vec![], false).await;
            put(
                3,
                Some(1),
                vec![ChainRow {
                    recipient: reader.0,
                    index: 0,
                    wrapped: row(),
                }],
                true,
            )
            .await;
            let asks = [ChainAsk {
                owner: writer.0,
                chain: 1,
                from: None,
            }];
            let out = log::chains::wraps_page(&relay, reader, conv, &asks)
                .await
                .unwrap();
            let AccountReply::WrapsPage { keys, served, .. } = out else {
                panic!("{out:?}");
            };
            assert_eq!(served, 1);
            let chains: Vec<u32> = keys.iter().map(|k| k.chain).collect();
            assert_eq!(chains, [3, 1], "from the start it holds, down its link");
            assert!(keys[0].direct.is_some() && keys[0].link.is_some());
        }
    }

    /// Round C measurement, not a check: `log::index` (every connect) with `ROUND_C_N`
    /// direct rows, 50 a conversation, among 250 accounts. `TMPDIR=$PWD/target/scratch/
    /// tmpdisk ROUND_C_N=1000000 cargo test -p voipc-server --bin voipc-server -- --ignored
    /// measure_log_index --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn measure_log_index() {
        let n: usize = std::env::var("ROUND_C_N")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100_000);
        let dbs = databases().await;
        let store = &dbs.stores[0];
        let relay = kept_relay(store, 250).await;
        let Store::Lite(b) = store else {
            panic!("SQLite")
        };
        let t = std::time::Instant::now();
        let mut tx = b.0.begin().await.unwrap();
        let mut convs = 0;
        'fill: for a in 1..=250u8 {
            for c in (a + 1)..=250u8 {
                let conv = voipc_protocol::conv::dm_conv(&[a; 16], &[c; 16]);
                for i in 0..50 {
                    if convs * 50 + i >= n {
                        break 'fill;
                    }
                    sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct) VALUES ($1, $2, 0, 1, 9007199254740991, $3)")
                        .bind(&conv)
                        .bind(&[if i % 2 == 0 { a } else { c }; 16][..])
                        .bind(&[1u8; 64][..])
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                }
                convs += 1;
            }
        }
        tx.commit().await.unwrap();
        eprintln!(
            "filled {n} rows, {convs} conversations in {:?}",
            t.elapsed()
        );
        for who in [1u8, 125, 250] {
            log::index(&relay, AccountId([who; 16])).await.unwrap();
            let t = std::time::Instant::now();
            let (out, _) = log::index(&relay, AccountId([who; 16])).await.unwrap();
            let AccountReply::LogConvs { convs } = out else {
                panic!("{out:?}");
            };
            eprintln!(
                "ROUND-C LogIndex n={n}: account {who} ({} conversations) {:?}",
                convs.len(),
                t.elapsed()
            );
        }
    }

    /// Listing someone's direct conversations reads no channel's rows, and finds them
    /// wherever the account's id falls in the conversation's name.
    #[tokio::test]
    async fn the_direct_conversations_read_keeps_out_of_channels_rows() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let relay = kept_relay(store, 4).await;
            let id = |n: u8| AccountId([n; 16]);
            let me = id(2);
            for (who, conv) in [
                (id(1), voipc_protocol::conv::dm_conv(&id(1).0, &me.0)),
                (id(3), voipc_protocol::conv::dm_conv(&id(3).0, &me.0)),
                (id(1), voipc_protocol::conv::dm_conv(&id(1).0, &id(3).0)),
                (id(1), "c:aa".to_string()),
            ] {
                db!(store, pool => {
                    sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct) VALUES ($1, $2, 0, 1, 9007199254740991, $3)")
                        .bind(&conv)
                        .bind(&who.0[..])
                        .bind(&[1u8; 8][..])
                        .execute(pool)
                        .await
                        .unwrap();
                });
            }
            let (out, _) = log::index(&relay, me).await.unwrap();
            let AccountReply::LogConvs { convs } = out else {
                panic!("{out:?}");
            };
            let names: Vec<&str> = convs.iter().map(|(c, _)| c.as_str()).collect();
            assert_eq!(
                names,
                [
                    voipc_protocol::conv::dm_conv(&id(1).0, &me.0),
                    voipc_protocol::conv::dm_conv(&me.0, &id(3).0)
                ]
            );
            // Only SQLite's plan says so on a table this small
            if let Store::Lite(b) = store {
                let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(
                    format!("EXPLAIN QUERY PLAN {}", log::DIRECT_CONVS),
                ))
                .bind("d:aa:")
                .bind("d:aa;")
                .bind("aa")
                .bind(0i64)
                .fetch_all(&b.0)
                .await
                .unwrap();
                // Each half a range of an index, neither a read of every direct row
                assert!(
                    plan.iter()
                        .any(|p| p.3.contains("voipc_log_conv_seq (conv>? AND conv<?)")),
                    "{plan:?}"
                );
                assert!(
                    plan.iter()
                        .any(|p| p.3.contains("voipc_log_dm_second (<expr>=?")),
                    "{plan:?}"
                );
                assert!(!plan.iter().any(|p| p.3.starts_with("SCAN")), "{plan:?}");
                let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
                    "EXPLAIN QUERY PLAN SELECT SUM(LENGTH(wrapped)) FROM voipc_wraps WHERE owner = $1",
                )
                .bind(&me.0[..])
                .fetch_all(&b.0)
                .await
                .unwrap();
                assert!(
                    plan.iter().any(|p| p.3.contains("voipc_wraps_owner")),
                    "{plan:?}"
                );
            }
        }
    }

    /// Every statement of the kept path, once, with what comes back read in the types
    /// the code reads: a column type wrong on one dialect fails only there, at run time.
    #[tokio::test]
    async fn the_kept_path_runs_on_both_backends() {
        use voipc_crypto::log::{LogKey, OWN_ROW_BYTES, ROW_BYTES};
        use voipc_protocol::messages::{BucketIn, ChainAsk, ChainRow, ChainSeal, WrapIn};
        let row = || vec![0xAB; ROW_BYTES];
        let frame = |epoch: u32, self_wrap: bool, last: bool| log::chains::ChainFrame {
            epoch,
            self_wrap: self_wrap.then(row),
            step: None,
            link: None,
            wraps: vec![],
            buckets: vec![],
            seals: vec![],
            last,
        };
        let seal = |bucket: u64, version: u32, index: u32| ChainSeal {
            bucket,
            version,
            index,
            sealed: row(),
        };
        let bucket = |id: u64, version: u32, me: [u8; 16], seats: &[[u8; 16]]| BucketIn {
            bucket: id,
            version,
            list: vec![1; 28 + 24 * seats.len()],
            seats: seats
                .iter()
                .map(|r| WrapIn {
                    recipient: *r,
                    wrapped: row(),
                })
                .chain([WrapIn {
                    recipient: me,
                    wrapped: vec![0xEE; OWN_ROW_BYTES],
                }])
                .collect(),
            down: None,
        };
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                kept_window: 2,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let id = |n: u8| AccountId([n; 16]);
            for n in 1..=5u8 {
                store
                    .create_user(
                        &l4f_accounts::model::NewUser {
                            id: id(n),
                            username: format!("kept{n}"),
                            display_name: format!("kept{n}"),
                            email_pending: None,
                            password_hash: None,
                            created_at: 1,
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            let (a, b, c, d, e) = (id(1), id(2), id(3), id(4), id(5));
            let conv = "c:aa";
            let count = async |sql: &str| raw(&relay, sql).await.unwrap();
            let may = || log::chains::Sharing {
                shares: true,
                may: true,
            };
            for who in [a, b, c, d] {
                let (out, _) = log::join(&relay, who, conv, true).await.unwrap();
                assert!(matches!(out, AccountReply::LogJoined { .. }), "{out:?}");
            }
            let (out, _) = log::join_many(&relay, e, &[conv.to_string()], &[true])
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogJoinedMany { .. }), "{out:?}");
            log::leave(&relay, e, conv).await.unwrap();

            // A chain with a bucket of two and a row of its own
            let mut f = frame(1 << 12, true, true);
            f.buckets = vec![bucket(u64::MAX - 7, 0, a.0, &[b.0, c.0])];
            f.seals = vec![seal(u64::MAX - 7, 0, 0)];
            f.wraps = vec![ChainRow {
                recipient: d.0,
                index: 0,
                wrapped: row(),
            }];
            let (out, _) = log::chains::chain_put(&relay, a, conv, f, may())
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );
            let out = log::append(&relay, a, conv, 1 << 12, &[1; 64], None)
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogAppended { .. }), "{out:?}");

            // A step and a row to someone new, once they are
            log::join(&relay, e, conv, true).await.unwrap();
            run_wait_over(&relay).await;
            let out = log::append(&relay, a, conv, 1 << 12, &[1; 64], None)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::ChainRekey { new_chain: false, missing, .. } if missing == &[e.0]),
                "{out:?}"
            );
            // ... which, as the last of an answer, ends the wait on this writer
            let mut f = frame(1 << 12 | 1, false, true);
            f.step = Some(row());
            f.wraps = vec![ChainRow {
                recipient: e.0,
                index: 1,
                wrapped: row(),
            }];
            let (out, _) = log::chains::chain_put(&relay, a, conv, f, may())
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );

            // The reads
            let out = log::append(&relay, a, conv, 1 << 12 | 1, &[1; 64], None)
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogAppended { .. }), "{out:?}");
            let out = log::chains::chain_fetch(&relay, e, conv, -500)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::ChainPage { entries, skipped: 1, .. } if entries.len() == 1),
                "{out:?}"
            );
            let out = log::fetch(&relay, b, conv, 0).await.unwrap();
            assert!(matches!(out, AccountReply::LogPage { .. }), "{out:?}");
            let ask = ChainAsk {
                owner: a.0,
                chain: 1,
                from: None,
            };
            let out = log::chains::wraps_page(&relay, b, conv, std::slice::from_ref(&ask))
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::WrapsPage { keys, .. } if keys[0].seal.is_some() && keys[0].steps.len() == 1),
                "{out:?}"
            );
            let out = log::chains::wraps_page(&relay, a, conv, std::slice::from_ref(&ask))
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::WrapsPage { keys, .. } if keys[0].self_wrap.is_some()),
                "{out:?}"
            );
            assert!(matches!(
                log::chains::member_ids(&relay, a, conv, None)
                    .await
                    .unwrap(),
                AccountReply::LogMemberIdsFound { .. }
            ));
            assert!(matches!(
                log::chains::member_ids(&relay, a, conv, Some(b.0))
                    .await
                    .unwrap(),
                AccountReply::LogMemberIdsFound { .. }
            ));
            let out = log::chains::own_chains(&relay, a, conv, None)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::OwnChains { chains, newest: Some(1), .. } if chains[0].top == 1),
                "{out:?}"
            );
            let out = log::chains::own_buckets(&relay, a, conv, None)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::OwnBuckets { buckets, .. } if buckets[0].bucket == u64::MAX - 7 && buckets[0].seats == 2),
                "{out:?}"
            );
            let out = log::chains::bucket_lists(&relay, a, conv, &[(u64::MAX - 7, 0)])
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::BucketLists { lists, .. } if lists.len() == 1),
                "{out:?}"
            );
            let out = log::chains::own_chain_rows(&relay, a, conv, 1, None)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::OwnChainRows { seals, direct, .. } if seals.len() == 1 && direct.len() == 2),
                "{out:?}"
            );
            let out = log::chains::own_chain_rows(&relay, a, conv, 1, Some(d.0))
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::OwnChainRows { .. }), "{out:?}");

            // Someone leaves: a new chain, a rotation, a link. Then the way down.
            log::leave(&relay, b, conv).await.unwrap();
            assert_eq!(count("SELECT COUNT(*) FROM voipc_left").await, 1);
            let out = log::append(&relay, a, conv, 1 << 12 | 1, &[1; 64], None)
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::ChainRekey { new_chain: true, gone, .. } if gone == &[(b.0, u64::MAX - 7)]),
                "{out:?}"
            );
            let mut f = frame(2 << 12, true, true);
            f.link = Some((1, row()));
            f.buckets = vec![BucketIn {
                down: Some((0, row())),
                ..bucket(u64::MAX - 7, 1, a.0, &[c.0])
            }];
            f.seals = vec![seal(u64::MAX - 7, 1, 0)];
            f.wraps = vec![
                ChainRow {
                    recipient: d.0,
                    index: 0,
                    wrapped: row(),
                },
                ChainRow {
                    recipient: e.0,
                    index: 0,
                    wrapped: row(),
                },
            ];
            let (out, _) = log::chains::chain_put(&relay, a, conv, f, may())
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_seats WHERE version = 0").await,
                1,
                "a leaver's frozen row, and only that"
            );
            let out = log::chains::wraps_page(&relay, c, conv, std::slice::from_ref(&ask))
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::WrapsPage { keys, .. } if keys[0].down.len() == 1),
                "{out:?}"
            );
            // e holds index 1 of chain 1 by a row, and the start of chain 2 which links
            // down to it: the entry at index 0 opens now, and the path comes with it
            let out = log::chains::chain_fetch(&relay, e, conv, 0).await.unwrap();
            assert!(
                matches!(&out, AccountReply::ChainPage { entries, skipped: 0, .. } if entries.len() == 2),
                "{out:?}"
            );
            let out = log::chains::wraps_page(&relay, e, conv, std::slice::from_ref(&ask))
                .await
                .unwrap();
            assert!(
                matches!(&out, AccountReply::WrapsPage { keys, .. } if keys.len() == 2 && keys[0].chain == 2 && keys[0].direct.is_some() && keys[0].link.is_some()),
                "{out:?}"
            );
            let (out, _) = log::index(&relay, e).await.unwrap();
            assert!(
                matches!(&out, AccountReply::LogConvs { convs } if convs.len() == 1),
                "{out:?}"
            );

            // A new log key, a share flag, a tombstone
            let identity = voipc_crypto::generate_identity_key_pair();
            relay
                .set_identity(d, &identity.identity_key().serialize())
                .await
                .unwrap();
            let key = LogKey::generate();
            let out = log::publish(&relay, d, &key.public(), &key.endorse(&identity))
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogKeyStored), "{out:?}");
            raw(&relay, "UPDATE voipc_logkeys SET updated_at = 0")
                .await
                .unwrap();
            let key = LogKey::generate();
            let out = log::publish(&relay, d, &key.public(), &key.endorse(&identity))
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogKeyStored), "{out:?}");
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_chain_wraps WHERE dead = TRUE").await,
                2
            );
            log::chains::set_shares(store, &a.0, false).await.unwrap();
            raw(&relay, "UPDATE voipc_writers SET shares = TRUE")
                .await
                .unwrap();
            log::chains::recheck_shares(&relay).await.unwrap();
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_writers WHERE shares = TRUE").await,
                0
            );
            // Someone who does not share owes nobody: any last frame ends a wait on them
            db!(store, pool => {
                sqlx::query("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ($1, $2, $3, 1)")
                    .bind(conv)
                    .bind(&a.0[..])
                    .bind(&e.0[..])
                    .execute(pool)
                    .await
                    .unwrap();
            });
            let none = log::chains::Sharing {
                shares: false,
                may: false,
            };
            let f = frame(1 << 12 | 1, false, true);
            let (out, told) = log::chains::chain_put(&relay, a, conv, f, none)
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );
            assert_eq!(told, [e.0]);
            db!(store, pool => {
                sqlx::query("INSERT INTO voipc_tombstones (account, at) VALUES ($1, 1)")
                    .bind(&b.0[..])
                    .execute(pool)
                    .await
                    .unwrap();
            });

            // The sweep: a floor, text and keys under it, an unfinished chain, the stone
            let mut f = frame(3 << 12, true, false);
            f.buckets = vec![bucket(9, 0, a.0, &[c.0])];
            let (out, _) = log::chains::chain_put(&relay, a, conv, f, may())
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );
            raw(&relay, "UPDATE voipc_log SET server_at = 1")
                .await
                .unwrap();
            let mut f = frame(2 << 12 | 1, false, false);
            f.step = Some(row());
            f.wraps = vec![ChainRow {
                recipient: d.0,
                index: 1,
                wrapped: row(),
            }];
            let (out, _) = log::chains::chain_put(&relay, a, conv, f, may())
                .await
                .unwrap();
            assert!(
                matches!(out, AccountReply::ChainStored { behind: false, .. }),
                "{out:?}"
            );
            let out = log::append(&relay, a, conv, 2 << 12 | 1, &[1; 64], None)
                .await
                .unwrap();
            assert!(matches!(out, AccountReply::LogAppended { .. }), "{out:?}");
            raw(&relay, "UPDATE voipc_log SET server_at = 1")
                .await
                .unwrap();
            raw(&relay, "UPDATE voipc_chains SET created_at = 1")
                .await
                .unwrap();
            raw(&relay, "UPDATE voipc_bucket_lists SET created_at = 1")
                .await
                .unwrap();
            log::sweep::sweep(&relay).await.unwrap();
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_log").await,
                2,
                "the window"
            );
            assert!(count("SELECT floor FROM voipc_log_floors").await > 0);
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_chains WHERE chain = 3").await,
                0
            );
            assert_eq!(
                count("SELECT COUNT(*) FROM voipc_seats WHERE bucket = 9").await,
                0
            );
            assert_eq!(count("SELECT COUNT(*) FROM voipc_tombstones").await, 0);
            let out = log::chains::chain_fetch(&relay, a, conv, 0).await.unwrap();
            assert!(matches!(out, AccountReply::ChainPage { .. }), "{out:?}");

            // Delete what I wrote, and a channel going
            let out = log::purge(&relay, a, Some(conv)).await.unwrap();
            assert!(matches!(out, AccountReply::LogPurged { .. }), "{out:?}");
            assert_eq!(count("SELECT COUNT(*) FROM voipc_chains").await, 0);
            assert_eq!(count("SELECT COUNT(*) FROM voipc_seats").await, 0);
            relay.channel_purge(conv).await.unwrap();
            assert_eq!(count("SELECT COUNT(*) FROM voipc_log_floors").await, 0);
        }
    }

    /// Lets a rejoin through at once: the wait has its own test.
    async fn run_wait_over(relay: &Relay) {
        raw(relay, "UPDATE voipc_left SET left_at = 0")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_modlog_round_trips_on_both_backends() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let wide = "\u{1F600}x\0".repeat(400);
            let key = format!("c:{}", "k".repeat(78));
            let entry = |action| crate::accounts::db::modlog::Entry {
                action,
                actor: Some([1; 16]),
                actor_name: &wide,
                target: Some([2; 16]),
                target_name: &wide,
                channel_key: &key,
                channel_name: &wide,
                reason: &wide,
                detail: &wide,
            };
            relay.modlog_put(&entry("ban")).await.unwrap();
            relay.modlog_put(&entry("hide")).await.unwrap();
            relay
                .modlog_put(&crate::accounts::db::modlog::Entry {
                    action: "kick",
                    actor_name: "server shell",
                    target_name: "kim",
                    ..Default::default()
                })
                .await
                .unwrap();
            let rows = relay.modlog_rows(0, 200).await.unwrap();
            assert_eq!(rows.len(), 3);
            assert!(rows[0].0 > rows[1].0 && rows[1].0 > rows[2].0);
            assert!(rows[0].1 > 1_700_000_000, "seconds: {}", rows[0].1);
            let (_, _, action, actor, target, k, name, reason, detail) = &rows[1];
            assert_eq!(action, "hide");
            assert_eq!(k.as_deref(), Some(key.as_str()));
            for (text, chars) in [
                (actor, 64),
                (target, 64),
                (name.as_ref().unwrap(), 64),
                (reason, 200),
                (detail, 255),
            ] {
                assert_eq!(text.chars().count(), chars, "{text}");
                assert!(!text.contains('\0'));
            }
            // An empty channel is none at all
            assert!(rows[0].5.is_none() && rows[0].6.is_none());
            assert_eq!(relay.modlog_rows(rows[1].0, 200).await.unwrap().len(), 1);
            assert_eq!(
                relay.modlog_notes_since([1; 16], 0).await.unwrap(),
                1,
                "the note, not the ban, and only this actor's"
            );
            assert_eq!(relay.modlog_notes_since([2; 16], 0).await.unwrap(), 0);
            assert_eq!(crate::accounts::db::modlog::sweep(&relay).await.unwrap(), 0);
            // The bind of a cutoff in the past takes what is older, on both
            let old = util::now() - 181 * 86_400;
            db!(store, pool => {
                sqlx::query("UPDATE voipc_modlog SET at = $1 WHERE action = 'kick'")
                    .bind(old)
                    .execute(pool)
                    .await
                    .unwrap();
            });
            assert_eq!(crate::accounts::db::modlog::sweep(&relay).await.unwrap(), 1);

            // What the log calls someone an admin banned, across a restart
            let ban = crate::bans::Ban {
                id: 0,
                label: "tom".into(),
                reason: String::new(),
                by: "boss".into(),
                created_at: 1,
                expires_at: None,
                addr: None,
                alias: Some("Guest-0001".into()),
            };
            relay
                .ban_put(&crate::bans::Key::Addr([7; 32]), &ban)
                .await
                .unwrap();
            let rows = relay.ban_rows(2).await.unwrap();
            assert_eq!(rows[0].1.log_name(), "Guest-0001");
            assert_eq!(rows[0].1.label, "tom");
        }
    }

    /// What a shell ban takes out of the logs, on both: its statements are `ban_put`'s.
    #[tokio::test]
    async fn a_banned_account_leaves_the_logs_on_both_backends() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let (dan, cat) = ([7u8; 16], [8u8; 16]);
            for (id, username) in [(dan, "dan"), (cat, "cat")] {
                store
                    .create_user(
                        &l4f_accounts::model::NewUser {
                            id: AccountId(id),
                            username: username.into(),
                            display_name: username.into(),
                            email_pending: None,
                            password_hash: None,
                            created_at: 1,
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            db!(store, pool => {
                for id in [dan, cat] {
                    sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', $1, 1)")
                        .bind(&id[..])
                        .execute(pool)
                        .await
                        .unwrap();
                }
                for (owner, recipient) in [(dan, cat), (cat, dan), (cat, cat)] {
                    sqlx::query("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', $1, $2, 1)")
                        .bind(&owner[..])
                        .bind(&recipient[..])
                        .execute(pool)
                        .await
                        .unwrap();
                }
            });
            relay.ban_out_of_logs(&dan).await.unwrap();
            let (members, pending): (i64, i64) = db!(store, pool => {
                let members = sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_members")
                    .fetch_one(pool)
                    .await
                    .unwrap();
                let pending = sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_pending")
                    .fetch_one(pool)
                    .await
                    .unwrap();
                (members, pending)
            });
            assert_eq!((members, pending), (1, 1), "the other member's stay");

            // A reason with a NUL in it, which Postgres would refuse in the bind
            let ban = crate::bans::Ban {
                id: 0,
                label: "dan".into(),
                reason: crate::session::ban_reason("a\0b".into()),
                by: "boss".into(),
                created_at: 1,
                expires_at: None,
                addr: None,
                alias: None,
            };
            relay
                .ban_put(&crate::bans::Key::Account(dan), &ban)
                .await
                .unwrap();
            assert_eq!(relay.ban_rows(2).await.unwrap()[0].1.reason, "ab");
        }
    }

    #[tokio::test]
    async fn a_removal_round_trips_on_both_backends() {
        let dbs = databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let id = AccountId([7; 16]);
            store
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id,
                        username: "kim".into(),
                        display_name: "kim".into(),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
            for (conv, server_at) in [
                ("c:aa", 2000_i64),
                ("c:bb", 3000),
                ("c:aa", 1),
                ("c:aa", 5000),
                ("d:aa", 2000),
            ] {
                db!(store, pool => {
                    sqlx::query(
                        "INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct) VALUES ($1, $2, 1, $3, $3, $4)",
                    )
                    .bind(conv)
                    .bind(&id.0[..])
                    .bind(server_at)
                    .bind(&[0u8][..])
                    .execute(pool)
                    .await
                    .unwrap();
                });
            }
            let wide = "\u{1F600}x\0".repeat(400);
            let row = crate::accounts::db::modlog::Entry {
                action: "remove_posts",
                actor: Some([1; 16]),
                actor_name: &wide,
                target: Some(id.0),
                target_name: &wide,
                reason: &wide,
                ..Default::default()
            };
            let window = "last hour";
            // What came from Discord: a wish, and the row counts what it covers
            db!(store, pool => {
                for (channel, dc_id, author) in [(5i64, 10i64, 77i64), (6, 11, 77), (5, 90, 77), (5, 12, 78)] {
                    sqlx::query(
                        "INSERT INTO voipc_archive (channel, dc_id, author_dc_id, author_name, body, import_id)
                             VALUES ($1, $2, $3, 'x', 'y', 1)",
                    )
                    .bind(channel)
                    .bind(dc_id)
                    .bind(author)
                    .execute(pool)
                    .await
                    .unwrap();
                }
            });
            let imported = crate::accounts::db::modlog::Imported {
                ids: &[77],
                low: 10,
                high: 50,
                say_how_many: true,
            };
            assert_eq!(
                relay
                    .posts_remove(Some(id.0), imported, 1000, 4000, window, &row)
                    .await
                    .unwrap(),
                2,
                "in the window, in channels"
            );
            let left: i64 = db!(store, pool => {
                sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_log")
                    .fetch_one(pool)
                    .await
                    .unwrap()
            });
            assert_eq!(left, 3);
            // A guest's deletes nothing, and has no account to name
            let guest = crate::accounts::db::modlog::Entry {
                action: "remove_posts",
                actor_name: "boss",
                target_name: "gus#0001",
                ..Default::default()
            };
            let imported = crate::accounts::db::modlog::Imported {
                ids: &[],
                low: 0,
                high: 0,
                say_how_many: true,
            };
            assert_eq!(
                relay
                    .posts_remove(None, imported, 0, 4000, window, &guest)
                    .await
                    .unwrap(),
                0
            );
            let marks = relay.modlog_marks().await.unwrap();
            assert_eq!(marks.len(), 2);
            assert_eq!(
                (
                    marks[0].account,
                    marks[0].name.as_str(),
                    marks[0].since_ms,
                    marks[0].before_ms,
                    marks[0].by.as_str()
                ),
                (None, "gus#0001", 0, 4000, "boss")
            );
            assert_eq!(
                (marks[1].account, marks[1].since_ms, marks[1].before_ms),
                (Some(id.0), 1000, 4000)
            );
            assert_eq!(marks[1].name.chars().count(), 64);
            assert_eq!(marks[1].by.chars().count(), 64);
            let rows = relay.modlog_rows(0, 200).await.unwrap();
            assert_eq!(rows[1].8, "2 kept messages, last hour, 2 imported");
            crate::accounts::db::archive::load(&relay).await.unwrap();
            let wishes = relay.wishes();
            use crate::accounts::db::archive::{verdict, Verdict};
            assert_eq!(verdict(&wishes, Some(77), 6, 11), Verdict::Erased);
            assert_eq!(verdict(&wishes, Some(77), 5, 90), Verdict::Shown);
            assert_eq!(verdict(&wishes, Some(78), 5, 12), Verdict::Shown);
            // Others' rows are no removals
            relay
                .modlog_put(&crate::accounts::db::modlog::Entry {
                    action: "ban",
                    target_name: "kim",
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(relay.modlog_marks().await.unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn a_privilege_removed_after_the_upgrade_is_not_given_back() {
        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            before_1_10(store, &OLD).await;
            boot(store).await;
            assert_eq!(group(store).await.scopes, NEW, "control: it did widen");
            set(store, &OLD).await;
            boot(store).await;
            assert_eq!(group(store).await.scopes, OLD);
            let fewer = &NEW[..NEW.len() - 1];
            set(store, fewer).await;
            boot(store).await;
            assert_eq!(group(store).await.scopes, fewer);
        }
    }

    /// The move's tables on each database: the longest text, ids past what a JS number
    /// holds, the statements the steps after this rest on (Postgres has no two-argument
    /// `max`, and no CI job runs it), and what goes with an account or a group.
    #[tokio::test]
    async fn the_move_tables_round_trip_on_both_backends() {
        macro_rules! run {
            ($store:expr, $sql:expr $(, $bind:expr)* $(,)?) => {
                db!($store, pool => {
                    sqlx::query($sql)$(.bind($bind))*.execute(pool).await.map(|r| r.rows_affected())
                })
            };
        }
        macro_rules! row {
            ($store:expr, $ty:ty, $sql:expr $(, $bind:expr)* $(,)?) => {
                db!($store, pool => {
                    sqlx::query_as::<_, $ty>($sql)$(.bind($bind))*.fetch_one(pool).await.unwrap()
                })
            };
        }
        const SNOWFLAKE: i64 = 1_454_987_148_113_234_751;
        const CURSOR: &str = "INSERT INTO voipc_import_cursors (uid, import_id, high) \
                VALUES ($1, $2, $3) ON CONFLICT (uid, import_id) DO UPDATE \
                SET high = excluded.high WHERE excluded.high > voipc_import_cursors.high";
        const CURSORS: &str = "SELECT CAST(MAX(c.high) AS BIGINT) FROM voipc_import_cursors c \
                JOIN voipc_imports i ON i.id = c.import_id WHERE c.uid = $1 AND i.undone_at IS NULL";
        const WISH: &str = "INSERT INTO voipc_archive_wishes \
                (author_dc_id, channel, low, high, erase, at) VALUES ($1, $2, $3, $4, $5, $6) \
                ON CONFLICT (author_dc_id, channel, low, high) DO UPDATE \
                SET erase = voipc_archive_wishes.erase OR excluded.erase";
        const MESSAGE: &str = "INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, \
                author_name, body, reply_to, reactions, attachments, pinned, import_id) \
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
                ON CONFLICT (channel, thread, dc_id) DO UPDATE SET \
                author_dc_id = excluded.author_dc_id, author_name = excluded.author_name, \
                body = excluded.body, reply_to = excluded.reply_to, reactions = excluded.reactions, \
                attachments = excluded.attachments, pinned = excluded.pinned";
        const THREAD: &str = "INSERT INTO voipc_archive (channel, thread, dc_id, author_name, \
                body, thread_name, replies, import_id) VALUES ($1, 0, $2, '', '', $3, $4, $5) \
                ON CONFLICT (channel, thread, dc_id) DO UPDATE \
                SET thread_name = excluded.thread_name, replies = excluded.replies";
        type Page = (
            i64,
            Option<i64>,
            String,
            String,
            Option<String>,
            Option<String>,
            i32,
            bool,
            i64,
        );
        const PAGE: &str = "SELECT dc_id, author_dc_id, author_name, body, reactions, \
                thread_name, replies, pinned, import_id FROM voipc_archive \
                WHERE channel = $1 AND thread = $2 AND dc_id < $3 ORDER BY dc_id DESC LIMIT $4";

        let dbs = databases().await;
        for store in &dbs.stores {
            boot(store).await;
            let wide = "\u{1F600}";

            // A run: ids go up, and marking one undone happens once
            let (first, second) = {
                let mut ids = Vec::new();
                for _ in 0..2 {
                    ids.push(row!(
                        store,
                        (i64,),
                        "INSERT INTO voipc_imports (guild_id, by_name, started_at, options) \
                             VALUES ($1, $2, $3, $4) RETURNING CAST(id AS BIGINT)",
                        SNOWFLAKE,
                        wide.repeat(64),
                        100i64,
                        "{\"messages\":true}",
                    ));
                }
                (ids[0].0, ids[1].0)
            };
            assert!(second > first);
            run!(
                store,
                "UPDATE voipc_imports SET archive_rows = archive_rows + $1 WHERE id = $2",
                5i64,
                first
            )
            .unwrap();
            let (guild, by, options, report, backup, rows, undone, done) = row!(
                store,
                (
                    i64,
                    String,
                    String,
                    Option<String>,
                    Option<String>,
                    i64,
                    Option<i64>,
                    Option<i64>
                ),
                "SELECT guild_id, by_name, options, report, backup, archive_rows, undone_at, \
                     archive_done_at FROM voipc_imports WHERE id = $1",
                first
            );
            assert_eq!(
                (guild, by, options.as_str(), rows),
                (SNOWFLAKE, wide.repeat(64), "{\"messages\":true}", 5)
            );
            assert_eq!((report, backup, undone, done), (None, None, None, None));

            // What a run made: a row stays as the run that made it left it
            for (run, local) in [(first, "c:dc-1"), (second, "changed")] {
                run!(
                    store,
                    "INSERT INTO voipc_import_items (kind, dc_id, import_id, local) \
                         VALUES ($1, $2, $3, $4) ON CONFLICT (kind, dc_id) DO NOTHING",
                    2i16,
                    SNOWFLAKE,
                    run,
                    local
                )
                .unwrap();
            }
            let (import_id, local) = row!(
                store,
                (i64, String),
                "SELECT import_id, local FROM voipc_import_items WHERE kind = $1 AND dc_id = $2",
                2i16,
                SNOWFLAKE
            );
            assert_eq!((import_id, local.as_str()), (first, "c:dc-1"));

            // A cursor only rises, and undoing a delta falls back to the run before
            for high in [50i64, 40, 60] {
                run!(store, CURSOR, SNOWFLAKE, first, high).unwrap();
            }
            run!(store, CURSOR, SNOWFLAKE, second, SNOWFLAKE).unwrap();
            let reached = row!(store, (i64,), CURSORS, SNOWFLAKE).0;
            assert_eq!(reached, SNOWFLAKE);
            let undo =
                "UPDATE voipc_imports SET undone_at = $1 WHERE id = $2 AND undone_at IS NULL";
            let once = run!(store, undo, 200i64, second).unwrap();
            let twice = run!(store, undo, 300i64, second).unwrap();
            assert_eq!((once, twice), (1, 0));
            let reached = row!(store, (i64,), CURSORS, SNOWFLAKE).0;
            assert_eq!(reached, 60, "40 did not lower it");

            // An account the move knows, and its group and twin
            let id = AccountId([7; 16]);
            store
                .create_user(
                    &l4f_accounts::model::NewUser {
                        id,
                        username: "kim".into(),
                        display_name: "kim".into(),
                        email_pending: None,
                        password_hash: None,
                        created_at: 1,
                    },
                    None,
                )
                .await
                .unwrap();
            let placeholder = "INSERT INTO voipc_placeholders \
                    (account, dc_id, import_id, banned, joined_at, imported_at) \
                    VALUES ($1, $2, $3, $4, $5, $6)";
            let unknown_run = run!(
                store,
                placeholder,
                &id.0[..],
                SNOWFLAKE,
                i64::MAX,
                false,
                None::<i64>,
                100i64
            );
            assert!(unknown_run.is_err(), "a row names a run that exists");
            run!(
                store,
                placeholder,
                &id.0[..],
                SNOWFLAKE,
                first,
                false,
                Some(50i64),
                100i64
            )
            .unwrap();
            let (dc_id, banned, joined, imported, claimed) = row!(
                store,
                (i64, bool, Option<i64>, i64, Option<i64>),
                "SELECT p.dc_id, p.banned, p.joined_at, p.imported_at, p.claimed_at \
                     FROM voipc_placeholders p \
                     WHERE NOT p.banned AND p.claimed_at IS NULL AND p.imported_at <= $1 \
                     ORDER BY p.imported_at LIMIT 200",
                100i64
            );
            assert_eq!(
                (dc_id, banned, joined, imported, claimed),
                (SNOWFLAKE, false, Some(50), 100, None)
            );
            let role = store.create_role("crew", "", None).await.unwrap().unwrap();
            let twin = store
                .create_role("crew-power", "", None)
                .await
                .unwrap()
                .unwrap();
            let group = "INSERT INTO voipc_import_groups (role, dc_role_id, power, import_id) \
                    VALUES ($1, $2, $3, $4)";
            run!(store, group, &role.0[..], SNOWFLAKE, false, first).unwrap();
            run!(store, group, &twin.0[..], SNOWFLAKE, true, first).unwrap();
            let another = store.create_role("crew2", "", None).await.unwrap().unwrap();
            let same_role = run!(store, group, &another.0[..], SNOWFLAKE, false, first);
            assert!(same_role.is_err(), "one zero-scope group for a role");
            let waiting = "INSERT INTO voipc_power_waiting (account, role) VALUES ($1, $2)";
            run!(store, waiting, &id.0[..], &twin.0[..]).unwrap();

            // Who is left out: `erase` is always said, since it destroys posts
            let excluded = "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) \
                    VALUES ($1, $2, $3, $4) ON CONFLICT (dc_id) DO UPDATE \
                    SET own = excluded.own, erase = excluded.erase";
            let unsaid = run!(
                store,
                "INSERT INTO voipc_import_excluded (dc_id, own, at) VALUES ($1, $2, $3)",
                1i64,
                false,
                1i64
            );
            assert!(unsaid.is_err(), "no default for `erase`");
            run!(store, excluded, SNOWFLAKE, false, false, 1i64).unwrap();
            run!(store, excluded, SNOWFLAKE, true, true, 2i64).unwrap();
            let (own, erase) = row!(
                store,
                (bool, bool),
                "SELECT own, erase FROM voipc_import_excluded WHERE dc_id = $1",
                SNOWFLAKE
            );
            assert_eq!((own, erase), (true, true));

            // A row of the archive: an upsert leaves its first run, a thread's name and
            // count, and a thread's upsert leaves its text
            let channel = SNOWFLAKE - 1;
            let body = format!("first line\nsecond\t{}", "x".repeat(16_000));
            let reactions = Some("[{\"emoji\":\"x\",\"count\":1}]");
            run!(
                store,
                MESSAGE,
                channel,
                0i64,
                SNOWFLAKE,
                Some(SNOWFLAKE),
                wide.repeat(64),
                "soon replaced",
                None::<i64>,
                None::<&str>,
                None::<&str>,
                false,
                first
            )
            .unwrap();
            run!(
                store,
                THREAD,
                channel,
                SNOWFLAKE,
                wide.repeat(100),
                12i32,
                second
            )
            .unwrap();
            run!(
                store,
                MESSAGE,
                channel,
                0i64,
                SNOWFLAKE,
                Some(SNOWFLAKE),
                wide.repeat(64),
                body.clone(),
                Some(SNOWFLAKE - 5),
                reactions,
                None::<&str>,
                true,
                second
            )
            .unwrap();
            // An anonymised row in a thread, and a thread with no such message
            run!(
                store,
                MESSAGE,
                channel,
                SNOWFLAKE,
                SNOWFLAKE - 3,
                None::<i64>,
                "Former member",
                "older",
                None::<i64>,
                None::<&str>,
                None::<&str>,
                false,
                second
            )
            .unwrap();
            run!(store, THREAD, channel, SNOWFLAKE - 9, "lone", 0i32, first).unwrap();
            let page = db!(store, pool => {
                sqlx::query_as::<_, Page>(PAGE)
                    .bind(channel)
                    .bind(0i64)
                    .bind(i64::MAX)
                    .bind(200i64)
                    .fetch_all(pool)
                    .await
                    .unwrap()
            });
            assert_eq!(page.len(), 2, "newest first: {page:?}");
            assert_eq!(page[1].0, SNOWFLAKE - 9);
            assert_eq!((page[1].2.as_str(), page[1].3.as_str()), ("", ""));
            let top = &page[0];
            assert_eq!((top.0, top.1), (SNOWFLAKE, Some(SNOWFLAKE)));
            assert_eq!(top.2, wide.repeat(64));
            assert_eq!(top.3, body, "its newlines kept");
            assert_eq!(top.5.as_deref(), Some(wide.repeat(100).as_str()));
            assert_eq!(top.4.as_deref(), reactions);
            assert_eq!((top.6, top.7), (12, true));
            assert_eq!(
                top.8, first,
                "a row belongs to the run that first brought it"
            );

            // The queries reading depends on, each on both
            let pin = row!(
                store,
                (i64,),
                "SELECT dc_id FROM voipc_archive WHERE channel = $1 AND pinned = TRUE \
                     AND dc_id < $2 ORDER BY dc_id DESC LIMIT $3",
                channel,
                i64::MAX,
                200i64
            );
            assert_eq!(pin.0, SNOWFLAKE);
            let thread_row = row!(
                store,
                (i64, Option<i64>),
                "SELECT dc_id, author_dc_id FROM voipc_archive WHERE channel = $1 AND thread > 0 \
                     AND (thread, dc_id) < ($2, $3) ORDER BY thread DESC, dc_id DESC LIMIT 2000",
                channel,
                i64::MAX,
                i64::MAX
            );
            assert_eq!(thread_row, (SNOWFLAKE - 3, None));

            // A wish outlives its rows: a hide never softens a delete, and the widest fits
            let wish = |erase: bool| (SNOWFLAKE, 0i64, 0i64, i64::MAX, erase, 1i64);
            for (a, c, l, h, e, at) in [wish(false), wish(true), wish(false)] {
                run!(store, WISH, a, c, l, h, e, at).unwrap();
            }
            let (high, erase) = row!(
                store,
                (i64, bool),
                "SELECT high, erase FROM voipc_archive_wishes WHERE author_dc_id = $1",
                SNOWFLAKE
            );
            assert_eq!((high, erase), (i64::MAX, true));

            // The worker's one statement: at most a batch, and only what it names
            let taken = run!(
                store,
                "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
                     (SELECT channel, thread, dc_id FROM voipc_archive \
                      WHERE author_dc_id = $1 LIMIT 5000)",
                SNOWFLAKE
            )
            .unwrap();
            assert_eq!(taken, 1);
            let left = row!(
                store,
                (i64,),
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive"
            );
            assert_eq!(left.0, 2, "the anonymised row and the lone root stay");

            // A channel keeps its place and starts as not private; its reader still works
            run!(
                store,
                "INSERT INTO voipc_channels (conv, position) VALUES ($1, $2)",
                "c:dc-1454987148113234751",
                0i32
            )
            .unwrap();
            let private = "SELECT archive_private FROM voipc_channels WHERE conv = $1";
            let conv = "c:dc-1454987148113234751";
            assert!(!row!(store, (bool,), private, conv).0);
            run!(
                store,
                "UPDATE voipc_channels SET archive_private = $1 WHERE conv = $2",
                true,
                conv
            )
            .unwrap();
            assert!(row!(store, (bool,), private, conv).0);

            // What goes with a group, and with an account. Nothing here is theirs to take
            // but the marker: runs, cursors, what was left out and the archive stay
            let count = |table: &'static str| {
                let store = store.clone();
                async move {
                    let sql = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
                    let (n,): (i64,) = db!(&store, pool => {
                        sqlx::query_as(sqlx::AssertSqlSafe(sql)).fetch_one(pool).await.unwrap()
                    });
                    n
                }
            };
            assert!(store.delete_role(role).await.unwrap());
            assert_eq!(count("voipc_import_groups").await, 1, "the twin stays");
            assert_eq!(count("voipc_power_waiting").await, 1);
            assert!(store.delete_role(twin).await.unwrap());
            assert_eq!(count("voipc_import_groups").await, 0);
            assert_eq!(count("voipc_power_waiting").await, 0, "with the twin");
            run!(store, waiting, &id.0[..], &another.0[..]).unwrap();
            let mut tx = store.begin().await.unwrap();
            assert!(Store::delete_user(tx.conn(), id).await.unwrap());
            tx.commit().await.unwrap();
            assert_eq!(count("voipc_placeholders").await, 0);
            assert_eq!(count("voipc_power_waiting").await, 0, "with the account");
            assert_eq!(count("voipc_imports").await, 2);
            assert_eq!(count("voipc_import_items").await, 1);
            assert_eq!(count("voipc_import_cursors").await, 2);
            assert_eq!(count("voipc_import_excluded").await, 1);
            assert_eq!(count("voipc_archive_wishes").await, 1);
            assert_eq!(count("voipc_archive").await, 2);
        }
    }
}

/// An account's history (`db/audit`), on every database a relay can run on.
mod history {
    use super::*;
    use l4f_accounts::model::{AccountId, NewUser};

    #[tokio::test]
    async fn sign_ins_do_not_push_the_rest_out_of_it() {
        let dbs = moderator_group::databases().await;
        for store in &dbs.stores {
            let cfg = AccountsConfig {
                mode: AccountsMode::Optional,
                ..Default::default()
            };
            let relay = Relay::open_with(&cfg, store.clone(), &[9u8; 32])
                .await
                .unwrap();
            let [bob, ann] = [AccountId([1; 16]), AccountId([2; 16])];
            for (id, name) in [(bob, "bob"), (ann, "ann")] {
                let new = NewUser {
                    id,
                    username: name.into(),
                    display_name: name.into(),
                    email_pending: None,
                    password_hash: None,
                    created_at: 1,
                };
                store.create_user(&new, None).await.unwrap();
            }
            let by = |event: &'static str, actor| store.audit(Some(bob), actor, event, "x", "");
            by("register", Some(bob)).await.unwrap();
            by("role_grant", Some(ann)).await.unwrap();
            for _ in 0..101 {
                by("login_ok", None).await.unwrap();
            }
            store
                .audit(Some(ann), None, "register", "", "")
                .await
                .unwrap();
            let rows = relay.history(bob).await.unwrap();
            let seen: Vec<_> = rows.iter().map(|r| (r.event.as_str(), r.actor)).collect();
            assert_eq!(seen, [("role_grant", Some(ann)), ("register", Some(bob))]);
        }
    }
}
