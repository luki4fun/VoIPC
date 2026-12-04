//! An account's place in the group key: its seat keys, self rows and epoch chains.

use super::*;
use crate::gk::tables;
use voipc_protocol::gk::SelfRowIn;

/// `AccountRequest::SeatKeysPublish`.
pub(super) async fn on_seat_keys_publish(
    cx: &AccountCx<'_>,
    kem: Vec<u8>,
    dh: Vec<u8>,
    n: u32,
    made: u64,
    sig: Vec<u8>,
) -> Result<AccountReply> {
    let AccountCx {
        state, relay, user, ..
    } = *cx;
    Ok({
        let keys = tables::SeatKeys {
            n,
            kem,
            dh,
            made,
            sig,
            published: log::now_ms().max(0) as u64,
        };
        seat_keys_publish(state, relay, user.id, keys).await?
    })
}

/// `AccountRequest::SelfRowPut`.
pub(super) async fn on_self_row_put(
    cx: &AccountCx<'_>,
    rows: Vec<SelfRowIn>,
) -> Result<AccountReply> {
    let AccountCx { relay, user, .. } = *cx;
    Ok({
        if rows.len() > voipc_protocol::gk::SELF_ROWS_MAX {
            refused("SelfRowPut", "too many rows at once")
        } else {
            AccountReply::SelfRowsStored {
                count: tables::put_self_rows(relay.store(), &user.id.0, &rows).await?,
            }
        }
    })
}

/// `AccountRequest::EpochChainStart`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn on_epoch_chain_start(
    cx: &AccountCx<'_>,
    conv: String,
    epoch: u32,
    self_wrap: Vec<u8>,
    link: Option<(u32, Vec<u8>)>,
    group: String,
    gen: [u8; 16],
    gk_epoch: u32,
    sealed: Vec<u8>,
    last: bool,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        let sharing = state
            .sessions
            .get(&session_id)
            .map(|s| log::chains::Sharing {
                shares: s.shares_history,
                may: holds_share_history(&s),
            })
            .unwrap_or(log::chains::Sharing {
                shares: false,
                may: false,
            });
        let start = log::chains::GkChainStart {
            epoch,
            self_wrap,
            link,
            group,
            gen,
            gk_epoch,
            sealed,
            last,
        };
        let (out, told) = log::chains::chain_start(relay, user.id, &conv, start, sharing).await?;
        for r in told {
            tell(state, &r, AccountReply::LogNews { conv: conv.clone() }).await;
        }
        out
    })
}

/// `AccountRequest::SelfRowsList`.
pub(super) async fn on_self_rows_list(
    cx: &AccountCx<'_>,
    after: Option<Vec<u8>>,
    limit: u16,
) -> Result<AccountReply> {
    let AccountCx { state, user, .. } = *cx;
    Ok({
        let limit = limit.min(voipc_protocol::gk::SELF_ROWS_MAX as u16);
        let (rows, next) = state.gk.rows_of(user.id.0, after.as_deref(), limit).await;
        AccountReply::SelfRows { rows, next }
    })
}
