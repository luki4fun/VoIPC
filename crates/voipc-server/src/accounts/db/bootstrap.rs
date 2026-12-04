//! Opening the accounts database: its configuration and key file, migrations, file
//! permissions, the relay's id, backups, and the moderator group a new database starts with.

use anyhow::{anyhow, bail, Context, Result};
use l4f_accounts::keys::Keys;
use l4f_accounts::service::Config;
use l4f_accounts::store::{Store, StoreConn};
use l4f_accounts::IpMode;
use tracing::{info, warn};

use super::config::{AccountsConfig, RegistrationMode};
use super::scopes::{
    HIDE, MODERATE_BECAME, MODERATE_WAS, MODERATOR, MODERATOR_SAID, MODERATOR_SAYS, MODLOG,
    REPORTS, RESTRICT, SHARE_HISTORY,
};

use std::io::Write;
use std::path::Path;

/// A copy of a SQLite accounts database at `path`, a new file private from
/// the start; safe while the relay runs (`VACUUM INTO`). Postgres has pg_dump.
pub async fn sqlite_backup(store: &Store, path: &std::path::Path) -> Result<()> {
    let Store::Lite(b) = store else {
        bail!("this is Postgres: back it up with pg_dump");
    };
    // Made empty and private first: SQLite copies into an empty file
    create_private(path, &[]).with_context(|| format!("creating {}", path.display()))?;
    let to = path.to_string_lossy();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "VACUUM INTO '{}'",
        to.replace('\'', "''")
    )))
    .execute(&b.0)
    .await
    .with_context(|| format!("backing up to {to}"))?;
    owner_only(path).with_context(|| format!("making {to} readable by this user only"))
}

/// The relay's own tables, under l4f's boot lock and in its own bookkeeping
/// table, so two boots never interleave and l4f's checksums never see ours.
pub(in super::super) async fn migrate_relay(store: &Store) -> Result<()> {
    fn ours(mut m: sqlx::migrate::Migrator) -> sqlx::migrate::Migrator {
        m.dangerous_set_table_name("voipc_migrations");
        m.set_locking(false);
        m
    }
    // What ran is said: an upgrade's only trace was the table (rc.2 device run)
    let before = relay_migrations(store).await.unwrap_or_default();
    let mut held = l4f_accounts::migrate::lock(store).await?;
    let r = match held.conn() {
        StoreConn::Pg(c) => ours(sqlx::migrate!("migrations/postgres")).run(c).await,
        StoreConn::Lite(c) => ours(sqlx::migrate!("migrations/sqlite")).run(c).await,
    };
    l4f_accounts::migrate::unlock(held).await;
    r?;
    let after = relay_migrations(store).await.unwrap_or_default();
    // Both dialects number and name them alike
    for m in sqlx::migrate!("migrations/sqlite").iter() {
        if after.contains(&m.version) && !before.contains(&m.version) {
            info!(
                version = m.version,
                "database migration applied: {}", m.description
            );
        }
    }
    Ok(())
}

/// The relay's migrations this database has, none before its first start.
pub(in super::super) async fn relay_migrations(store: &Store) -> Result<Vec<i64>> {
    Ok(db!(store, pool => {
        sqlx::query_scalar("SELECT version FROM voipc_migrations").fetch_all(pool).await?
    }))
}

/// The key this database was made with, recognised again: a check value
/// from it sits in `voipc_meta`, so a relay started with another key (another
/// key file, another working directory) stops instead of leaving every
/// two-factor secret, which that key seals, unreadable.
pub(in super::super) async fn check_key(store: &Store, keys: &Keys) -> Result<()> {
    let check = keys.subkey("voipc-key-check")[..16].to_vec();
    let v: Vec<u8> = db!(store, pool => {
        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('key_check', $1) ON CONFLICT DO NOTHING").bind(&check[..]).execute(pool).await?;
        sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = 'key_check'").fetch_one(pool).await?
    });
    if v != check {
        bail!("the accounts key is not the one this database was made with, and two-factor secrets are sealed under that one: point key_file at it, or set VOIPC_ACCOUNTS_KEY");
    }
    Ok(())
}

/// A SQLite database file readable by this user only: it holds the secret
/// hashes, the sealed two-factor secrets and the audit log.
pub(in super::super) fn owner_only_sqlite(url: &str) {
    let Some(path) = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))
    else {
        return;
    };
    let path = path.split('?').next().unwrap_or(path);
    if let Err(e) = owner_only(std::path::Path::new(path)) {
        warn!("could not make {path} readable by this user only: {e}");
    }
}

/// Made once with the database; a relay keeps it when it moves.
pub(in super::super) async fn relay_id(store: &Store) -> Result<[u8; 16]> {
    let fresh: [u8; 16] = rand::random();
    let v: Vec<u8> = db!(store, pool => {
        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('relay_id', $1) ON CONFLICT DO NOTHING").bind(&fresh[..]).execute(pool).await?;
        sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = 'relay_id'").fetch_one(pool).await?
    });
    v.try_into()
        .map_err(|_| anyhow!("voipc_meta.relay_id is not 16 bytes"))
}

pub(in super::super) async fn ensure_moderator(store: &Store) -> Result<()> {
    // Every boot: a role given `voipc:moderate` before 1.7 keeps what it
    // granted, under the scopes that replaced it. Writes nothing once done.
    for role in store.roles().await? {
        if role.scopes.iter().any(|s| s == MODERATE_WAS) {
            let mut scopes: Vec<String> = role
                .scopes
                .iter()
                .filter(|s| *s != MODERATE_WAS)
                .cloned()
                .chain(MODERATE_BECAME.iter().map(|s| s.to_string()))
                .collect();
            scopes.sort();
            scopes.dedup();
            store
                .set_role_scopes(role.id, &scopes)
                .await
                .map_err(|e| anyhow!("moving {} off voipc:moderate: {e:?}", role.name))?;
        }
    }
    // 1.10's tools reach a group still exactly at the old default, once. Written
    // on every first boot, a new database's too, so a group trimmed back to the
    // old three later is left there. A crash before the widening below errs
    // towards less: the group keeps the old three.
    let first_boot = db!(store, pool => {
        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('moderator_1_10', $1) ON CONFLICT DO NOTHING")
            .bind(&[1u8][..])
            .execute(pool)
            .await?
            .rows_affected()
            == 1
    });
    let Some(role) = store.role_by_name("moderator").await? else {
        // None: another boot made it first. The scopes come in the same
        // transaction, so a crash never leaves a moderator role that grants nothing.
        store
            .create_role_with_scopes(
                "moderator",
                MODERATOR_SAYS,
                Some("mod"),
                &MODERATOR.map(String::from),
            )
            .await?;
        return Ok(());
    };
    let mut held = role.scopes.clone();
    held.sort();
    if first_boot && held == MODERATE_BECAME {
        store
            .set_role_scopes(role.id, &MODERATOR.map(String::from))
            .await
            .map_err(|e| anyhow!("widening the moderator group: {e:?}"))?;
        if role.description == MODERATOR_SAID {
            store
                .update_role(role.id, MODERATOR_SAYS, role.badge.as_deref())
                .await?;
        }
        info!(
            "[accounts] the moderator group was untouched, so it now also hands out {RESTRICT}, \
             {HIDE}, {REPORTS} and {MODLOG}. This happens once: take them away in the group \
             editor and they stay away"
        );
    }
    Ok(())
}

/// l4f's settings as a relay needs them.
pub(crate) fn l4f_config(cfg: &AccountsConfig, relay_id: [u8; 16]) -> Config {
    // The client solves the proof of work; there is no form to fill slowly.
    // People behind one address sign up together on a voice relay (a
    // household, a LAN party): more than l4f's two a day, still bounded.
    let signup = l4f_accounts::pow::Limits {
        min_form_seconds: 0,
        max_accounts_per_ip_day: 20,
        max_accounts_per_hour: cfg.signups_per_hour as usize,
        // Each sign-up is an attempt too, so never fewer of those: at l4f's 60 a
        // move past that stops at "Too many attempts" whatever the setting says.
        max_attempts_per_hour: (cfg.signups_per_hour as usize).max(60),
        ..Default::default()
    };
    Config {
        enabled: true,
        registration_open: cfg.registration == RegistrationMode::Open,
        // Every connection signs in again (device key or password) and its
        // session ends with it; these only bound a session a crash left behind.
        session_idle_days: 30,
        session_max_days: 90,
        // What needs no codes, not what every account holds (`Relay::open_with` seeds
        // `user` empty). Sharing history reaches no one: the password opened it already.
        default_user_scopes: vec![SHARE_HISTORY.to_string()],
        require_2fa_for_privileged: true,
        signup,
        // Every new device signs in with the password once: a LAN party does
        // that together. The per-account cap still stops guessing at one name.
        login_per_15min: 30,
        login_per_15min_global: cfg.password_sign_ins_per_15min as usize,
        reserved_usernames: vec![
            "voipc".into(),
            "guest".into(),
            "moderator".into(),
            "general".into(),
            // What `@everyone` and `@here` mean
            "everyone".into(),
            "here".into(),
        ],
        storage_quota_bytes: i64::from(cfg.quota_mb) * 1024 * 1024,
        totp_issuer: "VoIPC".into(),
        // Device keys sign for this origin; it names the relay, not its address.
        base_url: format!("voipc://{}", hex::encode(relay_id)),
        oauth_base_url: cfg.public_url.clone(),
        cookie_secure: false,
        ip_mode: IpMode::Hash,
        ..Config::default()
    }
}

/// `VOIPC_ACCOUNTS_KEY`, else the key file, else — only for a database not
/// made with a key yet — a new key file (readable by this user only) and a
/// log line saying to back it up.
pub(in super::super) fn master_key(path: &str, made_with_key: bool) -> Result<Vec<u8>> {
    if let Ok(k) = std::env::var("VOIPC_ACCOUNTS_KEY") {
        if k.len() < l4f_accounts::keys::MIN_MASTER_LEN {
            bail!(
                "VOIPC_ACCOUNTS_KEY needs at least {} characters",
                l4f_accounts::keys::MIN_MASTER_LEN
            );
        }
        return Ok(k.into_bytes());
    }
    match std::fs::read_to_string(path) {
        Ok(s) => {
            let k = s.trim();
            if k.len() < l4f_accounts::keys::MIN_MASTER_LEN {
                bail!("{path} is too short to be an accounts key");
            }
            Ok(k.as_bytes().to_vec())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && made_with_key => Err(e).with_context(|| {
            format!(
                "{path} is not here, but this database was made with an accounts key, which seals the two-factor secrets: \
                 start where {path} is, give key_file its full path, or set VOIPC_ACCOUNTS_KEY"
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let k = hex::encode(rand::random::<[u8; 32]>());
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            std::io::Write::write_all(&mut o.open(path).with_context(|| format!("creating {path}"))?, k.as_bytes())?;
            warn!("made the accounts key {path}: back it up with the database — without it two-factor codes stop working");
            Ok(k.into_bytes())
        }
        Err(e) => Err(e).with_context(|| format!("reading {path}")),
    }
}

/// A database URL for the log, without its password (in the user part or in
/// the query).
pub(in super::super) fn redact(url: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, _)) => (base, "?…"),
        None => (url, ""),
    };
    match (base.split_once("://"), base.rfind('@')) {
        (Some((scheme, _)), Some(at)) => format!("{scheme}://…{}{query}", &base[at..]),
        _ => format!("{base}{query}"),
    }
}

/// A new file (never one already there) holding `bytes`, mode 0600 from the
/// start: a copy made with the umask and narrowed afterwards is readable by
/// others for a moment (1.0 audit H1-17). The relay's `fsutil.rs` has the same for its own files.
fn create_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Readable and writable by this user only (a no-op off Unix).
fn owner_only(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
