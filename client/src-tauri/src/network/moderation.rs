//! Moderation as the relay reports it to us: our admin standing and who takes reports.

use super::*;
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
