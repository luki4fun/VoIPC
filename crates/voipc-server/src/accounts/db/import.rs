//! An import's rows: its runs, items and cursors, what an undo would take, the report, and the
//! copy of the database taken before a run.

use super::bootstrap::sqlite_backup;
use super::modlog::clip;
use super::{refused, Relay};
use anyhow::Result;
use l4f_accounts::store::Store;
use l4f_accounts::util;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tracing::warn;
use voipc_protocol::messages::{AccountReply, AdminReply};
use voipc_protocol::types::{ImportOptions, ImportUndoCounts};

/// Copies of the database a relay keeps: each holds everything, so not many.
const COPIES_KEPT: usize = 2;
pub(in super::super) const NO_SUCH_RUN: &str = "No such run.";
/// What a run's copy is named, after the database file's own name.
const COPY_INFIX: &str = ".before-import-";
/// A resumed run's, when its first copy was dropped meanwhile: it holds what the run did
/// before it stopped, so it is no copy from before the run (W2-26).
const AGAIN_INFIX: &str = ".before-resuming-import-";
const PART: &str = ".part";
/// `voipc_import_items.kind`, a `SMALLINT` on Postgres, so bound as `i16`.
pub(crate) const KIND_CATEGORY: i16 = 1;
pub(crate) const KIND_CHANNEL: i16 = 2;
pub(in super::super) const KIND_EMOTE: i16 = 3;
/// A plain group and a twin someone deleted here: by Discord's role, with nothing to remove,
/// so that no later run makes them again.
pub(in super::super) const KIND_GROUP_DELETED: i16 = 4;
pub(in super::super) const KIND_TWIN_DELETED: i16 = 5;
/// A thread a run opened on a message an earlier run filed: by the thread's id, `local` its
/// channel. The row stays the earlier run's, so only this says the name and count are this
/// run's, for its undo to take off again (W2-25).
pub(in super::super) const KIND_THREAD_MADE: i16 = 6;
/// Rows of `ImportCursors` a reply holds: about 18 bytes each, under one frame.
const CURSOR_ROWS: i64 = 2000;
/// Accounts one `ImportUndo` call takes.
const UNDO_ACCOUNTS: i64 = 500;
/// How far something is read, in a run. Only ever up: a frame sent again cannot lower it.
pub(in super::super) const CURSOR_UP: &str =
    "INSERT INTO voipc_import_cursors (uid, import_id, high) \
     VALUES ($1, $2, $3) ON CONFLICT (uid, import_id) DO UPDATE \
     SET high = excluded.high WHERE excluded.high > voipc_import_cursors.high";

/// Postgres has no copy from here: the operator says they ran `pg_dump`, for a new run.
pub(in super::super) fn no_copy_from_here(
    backup_here: bool,
    resumed: bool,
    backup_taken: bool,
) -> Option<&'static str> {
    (!backup_here && !resumed && !backup_taken).then_some("Run pg_dump first, then tick this.")
}

/// A refused frame: the driver stops, and a panel's error is no business of its.
pub(in super::super) fn no_frame(reason: &str) -> AccountReply {
    AccountReply::Admin(AdminReply::ImportRefused {
        reason: reason.into(),
        channel: None,
    })
}

/// A frame that failed here says so, so the driver stops now and can resume: an `Err` is
/// only logged by the read loop, and it would wait two minutes for an answer.
pub(in super::super) fn frame_failed(e: anyhow::Error) -> AccountReply {
    warn!("a frame of an import: {e:#}");
    no_frame("The server could not keep that. Try again.")
}

/// The toggles that are on, in words, for the log.
pub(in super::super) fn on_words(o: &ImportOptions) -> String {
    let all = [
        ("channels", o.channels),
        ("roles", o.roles),
        ("permissions", o.permissions),
        ("members", o.members),
        ("bans", o.bans),
        ("emotes", o.emotes),
        ("messages", o.messages),
        ("threads", o.threads),
        ("pins", o.pins),
        ("reactions", o.reactions),
        ("anonymised", o.anonymise),
        ("acknowledged", o.acknowledged),
    ];
    let on: Vec<&str> = all.iter().filter(|(_, on)| *on).map(|(w, _)| *w).collect();
    on.join(", ")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p: OsString = path.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// Where a run's copy goes: next to the database, named here. Nothing of it comes from a
/// client.
fn copy_path(db: &Path, run: i64, again: bool) -> PathBuf {
    let infix = if again { AGAIN_INFIX } else { COPY_INFIX };
    with_suffix(db, &format!("{infix}{run}"))
}

/// Keeps `COPIES_KEPT` copies of this database: `made`, whatever its run (a resumed run's
/// comes after newer runs' copies, and went at once), then the newest by run; and what a
/// crash left of a copy at the newest run or later. Goes by the exact name: anything else
/// beside it is not ours to touch.
pub(in super::super) fn prune_copies(db: &Path, made: &Path) {
    let Some(name) = db.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let dir = db
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefixes = [
        format!("{name}{COPY_INFIX}"),
        format!("{name}{AGAIN_INFIX}"),
    ];
    let run_of = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<i64>().ok())
            .flatten()
    };
    let (mut whole, mut parts) = (Vec::new(), Vec::new());
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(rest) = file
            .to_str()
            .and_then(|f| prefixes.iter().find_map(|p| f.strip_prefix(p.as_str())))
        else {
            continue;
        };
        if let Some(run) = rest.strip_suffix(PART).and_then(run_of) {
            parts.push((run, entry.path()));
        } else if let Some(run) = run_of(rest) {
            whole.push((run, entry.path()));
        }
    }
    let newest = whole.iter().map(|(run, _)| *run).max().unwrap_or(0);
    // The one just made first, then by run
    whole.sort_by_key(|(run, path)| {
        (
            path.file_name() != made.file_name(),
            std::cmp::Reverse(*run),
        )
    });
    let gone = whole
        .into_iter()
        .skip(COPIES_KEPT)
        .chain(parts.into_iter().filter(|(run, _)| *run < newest));
    for (_, path) in gone {
        if let Err(e) = std::fs::remove_file(&path) {
            warn!("removing an old copy {}: {e}", path.display());
        }
    }
}

/// The copy of the database before a run, or `again` before the rest of it: private from
/// the start, under its real name only once it is whole. Its name goes on the run's row.
pub(in super::super) async fn take_copy(
    relay: &Relay,
    db: &Path,
    run: i64,
    again: bool,
) -> Result<String> {
    let to = copy_path(db, run, again);
    let part = with_suffix(&to, PART);
    // What a crash left of this one: SQLite copies only into an empty file
    match std::fs::remove_file(&part) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Err(e) = sqlite_backup(relay.store(), &part).await {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &to)?;
    let text = to.to_string_lossy().into_owned();
    db!(relay.store(), pool => {
        sqlx::query("UPDATE voipc_imports SET backup = $1 WHERE id = $2")
            .bind(&text)
            .bind(run)
            .execute(pool)
            .await?;
    });
    prune_copies(db, &to);
    Ok(text)
}

impl Relay {
    /// The file this relay's SQLite database is in; Postgres has none.
    pub(in super::super) fn db_file(&self) -> Option<PathBuf> {
        match self.store() {
            Store::Lite(b) => Some(b.0.connect_options().get_filename().to_path_buf()),
            Store::Pg(_) => None,
        }
    }

    /// The guild's run nobody finished, with the copy it has.
    pub(in super::super) async fn run_unfinished(
        &self,
        guild: i64,
    ) -> Result<Option<(i64, Option<String>)>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT CAST(id AS BIGINT), backup FROM voipc_imports
                 WHERE guild_id = $1 AND finished_at IS NULL AND undone_at IS NULL
                 ORDER BY id DESC LIMIT 1",
            )
            .bind(guild)
            .fetch_optional(pool)
            .await?
        }))
    }

    /// An undo of this guild's that has not finished clearing. A channel that comes back
    /// under the same key before then would keep the old rows the undo still has to take.
    pub(in super::super) async fn run_clearing(&self, guild: i64) -> Result<bool> {
        let n: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports i
                 WHERE i.guild_id = $1 AND i.undone_at IS NOT NULL
                   AND (i.archive_done_at IS NULL
                        OR EXISTS (SELECT 1 FROM voipc_import_items t WHERE t.import_id = i.id))",
            )
            .bind(guild)
            .fetch_one(pool)
            .await?
        });
        Ok(n > 0)
    }

    /// Undone runs whose archive rows are still to go.
    pub(in super::super) async fn runs_with_rows_to_go(&self) -> Result<Vec<i64>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(id AS BIGINT) FROM voipc_imports
                 WHERE undone_at IS NOT NULL AND archive_done_at IS NULL ORDER BY id",
            )
            .fetch_all(pool)
            .await?
        }))
    }

    pub(in super::super) async fn run_rows_gone(&self, run: i64) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_imports SET archive_done_at = $1 WHERE id = $2")
                .bind(util::now())
                .bind(run)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// An emote an import brought goes by another name now, or `to` is empty, which is
    /// nothing for an undo to remove.
    pub(crate) async fn emote_item_moved(&self, from: &str, to: &str) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_import_items SET local = $1 WHERE kind = $2 AND local = $3")
                .bind(to)
                .bind(KIND_EMOTE)
                .bind(from)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// (guild, stored count of archive rows, whether it is undone) of a run.
    pub(in super::super) async fn run_for_undo(
        &self,
        run: i64,
    ) -> Result<Option<(i64, i64, bool)>> {
        let row: Option<(i64, i64, Option<i64>)> = db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT CAST(guild_id AS BIGINT), CAST(archive_rows AS BIGINT), CAST(undone_at AS BIGINT)
                 FROM voipc_imports WHERE id = $1",
            )
            .bind(run)
            .fetch_optional(pool)
            .await?
        });
        Ok(row.map(|(guild, rows, undone)| (guild, rows, undone.is_some())))
    }

    /// Runs of this guild after this one that stand: a delta's rows mean nothing without the
    /// channels they live in, so those go first.
    pub(in super::super) async fn runs_after(&self, guild: i64, run: i64) -> Result<i64> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports
                 WHERE guild_id = $1 AND id > $2 AND undone_at IS NULL",
            )
            .bind(guild)
            .bind(run)
            .fetch_one(pool)
            .await?
        }))
    }

    /// What the run still has of a kind, with something to remove: Discord's id and the local
    /// name. Blanking `local` is what an undo goes on from.
    pub(in super::super) async fn undo_items(
        &self,
        run: i64,
        kind: i16,
        limit: i64,
    ) -> Result<Vec<(i64, String)>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT CAST(dc_id AS BIGINT), local FROM voipc_import_items
                 WHERE import_id = $1 AND kind = $2 AND local <> '' ORDER BY dc_id LIMIT $3",
            )
            .bind(run)
            .bind(kind)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }))
    }

    pub(in super::super) async fn undo_item_done(&self, kind: i16, dc_id: i64) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_import_items SET local = '' WHERE kind = $1 AND dc_id = $2")
                .bind(kind)
                .bind(dc_id)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// This run's accounts `drop_unclaimed` would take. One a moderator banned here stays,
    /// and goes by expiry once that is lifted.
    pub(in super::super) async fn undo_unclaimed(&self, run: i64) -> Result<Vec<Vec<u8>>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT p.account FROM voipc_placeholders p
                 WHERE p.import_id = $1 AND p.claimed_at IS NULL
                   AND NOT EXISTS (SELECT 1 FROM voipc_identity i WHERE i.account = p.account)
                   AND NOT EXISTS (SELECT 1 FROM voipc_bans b WHERE b.account = p.account)
                 LIMIT $2",
            )
            .bind(run)
            .bind(UNDO_ACCOUNTS)
            .fetch_all(pool)
            .await?
        }))
    }

    /// Someone who opened their account keeps everything, the mark too. It blocks nothing: a new
    /// import finds whoever still has Discord by their credential and leaves them as opened. And
    /// it is all that says who they were on Discord once they take it off, before or after this:
    /// without it a new import would link it back, and a ban's removal would find no rows. How
    /// many there are.
    pub(in super::super) async fn undo_claimed(&self, run: i64) -> Result<u64> {
        let kept: i64 = db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders
                 WHERE import_id = $1 AND claimed_at IS NOT NULL",
            )
            .bind(run)
            .fetch_one(pool)
            .await?
        });
        Ok(kept as u64)
    }

    /// The groups the run made: name, and whether it is a twin.
    pub(in super::super) async fn undo_groups(&self, run: i64) -> Result<Vec<(String, bool)>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_as(
                "SELECT r.name, g.power FROM voipc_import_groups g
                 JOIN acct_roles r ON r.id = g.role WHERE g.import_id = $1",
            )
            .bind(run)
            .fetch_all(pool)
            .await?
        }))
    }

    /// The end of an undo: the threads it opened on earlier runs' messages, the ledger's rows
    /// and how far the run read. With these gone, and its archive rows, a new run may begin.
    pub(in super::super) async fn undo_ledger_drop(&self, run: i64) -> Result<()> {
        db!(self.store(), pool => {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE voipc_archive SET thread_name = NULL, replies = 0 \
                 WHERE thread = 0 AND import_id <> $1 AND (channel, dc_id) IN \
                 (SELECT CAST(t.local AS BIGINT), t.dc_id FROM voipc_import_items t \
                  WHERE t.import_id = $1 AND t.kind = $2)",
            )
            .bind(run)
            .bind(KIND_THREAD_MADE)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM voipc_import_items WHERE import_id = $1")
                .bind(run)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM voipc_import_cursors WHERE import_id = $1")
                .bind(run)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        });
        Ok(())
    }

    pub(in super::super) async fn run_new(
        &self,
        guild: i64,
        by: &str,
        options: &str,
    ) -> Result<i64> {
        let by = clip(by, 64);
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "INSERT INTO voipc_imports (guild_id, by_name, started_at, options)
                 VALUES ($1, $2, $3, $4) RETURNING CAST(id AS BIGINT)",
            )
            .bind(guild)
            .bind(&by)
            .bind(util::now())
            .bind(options)
            .fetch_one(pool)
            .await?
        }))
    }

    /// What a resumed run runs under now: what `ImportMessages` holds a run to.
    pub(in super::super) async fn run_options_put(&self, run: i64, options: &str) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_imports SET options = $1 WHERE id = $2")
                .bind(options)
                .bind(run)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// The run's guild, while it takes rows.
    pub(in super::super) async fn run_open_guild(&self, run: i64) -> Result<Option<i64>> {
        Ok(db!(self.store(), pool => {
            sqlx::query_scalar(
                "SELECT CAST(guild_id AS BIGINT) FROM voipc_imports
                 WHERE id = $1 AND finished_at IS NULL AND undone_at IS NULL",
            )
            .bind(run)
            .fetch_optional(pool)
            .await?
        }))
    }

    /// Accounts, groups and bans the run made, for its row in the log. A twin is not
    /// counted: it holds back what its group's role could do.
    pub(in super::super) async fn run_counts(&self, run: i64) -> Result<(i64, i64, i64)> {
        Ok(db!(self.store(), pool => {
            let people = |banned: bool| {
                sqlx::query_scalar::<_, i64>(
                    "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE import_id = $1 AND banned = $2",
                )
                .bind(run)
                .bind(banned)
                .fetch_one(pool)
            };
            let accounts = people(false).await?;
            let bans = people(true).await?;
            let groups = sqlx::query_scalar::<_, i64>(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_groups WHERE import_id = $1 AND power = $2",
            )
            .bind(run)
            .bind(false)
            .fetch_one(pool)
            .await?;
            (accounts, groups, bans)
        }))
    }

    /// Whether this ended the run. Finished once: the answer to a second is no.
    pub(in super::super) async fn run_finish(&self, run: i64, report: &str) -> Result<bool> {
        let n = db!(self.store(), pool => {
            sqlx::query(
                "UPDATE voipc_imports SET finished_at = $1, report = $2
                 WHERE id = $3 AND finished_at IS NULL AND undone_at IS NULL",
            )
            .bind(util::now())
            .bind(report)
            .bind(run)
            .execute(pool)
            .await?
            .rows_affected()
        });
        Ok(n == 1)
    }

    /// Whether a run said yes to messages and to what copying them means: checked here as
    /// well, so that it is more than one client's checkbox.
    pub(in super::super) async fn run_takes_messages(&self, run: i64) -> Result<bool> {
        let options: Option<String> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT options FROM voipc_imports WHERE id = $1")
                .bind(run)
                .fetch_optional(pool)
                .await?
        });
        Ok(options
            .and_then(|o| serde_json::from_str::<ImportOptions>(&o).ok())
            .is_some_and(|o| o.messages && o.acknowledged))
    }

    /// What the runs made of this kind and still own: Discord's id, and the local name.
    pub(crate) async fn import_items(&self, kind: i16) -> Result<HashMap<i64, String>> {
        let rows: Vec<(i64, String)> = db!(self.store(), pool => {
            sqlx::query_as("SELECT CAST(dc_id AS BIGINT), local FROM voipc_import_items WHERE kind = $1")
                .bind(kind)
                .fetch_all(pool)
                .await?
        });
        Ok(rows.into_iter().collect())
    }

    /// (run, guild) of the newest unfinished run, and the options of the newest not undone.
    pub(in super::super) async fn runs_for_facts(
        &self,
    ) -> Result<(Option<(i64, i64)>, Option<String>)> {
        Ok(db!(self.store(), pool => {
            (
                sqlx::query_as(
                    "SELECT CAST(id AS BIGINT), CAST(guild_id AS BIGINT) FROM voipc_imports
                     WHERE finished_at IS NULL AND undone_at IS NULL ORDER BY id DESC LIMIT 1",
                )
                .fetch_optional(pool)
                .await?,
                sqlx::query_scalar(
                    "SELECT options FROM voipc_imports WHERE undone_at IS NULL ORDER BY id DESC LIMIT 1",
                )
                .fetch_optional(pool)
                .await?,
            )
        }))
    }
}

/// `AdminOp::ImportEmote`. A ledger row, so an undo finds it, and a cursor, so a delta
/// skips it: one removed here by hand stays removed.
pub(in super::super) async fn emote(
    relay: &Relay,
    run: i64,
    dc_id: u64,
    name: &str,
) -> Result<AccountReply> {
    let made = db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        let made = sqlx::query(
            "INSERT INTO voipc_import_items (kind, dc_id, import_id, local) VALUES ($1, $2, $3, $4)
             ON CONFLICT (kind, dc_id) DO NOTHING",
        )
        .bind(KIND_EMOTE)
        .bind(dc_id as i64)
        .bind(run)
        .bind(name)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        sqlx::query(CURSOR_UP)
            .bind(dc_id as i64)
            .bind(run)
            .bind(1i64)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        made
    }) as u32;
    Ok(AccountReply::Admin(AdminReply::ImportAcked {
        stored: made,
        skipped: 1 - made,
    }))
}

/// `AdminOp::ImportCursors`: how far each channel, thread and emote is read over the runs
/// not undone, and a channel of theirs never walked at 0: "messages off" to a delta, with
/// nothing else on the relay to say so. Past `after`, in order. Asks for no run, so the
/// dry-run can read it.
pub(in super::super) async fn cursors(relay: &Relay, after: u64) -> Result<AccountReply> {
    let after = i64::try_from(after).unwrap_or(i64::MAX);
    let mut rows: Vec<(i64, i64)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT CAST(s.uid AS BIGINT), CAST(MAX(s.high) AS BIGINT) FROM (
                SELECT c.uid AS uid, c.high AS high FROM voipc_import_cursors c
                  JOIN voipc_imports i ON i.id = c.import_id WHERE i.undone_at IS NULL
                UNION ALL
                SELECT t.dc_id AS uid, 0 AS high FROM voipc_import_items t
                  JOIN voipc_imports i ON i.id = t.import_id
                 WHERE t.kind = $1 AND i.undone_at IS NULL
             ) s WHERE s.uid > $2 GROUP BY s.uid ORDER BY s.uid LIMIT $3",
        )
        .bind(KIND_CHANNEL)
        .bind(after)
        .bind(CURSOR_ROWS + 1)
        .fetch_all(pool)
        .await?
    });
    let more = rows.len() as i64 > CURSOR_ROWS;
    rows.truncate(CURSOR_ROWS as usize);
    Ok(AccountReply::Admin(AdminReply::ImportCursors {
        rows: rows
            .into_iter()
            .map(|(uid, high)| (uid as u64, high as u64))
            .collect(),
        more,
    }))
}

/// `AdminOp::ImportUndoPreview`: what an undo would take, for the dialog that asks. The
/// archive's count is the stored one: no index has `import_id`, and a person's deletion since
/// makes it read a little high, which the dialog says as "about".
pub(in super::super) async fn undo_preview(relay: &Relay, run: i64) -> Result<AccountReply> {
    let Some((guild, archive_rows, _)) = relay.run_for_undo(run).await? else {
        return Ok(refused("Admin", NO_SUCH_RUN));
    };
    let later_runs = relay.runs_after(guild, run).await?;
    let (channels, live_posts, groups, placeholders, claimed_kept, emotes): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = db!(relay.store(), pool => {
        let people = |claimed: &'static str| {
            sqlx::query_scalar::<_, i64>(claimed).bind(run).fetch_one(pool)
        };
        (
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items t
                 JOIN voipc_channels c ON c.conv = t.local WHERE t.import_id = $1 AND t.kind = $2",
            )
            .bind(run)
            .bind(KIND_CHANNEL)
            .fetch_one(pool)
            .await?,
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_log l WHERE l.conv IN
                 (SELECT t.local FROM voipc_import_items t WHERE t.import_id = $1 AND t.kind = $2)",
            )
            .bind(run)
            .bind(KIND_CHANNEL)
            .fetch_one(pool)
            .await?,
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_groups WHERE import_id = $1 AND power = $2",
            )
            .bind(run)
            .bind(false)
            .fetch_one(pool)
            .await?,
            people("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE import_id = $1 AND claimed_at IS NULL").await?,
            people("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE import_id = $1 AND claimed_at IS NOT NULL").await?,
            sqlx::query_scalar(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items
                 WHERE import_id = $1 AND kind = $2 AND local <> ''",
            )
            .bind(run)
            .bind(KIND_EMOTE)
            .fetch_one(pool)
            .await?,
        )
    });
    let n = |v: i64| v.clamp(0, i64::from(u32::MAX)) as u32;
    Ok(AccountReply::Admin(AdminReply::ImportUndoPreview {
        run,
        counts: ImportUndoCounts {
            channels: n(channels),
            live_posts: live_posts.max(0) as u64,
            groups: n(groups),
            placeholders: n(placeholders),
            claimed_kept: n(claimed_kept),
            archive_rows: archive_rows.max(0) as u64,
            emotes: n(emotes),
            later_runs: n(later_runs),
        },
    }))
}

/// `AdminOp::ImportReport`.
pub(in super::super) async fn report(relay: &Relay, run: i64) -> Result<AccountReply> {
    let row: Option<Option<String>> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT report FROM voipc_imports WHERE id = $1")
            .bind(run)
            .fetch_optional(pool)
            .await?
    });
    Ok(match row {
        Some(report) => AccountReply::Admin(AdminReply::ImportReport {
            run,
            report: report.unwrap_or_default(),
        }),
        None => refused("Admin", NO_SUCH_RUN),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres_needs_backup_taken() {
        // There, a new run needs the tick
        assert!(no_copy_from_here(false, false, false).is_some());
        assert!(no_copy_from_here(false, false, true).is_none());
        // A resumed one had it, and SQLite makes its own
        assert!(no_copy_from_here(false, true, false).is_none());
        assert!(no_copy_from_here(true, false, false).is_none());
    }

    #[test]
    fn only_the_newest_two_copies_stay_and_nothing_else_is_touched() {
        let dir = std::env::temp_dir().join(format!("voipc-copies-{:08x}", rand::random::<u32>()));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("voipc.db");
        let names = [
            "voipc.db",
            "voipc.db-wal",
            // Two copies stay, however their names sort
            "voipc.db.before-import-9",
            "voipc.db.before-import-10",
            "voipc.db.before-import-11",
            // A dead attempt older than the newest copy goes, one at it stays
            "voipc.db.before-import-3.part",
            "voipc.db.before-import-11.part",
            // Not ours
            "voipc.db.before-import-notes",
            "voipc.db.before-import-",
            "voipc.db.before-import-9.bak",
            "other.db.before-import-1",
            "voipc.db.before-resuming-import-",
            // A resumed run's copy counts as a copy, and the one just made stays
            "voipc.db.before-resuming-import-4",
            "voipc.db.before-resuming-import-5",
        ];
        for n in names {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        prune_copies(&db, &dir.join("voipc.db.before-resuming-import-5"));
        let gone = [
            "voipc.db.before-import-9",
            "voipc.db.before-import-10",
            "voipc.db.before-import-3.part",
            "voipc.db.before-resuming-import-4",
        ];
        for n in names {
            assert_eq!(dir.join(n).exists(), !gone.contains(&n), "{n}");
        }
        for n in names {
            let _ = std::fs::remove_file(dir.join(n));
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
