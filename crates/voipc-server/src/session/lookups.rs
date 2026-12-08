//! Questions a member asks about people and the server: profiles and their pictures,
//! lobby pages, user lookups, and who takes reports.

use super::*;
use voipc_protocol::types::LobbyCursor;
use voipc_protocol::types::UserId;

/// `ClientMessage::ReportTakersGet`.
pub(super) async fn on_report_takers_get(cx: &Cx<'_>) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.spend(session_id, |s| &mut s.report_rate) {
        channel_error(tx, crate::report::ASKED_TOO_OFTEN).await;
        return Ok(());
    }
    let takers = crate::report::takers_for(state, session_id, user_id).await;
    let _ = send_msg(tx, &ServerMessage::ReportTakers { takers });
    Ok(())
}

/// `ClientMessage::RequestLobbyPage`.
pub(super) async fn on_request_lobby_page(
    cx: &Cx<'_>,
    after: Option<LobbyCursor>,
    prefix: String,
) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.spend(session_id, |s| &mut s.roster_rate) {
        return Ok(());
    }
    let _ = send_msg(tx, &crate::lobby::page(state, after, &prefix).await);
    Ok(())
}

/// `ClientMessage::LookupUsers`.
pub(super) async fn on_lookup_users(
    cx: &Cx<'_>,
    ids: Vec<UserId>,
    names: Vec<String>,
    accounts: Vec<[u8; 16]>,
) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.spend(session_id, |s| &mut s.roster_rate) {
        return Ok(());
    }
    let _ = send_msg(
        tx,
        &crate::lobby::lookup(state, &ids, &names, &accounts).await,
    );
    Ok(())
}

/// `ClientMessage::WatchLobby`.
pub(super) fn on_watch_lobby(cx: &Cx<'_>, on: bool) -> Result<()> {
    let Cx { state, user_id, .. } = *cx;
    if on {
        state.lobby.watchers.insert(user_id);
    } else {
        state.lobby.watchers.remove(&user_id);
    }
    Ok(())
}
