//! Searching a channel's archive: words folded for case and accents, in chunks under a budget,
//! nothing of it logged.

use super::*;
use crate::accounts::db::archive::{JOIN_FIRST, PAGE_BYTES};

use crate::accounts::db::archive::search::{fold, scan, Budget, SearchAt};

const SEARCH_BUSY: &str = "The server is busy searching. Try again in a moment.";
const SEARCH_HITS: usize = 50;
/// What holds on a slow disk: a request takes at most a chunk longer than this.
const SEARCH_TIME: Duration = Duration::from_millis(200);
const QUERY_BYTES: usize = 200;
const QUERY_WORDS: usize = 8;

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
            let viewer = super::reading::viewer_of(state, relay, session_id, user).await?;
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
