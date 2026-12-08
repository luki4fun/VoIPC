//! Reading the archive: who reads (`Viewer`), what a row shows them, and a page of rows under\nits byte budget.

use super::*;
use voipc_protocol::discord::snowflake_ms;
use voipc_protocol::types::ArchiveReaction;

/// Rows a page holds at most.
pub const PAGE_ROWS: usize = 200;
/// A row's numbers and the lengths of its strings, at most.
const ROW_OVERHEAD: usize = 96;
/// A reaction's count and the length of its emoji, at most.
const REACTION_OVERHEAD: usize = 8;

/// Who a row is being made ready for.
pub struct Viewer {
    pub ids: Vec<i64>,
    /// Holds `*`: gets a row's Discord id, which members have no use for.
    pub star: bool,
}

fn decimal_or_blank(id: Option<i64>) -> String {
    id.map(|i| i.to_string()).unwrap_or_default()
}

/// A row as this viewer gets it, if they get it. Erased goes for everyone, at once. Hidden
/// is for its author alone: not `*` either. A thread's opening row stays either way, as the
/// way in to the others' replies, with nothing of whoever took it back.
pub fn shown(wishes: &Wishes, viewer: &Viewer, channel: i64, row: ReadRow) -> Option<ArchiveRow> {
    let (thread, id, author, name, body, reply_to, reactions, thread_name, replies, pinned) = row;
    let mine = author.is_some_and(|a| viewer.ids.contains(&a));
    let hidden = match verdict(wishes, author, channel, id) {
        Verdict::Hidden if mine => true,
        Verdict::Shown => false,
        Verdict::Hidden | Verdict::Erased if thread_name.is_some() => {
            return Some(ArchiveRow {
                id: id.to_string(),
                author: String::new(),
                author_id: String::new(),
                at_ms: snowflake_ms(id).max(0) as u64,
                body: String::new(),
                thread: String::new(),
                reply_to: String::new(),
                reactions: Vec::new(),
                pinned: false,
                thread_name: THREAD_TAKEN_BACK.to_string(),
                replies: replies.max(0) as u32,
                mine: false,
                hidden: false,
            });
        }
        Verdict::Hidden | Verdict::Erased => return None,
    };
    Some(ArchiveRow {
        id: id.to_string(),
        author: name,
        author_id: decimal_or_blank(author.filter(|_| viewer.star)),
        at_ms: snowflake_ms(id).max(0) as u64,
        body,
        thread: decimal_or_blank(Some(thread).filter(|t| *t != 0)),
        reply_to: decimal_or_blank(reply_to),
        reactions: reactions
            .and_then(|r| serde_json::from_str(&r).ok())
            .unwrap_or_default(),
        pinned,
        thread_name: thread_name.unwrap_or_default(),
        replies: replies.max(0) as u32,
        mine,
        hidden,
    })
}

/// What a row can come to in a frame, at most.
pub fn row_bytes(row: &ArchiveRow) -> usize {
    let reactions: usize = row
        .reactions
        .iter()
        .map(|r: &ArchiveReaction| r.emoji.len() + REACTION_OVERHEAD)
        .sum();
    ROW_OVERHEAD
        + row.id.len()
        + row.author.len()
        + row.author_id.len()
        + row.body.len()
        + row.thread.len()
        + row.reply_to.len()
        + row.thread_name.len()
        + reactions
}

/// Rows below `below`, newest first, one past a page. Pins cross threads. `pinned = TRUE` is
/// a literal on purpose: a bound value does not match the partial index, and SQLite would
/// scan and sort.
pub async fn read_page(
    relay: &Relay,
    channel: i64,
    thread: i64,
    below: i64,
    pinned: bool,
) -> Result<Vec<ReadRow>> {
    let limit = PAGE_ROWS as i64 + 1;
    Ok(db!(relay.store(), pool => {
        if pinned {
            sqlx::query_as(reading!(
                "WHERE channel = $1 AND pinned = TRUE AND dc_id < $2 ORDER BY dc_id DESC LIMIT $3"
            ))
            .bind(channel)
            .bind(below)
            .bind(limit)
            .fetch_all(pool)
            .await?
        } else {
            sqlx::query_as(reading!(
                "WHERE channel = $1 AND thread = $2 AND dc_id < $3 ORDER BY dc_id DESC LIMIT $4"
            ))
            .bind(channel)
            .bind(thread)
            .bind(below)
            .bind(limit)
            .fetch_all(pool)
            .await?
        }
    }))
}
