//! Routing a signed-in member's messages to the module that handles each. It decides
//! nothing itself: every rule lives with its handler.

use super::*;

/// What every handler of a member's message works with: the server, who sent the
/// message, and where the answer goes.
#[derive(Clone, Copy)]
pub(super) struct Cx<'a> {
    pub(super) state: &'a Arc<ServerState>,
    pub(super) user_id: UserId,
    pub(super) session_id: SessionId,
    pub(super) tx: &'a ControlTx,
}

/// Handle a client message after authentication.
pub(super) async fn handle_message(
    msg: ClientMessage,
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    tx: &ControlTx,
) -> Result<()> {
    let cx = Cx {
        state,
        user_id,
        session_id,
        tx,
    };
    match msg {
        ClientMessage::JoinChannel {
            channel_id,
            password,
        } => {
            membership::handle_join_channel(
                state,
                user_id,
                session_id,
                channel_id,
                password.as_deref(),
                tx,
            )
            .await?;
        }
        ClientMessage::LeaveChannel { channel_id } => {
            membership::handle_leave_text_channel(state, user_id, session_id, channel_id, tx)
                .await?;
        }
        // One token however many: it tells nobody, which is what the budget pays for
        ClientMessage::JoinTextChannels { channels, quiet } => {
            membership::on_join_text_channels(&cx, channels, quiet).await?
        }
        ClientMessage::SetQuiet { channels, quiet } => {
            membership::on_set_quiet(&cx, channels, quiet).await?
        }
        ClientMessage::KeyCheck {
            channel_id,
            restart,
        } => e2e::on_key_check(&cx, channel_id, restart).await?,
        ClientMessage::OpenSessions {
            channel_id,
            targets,
        } => e2e::on_open_sessions(&cx, channel_id, targets).await?,
        ClientMessage::SessionHello {
            to,
            message_type,
            ciphertext,
        } => e2e::on_session_hello(&cx, to, message_type, ciphertext).await?,
        ClientMessage::DistributeSenderKeys { channel_id, keys } => {
            e2e::on_distribute_sender_keys(&cx, channel_id, keys).await?
        }
        ClientMessage::RenewSessionKeys {
            signed_prekey_id,
            signed_prekey,
            signed_prekey_signature,
            kyber_prekey_id,
            kyber_prekey,
            kyber_prekey_signature,
        } => e2e::on_renew_session_keys(
            &cx,
            signed_prekey_id,
            signed_prekey,
            signed_prekey_signature,
            kyber_prekey_id,
            kyber_prekey,
            kyber_prekey_signature,
        )?,
        ClientMessage::KeyWanted {
            channel_id,
            from,
            reset,
        } => e2e::on_key_wanted(&cx, channel_id, from, reset).await?,
        // The same rule as `RequestChannelUsers`, and no log: a gated list asked for says
        // which channel a person is looking at
        ClientMessage::RequestChannelPage { channel_id, after } => {
            membership::on_request_channel_page(&cx, channel_id, after).await?
        }
        ClientMessage::CreateChannel {
            name,
            password,
            proximity,
            anonymous,
            text,
        } => {
            channel_admin::on_create_channel(&cx, name, password, proximity, anonymous, text)
                .await?
        }
        ClientMessage::Disconnect => {
            debug!(user_id, "client sent disconnect");
            // Cleanup will happen when the connection loop ends
        }
        ClientMessage::SetMuted { muted } => self_state::on_set_muted(&cx, muted).await?,
        ClientMessage::SetHistorySharing { enabled } => {
            self_state::on_set_history_sharing(&cx, enabled).await?
        }
        ClientMessage::SetDeafened { deafened } => {
            self_state::on_set_deafened(&cx, deafened).await?
        }
        ClientMessage::RequestChannelList => membership::on_request_channel_list(&cx).await?,
        ClientMessage::Ping { timestamp } => {
            let _ = send_msg(tx, &ServerMessage::Pong { timestamp });
        }
        ClientMessage::SetChannelPassword {
            channel_id,
            password,
        } => channel_admin::on_set_channel_password(&cx, channel_id, password).await?,
        ClientMessage::SetChannelProximity {
            channel_id,
            proximity,
        } => channel_admin::on_set_channel_proximity(&cx, channel_id, proximity).await?,
        ClientMessage::SetChannelOptions {
            channel_id,
            options,
        } => channel_admin::on_set_channel_options(&cx, channel_id, options).await?,
        ClientMessage::KickUser {
            channel_id,
            user_id: target_id,
        } => {
            channel_admin::handle_kick_user(state, user_id, session_id, channel_id, target_id, tx)
                .await?;
        }
        ClientMessage::SetAudioFilter { allow } => {
            self_state::on_set_audio_filter(&cx, allow).await?
        }
        ClientMessage::ProfilesGet { accounts } => {
            crate::accounts::profile::answer_profiles(state, session_id, &accounts, tx).await;
        }
        ClientMessage::ProfilePictureGet { hash } => {
            crate::accounts::profile::answer_picture(state, session_id, hash, tx).await;
        }
        ClientMessage::ReportTakersGet => lookups::on_report_takers_get(&cx).await?,
        ClientMessage::RequestLobbyPage { after, prefix } => {
            lookups::on_request_lobby_page(&cx, after, prefix).await?
        }
        ClientMessage::LookupUsers {
            ids,
            names,
            accounts,
        } => lookups::on_lookup_users(&cx, ids, names, accounts).await?,
        ClientMessage::AdminLoad => admin::on_admin_load(&cx).await?,
        ClientMessage::WatchLobby { on } => lookups::on_watch_lobby(&cx, on)?,
        ClientMessage::RequestChannelUsers { channel_id } => {
            membership::on_request_channel_users(&cx, channel_id).await?
        }
        ClientMessage::SendInvite {
            channel_id,
            target_user_id,
        } => invites::on_send_invite(&cx, channel_id, target_user_id).await?,
        ClientMessage::AcceptInvite { channel_id } => {
            invites::on_accept_invite(&cx, channel_id).await?
        }
        ClientMessage::DeclineInvite { channel_id } => {
            invites::handle_decline_invite(state, user_id, channel_id).await?;
        }
        ClientMessage::SendPoke {
            target_user_id,
            ciphertext,
            message_type,
        } => invites::on_send_poke(&cx, target_user_id, ciphertext, message_type).await?,
        ClientMessage::StartScreenShare {
            source: _,
            resolution,
            codec,
            same_clock,
        } => {
            let format = crate::state::ShareFormat { codec, same_clock };
            share::on_start_screen_share(&cx, resolution, format).await?
        }
        ClientMessage::StopScreenShare => share::on_stop_screen_share(&cx).await?,
        // What the viewer decodes is for a sharer that may pick AV1 (`ShareViewerCodecs`),
        // which none does yet
        ClientMessage::WatchScreenShare {
            sharer_user_id,
            decodes: _,
        } => {
            share::handle_watch_screen_share(state, user_id, session_id, sharer_user_id, tx)
                .await?;
        }
        ClientMessage::StopWatchingScreenShare => {
            share::handle_stop_watching(state, user_id, session_id, tx).await?;
        }
        ClientMessage::RequestKeyframe { sharer_user_id } => {
            share::on_request_keyframe(&cx, sharer_user_id).await?
        }
        ClientMessage::VideoLossReport {
            sharer_user_id,
            frames_dropped,
            frames_received,
        } => share::on_video_loss_report(&cx, sharer_user_id, frames_dropped, frames_received)?,
        ClientMessage::EdgeFailed {
            sharer_user_id,
            placement,
        } => share::on_edge_failed(&cx, sharer_user_id, placement).await?,
        ClientMessage::StartCamera {
            codec,
            width,
            height,
            same_clock,
        } => camera::on_start_camera(&cx, codec, width, height, same_clock).await?,
        ClientMessage::StopCamera => camera::on_stop_camera(&cx).await?,
        ClientMessage::WatchCameras { user_ids, decodes } => {
            camera::on_watch_cameras(&cx, user_ids, decodes).await?
        }
        ClientMessage::RequestCameraKeyframe { user_id } => {
            camera::on_request_camera_keyframe(&cx, user_id)?
        }
        ClientMessage::CameraLossReport {
            user_id,
            frames_dropped,
            frames_received,
        } => camera::on_camera_loss_report(&cx, user_id, frames_dropped, frames_received)?,
        ClientMessage::EpochPost {
            channel_id,
            group,
            gen,
            epoch,
            blob,
            ciphertext,
        } => {
            group_keys::on_epoch_post(&cx, channel_id, group, gen, epoch, blob, ciphertext).await?
        }
        msg @ (ClientMessage::EpochFetch { .. }
        | ClientMessage::EpochCommit { .. }
        | ClientMessage::EpochDecline { .. }
        | ClientMessage::EpochWelcomes { .. }
        | ClientMessage::EpochListsWanted { .. }
        | ClientMessage::KeyringWanted { .. }
        | ClientMessage::EpochBlobWanted { .. }
        | ClientMessage::EpochNames { .. }
        | ClientMessage::EpochFloorAhead { .. }
        | ClientMessage::KeyholdVolunteer { .. }
        | ClientMessage::KeyholdResign { .. }
        | ClientMessage::KeyholdReplace { .. }) => {
            handle_gk(state, session_id, msg, tx).await;
        }
        ClientMessage::Authenticate { .. } | ClientMessage::AuthContinue(_) => {
            // debug, like the other things a client can repeat at line rate:
            // a log line is the cheapest thing on a server to make somebody
            // else write.
            debug!(
                user_id,
                "received a sign-in message after sign-in, ignoring"
            );
        }
        ClientMessage::Account(req) => {
            crate::accounts::handle_request(state, session_id, req, tx).await?;
        }

        // ── Files (protocol v13): negotiation only, bytes over HTTPS ─────
        ClientMessage::FileUpload { conv, size, hash } => {
            crate::files::handle_upload(state, session_id, conv, size, hash, tx).await;
        }
        ClientMessage::FileFetch { conv, hash } => {
            crate::files::handle_fetch(state, session_id, conv, hash, tx).await;
        }
        ClientMessage::FileCancel { hash } => {
            crate::files::handle_cancel(state, session_id, hash).await;
        }

        ClientMessage::EmoteAdd { emote } => {
            crate::emotes::handle_add(state, session_id, emote, tx).await;
        }
        ClientMessage::EmoteRemove { names } => {
            crate::emotes::handle_remove(state, session_id, names, tx).await;
        }
        ClientMessage::EmoteMove {
            names,
            pack,
            sticker,
        } => {
            crate::emotes::handle_move(state, session_id, names, pack, sticker, tx).await;
        }
        ClientMessage::EmoteStickers { on } => {
            crate::emotes::handle_stickers(state, session_id, on, tx).await;
        }
        ClientMessage::EmoteRename { from, to } => {
            crate::emotes::handle_rename(state, session_id, from, to, tx).await;
        }

        // ── E2E Encryption handlers ──────────────────────────────────────
        ClientMessage::RequestPreKeyBundle { target_user_id } => {
            e2e::on_request_pre_key_bundle(&cx, target_user_id).await?
        }
        ClientMessage::UploadPreKeys { prekeys } => e2e::on_upload_pre_keys(&cx, prekeys).await?,
        ClientMessage::SendEncryptedDirectMessage {
            target_user_id,
            ciphertext,
            message_type,
        } => {
            relay::on_send_encrypted_direct_message(&cx, target_user_id, ciphertext, message_type)
                .await?
        }
        ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext,
        } => relay::on_send_encrypted_channel_message(&cx, channel_id, ciphertext).await?,
        ClientMessage::DistributeSenderKey {
            channel_id,
            target_user_id,
            distribution_message,
            message_type,
        } => {
            e2e::on_distribute_sender_key(
                &cx,
                channel_id,
                target_user_id,
                distribution_message,
                message_type,
            )
            .await?
        }
        ClientMessage::DistributeMediaKey {
            channel_id,
            target_user_id,
            encrypted_media_key,
            message_type,
        } => {
            e2e::on_distribute_media_key(
                &cx,
                channel_id,
                target_user_id,
                encrypted_media_key,
                message_type,
            )
            .await?
        }

        // ── Moderation ─────────────────────────────────────────────────
        ClientMessage::AdminLogin { token } => {
            admin::handle_admin_login(state, user_id, session_id, &token, tx).await;
        }
        ClientMessage::AdminKick {
            user_id: target_id,
            reason,
        } => admin::on_admin_kick(&cx, target_id, reason).await?,
        ClientMessage::AdminBan {
            user_id: target_id,
            reason,
            duration_secs,
            account,
        } => admin::on_admin_ban(&cx, target_id, reason, duration_secs, account).await?,
        // The ban list is `voipc:bans` (before 1.7 an admin's alone, the 0.12
        // decision): banning someone in sight does not come with it.
        ClientMessage::AdminUnban { id } => admin::on_admin_unban(&cx, id).await?,
        ClientMessage::AdminListBans => admin::on_admin_list_bans(&cx).await?,
        ClientMessage::AdminBansPage { search, offset } => {
            admin::on_admin_bans_page(&cx, search, offset).await?
        }
        ClientMessage::AdminBanAccount {
            name,
            reason,
            duration_secs,
        } => admin::on_admin_ban_account(&cx, name, reason, duration_secs).await?,
        // Top-level as the kick and the ban are: a token admin on a relay without
        // accounts acts too, and an AccountRequest needs an account
        ClientMessage::AdminRestrict {
            user_id: target_id,
            voice,
            text,
            duration_secs,
            reason,
        } => admin::on_admin_restrict(&cx, target_id, voice, text, duration_secs, reason).await?,

        // ── Channel history hand-off ───────────────────────────────────
        ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id,
        } => relay::on_request_channel_history(&cx, channel_id, target_user_id).await?,
        ClientMessage::SendChannelHistory {
            channel_id,
            target_user_id,
            ciphertext,
            message_type,
        } => {
            relay::on_send_channel_history(
                &cx,
                channel_id,
                target_user_id,
                ciphertext,
                message_type,
            )
            .await?
        }
    }
    Ok(())
}
