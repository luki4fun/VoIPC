//! The kept log: the encrypted history an account keeps on the relay, its keys, chains
//! and members.

use super::*;
use voipc_protocol::messages::BucketIn;
use voipc_protocol::messages::ChainRow;
use voipc_protocol::messages::ChainSeal;
use voipc_protocol::messages::WrapIn;

/// `AccountRequest::LogKeys`.
pub(super) async fn on_log_keys(
    cx: &AccountCx<'_>,
    accounts: Vec<[u8; 16]>,
) -> Result<AccountReply> {
    let AccountCx { tx, relay, .. } = *cx;
    Ok({
        // Their kept keys first, so a sharer holds them by the time it holds the log keys.
        // Kept keys not read fail the answer, which the app asks again: the log keys alone
        // would have a sharer seal a newcomer a blank for good (RV g4 review)
        match log::kept_kems(relay, &accounts).await {
            Ok(pages) => {
                for kems in pages {
                    let _ = voipc_relay_control::send_msg(tx, &ServerMessage::Account(kems));
                }
                log::keys(relay, &accounts)
                    .await
                    .unwrap_or_else(|e| read_failed("LogKeys", e))
            }
            Err(e) => read_failed("LogKeys", e),
        }
    })
}

/// `AccountRequest::EpochPut`.
pub(super) async fn on_epoch_put(
    cx: &AccountCx<'_>,
    conv: String,
    epoch: u32,
    wraps: Vec<WrapIn>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        let (out, told) = log::epoch_put(relay, user.id, &conv, epoch, &wraps).await?;
        // A direct conversation's news, told the moment its writer goes by a pseudonym,
        // would tie the two for the other party: the keys wait for its next read
        let behind = !conv.starts_with("c:")
            && match state.sessions.get(&session_id).map(|s| s.user_id) {
                Some(uid) => state.names_of(uid).await.1.is_some(),
                None => false,
            };
        if !behind {
            for r in told {
                tell(state, &r, AccountReply::LogNews { conv: conv.clone() }).await;
            }
        }
        out
    })
}

/// `AccountRequest::LogAppend`.
pub(super) async fn on_log_append(
    cx: &AccountCx<'_>,
    conv: String,
    epoch: u32,
    ct: Vec<u8>,
    ttl_secs: Option<u32>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        match kept_post_ok(state, session_id, &conv).await {
            Err(reason) => refused("LogAppend", &reason),
            Ok(channel) => {
                let out = log::append(relay, user.id, &conv, epoch, &ct, ttl_secs).await?;
                // Slow mode's clock starts with what was filed. A `ChainRekey` filed nothing
                // and the same post comes straight back; two connections at once can each
                // get one through, which the clock is not there to stop.
                if let (AccountReply::LogAppended { .. }, Some((user_id, channel_id))) =
                    (&out, channel)
                {
                    let _ = state
                        .post_rules(
                            session_id,
                            user_id,
                            channel_id,
                            crate::state::PostStamp::Kept,
                        )
                        .await;
                }
                // The other party, if online, reads it now: a live copy that
                // missed them (they just reloaded, or sit on no list the
                // writer sees) has nothing else to bring it before their next
                // sign-in. A channel's members read it on entering instead.
                if let (AccountReply::LogAppended { .. }, Some((a, b))) = (&out, dm_parties(&conv))
                {
                    let other = if a == user.id.0 { b } else { a };
                    tell(state, &other, AccountReply::LogNews { conv: conv.clone() }).await;
                }
                out
            }
        }
    })
}

/// `AccountRequest::LogIndex`.
pub(super) async fn on_log_index(cx: &AccountCx<'_>) -> Result<AccountReply> {
    let AccountCx {
        tx, relay, user, ..
    } = *cx;
    Ok({
        let (convs, pending) = log::index(relay, user.id).await?;
        for p in pending {
            voipc_relay_control::send_msg(tx, &cx.reply(p))?;
        }
        convs
    })
}

/// `AccountRequest::LogJoin`.
pub(super) async fn on_log_join(cx: &AccountCx<'_>, conv: String) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        let user_id = state.sessions.get(&session_id).map(|s| s.user_id);
        let present =
            match user_id {
                Some(uid) => state.channels.read().await.values().any(|c| {
                    !c.info.log.is_empty() && c.info.log == conv && c.members.contains(&uid)
                }),
                None => false,
            };
        let (out, taken) = log::join(relay, user.id, &conv, present).await?;
        if banned_by_now(cx).await? {
            return Ok(refused("LogJoin", "Join the channel first."));
        }
        if taken.is_some() {
            relay.gk_joined_log(&conv, &user.id.0).await;
        }
        for o in taken.unwrap_or_default() {
            tell(
                state,
                &o,
                AccountReply::LogPending {
                    conv: conv.clone(),
                    joiners: vec![user.id.0],
                },
            )
            .await;
        }
        out
    })
}

/// Whether this account was banned while it took its seats in channels' logs: they go again,
/// since the ban may have cleared its seats before these were written (`bans::in_force`).
async fn banned_by_now(cx: &AccountCx<'_>) -> Result<bool> {
    let account = cx.user.id.0;
    if crate::bans::account_ban(cx.state, account).is_none() {
        return Ok(false);
    }
    cx.relay.ban_out_of_logs(&account).await?;
    Ok(true)
}

/// `AccountRequest::LogJoinMany`.
pub(super) async fn on_log_join_many(
    cx: &AccountCx<'_>,
    convs: Vec<String>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        let user_id = state.sessions.get(&session_id).map(|s| s.user_id);
        let here: std::collections::HashSet<String> = match user_id {
            Some(uid) => state
                .channels
                .read()
                .await
                .values()
                .filter(|c| !c.info.log.is_empty() && c.members.contains(&uid))
                .map(|c| c.info.log.clone())
                .collect(),
            None => Default::default(),
        };
        let present: Vec<bool> = convs.iter().map(|c| here.contains(c)).collect();
        let (out, told) = log::join_many(relay, user.id, &convs, &present).await?;
        if banned_by_now(cx).await? {
            return Ok(refused("LogJoinMany", "Join the channel first."));
        }
        for (conv, owners) in told {
            relay.gk_joined_log(&conv, &user.id.0).await;
            for o in owners {
                tell(
                    state,
                    &o,
                    AccountReply::LogPending {
                        conv: conv.clone(),
                        joiners: vec![user.id.0],
                    },
                )
                .await;
            }
        }
        out
    })
}

/// `AccountRequest::ChainPut`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn on_chain_put(
    cx: &AccountCx<'_>,
    conv: String,
    epoch: u32,
    self_wrap: Option<Vec<u8>>,
    step: Option<Vec<u8>>,
    link: Option<(u32, Vec<u8>)>,
    wraps: Vec<ChainRow>,
    buckets: Vec<BucketIn>,
    seals: Vec<ChainSeal>,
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
        let frame = log::chains::ChainFrame {
            epoch,
            self_wrap,
            step,
            link,
            wraps,
            buckets,
            seals,
            last,
        };
        let (out, told) = log::chains::chain_put(relay, user.id, &conv, frame, sharing).await?;
        for r in told {
            tell(state, &r, AccountReply::LogNews { conv: conv.clone() }).await;
        }
        out
    })
}
