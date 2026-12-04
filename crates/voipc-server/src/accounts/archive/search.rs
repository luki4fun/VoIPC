//! Searching a channel's archive: words folded for case and accents, in chunks under a budget,
//! nothing of it logged.

use super::reading::{row_bytes, shown, Viewer};
use super::*;

const SEARCH_BUSY: &str = "The server is busy searching. Try again in a moment.";
/// Rows a search reads at a time. Small enough that its task yields often.
const SEARCH_CHUNK: i64 = 2000;
const SEARCH_HITS: usize = 50;
/// What holds on a slow disk: a request takes at most a chunk longer than this.
const SEARCH_TIME: Duration = Duration::from_millis(200);
const QUERY_BYTES: usize = 200;
const QUERY_WORDS: usize = 8;

/// Lower case, without accents: the same meaning as the device's own search, and on both
/// databases, which is why this is no `LIKE`.
pub(super) fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let bare: String = text.nfd().filter(|c| !is_combining_mark(*c)).collect();
    bare.to_lowercase()
}

/// Whether every word is somewhere in what a row says, who wrote it, or its thread's name.
fn found_in(row: &ReadRow, words: &[String]) -> bool {
    let (body, name, thread) = (&row.4, &row.3, row.7.as_deref().unwrap_or(""));
    let hay = fold(&format!("{body}\n{name}\n{thread}"));
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Where a search stands: the channel's own flow newest first, then its threads, newest
/// thread first. Past this row, in that order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchAt {
    Flow(i64),
    Threads(i64, i64),
}

impl SearchAt {
    pub(super) fn of(thread: i64, id: i64) -> SearchAt {
        if thread == 0 {
            SearchAt::Flow(id)
        } else {
            SearchAt::Threads(thread, id)
        }
    }

    pub(super) fn text(self) -> String {
        match self {
            SearchAt::Flow(id) => format!("0:{id}"),
            SearchAt::Threads(thread, id) => format!("{thread}:{id}"),
        }
    }

    pub(super) fn parse(text: &str) -> Option<SearchAt> {
        if text.is_empty() {
            return Some(SearchAt::Flow(i64::MAX));
        }
        let (thread, id) = text.split_once(':')?;
        let id = id_of(id)?;
        match thread {
            "0" => Some(SearchAt::Flow(id)),
            thread => Some(SearchAt::Threads(id_of(thread)?, id)),
        }
    }
}

async fn read_chunk(relay: &Relay, channel: i64, at: SearchAt) -> Result<Vec<ReadRow>> {
    Ok(db!(relay.store(), pool => {
        match at {
            SearchAt::Flow(below) => {
                sqlx::query_as(reading!(
                    "WHERE channel = $1 AND thread = 0 AND dc_id < $2 ORDER BY dc_id DESC LIMIT $3"
                ))
                .bind(channel)
                .bind(below)
                .bind(SEARCH_CHUNK)
                .fetch_all(pool)
                .await?
            }
            SearchAt::Threads(thread, below) => {
                sqlx::query_as(reading!(
                    "WHERE channel = $1 AND thread > 0 AND (thread, dc_id) < ($2, $3) \
                     ORDER BY thread DESC, dc_id DESC LIMIT $4"
                ))
                .bind(channel)
                .bind(thread)
                .bind(below)
                .bind(SEARCH_CHUNK)
                .fetch_all(pool)
                .await?
            }
        }
    }))
}

/// Where a search answer stops, whichever comes first.
pub(crate) struct Budget {
    pub hits: usize,
    pub bytes: usize,
    pub until: Instant,
}

/// What a stretch of a search found: rows, where to carry on (`None`: the channel's end), and
/// how many rows it looked at. A scan in Rust and no index: one meaning on both databases and
/// no second code path. What the filter takes is not found by anyone else.
pub(crate) async fn scan(
    relay: &Relay,
    channel: i64,
    words: &[String],
    viewer: &Viewer,
    mut at: SearchAt,
    budget: Budget,
) -> Result<(Vec<ArchiveRow>, Option<SearchAt>, u32)> {
    let wishes = relay.wishes();
    let (mut rows, mut bytes, mut scanned) = (Vec::new(), 0, 0u32);
    loop {
        let chunk = read_chunk(relay, channel, at).await?;
        let whole = chunk.len() as i64 == SEARCH_CHUNK;
        for row in chunk {
            let place = SearchAt::of(row.0, row.1);
            if found_in(&row, words) {
                let row = shown(&wishes, viewer, channel, row).filter(|r| !taken_back(r));
                if let Some(row) = row {
                    let size = row_bytes(&row);
                    if bytes + size > budget.bytes && !rows.is_empty() {
                        return Ok((rows, Some(at), scanned));
                    }
                    bytes += size;
                    rows.push(row);
                }
            }
            scanned += 1;
            at = place;
            if rows.len() >= budget.hits {
                return Ok((rows, Some(at), scanned));
            }
        }
        if !whole {
            match at {
                SearchAt::Flow(_) => at = SearchAt::Threads(i64::MAX, i64::MAX),
                SearchAt::Threads(..) => return Ok((rows, None, scanned)),
            }
        }
        if Instant::now() >= budget.until {
            return Ok((rows, Some(at), scanned));
        }
    }
}

/// `AccountRequest::ArchiveSearch`.
pub(in super::super) async fn search(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    user: AccountId,
    channel_id: ChannelId,
    query: String,
    from: String,
) -> Result<AccountReply> {
    const ME: &str = "ArchiveSearch";
    let Some(archive) = readable(state, session_id, channel_id).await else {
        return Ok(refused(ME, JOIN_FIRST));
    };
    let words: Vec<String> = fold(&query).split_whitespace().map(String::from).collect();
    if query.len() > QUERY_BYTES || words.is_empty() || words.len() > QUERY_WORDS {
        return Ok(refused(ME, "Search for one to eight words."));
    }
    let Some(at) = SearchAt::parse(&from) else {
        return Ok(refused(ME, "That is not where a search stopped."));
    };
    let (rows, next, scanned) = match archive {
        None => (Vec::new(), None, 0),
        Some(channel) => {
            let Ok(_turn) = relay.archive_searches.try_acquire() else {
                return Ok(refused(ME, SEARCH_BUSY));
            };
            let viewer = Viewer::of(state, relay, session_id, user).await?;
            let budget = Budget {
                hits: SEARCH_HITS,
                bytes: PAGE_BYTES,
                until: Instant::now() + SEARCH_TIME,
            };
            scan(relay, channel, &words, &viewer, at, budget).await?
        }
    };
    Ok(AccountReply::ArchiveHits {
        channel_id,
        query,
        from,
        rows,
        next: next.map(SearchAt::text).unwrap_or_default(),
        scanned,
    })
}

#[cfg(test)]
mod tests;
