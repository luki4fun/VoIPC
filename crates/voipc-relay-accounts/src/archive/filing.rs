//! Filing what came from Discord: the limits a row is cut to, the rows and threads put, and\nwhat is gone from a part already read.

use super::*;
use crate::import::{CURSOR_UP, KIND_THREAD_MADE};
use crate::modlog::clip;
use serde::Serialize;
use voipc_protocol::names::bad_name_char;
use voipc_protocol::types::{
    ImportAttachment, ImportMessage, ImportReaction, ImportThread, IMPORT_BODY_BYTES,
    IMPORT_MESSAGE_ROWS,
};

/// VARCHAR limits hold on Postgres only: these are in characters, as those are.
const AUTHOR_CHARS: usize = 64;
const THREAD_CHARS: usize = 100;
const MAX_REACTIONS: usize = 20;
const EMOJI_CHARS: usize = 64;
const MAX_ATTACHMENTS: usize = 20;
const FILE_NAME_CHARS: usize = 128;
const MIME_CHARS: usize = 64;
/// A row a frame dropped, if a thread opens on it: a run files its threads first.
const ROOT_ONE: &str = root_taken_back!("channel = $2 AND thread = 0 AND dc_id = $3");

const FILE_ROW: &str =
    "INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, \
     body, reply_to, reactions, attachments, pinned, import_id) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
     ON CONFLICT (channel, thread, dc_id) DO UPDATE SET \
     author_dc_id = excluded.author_dc_id, author_name = excluded.author_name, \
     body = excluded.body, reply_to = excluded.reply_to, reactions = excluded.reactions, \
     attachments = excluded.attachments, pinned = excluded.pinned";

/// `$7` is the neutral name. Who named a thread counts as its author only on a row with no name
/// and no words: words with no id on them are an anonymised person's or a webhook's. Filed
/// neutral, such a row is that from then on, and only its count moves: a later run names the
/// thread again, and its owner need not be who took the words back.
const FILE_THREAD: &str = "INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, \
     author_name, body, thread_name, replies, import_id) VALUES ($1, 0, $2, $3, '', '', $4, $5, $6) \
     ON CONFLICT (channel, thread, dc_id) DO UPDATE SET author_dc_id = CASE \
     WHEN voipc_archive.author_name <> '' OR voipc_archive.body <> '' THEN voipc_archive.author_dc_id \
     WHEN voipc_archive.author_dc_id IS NULL AND voipc_archive.thread_name = $7 THEN NULL \
     WHEN excluded.author_dc_id IS NULL AND excluded.thread_name = $7 THEN NULL \
     ELSE COALESCE(voipc_archive.author_dc_id, excluded.author_dc_id) END, \
     thread_name = CASE WHEN voipc_archive.author_dc_id IS NULL AND voipc_archive.author_name = '' \
     AND voipc_archive.body = '' AND voipc_archive.thread_name = $7 \
     THEN voipc_archive.thread_name ELSE excluded.thread_name END, replies = excluded.replies";

/// A body as it is kept: what a person can read, with its lines. Postgres refuses a NUL, and
/// `clip` would eat the newlines.
pub fn clean_body(body: &str) -> String {
    body.chars()
        .filter(|c| *c >= ' ' || matches!(c, '\n' | '\t'))
        .collect()
}

/// A name as `session::bad_name_char` has names: nothing invisible, nothing it can hide behind.
pub fn clean_name(name: &str, chars: usize) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !bad_name_char(*c))
        .take(chars)
        .collect();
    // One of only what draws nothing is none: a blank author, or a blank thread (W1-36)
    if voipc_protocol::names::draws_something(&kept) {
        kept.trim().to_string()
    } else {
        String::new()
    }
}

/// A thread's name as kept. One that shows nothing goes by the neutral name: an empty one
/// would be no way in to its replies (`thread_name` is what marks an opening row).
pub fn thread_title(name: &str) -> String {
    let name = clean_name(name, THREAD_CHARS);
    if name.is_empty() {
        THREAD_TAKEN_BACK.to_string()
    } else {
        name
    }
}

/// JSON, or NULL for nothing, so most rows pay nothing.
fn json_of<T: Serialize>(rows: Vec<T>) -> Result<Option<String>> {
    Ok(if rows.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&rows)?)
    })
}

/// A row ready for its table, whatever the importer did.
struct Filed {
    thread: i64,
    id: i64,
    author: Option<i64>,
    name: String,
    body: String,
    reply_to: Option<i64>,
    reactions: Option<String>,
    attachments: Option<String>,
    pinned: bool,
}

fn filed(row: &ImportMessage, thread: i64) -> Result<Filed> {
    let reactions = row
        .reactions
        .iter()
        .take(MAX_REACTIONS)
        .map(|r| ImportReaction {
            emoji: clip(&r.emoji, EMOJI_CHARS),
            count: r.count,
        })
        .collect();
    let attachments = row
        .attachments
        .iter()
        .take(MAX_ATTACHMENTS)
        .map(|a| ImportAttachment {
            id: a.id,
            name: clip(&a.name, FILE_NAME_CHARS),
            bytes: a.bytes,
            mime: clip(&a.mime, MIME_CHARS),
        })
        .collect();
    let id = row.id as i64;
    Ok(Filed {
        // A thread's first message can have the thread's id: it is the root, not filed twice
        thread: if id == thread { 0 } else { thread },
        id,
        author: row.author.map(|a| a as i64),
        name: clean_name(&row.author_name, AUTHOR_CHARS),
        body: clean_body(&row.body),
        reply_to: row.reply_to.map(|r| r as i64),
        reactions: json_of(reactions)?,
        attachments: json_of(attachments)?,
        pinned: row.pinned,
    })
}

/// One frame and its cursor (uid, high), all or nothing, so a crash cannot pass what was
/// stored. A row keeps the run that first brought it, so undoing a delta leaves it, and only
/// `archive_threads` writes a thread's name and count. Rows wished away are counted and
/// dropped, so neither a delta nor a run after an undo brings them back, and a thread opening on
/// one is left neutral, as the worker would: its name may be those words. `Ok`: (stored, skipped).
pub async fn archive_put(
    relay: &Relay,
    import_id: i64,
    channel: i64,
    thread: i64,
    rows: &[ImportMessage],
    cursor: (i64, i64),
) -> Result<(u32, u32)> {
    let wishes = relay.wishes();
    let mut kept = Vec::with_capacity(rows.len());
    let mut wished_away = Vec::new();
    for row in rows {
        let (id, author) = (row.id as i64, row.author.map(|a| a as i64));
        if verdict(&wishes, author, channel, id) == Verdict::Erased {
            wished_away.push(id);
        } else {
            kept.push(filed(row, thread)?);
        }
    }
    let (stored, skipped) = (kept.len(), wished_away.len());
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        for f in &kept {
            sqlx::query(FILE_ROW)
                .bind(channel)
                .bind(f.thread)
                .bind(f.id)
                .bind(f.author)
                .bind(&f.name)
                .bind(&f.body)
                .bind(f.reply_to)
                .bind(f.reactions.as_deref())
                .bind(f.attachments.as_deref())
                .bind(f.pinned)
                .bind(import_id)
                .execute(&mut *tx)
                .await?;
        }
        for id in &wished_away {
            sqlx::query(ROOT_ONE)
                .bind(THREAD_TAKEN_BACK)
                .bind(channel)
                .bind(*id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(CURSOR_UP)
            .bind(cursor.0)
            .bind(import_id)
            .bind(cursor.1)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE voipc_imports SET archive_rows = archive_rows + $1 WHERE id = $2")
            .bind(stored as i64)
            .bind(import_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    });
    Ok((stored as u32, skipped as u32))
}

/// Each thread's root row: its name and count, on the message it started from if there is
/// one, whichever comes first, and with an empty body if there is none. Who named it counts as
/// its author if the row is no one's message, so that their wishes reach the name. A thread
/// opened on a message an earlier run filed goes in the ledger, for an undo.
pub async fn archive_threads(
    relay: &Relay,
    import_id: i64,
    threads: &[ImportThread],
) -> Result<()> {
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        for t in threads {
            sqlx::query(
                "INSERT INTO voipc_import_items (kind, dc_id, import_id, local) \
                 SELECT $1, dc_id, $2, $3 FROM voipc_archive \
                 WHERE channel = $4 AND thread = 0 AND dc_id = $5 AND import_id <> $2 \
                   AND thread_name IS NULL \
                 ON CONFLICT (kind, dc_id) DO NOTHING",
            )
            .bind(KIND_THREAD_MADE)
            .bind(import_id)
            .bind(t.parent.to_string())
            .bind(t.parent as i64)
            .bind(t.id as i64)
            .execute(&mut *tx)
            .await?;
            sqlx::query(FILE_THREAD)
                .bind(t.parent as i64)
                .bind(t.id as i64)
                .bind(t.owner.map(|o| o as i64))
                .bind(thread_title(&t.name))
                .bind(t.replies.min(i32::MAX as u32) as i32)
                .bind(import_id)
                .bind(THREAD_TAKEN_BACK)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

/// Whether anyone's wish takes a row at `id` in `channel`. A thread's frame names who opened
/// it, not who wrote the message it opened on, so whose wish it was cannot be told here.
pub fn erased_by_anyone(wishes: &Wishes, channel: i64, id: i64) -> bool {
    wishes.values().flatten().any(|w| {
        w.erase && (w.channel == 0 || w.channel == channel) && (w.low..=w.high).contains(&id)
    })
}

/// Whether the message a thread opened on is missing from a part of `channel` a run has
/// already read (runs not undone). Then it was taken back before the thread opened, and the
/// worker took its row whole, since no thread was on it yet: the title Discord gives the
/// thread may be its words. A message this run has not reached is not missing. `read_to`
/// keeps each channel's cursor for the frame.
pub async fn gone_from_read_part(
    relay: &Relay,
    read_to: &mut HashMap<i64, Option<i64>>,
    channel: i64,
    id: i64,
) -> Result<bool> {
    let high = match read_to.get(&channel) {
        Some(high) => *high,
        None => {
            let high: Option<i64> = db!(relay.store(), pool => {
                sqlx::query_scalar(
                    "SELECT CAST(MAX(c.high) AS BIGINT) FROM voipc_import_cursors c \
                     JOIN voipc_imports i ON i.id = c.import_id \
                     WHERE c.uid = $1 AND i.undone_at IS NULL",
                )
                .bind(channel)
                .fetch_one(pool)
                .await?
            });
            read_to.insert(channel, high);
            high
        }
    };
    if high.is_none_or(|high| id > high) {
        return Ok(false);
    }
    let here: Option<i64> = db!(relay.store(), pool => {
        sqlx::query_scalar(
            "SELECT dc_id FROM voipc_archive WHERE channel = $1 AND thread = 0 AND dc_id = $2",
        )
        .bind(channel)
        .bind(id)
        .fetch_optional(pool)
        .await?
    });
    Ok(here.is_none())
}

/// What is wrong with a frame on its face, whatever the importer did.
pub fn frame_ok(channel: u64, thread: Option<u64>, high: u64, rows: &[ImportMessage]) -> bool {
    rows.len() <= IMPORT_MESSAGE_ROWS
        && id_ok(channel)
        && thread.is_none_or(id_ok)
        && id_ok(high)
        && rows.iter().all(|r| {
            id_ok(r.id)
                && r.author.is_none_or(id_ok)
                && r.reply_to.is_none_or(id_ok)
                && r.body.len() <= IMPORT_BODY_BYTES
        })
}

#[cfg(test)]
mod tests;
