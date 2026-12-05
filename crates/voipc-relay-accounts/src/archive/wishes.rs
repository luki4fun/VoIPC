//! Someone's wishes on their own rows (hide, erase): the rows a wish reaches, the wishes kept and\ntheir page, and whether a wider hide still covers a narrower show.

use super::*;
use l4f_accounts::util;
use voipc_protocol::messages::{AccountReply, AdminReply};
use voipc_protocol::types::ArchiveWish;

/// Rows of `AdminReply::ArchiveWishes` a reply holds: at most 37 bytes each, under one frame.
const WISHES_PAGE: i64 = 1000;
const ROWS_ANYONE: &str = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive \
     WHERE channel BETWEEN $1 AND $2 AND dc_id BETWEEN $3 AND $4";

/// What a wish covers, channels as a range: 0 is every channel but no row's.
pub fn channels_of(channel: i64) -> (i64, i64) {
    if channel == 0 {
        (1, i64::MAX)
    } else {
        (channel, channel)
    }
}

/// How many rows a wish covers. `author` None: whoever wrote it.
pub async fn rows_under(relay: &Relay, author: Option<i64>, wish: &Wish) -> Result<u64> {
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

pub async fn wish_put(relay: &Relay, authors: &[i64], wish: &Wish) -> Result<()> {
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
pub async fn hides_drop(relay: &Relay, authors: &[i64], scope: &Wish) -> Result<u64> {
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

pub async fn wishes_of(relay: &Relay, author: i64) -> Result<i64> {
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
pub fn under_a_wider_hide(wishes: &Wishes, authors: &[i64], scope: &Wish) -> bool {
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
pub fn said_already(wishes: &Wishes, authors: &[i64], said: &Wish) -> bool {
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
pub fn all_erased(wishes: &Wishes, author: i64) -> bool {
    wishes.get(&author).is_some_and(|list| {
        list.iter()
            .any(|w| w.erase && w.channel == 0 && w.low == 0 && w.high == i64::MAX)
    })
}

pub fn imported_posts(n: u64) -> String {
    if n == 1 {
        "one imported post".to_string()
    } else {
        format!("{} imported posts", counted(n))
    }
}

/// `AdminOp::ArchiveWishes`: by author, past `after`. For a driver about to anonymise, which
/// keeps them in memory for the run: nothing goes in any log. A wish for whoever wrote it, or
/// someone's exclusion, is no business of this: the relay and `MoveExcluded` have those.
pub async fn wishes_page(relay: &Relay, after: Option<ArchiveWish>) -> Result<AccountReply> {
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
