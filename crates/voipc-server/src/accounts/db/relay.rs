//! The account relay: l4f-accounts' store and host for this server, the account's vault,
//! pins and group-key pages, and the slots that hold sign-ins still in progress.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use dashmap::DashMap;
use l4f_accounts::keys::Keys;
use l4f_accounts::model::{AccountId, User};
use l4f_accounts::service::{Accounts, Config, Ctx, Host};
use l4f_accounts::store::{PutBlob, PutLimited, Store, StoreConn};
use l4f_accounts::{scope, util};
use tokio::sync::Semaphore;
use tracing::warn;
use voipc_protocol::messages::AccountReply;
use voipc_protocol::types::{AccountInfo, Registration, RelayAccounts, VaultBlob, PIN_PAGES};

use super::bootstrap::{
    check_key, ensure_moderator, l4f_config, master_key, migrate_relay, owner_only_sqlite, redact,
    relay_id,
};
use super::config::{AccountsConfig, AccountsMode, RegistrationMode};
use super::scopes::{counted, Standing, APP_SCOPES};
use super::{at_connect, log, placeholder, refused};
use crate::gk::group::cause as gk_cause;

/// A step the client answers by itself.
pub(crate) const STEP_WAIT: Duration = Duration::from_secs(30);

use crate::gk::tables;

/// The vault's blobs, in l4f's storage under this namespace.
pub(in super::super) const VAULT_NS: &str = "voipc";

pub(in super::super) const VAULT_MAX_ITEMS: i64 = 64;

/// Under the 64 KiB control frame a write travels in, with room for its name.
pub(in super::super) const VAULT_MAX_BYTES: usize = 48 * 1024;

/// The whole vault: it goes to a signing-in device in one `AuthStep::Vault`
/// frame, so it must fit in one with every item's framing (about 80 bytes
/// each at most) on top.
pub(in super::super) const VAULT_TOTAL_BYTES: usize = 56 * 1024;

/// Pins past what that frame holds (`pins.N`), each page a vault item at most, asked for
/// one at a time after sign-in.
pub(crate) const PINS_NS: &str = "voipc.pins";

pub(in super::super) const PINS_TOTAL_BYTES: usize = PIN_PAGES as usize * VAULT_MAX_BYTES;

/// The group key's floor pages (`gkf.0`–`gkf.15`, counters `gkc.0`–`gkc.31`, plan 2g), asked
/// for one at a time like the pins'; their index `item.gk_floors` stays in the vault.
pub(crate) const GK_NS: &str = "voipc.gkfloors";

pub(in super::super) const GK_FLOOR_PAGES: u16 = 16;

pub(in super::super) const GK_COUNTER_PAGES: u16 = 32;

pub(in super::super) const GK_PAGES: u16 = GK_FLOOR_PAGES + GK_COUNTER_PAGES;

pub(in super::super) const GK_TOTAL_BYTES: usize = GK_PAGES as usize * VAULT_MAX_BYTES;

/// Sign-in work at once: a password hash, a device signature, the database.
/// Held only while the relay works, never while it waits for the client or a
/// person typing a code: held across those, a few addresses re-dialling every
/// minute kept every permit and nobody could sign in (1.0 audit H1-02). The
/// connections themselves are bounded by the pre-authentication pool.
pub(in super::super) const PENDING_SIGN_INS: usize = 32;

/// Of those, at most this many from one address (IPv6: one /64), so one
/// address cannot hold them all.
pub(in super::super) const PENDING_PER_ADDRESS: usize = 4;

/// How long a sign-in waits its turn when all of `PENDING_SIGN_INS` are working.
#[cfg(not(test))]
pub(in super::super) const SLOT_WAIT: Duration = Duration::from_secs(10);

#[cfg(test)]
pub(in super::super) const SLOT_WAIT: Duration = Duration::from_millis(300);

/// What l4f calls back into.
pub struct RelayHost {
    pub(in super::super) cfg: Arc<Config>,
    pub(in super::super) store: Store,
}

impl Host for RelayHost {
    fn config(&self) -> Arc<Config> {
        self.cfg.clone()
    }

    async fn export(&self, user: AccountId) -> Vec<(String, serde_json::Value)> {
        let identity = identity_of(&self.store, user).await.ok().flatten();
        let mut entries = vec![(
            "identity_key".into(),
            serde_json::json!(identity.map(hex::encode)),
        )];
        // What the move holds on them. The archive's rows have a way of their own, `ArchiveMine`
        match placeholder::discord_member(&self.store, user).await {
            Ok(Some(member)) => entries.push(("discord_member".into(), member)),
            Ok(None) => {}
            // Not left out without a word: that would read as nothing being held
            Err(e) => {
                tracing::warn!("reading what the move holds for an export: {e:#}");
                entries.push((
                    "discord_member".into(),
                    serde_json::json!("could not be read"),
                ));
            }
        }
        // Discord ids unlinked from it, kept so that deleting it takes their posts (W1-34)
        let unlinked: sqlx::Result<Vec<i64>> = db!(&self.store, pool => {
            sqlx::query_scalar(
                "SELECT CAST(dc_id AS BIGINT) FROM voipc_dc_unlinked WHERE account = $1 ORDER BY dc_id",
            )
            .bind(&user.0[..])
            .fetch_all(pool)
            .await
        });
        match unlinked {
            Ok(ids) if ids.is_empty() => {}
            Ok(ids) => entries.push((
                "discord_unlinked".into(),
                serde_json::json!(ids.iter().map(i64::to_string).collect::<Vec<_>>()),
            )),
            Err(e) => {
                tracing::warn!("reading unlinked Discord ids for an export: {e:#}");
                entries.push((
                    "discord_unlinked".into(),
                    serde_json::json!("could not be read"),
                ));
            }
        }
        entries
    }

    /// The relay's rows go with the account through their foreign keys. What outlives it
    /// is that no import makes them again, nor brings back what they wrote: someone who
    /// deleted their account stays gone, whether they are in the move's table, or linked
    /// Discord only later, or unlinked it first and are only in the other.
    async fn delete_user(
        &self,
        tx: StoreConn<'_>,
        user: AccountId,
        _delete_owned: bool,
    ) -> sqlx::Result<()> {
        macro_rules! keep_them_out {
            ($c:expr) => {{
                let c = $c;
                let mut ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT CAST(dc_id AS BIGINT) FROM voipc_placeholders WHERE account = $1",
                )
                .bind(&user.0[..])
                .fetch_all(&mut *c)
                .await?;
                let linked: Vec<Vec<u8>> = sqlx::query_scalar(
                    "SELECT ext_id FROM acct_credentials WHERE user_id = $1 AND kind = $2",
                )
                .bind(&user.0[..])
                .bind(l4f_accounts::oauth::Kind::Discord.credential_kind())
                .fetch_all(&mut *c)
                .await?;
                ids.extend(linked.iter().filter_map(|s| {
                    std::str::from_utf8(s).ok()?.parse::<i64>().ok()
                }));
                // And the ones it unlinked before (W1-34)
                let unlinked: Vec<i64> = sqlx::query_scalar(
                    "SELECT CAST(dc_id AS BIGINT) FROM voipc_dc_unlinked WHERE account = $1",
                )
                .bind(&user.0[..])
                .fetch_all(&mut *c)
                .await?;
                ids.extend(unlinked);
                for id in ids {
                    sqlx::query(
                        "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ($1, $2, $3, $4)
                         ON CONFLICT (dc_id) DO UPDATE SET own = excluded.own, erase = excluded.erase",
                    )
                    .bind(id)
                    .bind(true)
                    .bind(true)
                    .bind(util::now())
                    .execute(&mut *c)
                    .await?;
                }
            }};
        }
        // Rows naming them that only the sweep can reach (`log::sweep::sweep_tombstones`)
        macro_rules! stone {
            ($c:expr) => {
                sqlx::query("INSERT INTO voipc_tombstones (account, at) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                    .bind(&user.0[..])
                    .bind(util::now())
                    .execute(&mut *$c)
                    .await?
            };
        }
        match tx {
            StoreConn::Pg(c) => {
                keep_them_out!(&mut *c);
                stone!(c);
            }
            StoreConn::Lite(c) => {
                keep_them_out!(&mut *c);
                stone!(c);
            }
        }
        Ok(())
    }
}

pub struct Relay {
    pub accounts: Accounts<RelayHost>,
    pub relay_id: [u8; 16],
    pub required: bool,
    pub registration: RegistrationMode,
    pub cloud: bool,
    /// Bytes per account: its vault, and its stored messages again.
    pub quota: i64,
    /// The longest a stored message is kept.
    pub retention_ms: i64,
    /// How many messages a channel keeps at most.
    pub kept_window: i64,
    /// How many accounts a channel keeps messages for; 0 for no limit.
    pub kept_seats: i64,
    /// What each account that posted lately has left under `quota`, and when it was counted.
    pub kept_room: DashMap<[u8; 16], (i64, i64)>,
    /// Each account's log key changes lately: how many, and the last (`log::publish`). In
    /// memory: a restart forgets them, which costs one more change at the short wait.
    pub(crate) logkey_changes: DashMap<[u8; 16], (u32, i64)>,
    /// How long the moderation log keeps a row.
    pub modlog_days: u32,
    /// How long an account the move made waits for someone to open it. 0: for good.
    pub unclaimed_days: u32,
    /// The groups the move made that hold no privileges (`placeholder::load`). In memory,
    /// so the new-member wait costs no query.
    pub imported_groups: DashMap<String, ()>,
    /// How long what came from Discord is kept, by when it was written. 0: until removed.
    pub archive_days: u32,
    /// What people said about the archive's rows (`crate::accounts::db::archive::load`).
    pub(in super::super) archive_wishes:
        std::sync::RwLock<Arc<crate::accounts::db::archive::Wishes>>,
    /// Which Discord channels hold rows, and when that was read (`archive::reading::channels`).
    pub(in super::super) archive_held:
        tokio::sync::Mutex<Option<(std::time::Instant, Arc<std::collections::HashSet<i64>>)>>,
    /// Something in the archive is to go: `archive::worker::tidy` looks now.
    pub(crate) archive_kick: tokio::sync::Notify,
    /// Searches of the archive at once, whatever the number of members.
    pub(crate) archive_searches: Semaphore,
    pub(in super::super) pending: Arc<Semaphore>,
    pub(in super::super) pending_by_address: Arc<DashMap<String, usize>>,
    pub(in super::super) pow_key: Vec<u8>,
    /// One sign-up with a link at a time, from the gate's peek to its commit.
    pub(in super::super) link_lock: tokio::sync::Mutex<()>,
    /// What address bans are hashed with (`crate::bans`).
    pub(in super::super) ban_key: Vec<u8>,
    /// What an account the move made gets its id from, and what `Reset` shows for it.
    pub(in super::super) placeholder_key: Vec<u8>,
    /// Recovery-key resets per address (`ConnLimits` key): each fetches a
    /// vault's recovery slot, so they are few (5, then one per 3 minutes).
    pub(in super::super) resets: DashMap<IpAddr, voipc_relay_rate::RateLimiter>,
    /// Sign-ins out at a provider's page.
    pub(in super::super) providers: crate::accounts::db::provider::Flows,
    /// Pairings in progress, and how often each account may ask for one.
    pub(in super::super) pairs: DashMap<u64, crate::accounts::db::provider::pairing::PairLink>,
    pub(in super::super) pair_asks: DashMap<AccountId, voipc_relay_rate::RateLimiter>,
    /// One claim of a provider's account at a time (`provider::back::claim`).
    pub(in super::super) claiming: tokio::sync::Mutex<()>,
    /// What every connect is told before its join, kept a while (W2-16).
    pub(crate) at_connect: at_connect::AtConnect,
    /// The relay's group keys (`bind_gk`): told who left a log, was reset or deleted (C4).
    /// Never set in a shell command's process, which runs no groups.
    pub(in super::super) gk: std::sync::OnceLock<Arc<crate::gk::Groups>>,
    /// The device each device-key sign-in came from, by its session's token, until its
    /// connection is up (`gk_device_at_connect`): what a keyholder entry is removed by.
    pub(in super::super) devkey_signins: DashMap<String, (Vec<u8>, i64)>,
}

/// A key slot as `voipc_crypto::account::Vault` writes it: version byte,
/// salt (32), DEK id (8), nonce (12), the wrapped DEK and its tag (48).
pub(in super::super) const SLOT_LEN: usize = 1 + 32 + 8 + 12 + 48;

/// `slot.reset`: the reset key's public half (Ed25519).
pub(in super::super) const SLOT_RESET: &str = voipc_crypto::account::SLOT_RESET;

/// `voipc_meta`'s key prefix for an identity reset the relay's groups have not heard of yet,
/// before the account in unpadded base64url (26 characters of the 32 a key may hold).
pub(in super::super) const GK_RESET: &str = "gkr:";

pub(in super::super) const RESET_KEY_LEN: usize = 32;

/// What a recovery key that does not open the account hears, on a real one and a decoy.
pub(in super::super) const NOT_THIS_KEY: &str = "That recovery key is not this account's.";

/// One sign-in in progress: a share of the relay's slots and of its
/// address's, both given back when it ends.
pub struct PendingSlot {
    pub(in super::super) _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pub(in super::super) by_address: Arc<DashMap<String, usize>>,
    pub(in super::super) key: String,
}

impl Drop for PendingSlot {
    fn drop(&mut self) {
        if let Some(mut n) = self.by_address.get_mut(&self.key) {
            *n = n.saturating_sub(1);
        }
        self.by_address.remove_if(&self.key, |_, n| *n == 0);
    }
}

impl Relay {
    /// Connects, migrates, and reads or makes the relay id and the master key.
    pub async fn open(cfg: &AccountsConfig) -> Result<Relay> {
        let pool = l4f_accounts::store::PoolConfig {
            max_connections: cfg.db_connections.max(1),
            ..Default::default()
        };
        let store = Store::connect_with(&cfg.database, pool)
            .await
            .with_context(|| format!("accounts database {}", redact(&cfg.database)))?;
        owner_only_sqlite(&cfg.database);
        // Migrated first: whether this database was made with a key decides
        // whether a key file that is not there may be made anew.
        l4f_accounts::migrate::run(&store)
            .await
            .context("account migrations")?;
        migrate_relay(&store).await.context("relay migrations")?;
        let made_with_key = db!(&store, pool => {
            sqlx::query_scalar::<_, Vec<u8>>("SELECT v FROM voipc_meta WHERE k = 'key_check'").fetch_optional(pool).await?
        })
        .is_some();
        let master = master_key(&cfg.key_file, made_with_key)?;
        let mut relay = Self::open_with(cfg, store, &master).await?;
        if !cfg.public_url.is_empty() {
            match crate::accounts::db::provider::from_env()? {
                Some(oauth) => relay = relay.with_providers(oauth),
                None => warn!(
                    "[accounts] public_url is set, but no VOIPC_OAUTH_<PROVIDER>_ID and _SECRET are"
                ),
            }
        }
        Ok(relay)
    }

    pub async fn open_with(cfg: &AccountsConfig, store: Store, master: &[u8]) -> Result<Relay> {
        l4f_accounts::migrate::run(&store)
            .await
            .context("account migrations")?;
        migrate_relay(&store).await.context("relay migrations")?;
        let relay_id = relay_id(&store).await?;
        let keys = Keys::new(master, None).map_err(|e| anyhow!("accounts master key: {e:?}"))?;
        check_key(&store, &keys).await?;
        let pow_key = keys.subkey("voipc-pow").to_vec();
        let ban_key = keys.subkey("voipc-ban").to_vec();
        let placeholder_key = keys.subkey("voipc-placeholder").to_vec();
        let ip_salt = keys.subkey("voipc-ip").to_vec();
        let host = RelayHost {
            cfg: Arc::new(l4f_config(cfg, relay_id)),
            store: store.clone(),
        };
        // l4f seeds `user` with what `default_user_scopes` names, on a database with no such
        // row. Here that list says what needs no codes, so the row is made first, empty.
        // It never regrows (l4f: builtin_roles_are_seeded_once_and_never_regrow).
        store
            .ensure_builtin_roles(&[])
            .await
            .context("built-in groups")?;
        let accounts = Accounts::build(
            store.clone(),
            keys,
            Arc::default(),
            host,
            APP_SCOPES,
            Some(pow_key.clone()),
            ip_salt,
        )
        .await?;
        ensure_moderator(&store).await?;
        let relay = Relay {
            accounts,
            relay_id,
            required: cfg.mode == AccountsMode::Required,
            registration: cfg.registration,
            cloud: cfg.cloud,
            quota: i64::from(cfg.quota_mb) * 1024 * 1024,
            retention_ms: i64::from(cfg.retention_days) * 86_400_000,
            kept_window: i64::from(cfg.kept_window.max(1)),
            kept_seats: i64::from(cfg.kept_seats),
            kept_room: DashMap::new(),
            modlog_days: cfg.modlog_days,
            unclaimed_days: cfg.unclaimed_days,
            imported_groups: DashMap::new(),
            archive_days: cfg.archive_days,
            archive_wishes: std::sync::RwLock::default(),
            archive_held: tokio::sync::Mutex::default(),
            archive_kick: tokio::sync::Notify::new(),
            archive_searches: Semaphore::new(crate::accounts::db::archive::SEARCHES),
            // As many at once as the database takes, so a storm keeps it busy
            pending: Arc::new(Semaphore::new(
                PENDING_SIGN_INS.max(cfg.db_connections as usize),
            )),
            pending_by_address: Arc::default(),
            pow_key,
            link_lock: tokio::sync::Mutex::new(()),
            ban_key,
            placeholder_key,
            resets: DashMap::new(),
            providers: crate::accounts::db::provider::Flows::default(),
            pairs: DashMap::new(),
            pair_asks: DashMap::new(),
            claiming: tokio::sync::Mutex::new(()),
            logkey_changes: DashMap::new(),
            at_connect: Default::default(),
            gk: std::sync::OnceLock::new(),
            devkey_signins: DashMap::new(),
        };
        placeholder::load(&relay).await?;
        crate::accounts::db::archive::load(&relay).await?;
        Ok(relay)
    }

    pub fn store(&self) -> &Store {
        &self.accounts.store
    }

    /// The relay's group keys, which the accounts paths tell of exits from here on (C4).
    pub fn bind_gk(&self, gk: &Arc<crate::gk::Groups>) {
        let _ = self.gk.get_or_init(|| gk.clone());
    }

    /// The group keys, with the switch on: off, no account hook runs (2i).
    pub(crate) fn gk(&self) -> Option<&crate::gk::Groups> {
        self.gk.get().map(|g| &**g).filter(|g| g.on)
    }

    /// `me` keeps `conv`'s log now: it takes a seat in the conversation's group at once, with
    /// its published seat keys (plan 2d, C4), up to `kept_seats` a group.
    pub(crate) async fn gk_joined_log(&self, conv: &str, me: &[u8; 16]) {
        let Some(gk) = self.gk() else {
            return;
        };
        match self.identity(AccountId(*me)).await {
            Ok(ik) => {
                if let Some(ik) = ik.as_deref().and_then(crate::gk::store::ik_raw) {
                    gk.on_log_join(conv, *me, ik).await;
                }
            }
            Err(e) => warn!("reading an identity for a seat: {e:#}"),
        }
    }

    /// The exit of `accounts`' seats in `conv`'s group for `cause`, asked in the store before
    /// what takes them out is done (`Groups::ask_exit`): when, or `None` (the switch off, or
    /// the write failed).
    pub(crate) async fn gk_ask_exit(
        &self,
        conv: &str,
        accounts: &[[u8; 16]],
        cause: u8,
    ) -> Option<u64> {
        self.gk()?.ask_exit(conv, accounts, cause).await
    }

    /// `account` stops keeping `conv`'s log (`log::leave`, `remove` its membership's removal):
    /// its seats' exit is asked before `remove` runs and posted after (dive 4 F7, review R2-1),
    /// so a stop between the two still exits them at the group's next start. What `remove`
    /// gave: whether a membership row went.
    pub(crate) async fn gk_log_leave(
        &self,
        conv: &str,
        account: [u8; 16],
        remove: impl std::future::Future<Output = Result<bool>>,
    ) -> Result<bool> {
        let cause = gk_cause::LEAVE;
        let asked = self.gk_ask_exit(conv, &[account], cause).await;
        let gone = remove.await;
        let Some(gk) = self.gk() else {
            return gone;
        };
        match gone {
            // A failed delete exits all the same: the ask is there, and the app asks again
            Ok(true) | Err(_) => gk.exit_from_log(conv, vec![account], cause, asked),
            // No membership row (a leave asked again after a stop cut the first one off): a
            // seat no session of it holds here exits, and the ask is settled either way
            Ok(false) => {
                if let Some(at) = asked {
                    gk.exit_unless_held(conv, account, cause, at);
                }
            }
        }
        gone
    }

    /// `log::keep_only` (a new password), and the seats of all but `keep` in the
    /// conversation's group exit: those of a live follow alone too, which no stored member
    /// names (plan 2d). Who goes is asked first, so a stop while the members are taken out
    /// one by one still exits them all at the group's next start (dive 4 F7); their exit is
    /// one message, taken in one walk of the group.
    pub async fn log_keep_only(&self, conv: &str, keep: &[[u8; 16]]) -> Result<()> {
        let Some(gk) = self.gk() else {
            log::keep_only(self.store(), conv, keep).await?;
            return Ok(());
        };
        let mut gone = log::members_in(self.store(), conv).await?;
        gone.extend(tables::seated_accounts(self.store(), conv).await?);
        gone.retain(|a| !keep.contains(a));
        gone.sort_unstable();
        gone.dedup();
        let asked = gk.ask_exit(conv, &gone, gk_cause::GATE).await;
        let out = log::keep_only(self.store(), conv, keep).await;
        gk.exit_from_log(conv, gone, gk_cause::GATE, asked);
        out.map(|_| ())
    }

    /// A deleted account's group-key rows, at the tombstone sweep (`log::sweep::sweep_tombstones`):
    /// its seat keys and self-rows go, and its seats exit and its keyholder entries are
    /// removed, whatever path deleted it. How many of its seats and entries are left, which
    /// keep the stone (each sweep asks again: a group's actor may have stopped meanwhile).
    pub(crate) async fn gk_tombstone(&self, account: &[u8; 16]) -> Result<i64> {
        tables::forget_account(self.store(), account).await?;
        let m = voipc_crypto::group_key::MemberId::Account(*account).seat_id();
        let left = tables::seats_of(self.store(), account).await?
            + tables::holders_of(self.store(), &m, None).await?.len() as i64;
        if left > 0 {
            self.gk_account_gone(account, gk_cause::DELETED).await;
        }
        Ok(left)
    }

    /// Every seat of `account` exits, online or not, and (a ban, an identity reset, a
    /// deletion) its keyholder entries are removed.
    pub(crate) async fn gk_account_gone(&self, account: &[u8; 16], cause: u8) {
        if let Some(gk) = self.gk() {
            gk.on_account_gone(*account, cause).await;
        }
    }

    /// An identity reset (plan 2g): the seat keys the old identity endorsed, the self-rows
    /// sealed under them and the keyholder entries made with them are nobody's now. Every
    /// seat of the account exits, each entry is removed (its row tells where it is), and its
    /// next `SeatKeysPublish` seats it anew. In a process
    /// with no groups (the shell's `reclaim`) the relay is told by a mark it reads with the
    /// bans (`gk_shell_resets`).
    pub(crate) async fn gk_identity_reset(&self, account: &[u8; 16]) {
        if let Err(e) = tables::forget_account(self.store(), account).await {
            warn!("dropping an account's group-key rows after a reset: {e:#}");
        }
        use base64::Engine;
        let a = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(account);
        let k = format!("{GK_RESET}{a}");
        if self.gk.get().is_some() {
            // A mark the shell left is this reset's now (the claim after `reclaim`): read
            // later, it would take the new identity's seats and entries
            let dropped: Result<()> = async {
                db!(self.store(), pool => {
                    sqlx::query("DELETE FROM voipc_meta WHERE k = $1").bind(&k).execute(pool).await?;
                });
                Ok(())
            }
            .await;
            if let Err(e) = dropped {
                warn!("dropping an identity reset's mark: {e:#}");
            }
            self.gk_account_gone(account, gk_cause::RESET).await;
            return;
        }
        let marked: Result<()> = async {
            db!(self.store(), pool => {
                sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ($1, $2) ON CONFLICT (k) DO NOTHING")
                    .bind(&k)
                    .bind(&[0u8; 0][..])
                    .execute(pool)
                    .await?;
            });
            Ok(())
        }
        .await;
        if let Err(e) = marked {
            warn!("marking an identity reset for the relay: {e:#}");
        }
    }

    /// The identity resets another process marked (`gk_identity_reset`): their seats exit
    /// here, online or not. Run with the bans, at start and every `REVALIDATE_MINUTES`; a
    /// shell command reading the bans (`ban list`) reaches no group and leaves them.
    pub async fn gk_shell_resets(&self) -> Result<()> {
        if !self.gk().is_some_and(|g| g.attached()) {
            return Ok(());
        }
        let marks: Vec<String> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT k FROM voipc_meta WHERE k LIKE $1").bind(format!("{GK_RESET}%")).fetch_all(pool).await?
        });
        use base64::Engine;
        for k in marks {
            let account = k
                .strip_prefix(GK_RESET)
                .and_then(|a| {
                    base64::engine::general_purpose::URL_SAFE_NO_PAD
                        .decode(a)
                        .ok()
                })
                .and_then(|a| <[u8; 16]>::try_from(a).ok());
            if let Some(a) = account {
                self.gk_account_gone(&a, gk_cause::RESET).await;
            }
            db!(self.store(), pool => {
                sqlx::query("DELETE FROM voipc_meta WHERE k = $1").bind(&k).execute(pool).await?;
            });
        }
        Ok(())
    }

    /// A device-key sign-in's device, until its connection is up (`gk_device_at_connect`).
    pub(in super::super) fn devkey_signed_in(&self, token: &str, device: Vec<u8>) {
        let now = util::now();
        self.devkey_signins
            .retain(|_, (_, at)| now - *at < STEP_WAIT.as_secs() as i64 * 10);
        self.devkey_signins.insert(token.to_string(), (device, now));
    }
}

impl Relay {
    /// A slot for a sign-in from `ip`: `None` at once while that address has as many open as
    /// it takes, and when the relay's are all in use for `SLOT_WAIT`. A storm waits in turn
    /// for the database: refused at once, each sign-in came back with a new handshake, and a
    /// 50,000-account storm went from 390 sign-ins a second to 10 (63,000 refusals a minute).
    pub async fn pending_slot(&self, ip: IpAddr) -> Option<PendingSlot> {
        let key = util::ip_key(ip);
        {
            let mut n = self.pending_by_address.entry(key.clone()).or_insert(0);
            if *n >= PENDING_PER_ADDRESS {
                return None;
            }
            *n += 1;
        }
        // From here on, dropping the slot gives the address's share back.
        let mut slot = PendingSlot {
            _permit: None,
            by_address: self.pending_by_address.clone(),
            key,
        };
        let permit = tokio::time::timeout(SLOT_WAIT, self.pending.clone().acquire_owned());
        slot._permit = Some(permit.await.ok()?.ok()?);
        Some(slot)
    }

    pub fn info(&self) -> RelayAccounts {
        RelayAccounts {
            required: self.required,
            registration: match self.registration {
                RegistrationMode::Open => Registration::Open,
                RegistrationMode::Invite => Registration::Invite,
                RegistrationMode::Closed => Registration::Closed,
            },
            cloud: self.cloud,
            relay_id: self.relay_id,
        }
    }

    pub fn ctx(&self, ip: IpAddr, app_version: &str) -> Ctx {
        Ctx {
            ip,
            ua: format!("VoIPC {app_version}"),
            sec_fetch_site: String::new(),
        }
    }

    /// Whether a guest's name (without its #tag) is an account's here.
    pub async fn is_account_name(&self, name: &str) -> Result<bool> {
        let Ok(name) = scope::normalize_username(name, &[]) else {
            return Ok(false);
        };
        Ok(self.store().user_by_username(&name).await?.is_some())
    }

    pub async fn vault(&self, user: AccountId) -> Result<Vec<VaultBlob>> {
        Ok(self
            .store()
            .blobs(user, VAULT_NS)
            .await?
            .into_iter()
            .map(|b| VaultBlob {
                k: b.k,
                v: b.v,
                version: b.version,
            })
            .collect())
    }

    /// One page of an account's pins, or of its group-key floors.
    pub async fn vault_page(&self, user: AccountId, k: &str) -> Result<AccountReply> {
        let ns = if is_pin_page(k) {
            PINS_NS
        } else if is_gk_page(k) {
            GK_NS
        } else {
            return Ok(refused("VaultPage", "No such page."));
        };
        let blob = self.store().blob(user, ns, k).await?.map(|b| VaultBlob {
            k: b.k,
            v: b.v,
            version: b.version,
        });
        Ok(AccountReply::VaultPageFound {
            k: k.to_string(),
            blob,
        })
    }

    /// What an account holds in `ns`. l4f adds up all of an account's blobs against the
    /// quota it is handed, and each namespace here has a bound of its own.
    pub(in super::super) async fn blob_bytes(&self, user: AccountId, ns: &str) -> Result<i64> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar("SELECT CAST(COALESCE(SUM(LENGTH(v)), 0) AS BIGINT) FROM acct_blobs WHERE user_id = $1 AND ns = $2")
                .bind(&user.0[..])
                .bind(ns)
                .fetch_one(pool)
                .await?
        }))
    }

    /// One vault item or page of pins, compare-and-set on `expect` (0 = new).
    pub async fn vault_put(
        &self,
        user: AccountId,
        k: &str,
        v: &[u8],
        expect: i64,
    ) -> Result<AccountReply> {
        if let Err(reason) = vault_item_ok(k, v) {
            return Ok(refused("VaultPut", reason));
        }
        // The key slots and the identity (voipc_crypto::account) are written
        // once, at sign-up; no client writes them after that. Refused, so a
        // session somebody else got hold of cannot lock the owner out.
        if k.starts_with("slot.") || k == "item.identity" {
            return Ok(refused(
                "VaultPut",
                "That part of the vault is only written when the account is made.",
            ));
        }
        // The count and the size are checked inside the write's transaction, so
        // two writes at once cannot both pass. The vault, the pins and the group key's
        // floors are all an account keeps in l4f's storage, each with its own total there,
        // which l4f adds up across all three: each is let have its room plus what the
        // other two hold. The pins' room leaves the quota a vault at its fullest, and the
        // floors' a vault and the pins at theirs, so a password change or a seat-key
        // rotation always writes there under the quota alone.
        let vault_room = self.quota.min(VAULT_TOTAL_BYTES as i64);
        let pins_room = (self.quota - vault_room).clamp(0, PINS_TOTAL_BYTES as i64);
        let gk_room = (self.quota - vault_room - pins_room).clamp(0, GK_TOTAL_BYTES as i64);
        let (ns, others, max_items, room) = if k.starts_with("pins.") {
            if !is_pin_page(k) {
                return Ok(refused("VaultPut", "No such page."));
            }
            (PINS_NS, [VAULT_NS, GK_NS], i64::from(PIN_PAGES), pins_room)
        } else if k.starts_with("gkf.") || k.starts_with("gkc.") {
            if !is_gk_page(k) {
                return Ok(refused("VaultPut", "No such page."));
            }
            (GK_NS, [VAULT_NS, PINS_NS], i64::from(GK_PAGES), gk_room)
        } else {
            (VAULT_NS, [PINS_NS, GK_NS], VAULT_MAX_ITEMS, vault_room)
        };
        let quota = room
            + self.blob_bytes(user, others[0]).await?
            + self.blob_bytes(user, others[1]).await?;
        Ok(
            match self
                .store()
                .put_blob_limited(user, ns, k, v, expect, quota, Some(max_items), false)
                .await?
            {
                PutLimited::Put(PutBlob::Done(version)) => AccountReply::VaultStored {
                    k: k.to_string(),
                    version,
                },
                PutLimited::Put(PutBlob::Conflict) => {
                    let blob = self.store().blob(user, ns, k).await?.map(|b| VaultBlob {
                        k: b.k,
                        v: b.v,
                        version: b.version,
                    });
                    AccountReply::VaultConflict {
                        k: k.to_string(),
                        blob,
                    }
                }
                PutLimited::Put(PutBlob::Quota) | PutLimited::Full | PutLimited::SyncOff => {
                    refused("VaultPut", "The vault is full.")
                }
            },
        )
    }

    pub async fn identity(&self, user: AccountId) -> Result<Option<Vec<u8>>> {
        Ok(identity_of(self.store(), user).await?)
    }

    pub async fn set_identity(&self, user: AccountId, key: &[u8]) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_identity (account, identity_key, updated_at) VALUES ($1, $2, $3)
                 ON CONFLICT (account) DO UPDATE SET identity_key = excluded.identity_key, updated_at = excluded.updated_at",
            )
            .bind(&user.0[..])
            .bind(key)
            .bind(util::now())
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// The account as the client is told about it.
    /// The account's `Standing`: one read of its roles.
    pub async fn standing(&self, user: &User, scopes: &[String]) -> Result<Standing> {
        let mut standing = Standing::default();
        let roles = self.store().user_roles(user.id).await?;
        let counted = counted(&roles, scopes);
        standing.groups = counted.iter().map(|r| r.name.clone()).collect();
        standing.my_badges = self.badges_in_order(counted).await?;
        // The top ones, when there are more than a row shows
        standing.badges = standing.my_badges.clone();
        standing.badges.truncate(voipc_protocol::types::MAX_BADGES);
        Ok(standing)
    }

    pub async fn info_of(&self, user: &User, scopes: &[String]) -> Result<AccountInfo> {
        Ok(AccountInfo {
            id: user.id.0,
            name: user.username.clone(),
            scopes: scopes.to_vec(),
            needs_2fa: self.accounts.needs_2fa(user).await?,
            totp_enabled: user.totp_enabled,
        })
    }
}

pub(in super::super) async fn identity_of(
    store: &Store,
    user: AccountId,
) -> sqlx::Result<Option<Vec<u8>>> {
    db!(store, pool => {
        sqlx::query_scalar("SELECT identity_key FROM voipc_identity WHERE account = $1").bind(&user.0[..]).fetch_optional(pool).await
    })
}

/// `pins.0` to `pins.55`, written one way, so one page has one name.
pub(in super::super) fn is_pin_page(k: &str) -> bool {
    page_of(k, "pins.", PIN_PAGES)
}

/// `gkf.0` to `gkf.15` and `gkc.0` to `gkc.31`, written one way.
pub(in super::super) fn is_gk_page(k: &str) -> bool {
    page_of(k, "gkf.", GK_FLOOR_PAGES) || page_of(k, "gkc.", GK_COUNTER_PAGES)
}

pub(in super::super) fn page_of(k: &str, prefix: &str, pages: u16) -> bool {
    k.strip_prefix(prefix)
        .and_then(|n| {
            n.parse::<u16>()
                .ok()
                .filter(|n| k == format!("{prefix}{n}"))
        })
        .is_some_and(|n| n < pages)
}

pub(in super::super) fn vault_item_ok(k: &str, v: &[u8]) -> Result<(), &'static str> {
    if !(1..=64).contains(&k.len())
        || !k
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
    {
        return Err("A vault item's name is 1 to 64 characters of a-z, 0-9, '.', '_' and '-'.");
    }
    if v.len() > VAULT_MAX_BYTES {
        return Err("A vault item is at most 48 KiB.");
    }
    Ok(())
}
