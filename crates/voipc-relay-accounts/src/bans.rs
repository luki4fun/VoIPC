//! `voipc_bans`: the database half of `crate::bans`.

use std::net::IpAddr;

use anyhow::Result;
use l4f_accounts::store::Store;
use serde::{Deserialize, Serialize};

/// What a ban matches.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    /// A keyed hash of the address as `limit_key` sees it.
    Addr([u8; 32]),
    Account([u8; 16]),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ban {
    pub id: u64,
    /// The account's name, or the name the user went by when banned.
    pub label: String,
    pub reason: String,
    /// An account's name, "admin token" or "server shell".
    pub by: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; None = permanent.
    pub expires_at: Option<i64>,
    /// A relay without accounts: the address itself, for `bans.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addr: Option<IpAddr>,
    /// The pseudonym they went by when an admin banned them, whose label is the
    /// real name: what the moderation log, read by others, goes on calling them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

/// A new ban's number, over the `highest` in the list. The time in it, so the number of a ban
/// that was lifted or ran out never comes back: an Unban button in a list read before that would
/// lift whoever got it.
pub fn next_id(highest: u64) -> u64 {
    (highest + 1).max(crate::log::now_ms().max(0) as u64)
}

impl Ban {
    pub fn active(&self, now: i64) -> bool {
        self.expires_at.is_none_or(|t| t > now)
    }

    /// What a row in the moderation log calls whoever this ban covers.
    pub fn log_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.label)
    }

    /// The name a reader knows this ban by. Someone who is no admin has what the log
    /// says: the real name beside a row's time would say who it was.
    pub fn name_for(&self, admin: bool) -> &str {
        if admin {
            &self.label
        } else {
            self.log_name()
        }
    }
}

use super::Relay;
use voipc_relay_gk::group::cause::BAN;

/// Out of every channel's log, or the writers go on wrapping each new key to them. A
/// direct conversation is not in these and stays. Their seats in every group exit too
/// (`Relay::gk_account_gone`), online or not.
const OUT_OF_LOGS: [&str; 2] = [
    "DELETE FROM voipc_members WHERE account = $1",
    "DELETE FROM voipc_pending WHERE owner = $1 OR recipient = $1",
];

type Row = (
    i64,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
    String,
    String,
    String,
    i64,
    Option<i64>,
    Option<String>,
);

impl Relay {
    /// The key address bans are hashed with.
    pub fn ban_key(&self) -> &[u8] {
        &self.ban_key
    }

    /// Keeps `ban` under `key`, in place of an earlier ban of the same
    /// address or account. Returns its id.
    pub async fn ban_put(&self, key: &Key, ban: &Ban) -> Result<u64> {
        let (addr, account) = match key {
            Key::Addr(h) => (Some(h.to_vec()), None),
            Key::Account(a) => (None, Some(a.to_vec())),
        };
        let id: i64 = db!(self.store(), pool => {
            let mut tx = pool.begin().await?;
            sqlx::query("DELETE FROM voipc_bans WHERE addr_key = $1 OR account = $2")
                .bind(addr.clone())
                .bind(account.clone())
                .execute(&mut *tx)
                .await?;
            if let Some(a) = &account {
                for q in OUT_OF_LOGS {
                    sqlx::query(q).bind(a).execute(&mut *tx).await?;
                }
            }
            let highest: i64 = sqlx::query_scalar("SELECT CAST(COALESCE(MAX(id), 0) AS BIGINT) FROM voipc_bans").fetch_one(&mut *tx).await?;
            let id = next_id(highest.max(0) as u64) as i64;
            sqlx::query(
                "INSERT INTO voipc_bans (id, addr_key, account, label, reason, by_name, created_at, expires_at, alias)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(id)
            .bind(addr)
            .bind(account)
            .bind(&ban.label)
            .bind(&ban.reason)
            .bind(&ban.by)
            .bind(ban.created_at)
            .bind(ban.expires_at)
            .bind(&ban.alias)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            id
        });
        if let Key::Account(a) = key {
            self.gk_account_gone(a, BAN).await;
        }
        Ok(id as u64)
    }

    /// A banned account out of every channel's log, for a ban `ban_put` wrote in another
    /// process.
    pub async fn ban_out_of_logs(&self, account: &[u8; 16]) -> Result<()> {
        db!(self.store(), pool => {
            let mut tx = pool.begin().await?;
            for q in OUT_OF_LOGS {
                sqlx::query(q).bind(&account[..]).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
        self.gk_account_gone(account, BAN).await;
        Ok(())
    }

    /// Whether ban `id` was there.
    pub async fn ban_delete(&self, id: u64) -> Result<bool> {
        let n = db!(self.store(), pool => {
            sqlx::query("DELETE FROM voipc_bans WHERE id = $1").bind(id as i64).execute(pool).await?.rows_affected()
        });
        Ok(n > 0)
    }

    /// The bans still running at `now`; the expired ones are deleted.
    pub async fn ban_rows(&self, now: i64) -> Result<Vec<(Key, Ban)>> {
        let rows: Vec<Row> = db!(self.store(), pool => {
            sqlx::query("DELETE FROM voipc_bans WHERE expires_at IS NOT NULL AND expires_at <= $1").bind(now).execute(pool).await?;
            sqlx::query_as("SELECT id, addr_key, account, label, reason, by_name, created_at, expires_at, alias FROM voipc_bans").fetch_all(pool).await?
        });
        Ok(rows
            .into_iter()
            .filter_map(
                |(id, addr, account, label, reason, by, created_at, expires_at, alias)| {
                    let key = match (addr, account) {
                        (Some(h), None) => Key::Addr(h.try_into().ok()?),
                        (None, Some(a)) => Key::Account(a.try_into().ok()?),
                        _ => return None,
                    };
                    Some((
                        key,
                        Ban {
                            id: id as u64,
                            label,
                            reason,
                            by,
                            created_at,
                            expires_at,
                            addr: None,
                            alias,
                        },
                    ))
                },
            )
            .collect())
    }
}
