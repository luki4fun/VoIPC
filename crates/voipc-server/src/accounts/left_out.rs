//! Leaving someone out of the move (`AdminOp::MoveExclude`): the mod log's row, then the
//! exclusion written, and an account nobody opened dropped.

use super::db::modlog::Entry;
use super::db::placeholder::account_of;
use super::db::placeholder::left_out::{exclude_write, excluded_erase, excluded_page};
use super::*;
use voipc_protocol::types::SessionId;

/// `AdminOp::MoveExclude`, past its code. The log's row first, naming nobody: it outlives the
/// person, and the point of being left out is not being named. Holding (`erase` off) makes no
/// account and leaves their posts; leaving out takes those for good. Letting someone back in
/// after that leaves it so, by a wish up to now: their new posts come, the old ones never.
pub(super) async fn exclude(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    dc_id: i64,
    on: bool,
    erase: bool,
) -> Result<AccountReply> {
    let held = excluded_erase(relay, dc_id).await?;
    if !on && held.is_none() {
        return excluded_page(relay, 0).await;
    }
    let row = Entry {
        action: if on {
            "import_exclude"
        } else {
            "import_include"
        },
        detail: "one member",
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping someone's leaving out: {e:#}");
        return Ok(refused("Admin", "That could not be kept."));
    }
    exclude_write(relay, dc_id, on, erase, held).await?;
    if on {
        if let Some(id) = relay
            .place_of(dc_id)
            .await?
            .and_then(|(account, _, _)| account_of(&account))
        {
            relay.drop_unclaimed(id).await?;
        }
    }
    relay.archive_changed().await?;
    excluded_page(relay, 0).await
}
