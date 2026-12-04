//! The archive's worker: rows that go in batches (deletes, a run's rows, channels gone) and the
//! tidy after them.

use super::*;
use crate::accounts::db::archive::load;

use crate::accounts::db::archive::worker::{all_of, channel_after, run_rows_go, Going};
const TIDY_EVERY: Duration = Duration::from_secs(3600);

/// Whether a channel is here, in memory or its row: one from channels.json has no row and
/// is no orphan.
async fn channel_stands(state: &ServerState, relay: &Relay, conv: &str) -> Result<bool> {
    if state
        .channels
        .read()
        .await
        .values()
        .any(|c| c.gate_key == conv)
    {
        return Ok(true);
    }
    let row: Option<String> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT conv FROM voipc_channels WHERE conv = $1")
            .bind(conv)
            .fetch_optional(pool)
            .await?
    });
    Ok(row.is_some())
}

/// Everything that must go, in batches. Safe to stop anywhere: each part starts over from
/// what the database says.
pub async fn tidy(state: &ServerState, relay: &Relay) -> Result<u64> {
    // The server's shell is another process, and what it did is in the database
    load(relay).await?;
    let mut gone = 0;
    let any: Option<i64> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT channel FROM voipc_archive LIMIT 1")
            .fetch_optional(pool)
            .await?
    });
    if any.is_some() {
        // 1. What people asked to have gone. Every time: it is an index probe each, and it
        // catches a crash and a frame that raced a wish.
        let wishes = relay.wishes();
        for (author, list) in wishes.iter() {
            for wish in list.iter().filter(|w| w.erase) {
                all_of(relay, Going::Roots(*author, wish)).await?;
                gone += all_of(relay, Going::Wished(*author, wish)).await?;
            }
        }
        // 2. Channels that are gone: deleting one's row is what commits its archive, so
        // neither `ChannelDelete` nor an undo needs archive code. 3. Past `archive_days`.
        let floor = (relay.archive_days > 0)
            .then(|| snowflake_floor(log::now_ms() - i64::from(relay.archive_days) * 86_400_000));
        let mut channel = 0;
        while let Some(here) = channel_after(relay, channel).await? {
            channel = here;
            if !channel_stands(state, relay, &format!("c:dc-{channel}")).await? {
                gone += all_of(relay, Going::Channel(channel)).await?;
            } else if let Some(floor) = floor {
                all_of(relay, Going::OldRoots(channel, floor)).await?;
                gone += all_of(relay, Going::Older(channel, floor)).await?;
            }
        }
    }
    // 4. What undone runs filed. Empty or not, or a new run would wait for ever.
    for run in relay.runs_with_rows_to_go().await? {
        gone += run_rows_go(relay, run).await?;
        relay.run_rows_gone(run).await?;
    }
    Ok(gone)
}

/// One task: every hour, and when something is to go. It does not stop reading of what was
/// wished away, which the read filter has already done, so it is in no hurry.
pub async fn worker(state: Arc<ServerState>) {
    let Some(relay) = state.accounts.clone() else {
        return;
    };
    let mut every = tokio::time::interval(TIDY_EVERY);
    loop {
        tokio::select! {
            _ = every.tick() => {}
            () = relay.archive_kick.notified() => {}
        }
        if let Err(e) = tidy(&state, &relay).await {
            warn!("tidying what came from Discord: {e:#}");
        }
    }
}
