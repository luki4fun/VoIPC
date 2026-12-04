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

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use l4f_accounts::model::AccountId;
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

use super::db::import::{no_frame, CURSOR_UP, KIND_THREAD_MADE};
use super::db::modlog::clip;
use super::modlog;
use super::placeholder::id_ok;
use super::{is_star, log, refused, Relay};
use crate::session::bad_name_char;
use crate::state::ServerState;

// The tables, by one glob while the parts below still reach them as `super::` (d8 splits them)
use super::db::archive::*;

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

pub(crate) mod filing;
pub(crate) mod reading;
pub(crate) mod search;
pub(crate) mod wishes;
pub(crate) mod worker;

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
