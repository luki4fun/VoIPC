//! Someone's wishes over their own imported rows: a hide or a delete of theirs, what an
//! operator deletes by author, and the pages of them.

use super::*;
use crate::accounts::db::archive::{
    dc_channel, discord_ids, id_of, load, Wish, JOIN_FIRST, NOT_AN_ID,
};

use crate::accounts::db::archive::wishes::{
    all_erased, hides_drop, imported_posts, rows_under, said_already, under_a_wider_hide, wish_put,
    wishes_of,
};

const LINK_FIRST: &str =
    "Link your Discord account first: that is how this server knows which posts are yours.";
const SHOW_THOSE_FIRST: &str = "This is hidden with the rest of yours here. Show those first.";
const WISHES_FULL: &str = "Hide or delete everything of yours here instead.";
/// What one account can say about single rows: every wish lives in memory.
const WISHES_PER_AUTHOR: i64 = 1000;

/// `AccountRequest::ArchiveMine`. Each wish is keyed by the person's own id, so one naming
/// someone else's row matches nothing: no ownership read is needed, and that is the safety of
/// it. `Everything` goes through no gate: someone who lost a channel can still erase what
/// they wrote in it. No row in the log and no code: it is their own and takes no privilege,
/// and it may be an account with no codes.
pub(in super::super) async fn mine(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    user: AccountId,
    action: ArchiveAction,
    scope: ArchiveScope,
) -> Result<AccountReply> {
    const ME: &str = "ArchiveMine";
    let ids = discord_ids(relay, user).await?;
    if ids.is_empty() {
        return Ok(refused(ME, LINK_FIRST));
    }
    let erase = action == ArchiveAction::Delete;
    let whole = matches!(scope, ArchiveScope::Everything);
    let wish = match &scope {
        ArchiveScope::Everything => Some(Wish {
            channel: 0,
            low: 0,
            high: i64::MAX,
            erase,
        }),
        ArchiveScope::Channel { channel_id } => {
            let Some(archive) = readable(state, session_id, *channel_id).await else {
                return Ok(refused(ME, JOIN_FIRST));
            };
            archive.map(|channel| Wish {
                channel,
                low: 0,
                high: i64::MAX,
                erase,
            })
        }
        ArchiveScope::Message { channel_id, id } => {
            let Some(archive) = readable(state, session_id, *channel_id).await else {
                return Ok(refused(ME, JOIN_FIRST));
            };
            let Some(id) = id_of(id) else {
                return Ok(refused(ME, NOT_AN_ID));
            };
            archive.map(|channel| Wish {
                channel,
                low: id,
                high: id,
                erase,
            })
        }
    };
    let Some(wish) = wish else {
        return Ok(AccountReply::ArchiveMineDone { action, rows: 0 });
    };
    let mut rows = 0;
    for id in &ids {
        if action == ArchiveAction::Count && all_erased(&relay.wishes(), *id) {
            continue;
        }
        rows += rows_under(relay, Some(*id), &wish).await?;
    }
    match action {
        ArchiveAction::Count => {}
        ArchiveAction::Hide | ArchiveAction::Delete => {
            if said_already(&relay.wishes(), &ids, &wish) {
                return Ok(AccountReply::ArchiveMineDone { action, rows });
            }
            if !whole {
                for id in &ids {
                    if wishes_of(relay, *id).await? >= WISHES_PER_AUTHOR {
                        return Ok(refused(ME, WISHES_FULL));
                    }
                }
            }
            wish_put(relay, &ids, &wish).await?;
            // A hide only changes who reads: the worker has nothing to do for it
            if erase {
                relay.archive_changed().await?;
            } else {
                load(relay).await?;
            }
        }
        ArchiveAction::Show => {
            if under_a_wider_hide(&relay.wishes(), &ids, &wish) {
                return Ok(refused(ME, SHOW_THOSE_FIRST));
            }
            if hides_drop(relay, &ids, &wish).await? > 0 {
                load(relay).await?;
            }
        }
    }
    Ok(AccountReply::ArchiveMineDone { action, rows })
}

/// What `AdminOp::ArchiveDelete` would write, ahead of its code: whose rows (0: whoever wrote
/// it, the way to reach an anonymised row), and which.
pub(in super::super) async fn delete_target(
    state: &ServerState,
    target: &ArchiveTarget,
) -> std::result::Result<(i64, Wish), &'static str> {
    match target {
        ArchiveTarget::Author { id } => {
            let author = id_of(id).ok_or(NOT_AN_ID)?;
            Ok((
                author,
                Wish {
                    channel: 0,
                    low: 0,
                    high: i64::MAX,
                    erase: true,
                },
            ))
        }
        ArchiveTarget::Message { channel_id, id } => {
            let id = id_of(id).ok_or(NOT_AN_ID)?;
            let channel = state
                .channels
                .read()
                .await
                .get(channel_id)
                .and_then(|c| dc_channel(&c.gate_key))
                .ok_or("That channel holds nothing from Discord.")?;
            Ok((
                0,
                Wish {
                    channel,
                    low: id,
                    high: id,
                    erase: true,
                },
            ))
        }
    }
}

/// `AdminOp::ArchiveDelete`, past its code. The row first, with no name and no target: it
/// outlives the person, and someone who asked to be removed should not be named for months.
pub(in super::super) async fn delete(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    author: i64,
    wish: &Wish,
) -> Result<AccountReply> {
    let by = (author != 0).then_some(author);
    let rows = rows_under(relay, by, wish).await?;
    let row = crate::accounts::db::modlog::Entry {
        action: "archive_delete",
        detail: &imported_posts(rows),
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping a deletion from the archive: {e:#}");
        return Ok(refused(
            "Admin",
            "That could not be kept, so nothing was removed.",
        ));
    }
    wish_put(relay, &[author], wish).await?;
    relay.archive_changed().await?;
    Ok(AccountReply::Admin(AdminReply::ArchiveDeleted { rows }))
}
