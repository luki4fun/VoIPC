//! `voipc_modlog` (1.10): its rows, kept and read, and the sweep of those past their time.

use super::super::archive::wishes::counted;
use super::super::Relay;
use anyhow::Result;
use l4f_accounts::store::Store;
use l4f_accounts::util;
use voipc_protocol::types::PostsMark;

/// Removals told at connect: the newest. A device away for longer than that many is
/// not told of the rest, as one away past `modlog_days` is not.
pub(in super::super) const MARKS_AT_CONNECT: i64 = 2000;

/// A row to write. An empty string is no value. The actor is the session
/// (`put`), or the server's shell, never what a client says.
#[derive(Default)]
pub struct Entry<'a> {
    pub action: &'a str,
    pub actor: Option<[u8; 16]>,
    pub actor_name: &'a str,
    pub target: Option<[u8; 16]>,
    pub target_name: &'a str,
    pub channel_key: &'a str,
    pub channel_name: &'a str,
    pub reason: &'a str,
    pub detail: &'a str,
}

type MarkRow = (Option<Vec<u8>>, String, Option<i64>, Option<i64>, String);

pub(in super::super) type Row = (
    i64,
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
);

/// VARCHAR limits hold on Postgres only, which also refuses a NUL.
pub(crate) fn clip(s: &str, chars: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(chars).collect()
}

/// What `secs` of a ban come to, in words (0: permanent).
pub(in super::super) fn lasting(secs: u64) -> String {
    let (n, unit) = match secs {
        0 => return "permanent".into(),
        86_400.. => (secs / 86_400, "day"),
        3_600.. => (secs / 3_600, "hour"),
        _ => (secs.div_ceil(60), "minute"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// A ban row's detail: what it covers and for how long.
pub fn ban_detail(covers: &str, secs: u64) -> String {
    format!("{covers}, {}", lasting(secs))
}

/// What a removal takes of what came from Discord, by when it was written.
pub(in super::super) struct Imported<'a> {
    /// The Discord ids the account has linked.
    pub ids: &'a [i64],
    pub low: i64,
    pub high: i64,
    /// Whether the log's row may say how many. Next to a pseudonym, a count says something
    /// about who it is.
    pub say_how_many: bool,
}

impl Relay {
    /// What `account` wrote to channels' stored logs from `since_ms` to `before_ms`
    /// goes, and its row is written, or neither happens. `None` deletes nothing: a
    /// guest has nothing here. `window`: the row's words for how far back. What came from
    /// Discord is a wish in the same transaction: it stops being served at once, and a
    /// worker takes the rows, since a large channel would hold everyone's writes here.
    ///
    /// Not direct conversations: one is the other party's too, and may be the record
    /// of what got them banned. Not the wraps, unlike `log::purge`: the writer is told
    /// nothing, and goes on sealing under its keys when it is back.
    pub(in super::super) async fn posts_remove(
        &self,
        account: Option<[u8; 16]>,
        imported: Imported<'_>,
        since_ms: i64,
        before_ms: i64,
        window: &str,
        e: &Entry<'_>,
    ) -> Result<u64> {
        let actor_name = clip(e.actor_name, 64);
        let target_name = clip(e.target_name, 64);
        let reason = clip(e.reason, 200);
        let entries = db!(self.store(), pool => {
            let mut tx = pool.begin().await?;
            let mut entries = 0;
            if let Some(a) = &account {
                entries = sqlx::query(
                    "DELETE FROM voipc_log WHERE sender = $1 AND conv LIKE 'c:%' AND server_at >= $2 AND server_at <= $3",
                )
                .bind(&a[..])
                .bind(since_ms)
                .bind(before_ms)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            let plural = if entries == 1 { "" } else { "s" };
            let mut rows = 0i64;
            for id in imported.ids {
                sqlx::query(crate::accounts::db::archive::WISH_UP)
                    .bind(*id)
                    .bind(0i64)
                    .bind(imported.low)
                    .bind(imported.high)
                    .bind(true)
                    .bind(util::now())
                    .execute(&mut *tx)
                    .await?;
                rows += sqlx::query_scalar::<_, i64>(crate::accounts::db::archive::ROWS_BY)
                    .bind(*id)
                    .bind(1i64)
                    .bind(i64::MAX)
                    .bind(imported.low)
                    .bind(imported.high)
                    .fetch_one(&mut *tx)
                    .await?;
            }
            let from_discord = if rows > 0 && imported.say_how_many {
                format!(", {} imported", counted(rows as u64))
            } else {
                String::new()
            };
            sqlx::query(
                "INSERT INTO voipc_modlog (at, action, actor, actor_name, target, target_name, reason, detail, since_ms, before_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(util::now())
            .bind(e.action)
            .bind(e.actor.map(|a| a.to_vec()))
            .bind(&actor_name)
            .bind(e.target.map(|a| a.to_vec()))
            .bind(&target_name)
            .bind(&reason)
            .bind(format!("{entries} kept message{plural}, {window}{from_discord}"))
            .bind(since_ms)
            .bind(before_ms)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            entries
        });
        Ok(entries)
    }

    /// The removals still in the log, newest first, as a client is told of them.
    pub(in super::super) async fn modlog_marks(&self) -> Result<Vec<PostsMark>> {
        let rows: Vec<MarkRow> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT target, target_name, since_ms, before_ms, actor_name
                 FROM voipc_modlog WHERE action = 'remove_posts' ORDER BY id DESC LIMIT $1",
            )
            .bind(MARKS_AT_CONNECT)
            .fetch_all(pool)
            .await?
        });
        Ok(rows
            .into_iter()
            .map(|(account, name, since_ms, before_ms, by)| PostsMark {
                account: account.and_then(|a| a.try_into().ok()),
                name,
                since_ms: since_ms.unwrap_or(0).max(0) as u64,
                before_ms: before_ms.unwrap_or(0).max(0) as u64,
                by,
            })
            .collect())
    }

    pub async fn modlog_put(&self, e: &Entry<'_>) -> Result<()> {
        let channel_key = (!e.channel_key.is_empty()).then(|| e.channel_key.to_string());
        let channel_name = (!e.channel_name.is_empty()).then(|| clip(e.channel_name, 64));
        let actor_name = clip(e.actor_name, 64);
        let target_name = clip(e.target_name, 64);
        let reason = clip(e.reason, 200);
        let detail = clip(e.detail, 255);
        db!(self.store(), pool => {
            sqlx::query(
                "INSERT INTO voipc_modlog (at, action, actor, actor_name, target, target_name, channel_key, channel_name, reason, detail)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(util::now())
            .bind(e.action)
            .bind(e.actor.map(|a| a.to_vec()))
            .bind(&actor_name)
            .bind(e.target.map(|a| a.to_vec()))
            .bind(&target_name)
            .bind(&channel_key)
            .bind(&channel_name)
            .bind(&reason)
            .bind(&detail)
            .execute(pool)
            .await?;
        });
        Ok(())
    }

    /// Newest first, older than id `before`; one row past `limit` says there is more.
    pub(in super::super) async fn modlog_rows(
        &self,
        before: i64,
        limit: usize,
    ) -> Result<Vec<Row>> {
        let before = if before == 0 { i64::MAX } else { before };
        let rows: Vec<Row> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT id, at, action, actor_name, target_name, channel_key, channel_name, reason, detail
                 FROM voipc_modlog WHERE id < $1 ORDER BY id DESC LIMIT $2",
            )
            .bind(before)
            .bind(limit as i64 + 1)
            .fetch_all(pool)
            .await?
        });
        Ok(rows)
    }

    pub(in super::super) async fn modlog_notes_since(
        &self,
        actor: [u8; 16],
        since: i64,
    ) -> Result<i64> {
        let n: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog
                 WHERE actor = $1 AND at > $2 AND action IN ('hide', 'unhide')",
            )
            .bind(&actor[..])
            .bind(since)
            .fetch_one(pool)
            .await?
        });
        Ok(n)
    }
}

/// Rows past `modlog_days`; run with the hourly sweep. By time alone: evicting by
/// count would let a moderator flush their own bans out with notes.
pub async fn sweep(relay: &Relay) -> Result<u64> {
    let cutoff = util::now() - i64::from(relay.modlog_days) * 86_400;
    let n = db!(relay.store(), pool => {
        sqlx::query("DELETE FROM voipc_modlog WHERE at < $1").bind(cutoff).execute(pool).await?.rows_affected()
    });
    if n > 0 {
        relay.at_connect.marks.changed();
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ban_says_how_long_in_words() {
        assert_eq!(ban_detail("account", 0), "account, permanent");
        assert_eq!(ban_detail("address", 3600), "address, 1 hour");
        assert_eq!(
            ban_detail("address and account", 86_400 * 7),
            "address and account, 7 days"
        );
        assert_eq!(ban_detail("address", 90), "address, 2 minutes");
    }

    #[test]
    fn a_clip_counts_characters_and_takes_what_postgres_refuses() {
        assert_eq!(clip("ab\0c\nd", 3), "abc");
        assert_eq!(clip(&"ü".repeat(100), 64).chars().count(), 64);
    }
}
