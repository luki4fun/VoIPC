//! `voipc_placeholders`: an account the move from Discord made for someone who has not
//! come yet, and its power, which waits. Real `acct_users` rows with no password and no
//! vault: only a sign-in through Discord reaches one, and whoever does opens it.
//!
//! **Power is never automatic.** Each Discord role makes a group holding no privileges,
//! which carries the badge and the gates, and when the role could do anything a twin
//! holding what it maps to (`discord::scopes_of`, from the raw bits; no client names a
//! privilege). Members get the plain group. A twin goes on `voipc_power_waiting`, and only
//! `*` gives it, to someone who has opened their account. A hijacked Discord account can
//! open a placeholder; it holds a name and a badge then, and nothing over anyone.
//!
//! What counts is `claimed_at`, never whether an identity row is there: `admin reclaim`
//! takes that away from an account someone did open.
//!
//! Any other group with privileges an account of the move holds when someone opens it waits
//! too, however it came to hold it: `hold_power`, at the claim and at `admin reclaim`.

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use l4f_accounts::model::{AccountId, Credential, NewUser, Role, UserStatus};
use l4f_accounts::oauth::Kind;
use l4f_accounts::scope;
use l4f_accounts::service::{Actor, Ctx, Error, Host, RoleForm};
use l4f_accounts::store::{CreateUserError, Store, WriteError};
use l4f_accounts::util;
use tracing::warn;
use voipc_protocol::codec::encode_server_msg;
use voipc_protocol::discord;
use voipc_protocol::messages::{AccountReply, AdminReply, ServerMessage};
use voipc_protocol::types::{
    AdminUser, GroupInfo, ImportBan, ImportMember, ImportRole, MoveAccount, MoveFilter, MoveRun,
    MoveState, PowerRow, SessionId, VaultBlob, IMPORT_FRAME_ROWS,
};

use super::modlog::{self, clip, Entry};
use super::{archive, import, log, refused, Relay, SLOT_LEN};
use crate::state::ServerState;

/// One member's roles on Discord, at most: what a frame may say.
const MEMBER_ROLES: usize = 250;
/// Rows of `PowerWaiting` a page holds.
const POWER_PAGE: i64 = 50;
/// Accounts one pass of the sweep takes, under one row in the log.
const SWEEP_BATCH: usize = 200;
/// Rows of `MoveAccounts` a page holds.
const ACCOUNTS_PAGE: i64 = 50;
/// Runs `MoveStatus` tells of, the newest.
const RUNS_SHOWN: i64 = 50;
/// Rows of `MoveExcluded` a reply holds: some 32 bytes each, under one frame.
const EXCLUDED_PAGE: i64 = 1000;
/// The groups' list goes in one frame: a group past this is left out and named.
const GROUPS_BYTES: usize = 60 * 1024;
/// A group's name never gets a built-in's, whatever the role is called.
const BUILT_IN: [&str; 3] = ["admin", "user", "moderator"];
/// `item.identity` as a real vault has it: `0x02 | dek_id(8) | iv(12) |` the sealed
/// identity key pair. A test holds this to `voipc_crypto::account::Vault`.
const ITEM_IDENTITY_LEN: usize = 1 + 8 + 12 + 2 + 8 + 69 + 16;

type Place = (Vec<u8>, bool, Option<i64>);
type GroupRow = (Vec<u8>, i64, bool);
type WaitRow = (Vec<u8>, String, Vec<u8>, i64);
/// (id, name, codes on, created, Discord's id, banned, claimed, imported)
type AccountRow = (
    Vec<u8>,
    String,
    bool,
    i64,
    Option<i64>,
    Option<bool>,
    Option<i64>,
    Option<i64>,
);
/// (id, guild, by, started, finished, undone, accounts, groups, clearing)
type RunRow = (
    i64,
    i64,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    i64,
    i64,
    i64,
);

/// `MoveAccounts`' statements for one filter: a constant, no client text. `!` escapes, as l4f's
/// own search has it.
macro_rules! accounts_query {
    ($filter:literal) => {
        (
            concat!(
                "SELECT u.id, u.username, u.totp_enc IS NOT NULL, CAST(u.created_at AS BIGINT),
                        CAST(p.dc_id AS BIGINT), p.banned, CAST(p.claimed_at AS BIGINT),
                        CAST(p.imported_at AS BIGINT)
                 FROM acct_users u LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE u.username LIKE $1 ESCAPE '!' ",
                $filter,
                " ORDER BY u.created_at DESC, u.id LIMIT $2 OFFSET $3"
            ),
            concat!(
                "SELECT CAST(COUNT(*) AS BIGINT)
                 FROM acct_users u LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE u.username LIKE $1 ESCAPE '!' ",
                $filter
            ),
        )
    };
}

/// A Discord id that fits the BIGINT columns: snowflakes do until 2084.
pub(crate) fn id_ok(id: u64) -> bool {
    id != 0 && id <= i64::MAX as u64
}

/// The last `n` digits of a Discord id, which is what tells two equal names apart.
fn tail(dc_id: u64, n: usize) -> String {
    let d = dc_id.to_string();
    d[d.len().saturating_sub(n)..].to_string()
}

/// `first` bytes of something `clean_name` made, which is ASCII.
fn first(s: &str, n: usize) -> &str {
    &s[..s.len().min(n)]
}

/// What a Discord name comes to in the account alphabet. A `.` becomes `_`: dropping it
/// would merge `a.b` with `ab`.
fn clean_name(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .map(|c| {
            if c == '.' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
        .take(32)
        .collect();
    kept.trim_start_matches(['_', '-']).to_string()
}

/// The names to try in turn for someone. What the rules refuse (reserved, its look-alike
/// such as `1uki`, too short, all digits, nothing left) is `member-<last 6>`, and so
/// never `admin-123456`, which would read as staff. The bare name only if cleaning took
/// nothing away: `_alice` must not take `alice` from whoever is called that.
pub fn username_candidates(raw: &str, dc_id: u64, reserved: &[&str]) -> Vec<String> {
    let clean = clean_name(raw);
    let (six, ten) = (tail(dc_id, 6), tail(dc_id, 10));
    let mut names = match scope::normalize_username(&clean, reserved) {
        Ok(name) => {
            let whole = raw.to_ascii_lowercase().replace('.', "_") == clean;
            let bare = whole.then_some(name);
            bare.into_iter()
                .chain([
                    format!("{}-{six}", first(&clean, 25)),
                    format!("{}-{ten}", first(&clean, 21)),
                ])
                .collect()
        }
        Err(_) => vec![format!("member-{six}"), format!("member-{ten}")],
    };
    names.push(format!("dc-{dc_id}"));
    let mut seen = HashSet::new();
    names.retain(|n| scope::normalize_username(n, reserved).is_ok() && seen.insert(n.clone()));
    names
}

/// A group's name from a role's, leaving room for `-power`. No prefix, so a gate's list
/// stays readable: whatever must know a group came from Discord reads the table.
pub fn group_base(raw: &str, dc_id: u64) -> String {
    let clean = clean_name(raw);
    if clean.len() < 2 {
        return format!("role-{}", tail(dc_id, 6));
    }
    first(&clean, 26).to_string()
}

/// The names to try for the plain group. `create_role` answers `RoleTaken` for a taken
/// one, and there is no adopting by name.
fn group_names(base: &str, dc_id: u64) -> Vec<String> {
    let other = format!("{}-{}", first(base, 19), tail(dc_id, 6));
    if BUILT_IN.contains(&base) {
        vec![other]
    } else {
        vec![base.to_string(), other]
    }
}

fn twin_names(group: &str, dc_id: u64) -> Vec<String> {
    vec![
        format!("{group}-power"),
        format!("{}-{}-power", first(group, 19), tail(dc_id, 6)),
    ]
}

/// A role's name as a badge: `None` if it could not show as one.
fn badge_of(name: &str) -> Option<String> {
    let short: String = name.chars().take(32).collect();
    scope::clean_display_name(&short).ok()
}

/// When the wait starts for someone the move knows. Whoever had been in the Discord for
/// the whole wait when the import ran has served it. Everyone else counts from when they
/// opened the account here, never from when the row was made, which says nothing of who
/// came.
pub fn wait_start(joined_at: Option<i64>, imported_at: i64, claimed_at: i64, wait: i64) -> i64 {
    if joined_at.is_some_and(|j| imported_at.saturating_sub(j) >= wait) {
        0
    } else {
        claimed_at
    }
}

fn roles_fit(groups: &[GroupInfo]) -> bool {
    let frame = ServerMessage::Account(AccountReply::Admin(AdminReply::Groups {
        groups: groups.to_vec(),
    }));
    encode_server_msg(&frame).is_ok_and(|b| b.len() <= GROUPS_BYTES)
}

fn info_of(role: &Role) -> GroupInfo {
    GroupInfo {
        name: role.name.clone(),
        description: role.description.clone(),
        badge: role.badge.clone().unwrap_or_default(),
        scopes: role.scopes.clone(),
        builtin: role.builtin,
    }
}

fn account_of(bytes: &[u8]) -> Option<AccountId> {
    bytes.try_into().ok().map(AccountId)
}

/// The groups one guild's roles made: by Discord's id, the plain one and the twin.
#[derive(Default)]
struct Ledger {
    plain: HashMap<u64, AccountId>,
    twin: HashMap<u64, AccountId>,
    /// What a role is to this guild: Discord's id, and whether it is a twin.
    of: HashMap<AccountId, (u64, bool)>,
}

/// What making an account came to.
enum Made {
    Account,
    /// Someone signed up with that Discord this instant: ours went, theirs stays.
    Lost,
    NoName,
    /// Someone opened it, by this name, and took Discord off: nothing was written.
    Opened(String),
}

impl Relay {
    /// Keyed, so an id says nothing, and the same every time, so a crash between
    /// writes heals: the next run finds the account again, where a new id would leave one
    /// holding a name with no way in.
    pub(crate) fn placeholder_id(&self, dc_id: u64) -> AccountId {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &self.placeholder_key);
        let tag = ring::hmac::sign(&key, &dc_id.to_be_bytes());
        let mut id = [0u8; 16];
        id.copy_from_slice(&tag.as_ref()[..16]);
        AccountId(id)
    }

    /// What a banned row is called, in turn: `dc-<id>` can be signed up for by anyone who
    /// knows the id, so the second is one nobody can tell in advance. At most 27 characters.
    fn banned_names(&self, dc_id: u64) -> [String; 2] {
        let keyed = self.placeholder_id(dc_id).0;
        [
            format!("dc-{dc_id}"),
            format!("dc-{dc_id}-{:02x}{:02x}", keyed[0], keyed[1]),
        ]
    }

    /// A row that turned out banned goes by what one made banned goes by, everywhere a name
    /// of theirs was. False: both are taken, and it keeps what it has.
    async fn banned_rename(&self, ctx: &Ctx, id: AccountId, dc_id: u64) -> Result<bool> {
        for name in self.banned_names(dc_id) {
            match self.accounts.rename_as_host(ctx, id, &name).await {
                Ok(name) => {
                    db!(self.store(), pool => {
                        let mut tx = pool.begin().await?;
                        sqlx::query("UPDATE acct_users SET display_name = $1 WHERE id = $2")
                            .bind(&name)
                            .bind(&id.0[..])
                            .execute(&mut *tx)
                            .await?;
                        sqlx::query("UPDATE acct_credentials SET name = $1 WHERE user_id = $2 AND kind = $3")
                            .bind(&name)
                            .bind(&id.0[..])
                            .bind(Kind::Discord.credential_kind())
                            .execute(&mut *tx)
                            .await?;
                        tx.commit().await?;
                    });
                    return Ok(true);
                }
                Err(Error::UsernameTaken) => {}
                Err(e) => return Err(anyhow!("renaming a banned account: {}", e.message())),
            }
        }
        Ok(false)
    }

    /// The Discord id the move knows this account by, whether or not it is still linked.
    pub(super) async fn placeholder_dc_id(&self, id: AccountId) -> Result<Option<i64>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar("SELECT CAST(dc_id AS BIGINT) FROM voipc_placeholders WHERE account = $1")
                .bind(&id.0[..])
                .fetch_optional(pool)
                .await?
        }))
    }

    /// A group's row in the ledger, while its run stands: (Discord's role, a twin, the run).
    pub(super) async fn group_ledger_row(&self, name: &str) -> Result<Option<(i64, bool, i64)>> {
        let name = name.trim().to_ascii_lowercase();
        Ok(db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT CAST(g.dc_role_id AS BIGINT), g.power, CAST(g.import_id AS BIGINT)
                 FROM voipc_import_groups g
                 JOIN acct_roles r ON r.id = g.role
                 JOIN voipc_imports i ON i.id = g.import_id
                 WHERE r.name = $1 AND i.undone_at IS NULL",
            )
            .bind(&name)
            .fetch_optional(pool)
            .await?
        }))
    }

    /// One removed here stays removed, as a channel, a category and an emote do: the row
    /// goes with the run that made the group. Its own row in `voipc_import_groups` is gone.
    pub(super) async fn group_deleted_here(&self, row: (i64, bool, i64)) -> Result<()> {
        let (dc_role, twin, run) = row;
        let kind = if twin {
            import::KIND_TWIN_DELETED
        } else {
            import::KIND_GROUP_DELETED
        };
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_import_items (kind, dc_id, import_id, local) VALUES ($1, $2, $3, '')
                 ON CONFLICT (kind, dc_id) DO NOTHING",
            )
            .bind(kind)
            .bind(dc_role)
            .bind(run)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// A row of the move's that nobody has opened.
    pub(crate) async fn placeholder_open(&self, id: AccountId) -> Result<bool> {
        let n: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE account = $1 AND claimed_at IS NULL",
            )
            .bind(&id.0[..])
            .fetch_one(pool)
            .await?
        });
        Ok(n > 0)
    }

    /// A row of the move's for someone banned on Discord.
    pub(super) async fn banned_place(&self, id: AccountId) -> Result<bool> {
        let n: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE account = $1 AND banned = TRUE",
            )
            .bind(&id.0[..])
            .fetch_one(pool)
            .await?
        });
        Ok(n > 0)
    }

    /// Whether power given to this account now would go to whoever opens it next: one of
    /// the move's nobody has opened, or that `admin reclaim` put back. Here, and only for
    /// power, a missing identity counts: an OK given in between is not for them.
    pub async fn power_would_wait(&self, id: AccountId) -> Result<bool> {
        let n: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders p
                 WHERE p.account = $1
                   AND (p.claimed_at IS NULL
                        OR NOT EXISTS (SELECT 1 FROM voipc_identity i WHERE i.account = p.account))",
            )
            .bind(&id.0[..])
            .fetch_one(pool)
            .await?
        });
        Ok(n > 0)
    }

    /// The identity and the mark that the account was opened, both or neither: the sweep
    /// and the dashboard go by the mark.
    pub(super) async fn claim_done(&self, user: AccountId, key: &[u8]) -> Result<()> {
        let now = util::now();
        db!(self.store(), pool => {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "INSERT INTO voipc_identity (account, identity_key, updated_at) VALUES ($1, $2, $3)
                 ON CONFLICT (account) DO UPDATE SET identity_key = excluded.identity_key, updated_at = excluded.updated_at",
            )
            .bind(&user.0[..])
            .bind(key)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE voipc_placeholders SET claimed_at = $1 WHERE account = $2")
                .bind(now)
                .bind(&user.0[..])
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        });
        Ok(())
    }

    /// `name` for an account nobody has opened. Under the lock `claim` holds: a vault is
    /// bound to the name, so a rename slipping past a claim would leave one that never
    /// opens again. `Ok(Err(..))`: what the name screen says, for another try.
    pub(super) async fn placeholder_rename(
        &self,
        ctx: &Ctx,
        id: AccountId,
        name: &str,
    ) -> Result<Result<String, String>, String> {
        let gone = |_| "Something went wrong. Please try again.".to_string();
        let _one = self.claiming.lock().await;
        if !self.placeholder_open(id).await.map_err(gone)?
            || self.identity(id).await.map_err(gone)?.is_some()
        {
            return Err("This account was opened just now, somewhere else.".into());
        }
        match self.accounts.rename_as_host(ctx, id, name).await {
            Ok(new) => Ok(Ok(new)),
            Err(e @ (Error::UsernameTaken | Error::Invalid(_))) => Ok(Err(e.message().to_string())),
            Err(e) => Err(e.message().to_string()),
        }
    }

    /// The account of a Discord id the move has made a row for.
    async fn place_of(&self, dc_id: i64) -> Result<Option<Place>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT account, banned, CAST(claimed_at AS BIGINT) FROM voipc_placeholders WHERE dc_id = $1",
            )
            .bind(dc_id)
            .fetch_optional(pool)
            .await?
        }))
    }

    /// Whether a ban on this id stays lifted: a lifted ban (`own` off), or one lifted for
    /// someone who deleted their own account (`lifted`, W1-31).
    async fn ban_lifted(&self, dc_id: i64) -> Result<bool> {
        let row: Option<(bool, bool)> = db!(self.store(), pool => {
            sqlx::query_as("SELECT own, lifted FROM voipc_import_excluded WHERE dc_id = $1")
                .bind(dc_id)
                .fetch_optional(pool)
                .await?
        });
        Ok(row.is_some_and(|(own, lifted)| !own || lifted))
    }

    /// `Some(own)` for an id no import touches.
    async fn excluded_own(&self, dc_id: i64) -> Result<Option<bool>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar("SELECT own FROM voipc_import_excluded WHERE dc_id = $1")
                .bind(dc_id)
                .fetch_optional(pool)
                .await?
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn place_put(
        &self,
        id: AccountId,
        dc_id: i64,
        run: i64,
        banned: bool,
        joined_at: Option<i64>,
        now: i64,
        claimed_at: Option<i64>,
    ) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_placeholders (account, dc_id, import_id, banned, joined_at, imported_at, claimed_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
            )
            .bind(&id.0[..])
            .bind(dc_id)
            .bind(run)
            .bind(banned)
            .bind(joined_at)
            .bind(now)
            .bind(claimed_at)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// The bytes a sign-in looks the Discord account up by (`Identity.subject`), written
    /// for `id`. False: another account has them.
    async fn discord_link(&self, id: AccountId, dc_id: u64, handle: &str) -> Result<bool> {
        let credential = Credential {
            kind: Kind::Discord.credential_kind(),
            ext_id: dc_id.to_string().into_bytes(),
            user_id: id,
            public_key: None,
            alg: 0,
            sign_count: 0,
            flags: 0,
            name: scope::clean_display_name(handle).unwrap_or_else(|_| "Discord".into()),
            created_at: util::now(),
            last_used_at: None,
            public: false,
        };
        Ok(self.store().insert_credential(&credential).await?)
    }

    /// An account with no way in but Discord's, from `dc_id`. Or the one a run that died
    /// left behind, never one someone opened. A banned one is `dc-<id>`, so that it squats no
    /// real name, and disabled before it can be signed in to at all.
    async fn make_account(
        &self,
        dc_id: u64,
        handle: &str,
        joined_at: Option<i64>,
        run: i64,
        banned: bool,
    ) -> Result<Made> {
        let id = self.placeholder_id(dc_id);
        let now = util::now();
        let user = self.store().user_by_id(id).await?;
        if let (Some(user), Some(_)) = (&user, self.identity(id).await?) {
            return Ok(Made::Opened(user.username.clone()));
        }
        if user.is_none() {
            let cfg = self.accounts.host.config();
            let reserved: Vec<&str> = cfg.reserved_usernames.iter().map(String::as_str).collect();
            let names = if banned {
                self.banned_names(dc_id).to_vec()
            } else {
                username_candidates(handle, dc_id, &reserved)
            };
            let mut made = false;
            for username in names {
                let new = NewUser {
                    id,
                    username: username.clone(),
                    display_name: username,
                    email_pending: None,
                    password_hash: None,
                    // Never older than it is: the wait does not read it for these rows
                    created_at: now,
                };
                match self.store().create_user(&new, Some("user")).await {
                    Ok(()) => {
                        made = true;
                        break;
                    }
                    Err(CreateUserError::UsernameTaken) => {}
                    Err(CreateUserError::Db(e)) => return Err(e.into()),
                }
            }
            if !made {
                return Ok(Made::NoName);
            }
        }
        if banned {
            self.store()
                .set_status(id, UserStatus::Disabled)
                .await
                .map_err(|e| anyhow!("disabling a banned account: {e:?}"))?;
        }
        self.place_put(id, dc_id as i64, run, banned, joined_at, now, None)
            .await?;
        if !self.discord_link(id, dc_id, handle).await? {
            self.delete_quietly(id).await?;
            return Ok(Made::Lost);
        }
        Ok(Made::Account)
    }

    /// `Store::delete_user` itself, so that `Host::delete_user` does not run: this is
    /// nobody asking to be left out.
    async fn delete_quietly(&self, id: AccountId) -> Result<bool> {
        let mut tx = self.store().begin().await?;
        let gone = Store::delete_user(tx.conn(), id)
            .await
            .map_err(|e| anyhow!("deleting an unopened account: {e:?}"))?;
        tx.commit().await?;
        Ok(gone)
    }

    /// An account nobody opened goes, if that is still so with `claiming` held. False: it
    /// was opened meanwhile, or a moderator banned it in the app, which would cascade away.
    pub(crate) async fn drop_unclaimed(&self, id: AccountId) -> Result<bool> {
        let _one = self.claiming.lock().await;
        let still: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders p
                 WHERE p.account = $1 AND p.claimed_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM voipc_identity i WHERE i.account = p.account)
                   AND NOT EXISTS (SELECT 1 FROM voipc_bans b WHERE b.account = p.account)",
            )
            .bind(&id.0[..])
            .fetch_one(pool)
            .await?
        });
        if still == 0 {
            return Ok(false);
        }
        self.delete_quietly(id).await
    }

    /// What `AccountSession.wait_from` is for this account, `None` if the move does not
    /// know it.
    pub async fn wait_from(&self, user: AccountId, wait: i64) -> Result<Option<i64>> {
        let row: Option<(Option<i64>, i64, Option<i64>)> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT CAST(joined_at AS BIGINT), CAST(imported_at AS BIGINT), CAST(claimed_at AS BIGINT)
                 FROM voipc_placeholders WHERE account = $1",
            )
            .bind(&user.0[..])
            .fetch_optional(pool)
            .await?
        });
        Ok(row.map(|(joined, imported, claimed)| {
            wait_start(joined, imported, claimed.unwrap_or_else(util::now), wait)
        }))
    }

    async fn ledger(&self, guild: i64) -> Result<Ledger> {
        let rows: Vec<GroupRow> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT g.role, CAST(g.dc_role_id AS BIGINT), g.power FROM voipc_import_groups g
                 JOIN voipc_imports i ON i.id = g.import_id WHERE i.guild_id = $1",
            )
            .bind(guild)
            .fetch_all(pool)
            .await?
        });
        let mut ledger = Ledger::default();
        for (role, dc_role, power) in rows {
            let Some(role) = account_of(&role) else {
                continue;
            };
            let map = if power {
                &mut ledger.twin
            } else {
                &mut ledger.plain
            };
            map.insert(dc_role as u64, role);
            ledger.of.insert(role, (dc_role as u64, power));
        }
        Ok(ledger)
    }

    /// The group a Discord role made that holds no privileges, by name: all a gate can name
    /// from an import, so that no client can name a group, and no gate lets power through.
    pub(crate) async fn zero_group_of(&self, dc_role: u64) -> Result<Option<String>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT r.name FROM voipc_import_groups g JOIN acct_roles r ON r.id = g.role
                 WHERE g.dc_role_id = $1 AND g.power = $2",
            )
            .bind(dc_role as i64)
            .bind(false)
            .fetch_optional(pool)
            .await?
        }))
    }

    /// Whether the groups' list would still fit one frame with `group` saved: past that the
    /// panel silently stops getting it, and nobody could see what to shorten.
    pub(super) async fn group_save_fits(&self, create: bool, group: &GroupInfo) -> Result<bool> {
        let mut groups: Vec<GroupInfo> = self
            .groups_in_order()
            .await?
            .iter()
            .map(|(r, _)| info_of(r))
            .collect();
        match groups.iter_mut().find(|g| g.name == group.name.trim()) {
            Some(held) if !create => {
                held.description = group.description.clone();
                held.badge = group.badge.clone();
                held.scopes = group.scopes.clone();
            }
            _ => groups.push(group.clone()),
        }
        Ok(roles_fit(&groups))
    }

    /// A group a run made and then stopped before its ledger row: `name`, just as `form`
    /// makes it, in no run's ledger and holding nobody. The next run takes it up, where it
    /// made `<name>-<tail>` beside it and the first stayed for good (W2-24). One made by hand
    /// differs in its description, its badge, its privileges or its people.
    async fn stopped_group(&self, name: &str, form: &RoleForm<'_>) -> Result<Option<AccountId>> {
        let Some(role) = self.store().role_by_name(name).await? else {
            return Ok(None);
        };
        let mut scopes = form.scopes.to_vec();
        scopes.sort();
        scopes.dedup();
        if role.builtin
            || role.description != form.description
            || role.badge.as_deref().unwrap_or("") != form.badge
            || role.scopes != scopes
        {
            return Ok(None);
        }
        let ledgered: i64 = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_groups WHERE role = $1")
                .bind(&role.id.0[..])
                .fetch_one(pool)
                .await?
        });
        if ledgered > 0 {
            return Ok(None);
        }
        let (_, people) = self.store().role_members(role.id, 1, 0).await?;
        Ok((people == 0).then_some(role.id))
    }

    async fn ledger_put(&self, role: AccountId, dc_role: u64, power: bool, run: i64) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_import_groups (role, dc_role_id, power, import_id)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(&role.0[..])
            .bind(dc_role as i64)
            .bind(power)
            .bind(run)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// A group an undo kept is this run's once it takes it up: a delete from then on is kept
    /// under a run that stands, and the group goes with this run's undo.
    async fn ledger_take_up(&self, dc_role: u64, run: i64) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "UPDATE voipc_import_groups SET import_id = $1 WHERE dc_role_id = $2
                 AND import_id IN (SELECT id FROM voipc_imports WHERE undone_at IS NOT NULL)",
            )
            .bind(run)
            .bind(dc_role as i64)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    async fn waiting_put(&self, account: AccountId, role: AccountId) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_power_waiting (account, role) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(&account.0[..])
            .bind(&role.0[..])
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    async fn waiting_roles(&self, account: AccountId) -> Result<Vec<AccountId>> {
        let rows: Vec<Vec<u8>> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT role FROM voipc_power_waiting WHERE account = $1")
                .bind(&account.0[..])
                .fetch_all(pool)
                .await?
        });
        Ok(rows.iter().filter_map(|r| account_of(r)).collect())
    }

    pub(super) async fn waiting_drop(&self, account: AccountId, role: AccountId) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("DELETE FROM voipc_power_waiting WHERE account = $1 AND role = $2")
                .bind(&account.0[..])
                .bind(&role.0[..])
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// The role and the person's name, if `group` waits for this account's OK.
    pub(super) async fn waiting_row(
        &self,
        account: AccountId,
        group: &str,
    ) -> Result<Option<(AccountId, String)>> {
        let row: Option<(Vec<u8>, String)> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT w.role, u.username FROM voipc_power_waiting w
                 JOIN acct_roles r ON r.id = w.role
                 JOIN acct_users u ON u.id = w.account
                 WHERE w.account = $1 AND r.name = $2",
            )
            .bind(&account.0[..])
            .bind(group.trim())
            .fetch_optional(pool)
            .await?
        });
        Ok(row.and_then(|(role, name)| Some((account_of(&role)?, name))))
    }

    /// Every group with privileges an account of the move's holds goes to waiting: whoever
    /// opens it may be anyone. An account the move does not know keeps its groups. By its
    /// scopes, not `holds_power`, which skips reports, the log and mentioning everyone; a group
    /// holding only Share history gives nothing over anyone, and gates may name it. `user`
    /// stays, since it goes to every account, moved or not. `Err`, in words for whoever can act
    /// on them: it holds the last `*`, and nothing changed.
    pub(super) async fn hold_power(&self, id: AccountId) -> Result<()> {
        if self.placeholder_dc_id(id).await?.is_none() {
            return Ok(());
        }
        let mut held: Vec<Role> = self.store().user_roles(id).await?;
        held.retain(|r| !super::no_power_over_anyone(&r.scopes) && r.name != "user");
        // `*` first: a last-admin refusal then comes before anything has changed
        held.sort_by_key(|r| !super::is_star(&r.scopes));
        for role in held {
            // Revoked first: a crash loses a hold, and never leaves power on
            match self.store().revoke_role(id, role.id).await {
                Ok(_) => {}
                Err(WriteError::LastAdmin) => {
                    return Err(anyhow!(
                        "{} holds the last admin group here: give it to another account first.",
                        role.name
                    ));
                }
                Err(e) => return Err(anyhow!("taking back a held-back group: {e:?}")),
            }
            self.waiting_put(id, role.id).await?;
            self.store()
                .audit(
                    Some(id),
                    None,
                    "role_revoke",
                    &format!("{}: waits for an admin's OK", role.name),
                    "",
                )
                .await?;
        }
        Ok(())
    }

    /// Back to waiting, for an account of the move's that `admin reclaim` wipes. Someone
    /// else may hold that Discord login next, and what the owner said OK to was for the
    /// person before.
    pub(super) async fn power_back_to_waiting(&self, id: AccountId) -> Result<()> {
        self.hold_power(id).await?;
        // The next to open it may be someone else: tenure does not carry over
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_placeholders SET joined_at = NULL WHERE account = $1")
                .bind(&id.0[..])
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// `slot.recovery` and `item.identity` for an account with no vault to hand out,
    /// shaped like the real thing and the same at every ask and after a restart, so that
    /// `Reset` does not say whether anyone has opened it. Whatever key is tried, the
    /// client reads a wrong one, as with a real account.
    pub(super) fn decoy_blobs(&self, user: AccountId) -> Vec<VaultBlob> {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &self.placeholder_key);
        let bytes = |label: &str, n: usize| {
            let mut out = Vec::with_capacity(n + 32);
            let mut block = 0u8;
            while out.len() < n {
                let mut ctx = ring::hmac::Context::with_key(&key);
                ctx.update(&user.0);
                ctx.update(label.as_bytes());
                ctx.update(&[block]);
                out.extend_from_slice(ctx.sign().as_ref());
                block += 1;
            }
            out.truncate(n);
            out
        };
        // The same data key's id in both, as a real vault has it
        let dek_id = bytes("dek", 8);
        let mut item = vec![0x02];
        item.extend_from_slice(&dek_id);
        item.extend_from_slice(&bytes("item", ITEM_IDENTITY_LEN - item.len()));
        let mut slot = vec![0x01];
        slot.extend_from_slice(&bytes("salt", 32));
        slot.extend_from_slice(&dek_id);
        slot.extend_from_slice(&bytes("slot", SLOT_LEN - slot.len()));
        [("item.identity", item), ("slot.recovery", slot)]
            .into_iter()
            .map(|(k, v)| VaultBlob {
                k: k.into(),
                v,
                version: 1,
            })
            .collect()
    }

    /// The accounts past `imported_at <= before`. The clock is the first import's: a
    /// delta does not restart it.
    async fn unclaimed_past(&self, before: i64) -> Result<Vec<AccountId>> {
        let rows: Vec<Vec<u8>> = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT p.account FROM voipc_placeholders p
                 WHERE p.banned = $1 AND p.claimed_at IS NULL AND p.imported_at <= $2
                   AND NOT EXISTS (SELECT 1 FROM voipc_identity i WHERE i.account = p.account)
                   AND NOT EXISTS (SELECT 1 FROM voipc_bans b WHERE b.account = p.account)
                 ORDER BY p.imported_at LIMIT $3",
            )
            .bind(false)
            .bind(before)
            .bind(SWEEP_BATCH as i64)
            .fetch_all(pool)
            .await?
        });
        Ok(rows.iter().filter_map(|r| account_of(r)).collect())
    }
}

/// The names of the plain groups the move made, which do not lift the new-member wait:
/// Discord's autorole bots give one to every joiner, where a group given here took a
/// person choosing. Read at the open, and after anything that changes them.
pub async fn load(relay: &Relay) -> Result<()> {
    let names: Vec<String> = db!(relay.store(), pool => {
        sqlx::query_scalar(
            "SELECT r.name FROM voipc_import_groups g JOIN acct_roles r ON r.id = g.role WHERE g.power = $1",
        )
        .bind(false)
        .fetch_all(pool)
        .await?
    });
    let keep: HashSet<&str> = names.iter().map(String::as_str).collect();
    relay
        .imported_groups
        .retain(|name, _| keep.contains(name.as_str()));
    for name in &names {
        relay.imported_groups.insert(name.clone(), ());
    }
    Ok(())
}

/// Hourly: accounts nobody opened in `unclaimed_days`. 0 is never, so a mistyped 0 cannot
/// wipe an import. A row in the log for each batch, before it. No exclusion comes of it:
/// this is no request to be left out, and the next import makes them again.
pub async fn sweep(relay: &Relay) -> Result<u64> {
    if relay.unclaimed_days == 0 {
        return Ok(0);
    }
    let days = i64::from(relay.unclaimed_days);
    let before = util::now().saturating_sub(days.saturating_mul(86_400));
    let mut gone = 0;
    loop {
        let batch = relay.unclaimed_past(before).await?;
        if batch.is_empty() {
            return Ok(gone);
        }
        let plural = if batch.len() == 1 { "" } else { "s" };
        let detail = format!(
            "{} account{plural} nobody opened in {days} days",
            batch.len()
        );
        relay
            .modlog_put(&Entry {
                action: "unclaimed_expired",
                actor_name: "server",
                detail: &detail,
                ..Default::default()
            })
            .await?;
        let mut dropped = 0;
        for id in &batch {
            if relay.drop_unclaimed(*id).await? {
                dropped += 1;
            }
        }
        gone += dropped;
        // None went: each was taken meanwhile, and the next pass finds them gone from the list
        if dropped == 0 || batch.len() < SWEEP_BATCH {
            return Ok(gone);
        }
    }
}

/// `AdminOp::ImportRoles`, past `import::frame`. Each role is a plain group and, when it
/// could do anything, a twin. A delta moves badge, colour and order; the name stays, since
/// gates name groups by it. It never touches what a twin holds, and says if that differs.
pub(super) async fn roles(
    relay: &Relay,
    ctx: &Ctx,
    actor: Actor<'_>,
    run: i64,
    guild: i64,
    mut rows: Vec<ImportRole>,
) -> Result<AdminReply> {
    // The top ones first: what does not fit is the bottom of the list
    rows.sort_by_key(|r| std::cmp::Reverse(r.position));
    let ledger = relay.ledger(guild).await?;
    let in_order = relay.groups_in_order().await?;
    let mut groups: Vec<GroupInfo> = in_order.iter().map(|(r, _)| info_of(r)).collect();
    // A group with no place sorts after every group with one, so whoever has none gets
    // it first: the built-in groups stay on top
    let ours: HashSet<[u8; 16]> = ledger
        .plain
        .values()
        .chain(ledger.twin.values())
        .map(|r| r.0)
        .collect();
    let mut after = 0i64;
    for (role, _) in &in_order {
        if !ours.contains(&role.id.0) {
            relay.group_position_put(role.id, after).await?;
            after += 1;
        }
    }
    let held: HashMap<[u8; 16], Role> = in_order.into_iter().map(|(r, _)| (r.id.0, r)).collect();
    let deleted = relay.import_items(import::KIND_GROUP_DELETED).await?;
    let twin_deleted = relay.import_items(import::KIND_TWIN_DELETED).await?;
    let (mut made, mut updated) = (0u32, 0u32);
    let (mut skipped, mut power_changed) = (Vec::new(), Vec::new());
    for r in &rows {
        let said = clip(&r.name, 32);
        if r.dc_id == guild as u64 || !id_ok(r.dc_id) || deleted.contains_key(&(r.dc_id as i64)) {
            skipped.push(said);
            continue;
        }
        relay.ledger_take_up(r.dc_id, run).await?;
        let badge = badge_of(&r.name);
        let color = (r.color != 0).then_some(r.color);
        // In Discord's order, below all that was here
        let position = after + i64::from(u16::MAX) - i64::from(r.position.min(u32::from(u16::MAX)));
        let existing = ledger.plain.get(&r.dc_id).and_then(|id| held.get(&id.0));
        let (plain, name) = match existing {
            Some(role) => {
                if role.badge != badge {
                    relay
                        .store()
                        .update_role(role.id, &role.description, badge.as_deref())
                        .await?;
                }
                updated += 1;
                (role.id, role.name.clone())
            }
            None => {
                let form = RoleForm {
                    name: "",
                    description: "From Discord",
                    badge: badge.as_deref().unwrap_or(""),
                    scopes: &[],
                };
                let names = group_names(&group_base(&r.name, r.dc_id), r.dc_id);
                let Some((id, name)) =
                    make_group(relay, ctx, actor, form, &names, &mut groups).await?
                else {
                    skipped.push(said);
                    continue;
                };
                relay.ledger_put(id, r.dc_id, false, run).await?;
                made += 1;
                (id, name)
            }
        };
        relay.group_style_put(plain, color, r.hoist).await?;
        relay.group_position_put(plain, position).await?;

        let scopes: Vec<String> = discord::scopes_of(r.permissions)
            .into_iter()
            .map(String::from)
            .collect();
        match ledger.twin.get(&r.dc_id).and_then(|id| held.get(&id.0)) {
            Some(twin) => {
                // Discord never says Share history: an admin added it, and it is no change
                if super::without_share(&twin.scopes) != scopes {
                    power_changed.push(twin.name.clone());
                }
            }
            None if scopes.is_empty() => {}
            None if twin_deleted.contains_key(&(r.dc_id as i64)) => skipped.push(said),
            None => {
                let shown = badge.as_deref().unwrap_or("role");
                let description =
                    format!("Held back for the owner's OK: what Discord's {shown} could do");
                let form = RoleForm {
                    name: "",
                    description: &description,
                    badge: "",
                    scopes: &scopes,
                };
                let names = twin_names(&name, r.dc_id);
                match make_group(relay, ctx, actor, form, &names, &mut groups).await? {
                    Some((id, _)) => {
                        relay.ledger_put(id, r.dc_id, true, run).await?;
                        // No section: a row shows the plain group
                        relay.group_style_put(id, None, false).await?;
                        made += 1;
                    }
                    None => skipped.push(said),
                }
            }
        }
    }
    load(relay).await?;
    Ok(AdminReply::ImportRolesDone {
        made,
        updated,
        skipped,
        power_changed,
    })
}

/// The first of `names` not taken, as long as the groups' list still fits one frame.
/// `None`: the role is left out, and the owner told. A gate naming it loses those people:
/// narrower, never wider.
async fn make_group(
    relay: &Relay,
    ctx: &Ctx,
    actor: Actor<'_>,
    form: RoleForm<'_>,
    names: &[String],
    groups: &mut Vec<GroupInfo>,
) -> Result<Option<(AccountId, String)>> {
    for name in names {
        let info = GroupInfo {
            name: name.clone(),
            description: form.description.to_string(),
            badge: form.badge.to_string(),
            scopes: form.scopes.to_vec(),
            builtin: false,
        };
        groups.push(info);
        if !roles_fit(groups) {
            groups.pop();
            return Ok(None);
        }
        let this = RoleForm { name, ..form };
        match relay.accounts.create_role(ctx, actor, this).await {
            Ok(id) => return Ok(Some((id, name.clone()))),
            Err(Error::RoleTaken) => {
                groups.pop();
                if let Some(id) = relay
                    .stopped_group(name, &RoleForm { name, ..form })
                    .await?
                {
                    return Ok(Some((id, name.clone())));
                }
            }
            Err(e) => {
                groups.pop();
                return Err(anyhow!("making a group from a role: {}", e.message()));
            }
        }
    }
    Ok(None)
}

/// `AdminOp::ImportMembers`, past `import::frame`.
pub(super) async fn members(
    relay: &Relay,
    by: AccountId,
    run: i64,
    guild: i64,
    rows: &[ImportMember],
) -> Result<AdminReply> {
    let kind = Kind::Discord.credential_kind();
    let mut ledger = relay.ledger(guild).await?;
    // Members only ever get a group holding nothing over anyone. One that has come to hold
    // more, past `AdminOp::GroupSave`'s refusal, is for the owner to give
    let no_power: HashSet<[u8; 16]> = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .filter(|r| super::no_power_over_anyone(&r.scopes))
        .map(|r| r.id.0)
        .collect();
    ledger.plain.retain(|_, role| no_power.contains(&role.0));
    let (mut made, mut updated, mut left_out) = (0u32, 0u32, 0u32);
    let (mut nicknames_dropped, mut unlinked, mut kept_power) = (0u32, 0u32, 0u32);
    let mut failed = Vec::new();
    for m in rows {
        let said = || clip(&m.username, 32);
        let dc = m.dc_id as i64;
        if relay.excluded_own(dc).await?.is_some() {
            left_out += 1;
            continue;
        }
        let joined = (m.joined_at != 0).then_some(m.joined_at);
        let ext_id = m.dc_id.to_string();
        let mut cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
        let mut row = relay.place_of(dc).await?;
        if cred.is_none() && row.is_none() {
            match relay
                .make_account(m.dc_id, &m.username, joined, run, false)
                .await?
            {
                Made::Account => made += 1,
                Made::NoName => {
                    failed.push(said());
                    continue;
                }
                // Theirs now: as someone who had linked it already
                Made::Lost => {}
                Made::Opened(_) => {
                    unlinked += 1;
                    continue;
                }
            }
            cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
            row = relay.place_of(dc).await?;
        } else {
            updated += 1;
        }
        let account = match (cred, row) {
            // Theirs may differ from the row only if someone unlinked and linked again
            (Some(c), Some((account, banned, claimed_at))) => {
                if banned {
                    failed.push(said());
                    continue;
                }
                let open = claimed_at.is_none() && account_of(&account) == Some(c.user_id);
                Some((c.user_id, open))
            }
            // An account here had linked it already: that counts as opened, and keeps its name
            (Some(c), None) => {
                let user = relay.store().user_by_id(c.user_id).await?;
                let Some(user) = user.filter(|u| u.status == UserStatus::Active) else {
                    failed.push(said());
                    continue;
                };
                relay
                    .place_put(
                        c.user_id,
                        dc,
                        run,
                        false,
                        joined,
                        util::now(),
                        Some(user.created_at),
                    )
                    .await?;
                Some((c.user_id, false))
            }
            // They took it off on purpose: never linked again
            (None, Some((_, _, Some(_)))) => {
                unlinked += 1;
                None
            }
            // A run that died between the row and the credential
            (None, Some((account, banned, None))) => {
                let Some(id) = account_of(&account) else {
                    failed.push(said());
                    continue;
                };
                if !relay.discord_link(id, m.dc_id, &m.username).await? {
                    failed.push(said());
                    continue;
                }
                (!banned).then_some((id, true))
            }
            (None, None) => {
                failed.push(said());
                None
            }
        };
        let Some((account, open)) = account else {
            continue;
        };
        if open {
            db!(relay.store(), pool => {
                sqlx::query("UPDATE voipc_placeholders SET joined_at = $1 WHERE account = $2")
                    .bind(joined)
                    .bind(&account.0[..])
                    .execute(pool)
                    .await?;
            });
            let Some(user) = relay.store().user_by_id(account).await? else {
                continue;
            };
            match relay.display_name_ok(&user, &m.shown_as).await {
                Ok(name) => relay.profile_name_put(account, name.as_deref()).await?,
                Err(_) => nicknames_dropped += 1,
            }
        }
        kept_power += groups_of(relay, &ledger, by, account, &m.roles).await?;
    }
    Ok(AdminReply::ImportMembersDone {
        made,
        updated,
        left_out,
        nicknames_dropped,
        unlinked,
        kept_power,
        failed,
    })
}

/// Plain groups follow Discord both ways, for what this guild made: gates must. A twin
/// waits for the owner. One they hold already stays, whatever Discord says now: a hijacked
/// Discord admin stripping roles before a routine delta must not demote every moderator.
/// Returns how many they kept that way.
async fn groups_of(
    relay: &Relay,
    ledger: &Ledger,
    by: AccountId,
    account: AccountId,
    discord_roles: &[u64],
) -> Result<u32> {
    let holds: HashSet<u64> = discord_roles.iter().copied().collect();
    let now = relay.store().user_roles(account).await?;
    let held: HashSet<[u8; 16]> = now.iter().map(|r| r.id.0).collect();
    for dc_role in &holds {
        if let Some(plain) = ledger.plain.get(dc_role) {
            if !held.contains(&plain.0) {
                relay.store().grant_role(account, *plain, Some(by)).await?;
            }
        }
        if let Some(twin) = ledger.twin.get(dc_role) {
            if !held.contains(&twin.0) {
                relay.waiting_put(account, *twin).await?;
            }
        }
    }
    let mut kept = 0;
    for role in &now {
        match ledger.of.get(&role.id).copied() {
            Some((dc_role, false)) if !holds.contains(&dc_role) => {
                relay
                    .store()
                    .revoke_role(account, role.id)
                    .await
                    .map_err(|e| anyhow!("taking a plain group away: {e:?}"))?;
            }
            Some((dc_role, true)) if !holds.contains(&dc_role) => kept += 1,
            _ => {}
        }
    }
    for role in relay.waiting_roles(account).await? {
        if matches!(ledger.of.get(&role), Some((dc_role, true)) if !holds.contains(dc_role)) {
            relay.waiting_drop(account, role).await?;
        }
    }
    Ok(kept)
}

/// `AdminOp::ImportBans`, past `import::frame`. An import never acts on someone who has
/// opened an account: those are named, and the owner bans by name if they mean it. A
/// lifted ban stays lifted, since a lift leaves the id on the excluded list; someone's own
/// exclusion (they deleted their account) does not stop a ban, until one was lifted for them
/// (`lifted`, W1-31).
pub(super) async fn bans(
    relay: &Relay,
    ctx: &Ctx,
    run: i64,
    rows: &[ImportBan],
) -> Result<AdminReply> {
    let kind = Kind::Discord.credential_kind();
    let (mut made, mut converted) = (0u32, 0u32);
    let (mut claimed, mut names_kept) = (Vec::new(), Vec::new());
    for b in rows {
        let dc = b.dc_id as i64;
        if relay.ban_lifted(dc).await? {
            continue;
        }
        let ext_id = b.dc_id.to_string();
        let cred = relay.store().credential(&kind, ext_id.as_bytes()).await?;
        let place = relay.place_of(dc).await?;
        let handle = format!("dc-{}", b.dc_id);
        match (cred, place) {
            (None, None) => {
                match relay
                    .make_account(b.dc_id, &handle, None, run, true)
                    .await?
                {
                    Made::Account => made += 1,
                    Made::NoName | Made::Lost => claimed.push(handle),
                    Made::Opened(name) => claimed.push(name),
                }
            }
            (cred, Some((account, banned, None))) => {
                let Some(id) = account_of(&account) else {
                    continue;
                };
                // `claim` waits for this: a vault is bound to the name it was made under
                let _one = relay.claiming.lock().await;
                if !banned {
                    // Opened this instant: left alone, and the next run names them
                    if relay.identity(id).await?.is_some() {
                        continue;
                    }
                    relay
                        .store()
                        .set_status(id, UserStatus::Disabled)
                        .await
                        .map_err(|e| anyhow!("disabling a banned account: {e:?}"))?;
                    db!(relay.store(), pool => {
                        // This run's now, so that undoing it undoes this too
                        sqlx::query("UPDATE voipc_placeholders SET banned = $1, import_id = $2 WHERE account = $3")
                            .bind(true)
                            .bind(run)
                            .bind(&id.0[..])
                            .execute(pool)
                            .await?;
                        sqlx::query("DELETE FROM voipc_power_waiting WHERE account = $1")
                            .bind(&id.0[..])
                            .execute(pool)
                            .await?;
                    });
                    converted += 1;
                }
                // The name after the mark, and again on a later run while it is not yet a
                // banned one's: stopped in between, a run left the real name squatted on a
                // banned row, which the mark then skipped (W2-23)
                let user = relay.store().user_by_id(id).await?;
                let names = relay.banned_names(b.dc_id);
                if !user.as_ref().is_some_and(|u| names.contains(&u.username)) {
                    relay.profile_name_put(id, None).await?;
                    if !relay.banned_rename(ctx, id, b.dc_id).await? {
                        names_kept.extend(user.map(|u| u.username));
                    }
                }
                if cred.is_none() {
                    relay.discord_link(id, b.dc_id, &handle).await?;
                }
            }
            (cred, place) => {
                let id = cred
                    .map(|c| c.user_id)
                    .or_else(|| place.and_then(|(account, _, _)| account_of(&account)));
                let name = match id {
                    Some(id) => relay.store().user_by_id(id).await?.map(|u| u.username),
                    None => None,
                };
                claimed.push(name.unwrap_or(handle));
            }
        }
    }
    Ok(AdminReply::ImportBansDone {
        made,
        converted,
        claimed,
        names_kept,
    })
}

/// Why a name of the move's shape is refused, to anyone, whoever holds one.
pub(crate) const KEPT_FOR_THE_MOVE: &str =
    "Names like dc-<number> are kept for accounts moved from Discord: pick another.";

/// `dc-` and a digit: the move's own names (`names_for`, `banned_names`). Nobody else takes
/// one, as a guest, at sign-up or as a display name, whether or not such an account exists:
/// an answer that turned on that would tell anyone who knows a Discord id that it was banned
/// there (W1-30). A look-alike in another script is checked by its ASCII spelling.
pub(crate) fn kept_for_the_move(name: &str) -> bool {
    let name = name.trim().as_bytes();
    name.len() > 3 && name[..3].eq_ignore_ascii_case(b"dc-") && name[3].is_ascii_digit()
}

/// What refuses `AdminOp::MoveExclude`, ahead of its code. Someone who opened their account
/// can delete it themselves, and someone who did that stays out: nobody may let them back. A
/// ban by name here holds the account, name and Discord id with it, which leaving out would
/// then keep while saying done (W1-32): the ban is lifted first, on purpose.
pub(super) async fn exclude_refusal(
    relay: &Relay,
    dc_id: i64,
    on: bool,
) -> Result<Option<&'static str>> {
    if on {
        let place = relay.place_of(dc_id).await?;
        if matches!(place, Some((_, _, Some(_)))) {
            return Ok(Some(
                "They have opened their account: they can delete it themselves.",
            ));
        }
        if let Some((account, _, None)) = place {
            let banned: Option<i64> = db!(relay.store(), pool => {
                sqlx::query_scalar("SELECT id FROM voipc_bans WHERE account = $1")
                    .bind(&account)
                    .fetch_optional(pool)
                    .await?
            });
            if banned.is_some() {
                return Ok(Some(
                    "They are banned here by name, and the ban holds their account. Lift it under Bans first, then leave them out.",
                ));
            }
        }
    } else if relay.excluded_own(dc_id).await? == Some(true) {
        return Ok(Some(
            "They deleted their account themselves: nobody can let them back in.",
        ));
    }
    Ok(None)
}

/// `AdminOp::MoveExclude`, past its code. The log's row first, naming nobody: it outlives the
/// person, and the point of being left out is not being named. Holding (`erase` off) makes no
/// account and leaves their posts; leaving out takes those for good. Letting someone back in
/// after that leaves it so, by a wish up to now: their new posts come, the old ones never.
pub(super) async fn exclude(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    dc_id: i64,
    on: bool,
    erase: bool,
) -> Result<AccountReply> {
    let held = db!(relay.store(), pool => {
        sqlx::query_scalar::<_, bool>("SELECT erase FROM voipc_import_excluded WHERE dc_id = $1")
            .bind(dc_id)
            .fetch_optional(pool)
            .await?
    });
    if !on && held.is_none() {
        return excluded_page(relay, 0).await;
    }
    let row = Entry {
        action: if on {
            "import_exclude"
        } else {
            "import_include"
        },
        detail: "one member",
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping someone's leaving out: {e:#}");
        return Ok(refused("Admin", "That could not be kept."));
    }
    let now = util::now();
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        if on {
            sqlx::query(
                // On someone who deleted their own account, holding is all a lift can be: it
                // stays lifted (W1-31)
                "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (dc_id) DO UPDATE SET erase = voipc_import_excluded.erase OR excluded.erase,
                   lifted = voipc_import_excluded.lifted
                     OR (voipc_import_excluded.own AND NOT excluded.erase)",
            )
            .bind(dc_id)
            .bind(false)
            .bind(erase)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query("DELETE FROM voipc_import_excluded WHERE dc_id = $1")
                .bind(dc_id)
                .execute(&mut *tx)
                .await?;
            if held == Some(true) {
                sqlx::query(archive::WISH_UP)
                    .bind(dc_id)
                    .bind(0i64)
                    .bind(0i64)
                    .bind(discord::snowflake_floor(log::now_ms()))
                    .bind(true)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
    });
    if on {
        if let Some(id) = relay
            .place_of(dc_id)
            .await?
            .and_then(|(account, _, _)| account_of(&account))
        {
            relay.drop_unclaimed(id).await?;
        }
    }
    relay.archive_changed().await?;
    excluded_page(relay, 0).await
}

/// `AdminOp::MoveExcluded`: by id, past `after`.
pub(super) async fn excluded_page(relay: &Relay, after: i64) -> Result<AccountReply> {
    let mut rows: Vec<(i64, bool, bool, i64)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT CAST(dc_id AS BIGINT), own, erase, CAST(at AS BIGINT) FROM voipc_import_excluded
             WHERE dc_id > $1 ORDER BY dc_id LIMIT $2",
        )
        .bind(after)
        .bind(EXCLUDED_PAGE + 1)
        .fetch_all(pool)
        .await?
    });
    let more = rows.len() as i64 > EXCLUDED_PAGE;
    rows.truncate(EXCLUDED_PAGE as usize);
    Ok(AccountReply::Admin(AdminReply::MoveExcluded {
        ids: rows
            .into_iter()
            .map(|(id, own, erase, at)| (id.to_string(), own, erase, at))
            .collect(),
        more,
    }))
}

/// `%`, `_` and the escape itself are plain characters in a search box.
fn like_pattern(search: &str) -> String {
    let mut pattern = String::from("%");
    for c in search.trim().to_lowercase().chars() {
        if matches!(c, '!' | '%' | '_') {
            pattern.push('!');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// A page of one of `accounts_query!`'s pairs of statements, with the total.
async fn account_rows(
    relay: &Relay,
    (select, count): (&'static str, &'static str),
    search: &str,
    offset: u32,
) -> Result<(Vec<AccountRow>, i64)> {
    let like = like_pattern(search);
    Ok(db!(relay.store(), pool => {
        (
            sqlx::query_as(select)
                .bind(&like)
                .bind(ACCOUNTS_PAGE)
                .bind(i64::from(offset))
                .fetch_all(pool)
                .await?,
            sqlx::query_scalar(count).bind(&like).fetch_one(pool).await?,
        )
    }))
}

/// `AdminOp::MoveAccounts`: a Discord id goes only to `star`, and so does who was banned there,
/// by the mark and never by the name. `AdminUser` and its op stay as they are, which would need
/// a row for every older protocol.
pub(super) async fn move_accounts(
    relay: &Relay,
    star: bool,
    search: String,
    offset: u32,
    filter: MoveFilter,
) -> Result<AccountReply> {
    let statements = match (filter, star) {
        (MoveFilter::Banned, false) => {
            return Ok(refused(
                "Admin",
                "Only an admin may see who was banned on Discord.",
            ));
        }
        (MoveFilter::All, true) => accounts_query!(""),
        (MoveFilter::All, false) => accounts_query!("AND (p.banned IS NULL OR p.banned = FALSE)"),
        (MoveFilter::Waiting, _) => {
            accounts_query!("AND p.claimed_at IS NULL AND p.banned = FALSE")
        }
        (MoveFilter::Claimed, _) => accounts_query!("AND p.claimed_at IS NOT NULL"),
        (MoveFilter::Banned, true) => accounts_query!("AND p.banned = TRUE"),
    };
    let (rows, total) = account_rows(relay, statements, &search, offset).await?;
    let wait = i64::from(relay.unclaimed_days).saturating_mul(86_400);
    let rows = rows
        .into_iter()
        .filter_map(
            |(id, name, totp, created_at, dc_id, banned, claimed, imported)| {
                let state = match (dc_id, banned, claimed) {
                    (None, _, _) => MoveState::NotImported,
                    (_, Some(true), _) => MoveState::Banned,
                    (_, _, Some(_)) => MoveState::Claimed,
                    _ => MoveState::Waiting,
                };
                let expires_at = match (state, imported) {
                    (MoveState::Waiting, Some(at)) if wait > 0 => at.saturating_add(wait),
                    _ => 0,
                };
                Some(MoveAccount {
                    user: AdminUser {
                        id: account_of(&id)?.0,
                        name,
                        totp,
                        created_at,
                    },
                    state,
                    dc_id: dc_id
                        .filter(|_| star)
                        .map(|d| d.to_string())
                        .unwrap_or_default(),
                    expires_at,
                })
            },
        )
        .collect();
    Ok(AccountReply::Admin(AdminReply::MoveAccounts {
        search,
        offset,
        filter,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        rows,
    }))
}

/// `AdminOp::Users` past `*`: the list less those banned on Discord. What is typed looks at the
/// name only, as `move_accounts` does: this app asks that op, and only an older one asks this.
pub(super) async fn users_page(relay: &Relay, search: String, offset: u32) -> Result<AccountReply> {
    let statements = accounts_query!("AND (p.banned IS NULL OR p.banned = FALSE)");
    let (rows, total) = account_rows(relay, statements, &search, offset).await?;
    Ok(AccountReply::Admin(AdminReply::Users {
        search,
        offset,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        users: rows
            .into_iter()
            .filter_map(|(id, name, totp, created_at, ..)| {
                Some(AdminUser {
                    id: account_of(&id)?.0,
                    name,
                    totp,
                    created_at,
                })
            })
            .collect(),
    }))
}

/// `AdminOp::GroupMembers` past `*`: a banned row holds `user` and keeps its plain groups.
/// l4f has said the group exists and that this may be read.
pub(super) async fn members_not_banned(
    relay: &Relay,
    group: &str,
    offset: u32,
) -> Result<(Vec<AdminUser>, i64)> {
    let group = group.trim().to_ascii_lowercase();
    let Some(role) = relay.store().role_by_name(&group).await? else {
        return Ok((Vec::new(), 0));
    };
    type MemberRow = (Vec<u8>, String, bool, i64);
    let (rows, total): (Vec<MemberRow>, i64) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT u.id, u.username, u.totp_enc IS NOT NULL, CAST(u.created_at AS BIGINT)
                 FROM acct_users u
                 JOIN acct_user_roles ur ON ur.user_id = u.id
                 LEFT JOIN voipc_placeholders p ON p.account = u.id
                 WHERE ur.role_id = $1 AND (p.banned IS NULL OR p.banned = FALSE)
                 ORDER BY u.username LIMIT $2 OFFSET $3",
            )
            .bind(&role.id.0[..])
            .bind(ACCOUNTS_PAGE)
            .bind(i64::from(offset))
            .fetch_all(pool)
            .await?,
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT)
                 FROM acct_user_roles ur
                 LEFT JOIN voipc_placeholders p ON p.account = ur.user_id
                 WHERE ur.role_id = $1 AND (p.banned IS NULL OR p.banned = FALSE)",
            )
            .bind(&role.id.0[..])
            .fetch_one(pool)
            .await?,
        )
    });
    let users = rows
        .into_iter()
        .filter_map(|(id, name, totp, created_at)| {
            Some(AdminUser {
                id: account_of(&id)?.0,
                name,
                totp,
                created_at,
            })
        })
        .collect();
    Ok((users, total))
}

/// `AdminOp::MoveStatus`: what the dashboard shows, the newest runs first.
pub(super) async fn move_status(relay: &Relay) -> Result<AccountReply> {
    let ((claimed, waiting, banned), power_waiting, excluded, runs): (
        (i64, i64, i64),
        i64,
        i64,
        Vec<RunRow>,
    ) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT CAST(COALESCE(SUM(CASE WHEN claimed_at IS NOT NULL THEN 1 ELSE 0 END), 0) AS BIGINT),
                        CAST(COALESCE(SUM(CASE WHEN claimed_at IS NULL AND banned = FALSE THEN 1 ELSE 0 END), 0) AS BIGINT),
                        CAST(COALESCE(SUM(CASE WHEN claimed_at IS NULL AND banned = TRUE THEN 1 ELSE 0 END), 0) AS BIGINT)
                 FROM voipc_placeholders",
            )
            .fetch_one(pool)
            .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting")
                .fetch_one(pool)
                .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded")
                .fetch_one(pool)
                .await?,
            sqlx::query_as(
                "SELECT CAST(i.id AS BIGINT), CAST(i.guild_id AS BIGINT), i.by_name,
                        CAST(i.started_at AS BIGINT), CAST(i.finished_at AS BIGINT),
                        CAST(i.undone_at AS BIGINT),
                        CAST((SELECT COUNT(*) FROM voipc_placeholders p
                               WHERE p.import_id = i.id AND p.banned = FALSE) AS BIGINT),
                        CAST((SELECT COUNT(*) FROM voipc_import_groups g
                               WHERE g.import_id = i.id AND g.power = FALSE) AS BIGINT),
                        CAST(CASE WHEN i.undone_at IS NOT NULL
                                   AND (i.archive_done_at IS NULL
                                        OR EXISTS (SELECT 1 FROM voipc_import_items t WHERE t.import_id = i.id))
                             THEN 1 ELSE 0 END AS BIGINT)
                 FROM voipc_imports i ORDER BY i.id DESC LIMIT $1",
            )
            .bind(RUNS_SHOWN)
            .fetch_all(pool)
            .await?,
        )
    });
    let n = |v: i64| v.clamp(0, i64::from(u32::MAX)) as u32;
    Ok(AccountReply::Admin(AdminReply::MoveStatus {
        claimed: n(claimed),
        waiting: n(waiting),
        banned: n(banned),
        power_waiting: n(power_waiting),
        excluded: n(excluded),
        unclaimed_days: relay.unclaimed_days,
        runs: runs
            .into_iter()
            .map(
                |(
                    id,
                    guild,
                    by,
                    started_at,
                    finished_at,
                    undone_at,
                    accounts,
                    groups,
                    clearing,
                )| {
                    MoveRun {
                        id,
                        guild_id: guild.to_string(),
                        by,
                        started_at,
                        finished_at,
                        undone_at,
                        accounts: n(accounts),
                        groups: n(groups),
                        clearing: clearing != 0,
                    }
                },
            )
            .collect(),
    }))
}

/// `AdminOp::PowerWaiting`: who has opened their account first, then by name.
pub(super) async fn waiting_page(relay: &Relay, offset: u32) -> Result<AccountReply> {
    let (rows, total): (Vec<WaitRow>, i64) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT w.account, u.username, w.role,
                        CAST(CASE WHEN i.account IS NOT NULL AND (p.account IS NULL OR p.claimed_at IS NOT NULL)
                                  THEN 1 ELSE 0 END AS BIGINT) AS opened
                 FROM voipc_power_waiting w
                 JOIN acct_users u ON u.id = w.account
                 LEFT JOIN voipc_placeholders p ON p.account = w.account
                 LEFT JOIN voipc_identity i ON i.account = w.account
                 ORDER BY opened DESC, u.username, w.role LIMIT $1 OFFSET $2",
            )
            .bind(POWER_PAGE)
            .bind(i64::from(offset))
            .fetch_all(pool)
            .await?,
            sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting")
                .fetch_one(pool)
                .await?,
        )
    });
    let roles: HashMap<[u8; 16], Role> = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .map(|r| (r.id.0, r))
        .collect();
    // What the twin's plain group shows, since a twin has no badge of its own
    let siblings: Vec<(Vec<u8>, Vec<u8>)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT t.role, z.role FROM voipc_import_groups t
             JOIN voipc_import_groups z ON z.dc_role_id = t.dc_role_id AND z.power = $1
             WHERE t.power = $2",
        )
        .bind(false)
        .bind(true)
        .fetch_all(pool)
        .await?
    });
    let badge_of_twin = |twin: &[u8]| {
        siblings
            .iter()
            .find(|(t, _)| t == twin)
            .and_then(|(_, z)| <[u8; 16]>::try_from(z.as_slice()).ok())
            .and_then(|z| roles.get(&z))
            .and_then(|z| z.badge.clone())
    };
    let rows = rows
        .into_iter()
        .filter_map(|(account, name, role, opened)| {
            let id: [u8; 16] = role.as_slice().try_into().ok()?;
            let twin = roles.get(&id)?;
            Some(PowerRow {
                account: account.as_slice().try_into().ok()?,
                name,
                claimed: opened == 1,
                group: twin.name.clone(),
                badge: badge_of_twin(&role)
                    .or_else(|| twin.badge.clone())
                    .unwrap_or_default(),
                scopes: twin.scopes.clone(),
            })
        })
        .collect();
    Ok(AccountReply::Admin(AdminReply::PowerWaiting {
        offset,
        total: total.clamp(0, i64::from(u32::MAX)) as u32,
        rows,
    }))
}

/// Whether a frame's rows are of a size and shape this takes at all. Refused whole.
pub(super) fn members_ok(rows: &[ImportMember]) -> bool {
    rows.len() <= IMPORT_FRAME_ROWS
        && rows
            .iter()
            .all(|m| id_ok(m.dc_id) && m.roles.len() <= MEMBER_ROLES)
}

pub(super) fn bans_ok(rows: &[ImportBan]) -> bool {
    rows.len() <= IMPORT_FRAME_ROWS && rows.iter().all(|b| id_ok(b.dc_id))
}

/// `Host::export`'s entry: what the move holds on an account, with the id in decimal, as
/// everything reaching a page has it. None: nothing.
pub(super) async fn discord_member(
    store: &Store,
    user: AccountId,
) -> sqlx::Result<Option<serde_json::Value>> {
    let row: Option<(i64, Option<i64>, i64, Option<i64>)> = db!(store, pool => {
        sqlx::query_as(
            "SELECT CAST(dc_id AS BIGINT), CAST(joined_at AS BIGINT), CAST(imported_at AS BIGINT),
                    CAST(claimed_at AS BIGINT)
             FROM voipc_placeholders WHERE account = $1",
        )
        .bind(&user.0[..])
        .fetch_optional(pool)
        .await
    })?;
    Ok(row.map(|(dc_id, joined_at, imported_at, claimed_at)| {
        serde_json::json!({
            "dc_id": dc_id.to_string(),
            "joined_at": joined_at,
            "imported_at": imported_at,
            "claimed_at": claimed_at,
        })
    }))
}

#[cfg(test)]
mod tests;
