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
use voipc_protocol::codec::encode_server_msg;
use voipc_protocol::discord;
use voipc_protocol::messages::{AccountReply, AdminReply, ServerMessage};
use voipc_protocol::types::{
    AdminUser, GroupInfo, ImportBan, ImportMember, ImportRole, MoveAccount, MoveFilter, MoveRun,
    MoveState, PowerRow, VaultBlob, IMPORT_FRAME_ROWS,
};

use super::modlog::{clip, Entry};
use super::relay::SLOT_LEN;
use super::{log, refused, Relay};

pub mod dashboard;
pub mod frames;
pub mod left_out;
/// Accounts one pass of the sweep takes, under one row in the log.
const SWEEP_BATCH: usize = 200;
/// The groups' list goes in one frame: a group past this is left out and named.
const GROUPS_BYTES: usize = 60 * 1024;
/// A group's name never gets a built-in's, whatever the role is called.
const BUILT_IN: [&str; 3] = ["admin", "user", "moderator"];
/// `item.identity` as a real vault has it: `0x02 | dek_id(8) | iv(12) |` the sealed
/// identity key pair. A test holds this to `voipc_crypto::account::Vault`.
pub const ITEM_IDENTITY_LEN: usize = 1 + 8 + 12 + 2 + 8 + 69 + 16;

type Place = (Vec<u8>, bool, Option<i64>);
type GroupRow = (Vec<u8>, i64, bool);

/// A Discord id that fits the BIGINT columns: snowflakes do until 2084.
pub fn id_ok(id: u64) -> bool {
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
pub fn group_names(base: &str, dc_id: u64) -> Vec<String> {
    let other = format!("{}-{}", first(base, 19), tail(dc_id, 6));
    if BUILT_IN.contains(&base) {
        vec![other]
    } else {
        vec![base.to_string(), other]
    }
}

pub fn twin_names(group: &str, dc_id: u64) -> Vec<String> {
    vec![
        format!("{group}-power"),
        format!("{}-{}-power", first(group, 19), tail(dc_id, 6)),
    ]
}

/// A role's name as a badge: `None` if it could not show as one.
pub fn badge_of(name: &str) -> Option<String> {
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

pub fn account_of(bytes: &[u8]) -> Option<AccountId> {
    bytes.try_into().ok().map(AccountId)
}

/// The groups one guild's roles made: by Discord's id, the plain one and the twin.
#[derive(Default)]
pub struct Ledger {
    pub plain: HashMap<u64, AccountId>,
    pub twin: HashMap<u64, AccountId>,
    /// What a role is to this guild: Discord's id, and whether it is a twin.
    pub of: HashMap<AccountId, (u64, bool)>,
}

/// What making an account came to.
pub enum Made {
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
    pub fn placeholder_id(&self, dc_id: u64) -> AccountId {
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
    pub async fn banned_rename(&self, ctx: &Ctx, id: AccountId, dc_id: u64) -> Result<bool> {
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
    pub async fn placeholder_dc_id(&self, id: AccountId) -> Result<Option<i64>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar("SELECT CAST(dc_id AS BIGINT) FROM voipc_placeholders WHERE account = $1")
                .bind(&id.0[..])
                .fetch_optional(pool)
                .await?
        }))
    }

    /// A group's row in the ledger, while its run stands: (Discord's role, a twin, the run).
    pub async fn group_ledger_row(&self, name: &str) -> Result<Option<(i64, bool, i64)>> {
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
    pub async fn group_deleted_here(&self, row: (i64, bool, i64)) -> Result<()> {
        let (dc_role, twin, run) = row;
        let kind = if twin {
            crate::import::KIND_TWIN_DELETED
        } else {
            crate::import::KIND_GROUP_DELETED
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
    pub async fn placeholder_open(&self, id: AccountId) -> Result<bool> {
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
    pub async fn banned_place(&self, id: AccountId) -> Result<bool> {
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
    pub async fn claim_done(&self, user: AccountId, key: &[u8]) -> Result<()> {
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
    pub async fn placeholder_rename(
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
        // Refused alike whether such an account is here or not, as at every other door
        if kept_for_the_move(name) {
            return Ok(Err(KEPT_FOR_THE_MOVE.into()));
        }
        match self.accounts.rename_as_host(ctx, id, name).await {
            Ok(new) => Ok(Ok(new)),
            Err(e @ (Error::UsernameTaken | Error::Invalid(_))) => Ok(Err(e.message().to_string())),
            Err(e) => Err(e.message().to_string()),
        }
    }

    /// The account of a Discord id the move has made a row for.
    pub async fn place_of(&self, dc_id: i64) -> Result<Option<Place>> {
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
    pub async fn excluded_own(&self, dc_id: i64) -> Result<Option<bool>> {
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
    pub async fn discord_link(&self, id: AccountId, dc_id: u64, handle: &str) -> Result<bool> {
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
    pub async fn make_account(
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
    pub async fn drop_unclaimed(&self, id: AccountId) -> Result<bool> {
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

    pub async fn ledger(&self, guild: i64) -> Result<Ledger> {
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
    pub async fn zero_group_of(&self, dc_role: u64) -> Result<Option<String>> {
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
    pub async fn group_save_fits(&self, create: bool, group: &GroupInfo) -> Result<bool> {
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
    pub async fn ledger_take_up(&self, dc_role: u64, run: i64) -> Result<()> {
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

    pub async fn waiting_drop(&self, account: AccountId, role: AccountId) -> Result<()> {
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
    pub async fn waiting_row(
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
    pub async fn hold_power(&self, id: AccountId) -> Result<()> {
        if self.placeholder_dc_id(id).await?.is_none() {
            return Ok(());
        }
        let mut held: Vec<Role> = self.store().user_roles(id).await?;
        held.retain(|r| !super::scopes::no_power_over_anyone(&r.scopes) && r.name != "user");
        // `*` first: a last-admin refusal then comes before anything has changed
        held.sort_by_key(|r| !super::scopes::is_star(&r.scopes));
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
    pub async fn power_back_to_waiting(&self, id: AccountId) -> Result<()> {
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
    pub fn decoy_blobs(&self, user: AccountId) -> Vec<VaultBlob> {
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

    /// Whether such an account's `Reset` says it has two-factor codes: one in four does, the
    /// same ones at every ask, so that codes do not tell an account somebody opened.
    pub fn decoy_codes(&self, user: AccountId) -> bool {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &self.placeholder_key);
        let mut ctx = ring::hmac::Context::with_key(&key);
        ctx.update(&user.0);
        ctx.update(b"codes");
        ctx.sign().as_ref()[0] < 64
    }

    /// The accounts past `imported_at <= before`. The clock is the first import's: a
    /// delta does not restart it.
    pub async fn unclaimed_past(&self, before: i64) -> Result<Vec<AccountId>> {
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

/// Why a name of the move's shape is refused, to anyone, whoever holds one.
pub const KEPT_FOR_THE_MOVE: &str =
    "Names like dc-<number> are kept for accounts moved from Discord: pick another.";

/// `dc-` and a digit: the move's own names (`names_for`, `banned_names`). Nobody else takes
/// one, as a guest, at sign-up or as a display name, whether or not such an account exists:
/// an answer that turned on that would tell anyone who knows a Discord id that it was banned
/// there (W1-30). A look-alike in another script is checked by its ASCII spelling.
pub fn kept_for_the_move(name: &str) -> bool {
    let name = name.trim().as_bytes();
    name.len() > 3 && name[..3].eq_ignore_ascii_case(b"dc-") && name[3].is_ascii_digit()
}

/// `Host::export`'s entry: what the move holds on an account, with the id in decimal, as
/// everything reaching a page has it. None: nothing.
pub async fn discord_member(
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
