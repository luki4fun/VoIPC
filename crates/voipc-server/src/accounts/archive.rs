//! `voipc_archive` (protocol v20): what came from Discord. The one thing here this relay can
//! read, labelled as such, and apart from every live message: a row is never a `ChatMessage`.
//!
//! A row names a Discord id, not an account, so what someone said about it lives apart
//! (`voipc_archive_wishes`, `voipc_import_excluded`) and outlives it, an undo and a new
//! import: nothing filed here can bring back what they deleted. Wishes are read from memory,
//! so filing and reading stop at once and the rows themselves can go in batches later.
//!
//! Who may read is who stands in the channel now, which its gate, password and kicks have
//! already decided. Who opens what, and what they search for, is new knowledge for the relay:
//! it goes in no log, no counter and no row.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use anyhow::Result;
use l4f_accounts::model::AccountId;
use l4f_accounts::oauth::Kind;
use l4f_accounts::store::Store;
use l4f_accounts::util;
use serde::Serialize;
use tracing::warn;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;
use voipc_protocol::discord::{snowflake_floor, snowflake_ms};
use voipc_protocol::messages::{AccountReply, AdminReply};
use voipc_protocol::types::{
    ArchiveAction, ArchiveReaction, ArchiveRow, ArchiveScope, ArchiveTarget, ArchiveWish,
    ChannelId, ImportAttachment, ImportMessage, ImportReaction, ImportThread, SessionId,
    IMPORT_BODY_BYTES, IMPORT_FRAME_ROWS, IMPORT_MESSAGE_ROWS, THREAD_TAKEN_BACK,
};

use super::import::{no_frame, CURSOR_UP, KIND_THREAD_MADE};
use super::modlog::{self, clip};
use super::placeholder::id_ok;
use super::{is_star, log, refused, Relay};
use crate::session::bad_name_char;
use crate::state::ServerState;
/// The same words for a channel not there, one behind a gate, and one not joined.
const JOIN_FIRST: &str = "Join the channel first.";
const NOT_AN_ID: &str = "That is not a Discord id.";

/// How long what `archive_held` read holds. An import's end and an undo drop it, and their last
/// frame sends the layout, on which every app online asks again.
const HELD_KEPT: Duration = Duration::from_secs(60);
/// And bytes: a reply over a frame is not sent at all.
const PAGE_BYTES: usize = 44 * 1024;
/// Searches at once on a relay.
pub(super) const SEARCHES: usize = 2;
/// Rows a transaction of the worker takes, and its breath after: SQLite has one writer, and
/// everyone's sign-ins wait behind it.
pub(crate) const BATCH: i64 = 5000;

/// What a reader may get of a row, in one order. Never `attachments`: those are names for a
/// later backfill. A macro so that each statement stays one `&'static str`.
macro_rules! reading {
    ($rest:literal) => {
        concat!(
            "SELECT thread, dc_id, author_dc_id, author_name, body, reply_to, reactions, \
             thread_name, replies, pinned FROM voipc_archive ",
            $rest
        )
    };
}

/// (thread, id, author, name, body, reply_to, reactions, thread_name, replies, pinned)
pub(super) type ReadRow = (
    i64,
    i64,
    Option<i64>,
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<String>,
    i32,
    bool,
);

/// What someone said, once. A hide can never soften a delete.
pub(super) const WISH_UP: &str = "INSERT INTO voipc_archive_wishes \
     (author_dc_id, channel, low, high, erase, at) VALUES ($1, $2, $3, $4, $5, $6) \
     ON CONFLICT (author_dc_id, channel, low, high) DO UPDATE \
     SET erase = voipc_archive_wishes.erase OR excluded.erase";

/// One author's rows in some channels and a span of ids.
pub(super) const ROWS_BY: &str = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive \
     WHERE author_dc_id = $1 AND channel BETWEEN $2 AND $3 AND dc_id BETWEEN $4 AND $5";

/// A thread's opening row is not among these: `ROOT_BY` and `ROOT_ANYONE` have it.
const ERASE_BY: &str = "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
     (SELECT channel, thread, dc_id FROM voipc_archive \
      WHERE author_dc_id = $1 AND channel BETWEEN $2 AND $3 AND dc_id BETWEEN $4 AND $5 \
      AND thread_name IS NULL LIMIT $6)";
/// By anyone, in one channel (`$1`) or in all (`ERASE_ANYONE_ALL`): two statements, so that
/// each is a range of an index, `(channel, dc_id)` or `(dc_id)`. With `channel BETWEEN` the
/// planner walked the primary key over the whole channel, every pass (W2-3).
const ERASE_ANYONE: &str = "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
     (SELECT channel, thread, dc_id FROM voipc_archive \
      WHERE channel = $1 AND dc_id BETWEEN $2 AND $3 \
      AND thread_name IS NULL LIMIT $4)";
const ERASE_ANYONE_ALL: &str = "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
     (SELECT channel, thread, dc_id FROM voipc_archive \
      WHERE dc_id BETWEEN $1 AND $2 \
      AND thread_name IS NULL LIMIT $3)";

/// A thread's opening row someone took back keeps only that a thread is here: the replies in
/// it are other people's, and it is the way in to them. A macro so that each statement stays
/// one `&'static str`. `$1` is the neutral name.
macro_rules! root_taken_back {
    ($which:literal) => {
        concat!(
            "UPDATE voipc_archive SET author_dc_id = NULL, author_name = '', body = '', \
             reply_to = NULL, reactions = NULL, attachments = NULL, pinned = FALSE, thread_name = $1 \
             WHERE (channel, thread, dc_id) IN (SELECT channel, thread, dc_id FROM voipc_archive \
             WHERE thread_name IS NOT NULL AND ",
            $which,
            ")"
        )
    };
}

pub(crate) mod filing;
pub(crate) mod reading;
pub(crate) mod search;
pub(crate) mod wishes;
pub(crate) mod worker;
const ROOT_BY: &str = root_taken_back!(
    "author_dc_id = $2 AND channel BETWEEN $3 AND $4 AND dc_id BETWEEN $5 AND $6 LIMIT $7"
);
/// Only what is not that already: this wish still covers the row afterwards. In one channel
/// or in all, as `ERASE_ANYONE`.
const ROOT_ANYONE: &str = root_taken_back!(
    "channel = $2 AND dc_id BETWEEN $3 AND $4 \
     AND (author_dc_id IS NOT NULL OR author_name <> '' OR body <> '' OR reply_to IS NOT NULL \
     OR reactions IS NOT NULL OR attachments IS NOT NULL OR pinned = TRUE OR thread_name <> $1) \
     LIMIT $5"
);
const ROOT_ANYONE_ALL: &str = root_taken_back!(
    "dc_id BETWEEN $2 AND $3 \
     AND (author_dc_id IS NOT NULL OR author_name <> '' OR body <> '' OR reply_to IS NOT NULL \
     OR reactions IS NOT NULL OR attachments IS NOT NULL OR pinned = TRUE OR thread_name <> $1) \
     LIMIT $4"
);
/// Past `archive_days`, but its thread has replies inside: it is the way in to them, so it
/// keeps that a thread is here, and none of its words (W2-7). Only what is not that already.
const ROOT_OLD: &str = root_taken_back!(
    "channel = $2 AND thread = 0 AND dc_id < $3 \
     AND EXISTS (SELECT 1 FROM voipc_archive r \
       WHERE r.channel = $2 AND r.thread = voipc_archive.dc_id AND r.dc_id >= $3) \
     AND (author_dc_id IS NOT NULL OR author_name <> '' OR body <> '' OR reply_to IS NOT NULL \
     OR reactions IS NOT NULL OR attachments IS NOT NULL OR pinned = TRUE OR thread_name <> $1) \
     LIMIT $4"
);
/// Past `archive_days`, but not a thread's opening row while its thread has replies inside.
const ERASE_OLD: &str = "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
     (SELECT a.channel, a.thread, a.dc_id FROM voipc_archive a WHERE a.channel = $1 AND a.dc_id < $2 \
      AND NOT (a.thread = 0 AND a.thread_name IS NOT NULL AND EXISTS (SELECT 1 FROM voipc_archive r \
        WHERE r.channel = $1 AND r.thread = a.dc_id AND r.dc_id >= $2)) LIMIT $3)";

/// The statements a tidy pass repeats, for the Round C measurement's query plans.
#[cfg(test)]
pub(crate) const PLANNED: [&str; 8] = [
    ERASE_BY,
    ERASE_ANYONE,
    ERASE_ANYONE_ALL,
    ROOT_BY,
    ROOT_ANYONE,
    ROOT_ANYONE_ALL,
    ROOT_OLD,
    ERASE_OLD,
];

/// What someone said about some rows. `channel` 0: every channel. `low..=high`: Discord ids,
/// so one message, a time span or everything. Without `erase`, hidden from all but its author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    pub channel: i64,
    pub low: i64,
    pub high: i64,
    pub erase: bool,
}

/// By author's Discord id. Key 0: whoever wrote it. Replaced whole on a change, and never
/// read across an await.
pub type Wishes = HashMap<i64, Vec<Wish>>;

/// What the wishes come to for one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Shown,
    /// To its author alone.
    Hidden,
    /// To nobody, and an import does not take it.
    Erased,
}

/// What a row `id` in `channel` by `author` (None: anonymised, or a webhook's) has come to.
/// Erased wins over hidden, whichever came first.
pub fn verdict(wishes: &Wishes, author: Option<i64>, channel: i64, id: i64) -> Verdict {
    let lists = [author.and_then(|a| wishes.get(&a)), wishes.get(&0)];
    let mut said = Verdict::Shown;
    for wish in lists.into_iter().flatten().flatten() {
        if (wish.channel == 0 || wish.channel == channel) && (wish.low..=wish.high).contains(&id) {
            if wish.erase {
                return Verdict::Erased;
            }
            said = Verdict::Hidden;
        }
    }
    said
}

impl Relay {
    pub(crate) fn wishes(&self) -> Arc<Wishes> {
        self.archive_wishes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) async fn archive_private(&self, conv: &str) -> Result<bool> {
        let row: Option<bool> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT archive_private FROM voipc_channels WHERE conv = $1")
                .bind(conv)
                .fetch_optional(pool)
                .await?
        });
        Ok(row.unwrap_or(false))
    }

    /// From now on what this channel keeps counts as private. One way, as the column says.
    pub(crate) async fn archive_private_set(&self, conv: &str) -> Result<()> {
        db!(self.store(), pool => {
            sqlx::query("UPDATE voipc_channels SET archive_private = $1 WHERE conv = $2")
                .bind(true)
                .bind(conv)
                .execute(pool)
                .await?;
        });
        Ok(())
    }

    /// Whether this channel's key names a Discord channel with rows under it, hidden or wordless
    /// ones too. One made in the app has a random uid, and so none.
    pub(crate) async fn holds_archive(&self, conv: &str) -> Result<bool> {
        match dc_channel(conv) {
            Some(channel) => self.channel_holds_rows(channel).await,
            None => Ok(false),
        }
    }

    async fn channel_holds_rows(&self, channel: i64) -> Result<bool> {
        let row: Option<i64> = db!(self.store(), pool => {
            sqlx::query_scalar("SELECT channel FROM voipc_archive WHERE channel = $1 LIMIT 1")
                .bind(channel)
                .fetch_optional(pool)
                .await?
        });
        Ok(row.is_some())
    }

    /// Which of these Discord channels hold rows. Read at most once a minute however many
    /// connect at once: a relay's restart is everyone asking in the same few seconds.
    async fn archive_held(&self, all: Vec<i64>) -> Result<Arc<HashSet<i64>>> {
        let mut held = self.archive_held.lock().await;
        if let Some((at, set)) = held.as_ref() {
            if at.elapsed() < HELD_KEPT {
                return Ok(set.clone());
            }
        }
        let mut set = HashSet::new();
        for channel in all {
            if self.channel_holds_rows(channel).await? {
                set.insert(channel);
            }
        }
        let set = Arc::new(set);
        *held = Some((Instant::now(), set.clone()));
        Ok(set)
    }

    /// An import ended or was undone: which channels hold rows is read afresh.
    pub(super) async fn archive_held_changed(&self) {
        *self.archive_held.lock().await = None;
    }

    /// What people said about rows changed: it holds from here on, and the rows go soon.
    pub(super) async fn archive_changed(&self) -> Result<()> {
        load(self).await?;
        self.archive_kick.notify_one();
        Ok(())
    }
}

/// The wishes from the database, whole. Someone left out who asked for it, or who deleted
/// their account, counts as a wish for everything; someone merely held does not, and their
/// posts keep arriving.
pub async fn load(relay: &Relay) -> Result<()> {
    type WishRow = (i64, i64, i64, i64, bool);
    let (rows, erased): (Vec<WishRow>, Vec<i64>) = db!(relay.store(), pool => {
        (
            sqlx::query_as(
                "SELECT CAST(author_dc_id AS BIGINT), CAST(channel AS BIGINT), CAST(low AS BIGINT),
                        CAST(high AS BIGINT), erase FROM voipc_archive_wishes",
            )
            .fetch_all(pool)
            .await?,
            sqlx::query_scalar("SELECT CAST(dc_id AS BIGINT) FROM voipc_import_excluded WHERE erase = $1")
                .bind(true)
                .fetch_all(pool)
                .await?,
        )
    });
    let mut wishes = Wishes::new();
    for (author, channel, low, high, erase) in rows {
        wishes.entry(author).or_default().push(Wish {
            channel,
            low,
            high,
            erase,
        });
    }
    // Key 0 is whoever wrote it: an id of 0, however it got here, must not mean everybody
    for id in erased.into_iter().filter(|id| *id != 0) {
        wishes.entry(id).or_default().push(Wish {
            channel: 0,
            low: 0,
            high: i64::MAX,
            erase: true,
        });
    }
    *relay
        .archive_wishes
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Arc::new(wishes);
    Ok(())
}

/// A decimal Discord id from a front end, which has them as strings.
pub(super) fn id_of(text: &str) -> Option<i64> {
    text.parse::<u64>()
        .ok()
        .filter(|id| id_ok(*id))
        .map(|id| id as i64)
}

/// The Discord channel behind a channel's key: only one from an import has an archive.
pub(crate) fn dc_channel(gate_key: &str) -> Option<i64> {
    id_of(gate_key.strip_prefix("c:dc-")?)
}

/// Whether this session may read a channel's archive: it stands in it now. Not
/// `voipc_members`: that list is opt-in and capped by `kept_seats`, and reading an archive must not
/// be. Not `info.log` either, which is blank in an anonymous channel, in one hiding its
/// members and with `cloud` off. One answer for a gated channel and for none at all.
/// `None`: refused. `Some(None)`: may read, and it has no archive. `Some(Some(id))`: read that.
async fn readable(
    state: &ServerState,
    session_id: SessionId,
    channel_id: ChannelId,
) -> Option<Option<i64>> {
    let uid = state
        .sessions
        .get(&session_id)
        .filter(|s| s.account.is_some())?
        .user_id;
    let channels = state.channels.read().await;
    let c = channels.get(&channel_id)?;
    (c.members.contains(&uid) && !c.info.anonymous && state.passes(session_id, &c.gate.groups))
        .then(|| dc_channel(&c.gate_key))
}

/// The Discord ids this account has linked: what makes a row its own. A name proves nothing.
pub(super) async fn discord_ids(relay: &Relay, user: AccountId) -> Result<Vec<i64>> {
    let kind = Kind::Discord.credential_kind();
    let linked = relay.store().credentials_of(user, &kind).await?;
    Ok(linked
        .iter()
        .filter_map(|c| id_of(std::str::from_utf8(&c.ext_id).ok()?))
        .collect())
}

/// A thread's opening row with nothing left of it: there to open the thread, and neither a pin
/// nor a search hit. What a search matched in it would say what was taken back.
fn taken_back(row: &ArchiveRow) -> bool {
    row.thread_name == THREAD_TAKEN_BACK && row.body.is_empty() && row.author.is_empty()
}

/// A row as its table holds it, for tests.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ArchivedRow {
    pub author: Option<i64>,
    pub name: String,
    pub body: String,
    pub reply_to: Option<i64>,
    pub reactions: Option<String>,
    pub attachments: Option<String>,
    pub thread_name: Option<String>,
    pub replies: i32,
    pub pinned: bool,
    pub import_id: i64,
}

#[cfg(test)]
pub(crate) async fn archived_row(
    relay: &Relay,
    channel: i64,
    thread: i64,
    id: i64,
) -> Result<Option<ArchivedRow>> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        Option<i64>,
        String,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        i32,
        bool,
        i64,
    )> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT author_dc_id, author_name, body, reply_to, reactions, attachments, thread_name,
                    replies, pinned, import_id
             FROM voipc_archive WHERE channel = $1 AND thread = $2 AND dc_id = $3",
        )
        .bind(channel)
        .bind(thread)
        .bind(id)
        .fetch_optional(pool)
        .await?
    });
    Ok(row.map(
        |(
            author,
            name,
            body,
            reply_to,
            reactions,
            attachments,
            thread_name,
            replies,
            pinned,
            import_id,
        )| {
            ArchivedRow {
                author,
                name,
                body,
                reply_to,
                reactions,
                attachments,
                thread_name,
                replies,
                pinned,
                import_id,
            }
        },
    ))
}

#[cfg(test)]
mod tests;
