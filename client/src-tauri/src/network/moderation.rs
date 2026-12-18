//! Moderation on this connection: what the relay reports to us (our admin standing, who takes
//! reports), and the admin and moderation commands the page sends.

use super::*;
use crate::app_state::{conn, AppState};
use crate::network;
use tauri::State;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::ReportTaker;
use voipc_protocol::types::UserId;

/// `ServerMessage::ReportTakers`.
pub(super) fn on_report_takers(cx: &ConnCtx, takers: Vec<ReportTaker>) {
    let app_handle = &cx.app;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    if let Some(link) = account {
        link.session().note_takers(&takers);
    }
    emit_server(
        app_handle,
        server,
        "report-takers",
        serde_json::json!({ "takers": takers }),
    );
}

/// `ServerMessage::AdminStatus`.
pub(super) fn on_admin_status(cx: &ConnCtx, user_id: UserId, is_admin: bool) {
    let app_handle = &cx.app;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    // `own` decided here: a role admin's comes right after the
    // sign-in, before the page may know its own id on this server
    emit_server(
        app_handle,
        server,
        "admin-status",
        serde_json::json!({"user_id": user_id, "is_admin": is_admin, "own": user_id == own_user_id}),
    );
}

/// Kick a user from a channel (creator only).
#[tauri::command]
pub async fn kick_user(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    user_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::KickUser {
            channel_id,
            user_id,
        },
    )
    .await
}

async fn send_admin_message(
    state: &AppState,
    server: &str,
    msg: ClientMessage,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, server)?;
    network::send_tcp_message(&connection.tcp_tx, &msg).await
}

/// Log this session in as server admin. The reply arrives as the
/// `admin-status` event (or `admin-error`).
#[tauri::command]
pub async fn admin_login(
    state: State<'_, AppState>,
    server: String,
    token: String,
) -> Result<(), String> {
    send_admin_message(&state, &server, ClientMessage::AdminLogin { token }).await
}

/// Disconnect a user from the server (admin only).
#[tauri::command]
pub async fn admin_kick(
    state: State<'_, AppState>,
    server: String,
    user_id: u32,
    reason: String,
) -> Result<(), String> {
    send_admin_message(
        &state,
        &server,
        ClientMessage::AdminKick { user_id, reason },
    )
    .await
}

/// Disconnect a user and ban their address, and with `account` their account
/// too (admin or moderator). `duration_secs` 0 = permanent.
#[tauri::command]
pub async fn admin_ban(
    state: State<'_, AppState>,
    server: String,
    user_id: u32,
    reason: String,
    duration_secs: u32,
    account: Option<bool>,
) -> Result<(), String> {
    let account = account.unwrap_or(false);
    send_admin_message(
        &state,
        &server,
        ClientMessage::AdminBan {
            user_id,
            reason,
            duration_secs,
            account,
        },
    )
    .await
}

/// Restrict a member (`voipc:restrict`): both false lifts, `duration_secs` 0 is
/// until lifted.
#[tauri::command]
pub async fn admin_restrict(
    state: State<'_, AppState>,
    server: String,
    user_id: u32,
    voice: bool,
    text: bool,
    duration_secs: u32,
    reason: String,
) -> Result<(), String> {
    send_admin_message(
        &state,
        &server,
        ClientMessage::AdminRestrict {
            user_id,
            voice,
            text,
            duration_secs,
            reason,
        },
    )
    .await
}

/// Ban an account by name, online or not (admin only).
#[tauri::command]
pub async fn admin_ban_account(
    state: State<'_, AppState>,
    server: String,
    name: String,
    reason: String,
    duration_secs: u32,
) -> Result<(), String> {
    send_admin_message(
        &state,
        &server,
        ClientMessage::AdminBanAccount {
            name,
            reason,
            duration_secs,
        },
    )
    .await
}

/// Lift a ban by its id (admin only). The updated list arrives as `admin-bans-page`, or
/// `admin-bans` from a relay before protocol 20.
#[tauri::command]
pub async fn admin_unban(
    state: State<'_, AppState>,
    server: String,
    id: u64,
) -> Result<(), String> {
    send_admin_message(&state, &server, ClientMessage::AdminUnban { id }).await
}

/// Who takes a report of a message now; delivered as the `report-takers` event.
#[tauri::command]
pub async fn report_takers_get(state: State<'_, AppState>, server: String) -> Result<(), String> {
    send_admin_message(&state, &server, ClientMessage::ReportTakersGet).await
}

/// What the relay carries now (admin only, protocol 25): the `admin-load` event.
#[tauri::command]
pub async fn admin_load(state: State<'_, AppState>, server: String) -> Result<(), String> {
    send_admin_message(&state, &server, ClientMessage::AdminLoad).await
}

/// Request the ban list (admin only) of a relay before protocol 20; delivered as the
/// `admin-bans` event.
#[tauri::command]
pub async fn admin_list_bans(state: State<'_, AppState>, server: String) -> Result<(), String> {
    send_admin_message(&state, &server, ClientMessage::AdminListBans).await
}

/// A page of the ban list (admin only), protocol 20; delivered as the `admin-bans-page` event.
#[tauri::command]
pub async fn admin_bans_page(
    state: State<'_, AppState>,
    server: String,
    search: String,
    offset: u32,
) -> Result<(), String> {
    send_admin_message(
        &state,
        &server,
        ClientMessage::AdminBansPage { search, offset },
    )
    .await
}
