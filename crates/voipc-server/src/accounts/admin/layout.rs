//! Admin steps on the channel layout (`crate::layout`, `crate::gates`): channels, categories, their
//! order and the welcome channel, and the gates on who sees, joins and speaks.

use super::*;
use crate::accounts::Powers;
use voipc_protocol::types::ChannelGate;
use voipc_protocol::types::ChannelId;

/// `AdminOp::GateGet`.
pub(super) async fn on_gate_get(cx: &Cx<'_>, channel_id: ChannelId) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_GATES) {
        return Ok(r);
    }
    let gate = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .filter(|c| state.passes(session_id, &c.gate.groups))
        .map(|c| c.gate.clone());
    let Some(gate) = gate else {
        return Ok(refused("Admin", "channel does not exist"));
    };
    gate_reply(relay, channel_id, gate).await
}

/// `AdminOp::GateSet`.
pub(super) async fn on_gate_set(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    gate: ChannelGate,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_GATES) {
        return Ok(r);
    }
    match crate::gates::set(state, session_id, channel_id, gate).await {
        Ok(gate) => gate_reply(relay, channel_id, gate).await,
        Err(reason) => Ok(refused("Admin", &reason)),
    }
}

/// `AdminOp::ChannelSave`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn on_channel_save(
    cx: &Cx<'_>,
    id: Option<ChannelId>,
    name: String,
    description: String,
    text: bool,
    auto_join: bool,
    category: Option<u32>,
    gate: Option<ChannelGate>,
) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    Ok(done(
        crate::layout::channel_save(
            state,
            session_id,
            id,
            &name,
            &description,
            text,
            auto_join,
            category,
            gate,
        )
        .await
        .map(Some),
    ))
}

/// `AdminOp::ChannelDelete`.
pub(super) async fn on_channel_delete(cx: &Cx<'_>, id: ChannelId) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    if let Err(reason) = crate::layout::channel_delete_refusal(state, session_id, id).await {
        return Ok(refused("Admin", &reason));
    }
    // Everything kept in it goes: not a step for one stolen session
    step_up!(cx);
    Ok(done(
        crate::layout::channel_delete(state, session_id, id)
            .await
            .map(|()| None),
    ))
}

/// `AdminOp::CategorySave`.
pub(super) async fn on_category_save(
    cx: &Cx<'_>,
    id: Option<u32>,
    name: String,
) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    Ok(done(
        crate::layout::category_save(state, session_id, id, &name)
            .await
            .map(|_| None),
    ))
}

/// `AdminOp::CategoryDelete`.
pub(super) async fn on_category_delete(cx: &Cx<'_>, id: u32) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    Ok(done(
        crate::layout::category_delete(state, session_id, id)
            .await
            .map(|()| None),
    ))
}

/// `AdminOp::LayoutSet`.
pub(super) async fn on_layout_set(
    cx: &Cx<'_>,
    categories: Vec<u32>,
    channels: Vec<(ChannelId, Option<u32>)>,
) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    Ok(done(
        crate::layout::layout_set(state, session_id, &categories, &channels)
            .await
            .map(|()| None),
    ))
}

/// `AdminOp::WelcomeSet`.
pub(super) async fn on_welcome_set(
    cx: &Cx<'_>,
    channel_id: Option<ChannelId>,
) -> Result<AccountReply> {
    let state = cx.state;
    let session_id = cx.session_id;
    if let Some(r) = may_change(cx, NOT_CHANNELS) {
        return Ok(r);
    }
    Ok(done(
        crate::layout::welcome_set(state, session_id, channel_id)
            .await
            .map(|()| None),
    ))
}

/// What a channel step came to.
pub(super) fn done(r: Result<Option<u32>, String>) -> AccountReply {
    match r {
        Ok(channel_id) => AccountReply::Admin(AdminReply::ChannelDone { channel_id }),
        Err(reason) => refused("Admin", &reason),
    }
}

pub(super) async fn gate_reply(
    relay: &Relay,
    channel_id: u32,
    gate: voipc_protocol::types::ChannelGate,
) -> Result<AccountReply> {
    let groups = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .map(|r| r.name)
        .collect();
    Ok(AccountReply::Admin(AdminReply::Gate {
        channel_id,
        gate,
        groups,
    }))
}

const NOT_CHANNELS: &str = "You may not change channels.";
const NOT_GATES: &str = "You may not change channels' gates.";

/// Changing channels, or their gates, takes `Powers::CHANNELS`: otherwise `refusal`.
fn may_change(cx: &Cx<'_>, refusal: &str) -> Option<AccountReply> {
    if cx.state.can(cx.session_id, Powers::CHANNELS) {
        None
    } else {
        Some(refused("Admin", refusal))
    }
}
