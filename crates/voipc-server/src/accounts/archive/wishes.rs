//! Someone's wishes over their own imported rows: a hide or a delete of theirs, what an
//! operator deletes by author, and the pages of them.

use super::*;

const LINK_FIRST: &str =
    "Link your Discord account first: that is how this server knows which posts are yours.";
const SHOW_THOSE_FIRST: &str = "This is hidden with the rest of yours here. Show those first.";
const WISHES_FULL: &str = "Hide or delete everything of yours here instead.";
/// What one account can say about single rows: every wish lives in memory.
const WISHES_PER_AUTHOR: i64 = 1000;
/// Rows of `AdminReply::ArchiveWishes` a reply holds: at most 37 bytes each, under one frame.
const WISHES_PAGE: i64 = 1000;
const ROWS_ANYONE: &str = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive \
     WHERE channel BETWEEN $1 AND $2 AND dc_id BETWEEN $3 AND $4";

/// What a wish covers, channels as a range: 0 is every channel but no row's.
pub(super) fn channels_of(channel: i64) -> (i64, i64) {
    if channel == 0 {
        (1, i64::MAX)
    } else {
        (channel, channel)
    }
}

/// How many rows a wish covers. `author` None: whoever wrote it.
pub(in super::super) async fn rows_under(
    relay: &Relay,
    author: Option<i64>,
    wish: &Wish,
) -> Result<u64> {
    let (first, last) = channels_of(wish.channel);
    let n: i64 = db!(relay.store(), pool => {
        match author {
            Some(author) => {
                sqlx::query_scalar(ROWS_BY)
                    .bind(author)
                    .bind(first)
                    .bind(last)
                    .bind(wish.low)
                    .bind(wish.high)
                    .fetch_one(pool)
                    .await?
            }
            None => {
                sqlx::query_scalar(ROWS_ANYONE)
                    .bind(first)
                    .bind(last)
                    .bind(wish.low)
                    .bind(wish.high)
                    .fetch_one(pool)
                    .await?
            }
        }
    });
    Ok(n.max(0) as u64)
}

pub(in super::super) async fn wish_put(relay: &Relay, authors: &[i64], wish: &Wish) -> Result<()> {
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        for author in authors {
            sqlx::query(WISH_UP)
                .bind(*author)
                .bind(wish.channel)
                .bind(wish.low)
                .bind(wish.high)
                .bind(wish.erase)
                .bind(util::now())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

/// The hides inside this scope go, and how many did. A delete is for good.
pub(in super::super) async fn hides_drop(
    relay: &Relay,
    authors: &[i64],
    scope: &Wish,
) -> Result<u64> {
    let (first, last) = match scope.channel {
        0 => (0, i64::MAX),
        c => (c, c),
    };
    Ok(db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        let mut gone = 0;
        for author in authors {
            gone += sqlx::query(
                "DELETE FROM voipc_archive_wishes WHERE author_dc_id = $1 AND erase = $2
                   AND channel BETWEEN $3 AND $4 AND low >= $5 AND high <= $6",
            )
            .bind(*author)
            .bind(false)
            .bind(first)
            .bind(last)
            .bind(scope.low)
            .bind(scope.high)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        gone
    }))
}

pub(in super::super) async fn wishes_of(relay: &Relay, author: i64) -> Result<i64> {
    Ok(db!(relay.store(), pool => {
        sqlx::query_scalar(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes WHERE author_dc_id = $1",
        )
        .bind(author)
        .fetch_one(pool)
        .await?
    }))
}

/// Whether a hide wider than `scope`, which `Show` on `scope` would not reach, covers it.
pub(super) fn under_a_wider_hide(wishes: &Wishes, authors: &[i64], scope: &Wish) -> bool {
    authors
        .iter()
        .filter_map(|a| wishes.get(a))
        .flatten()
        .any(|w| {
            let covers = (w.channel == 0 || w.channel == scope.channel)
                && w.low <= scope.low
                && w.high >= scope.high;
            let inside = w.channel == scope.channel && w.low >= scope.low && w.high <= scope.high;
            !w.erase && covers && !inside
        })
}

/// Whether all of `authors` have said this, or more: nothing to write, read again or wake for.
fn said_already(wishes: &Wishes, authors: &[i64], said: &Wish) -> bool {
    authors.iter().all(|a| {
        wishes.get(a).is_some_and(|list| {
            list.iter().any(|w| {
                (w.channel, w.low, w.high) == (said.channel, said.low, said.high)
                    && (w.erase || !said.erase)
            })
        })
    })
}

/// Whether everything by this author is going: gone for every reader already, whatever the
/// worker has reached. A count that went by the rows alone would still read the old number.
fn all_erased(wishes: &Wishes, author: i64) -> bool {
    wishes.get(&author).is_some_and(|list| {
        list.iter()
            .any(|w| w.erase && w.channel == 0 && w.low == 0 && w.high == i64::MAX)
    })
}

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

/// In thousands, as a person reads a count in the log.
pub(in super::super) fn counted(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

pub(super) fn imported_posts(n: u64) -> String {
    if n == 1 {
        "one imported post".to_string()
    } else {
        format!("{} imported posts", counted(n))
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

/// `AdminOp::ArchiveWishes`: by author, past `after`. For a driver about to anonymise, which
/// keeps them in memory for the run: nothing goes in any log. A wish for whoever wrote it, or
/// someone's exclusion, is no business of this: the relay and `MoveExcluded` have those.
pub(in super::super) async fn wishes_page(
    relay: &Relay,
    after: Option<ArchiveWish>,
) -> Result<AccountReply> {
    type Row = (i64, i64, i64, i64, bool);
    let fits = |id: u64| i64::try_from(id).unwrap_or(i64::MAX);
    let at = after.map_or((0, -1, -1, -1), |w| {
        (fits(w.author), fits(w.channel), fits(w.low), fits(w.high))
    });
    let mut rows: Vec<Row> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT CAST(author_dc_id AS BIGINT), CAST(channel AS BIGINT), CAST(low AS BIGINT),
                    CAST(high AS BIGINT), erase
             FROM voipc_archive_wishes
             WHERE author_dc_id <> 0 AND (author_dc_id, channel, low, high) > ($1, $2, $3, $4)
             ORDER BY author_dc_id, channel, low, high LIMIT $5",
        )
        .bind(at.0)
        .bind(at.1)
        .bind(at.2)
        .bind(at.3)
        .bind(WISHES_PAGE + 1)
        .fetch_all(pool)
        .await?
    });
    let more = rows.len() as i64 > WISHES_PAGE;
    rows.truncate(WISHES_PAGE as usize);
    Ok(AccountReply::Admin(AdminReply::ArchiveWishes {
        rows: rows
            .into_iter()
            .map(|(author, channel, low, high, erase)| ArchiveWish {
                author: author as u64,
                channel: channel as u64,
                low: low as u64,
                high: high as u64,
                erase,
            })
            .collect(),
        more,
    }))
}

#[cfg(test)]
mod tests;
