//! Reading a channel's archive: who may (who stands in the channel now), what they are shown,
//! and pages that fit a frame.

use super::*;

/// Rows a page holds at most.
const PAGE_ROWS: usize = 200;
/// A row's numbers and the lengths of its strings, at most.
const ROW_OVERHEAD: usize = 96;
/// A reaction's count and the length of its emoji, at most.
const REACTION_OVERHEAD: usize = 8;

/// `AccountRequest::ArchiveChannels`: of the channels this session stands in and may read,
/// which hold anything. Asked at connect, at a join and as an import ends, so that opening one
/// asks the relay nothing.
pub(in super::super) async fn channels(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
) -> Result<AccountReply> {
    let Some(uid) = state
        .sessions
        .get(&session_id)
        .filter(|s| s.account.is_some())
        .map(|s| s.user_id)
    else {
        return Ok(refused("ArchiveChannels", JOIN_FIRST));
    };
    let (all, theirs) = {
        let channels = state.channels.read().await;
        let all: Vec<i64> = channels
            .values()
            .filter_map(|c| dc_channel(&c.gate_key))
            .collect();
        let theirs: Vec<(ChannelId, i64)> = channels
            .values()
            .filter(|c| {
                c.members.contains(&uid)
                    && !c.info.anonymous
                    && state.passes(session_id, &c.gate.groups)
            })
            .filter_map(|c| Some((c.info.channel_id, dc_channel(&c.gate_key)?)))
            .collect();
        (all, theirs)
    };
    let held = relay.archive_held(all).await?;
    Ok(AccountReply::ArchiveChannels {
        channels: theirs
            .into_iter()
            .filter(|(_, dc)| held.contains(dc))
            .map(|(id, _)| id)
            .collect(),
    })
}

/// Who a row is being made ready for.
pub(crate) struct Viewer {
    pub ids: Vec<i64>,
    /// Holds `*`: gets a row's Discord id, which members have no use for.
    pub star: bool,
}

impl Viewer {
    pub(super) async fn of(
        state: &ServerState,
        relay: &Relay,
        session_id: SessionId,
        user: AccountId,
    ) -> Result<Viewer> {
        let star = state
            .sessions
            .get(&session_id)
            .and_then(|s| s.account.as_ref().map(|a| is_star(&a.scopes)))
            .unwrap_or(false);
        Ok(Viewer {
            ids: discord_ids(relay, user).await?,
            star,
        })
    }
}

fn decimal_or_blank(id: Option<i64>) -> String {
    id.map(|i| i.to_string()).unwrap_or_default()
}

/// A row as this viewer gets it, if they get it. Erased goes for everyone, at once. Hidden
/// is for its author alone: not `*` either. A thread's opening row stays either way, as the
/// way in to the others' replies, with nothing of whoever took it back.
pub(super) fn shown(
    wishes: &Wishes,
    viewer: &Viewer,
    channel: i64,
    row: ReadRow,
) -> Option<ArchiveRow> {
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
pub(super) fn row_bytes(row: &ArchiveRow) -> usize {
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
pub(in super::super) async fn read_page(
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

/// `AccountRequest::ArchiveFetch`. An empty first page is how a client learns a channel has
/// no archive, so nothing is broadcast and a channel's list is not reshaped for it.
#[allow(clippy::too_many_arguments)]
pub(in super::super) async fn fetch(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    user: AccountId,
    channel_id: ChannelId,
    thread: String,
    before: String,
    pinned: bool,
) -> Result<AccountReply> {
    const ME: &str = "ArchiveFetch";
    let Some(archive) = readable(state, session_id, channel_id).await else {
        return Ok(refused(ME, JOIN_FIRST));
    };
    let (Some(in_thread), Some(below)) = (
        if thread.is_empty() {
            Some(0)
        } else {
            id_of(&thread)
        },
        if before.is_empty() {
            Some(i64::MAX)
        } else {
            id_of(&before)
        },
    ) else {
        return Ok(refused(ME, NOT_AN_ID));
    };
    let (mut rows, mut next) = (Vec::new(), String::new());
    if let Some(channel) = archive {
        let read = read_page(relay, channel, in_thread, below, pinned).await?;
        let mut more = read.len() > PAGE_ROWS;
        let viewer = Viewer::of(state, relay, session_id, user).await?;
        let wishes = relay.wishes();
        let (mut bytes, mut last) = (0, 0);
        for row in read.into_iter().take(PAGE_ROWS) {
            let id = row.1;
            let row = shown(&wishes, &viewer, channel, row).filter(|r| !(pinned && taken_back(r)));
            if let Some(row) = row {
                bytes += row_bytes(&row);
                if bytes > PAGE_BYTES && !rows.is_empty() {
                    more = true;
                    break;
                }
                rows.push(row);
            }
            // Also when the filter took it: a page of erased rows still moves on
            last = id;
        }
        if more {
            next = last.to_string();
        }
    }
    Ok(AccountReply::ArchivePage {
        channel_id,
        thread,
        before,
        pinned,
        rows,
        next,
    })
}
