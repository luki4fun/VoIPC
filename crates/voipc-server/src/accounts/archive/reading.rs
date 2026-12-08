//! Reading a channel's archive: who may (who stands in the channel now), what they are shown,
//! and pages that fit a frame.

use super::*;
use crate::accounts::db::archive::{
    dc_channel, discord_ids, id_of, taken_back, JOIN_FIRST, NOT_AN_ID, PAGE_BYTES,
};

use crate::accounts::db::archive::reading::{read_page, row_bytes, shown, Viewer, PAGE_ROWS};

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

/// The reader asking: whose Discord ids, and whether a star admin (who reads what others hid).
pub(super) async fn viewer_of(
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
        let viewer = viewer_of(state, relay, session_id, user).await?;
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
