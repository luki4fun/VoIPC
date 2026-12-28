//! The group key's client messages: epoch posts and fetches, the budget they spend, and
//! refusing the old key paths where a group key is on.

use super::*;
use voipc_protocol::types::ChannelId;

/// The group key's asks but `EpochPost` (`gk::session`), past this connection's budgets (plan
/// 1b): over one, `EpochRefused{RATE}`, which the app paces, or for what needs no answer
/// nothing. With the key off only a fetch goes on, for the kept reads such a relay still
/// serves (2i); the rest is dropped.
pub(super) async fn handle_gk(
    state: &Arc<ServerState>,
    session_id: SessionId,
    msg: ClientMessage,
    tx: &ControlTx,
) {
    use voipc_protocol::gk::refused_why;
    if !state.gk.on && !matches!(msg, ClientMessage::EpochFetch { .. }) {
        debug!(session_id, "a group key message with the key off, dropped");
        return;
    }
    // Before anything is kept of it, or a refusal carries it back
    if group_named(&msg).is_some_and(|g| voipc_protocol::gk::check_group(g).is_err()) {
        debug!(
            session_id,
            "a group key message for no group's name, dropped"
        );
        return;
    }
    let budget = state
        .sessions
        .get_mut(&session_id)
        .map_or(Err(None), |mut s| gk_budget(&mut s, &msg));
    match budget {
        Ok(()) => state.gk.handle(state, session_id, msg, tx).await,
        Err(Some((group, what))) => {
            let _ = send_msg(
                tx,
                &ServerMessage::EpochRefused {
                    group,
                    what,
                    why: refused_why::RATE,
                    detail: String::new(),
                },
            );
        }
        Err(None) => debug!(session_id, "a group key message over its budget, dropped"),
    }
}

/// The group a group key message names, if it names one.
fn group_named(msg: &ClientMessage) -> Option<&str> {
    match msg {
        ClientMessage::EpochFetch { group, .. }
        | ClientMessage::EpochCommit { group, .. }
        | ClientMessage::EpochDecline { group, .. }
        | ClientMessage::EpochListsWanted { group, .. }
        | ClientMessage::KeyringWanted { group, .. }
        | ClientMessage::EpochBlobWanted { group, .. }
        | ClientMessage::EpochNames { group, .. }
        | ClientMessage::EpochFloorAhead { group, .. }
        | ClientMessage::EpochWelcomes { group, .. }
        | ClientMessage::KeyholdResign { group, .. } => Some(group),
        _ => None,
    }
}

/// A `KeyholdVolunteer{on}` held past its budget goes once a token is there, looked at each
/// keepalive tick: it is still the page's newest offer (an `off` would have dropped it).
pub(super) async fn gk_volunteer_late(
    state: &Arc<ServerState>,
    session_id: SessionId,
    tx: &ControlTx,
) {
    let held = state.sessions.get_mut(&session_id).and_then(|mut s| {
        if s.gk_volunteer_held.is_none() || !s.gk_volunteer_rate.try_consume() {
            return None;
        }
        s.gk_volunteered = true;
        s.gk_volunteer_held.take()
    });
    if let Some(msg) = held {
        state.gk.handle(state, session_id, msg, tx).await;
    }
}

/// How often one connection may tell a group its floor is ahead (plan 1b), and of how many
/// groups at once. The app tells each once an hour (`FLOOR_AHEAD_GAP_SECS`).
pub(super) const FLOOR_AHEAD_GAP: Duration = Duration::from_secs(60);

pub(super) const FLOOR_AHEAD_GROUPS: usize = 64;

/// Whether `msg` is within this connection's budget (plan 1b): `Err(Some((group, what)))`
/// to refuse `RATE`, `Err(None)` to drop what the app needs no answer to.
pub(super) fn gk_budget(
    s: &mut crate::state::UserSession,
    msg: &ClientMessage,
) -> std::result::Result<(), Option<(String, u8)>> {
    use voipc_protocol::gk::refused_what;
    let paced = |within: bool, group: &str, what: u8| match within {
        true => Ok(()),
        false => Err(Some((group.to_string(), what))),
    };
    match msg {
        ClientMessage::EpochFetch { group, .. } => {
            paced(s.gk_fetch_rate.try_consume(), group, refused_what::FETCH)
        }
        ClientMessage::EpochBlobWanted { group, .. } => {
            paced(s.gk_blob_rate.try_consume(), group, refused_what::BLOB)
        }
        ClientMessage::EpochNames { group, .. } => {
            paced(s.gk_names_rate.try_consume(), group, refused_what::NAMES)
        }
        // Each a walk of the group's lists, or a read of its keyring from the database
        ClientMessage::EpochListsWanted { group, .. }
        | ClientMessage::KeyringWanted { group, .. } => paced(
            s.gk_keyholder_rate.try_consume(),
            group,
            refused_what::COMMIT,
        ),
        // An offer reads the database and reaches every group followed. Past its budget the
        // newest is held for a later tick (`gk_volunteer_late`), never refused
        ClientMessage::KeyholdVolunteer { on: true, .. } => {
            if !s.gk_volunteer_rate.try_consume() {
                s.gk_volunteer_held = Some(msg.clone());
                return Err(None);
            }
            s.gk_volunteer_held = None;
            s.gk_volunteered = true;
            Ok(())
        }
        ClientMessage::KeyholdVolunteer { on: false, .. } => {
            s.gk_volunteer_held = None;
            match std::mem::take(&mut s.gk_volunteered) {
                true => Ok(()),
                false => Err(None),
            }
        }
        // A notice: it costs the group's task a signature check and a log line
        ClientMessage::EpochFloorAhead { group, .. } => {
            let now = Instant::now();
            s.gk_ahead
                .retain(|_, at| now.duration_since(*at) < FLOOR_AHEAD_GAP);
            if s.gk_ahead.contains_key(group) || s.gk_ahead.len() >= FLOOR_AHEAD_GROUPS {
                return Err(None);
            }
            s.gk_ahead.insert(group.clone(), now);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// An `EpochPost`'s fields.
pub(super) struct GkPost {
    pub(super) channel_id: ChannelId,
    pub(super) group: String,
    pub(super) gen: [u8; 16],
    pub(super) epoch: u32,
    pub(super) blob: Option<Vec<u8>>,
    pub(super) ciphertext: Vec<u8>,
}

/// `EpochPost`: a text channel's post under its group's epoch key (plan 1f). Its size and
/// budgets here, as it is read; the rest (`finish_epoch_post`) right away, or, when it
/// carries a blob (which the group's task stores before the post goes) or this
/// connection's last post still waits on one, in a task behind that one: the connection's
/// posts keep their order and its other frames are read meanwhile (2a). The budgets bound
/// what waits so. A voice room's chat comes here too, under the room's group (plan part 5).
pub(super) async fn handle_epoch_post(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    post: GkPost,
    tx: &ControlTx,
) {
    use voipc_protocol::gk::refused_why;
    if voipc_protocol::gk::check_group(&post.group).is_err() {
        debug!(session_id, "a post for no group's name, dropped");
        return;
    }
    if !state.gk.on {
        return epoch_refused(tx, &post, refused_why::OFF, "");
    }
    if post.ciphertext.len() > MAX_TEXT_POST.min(MAX_RELAY_CIPHERTEXT) {
        return rule_refused(tx, &post, refused_why::TOO_LARGE, POST_TOO_LARGE).await;
    }
    let bytes = post.ciphertext.len() as f64;
    let Some(budget) = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| s.gk_post_rate.try_consume() && s.post_bytes_rate.try_consume_n(bytes))
    else {
        return;
    };
    if !budget {
        let reason = "sending too fast, slow down";
        return rule_refused(tx, &post, refused_why::NOT_MEMBER, reason).await;
    }
    let waiting = |t: &mut oneshot::Receiver<()>| {
        matches!(t.try_recv(), Err(oneshot::error::TryRecvError::Empty))
    };
    let tail = state
        .sessions
        .get_mut(&session_id)
        .and_then(|mut s| s.gk_post_tail.take())
        .and_then(|mut t| waiting(&mut t).then_some(t));
    if tail.is_none() && post.blob.is_none() {
        return finish_epoch_post(state, user_id, session_id, post, tx).await;
    }
    let (done, next) = oneshot::channel::<()>();
    if let Some(mut s) = state.sessions.get_mut(&session_id) {
        s.gk_post_tail = Some(next);
    }
    let (state, tx) = (state.clone(), tx.clone());
    tokio::spawn(async move {
        if let Some(tail) = tail {
            let _ = tail.await;
        }
        finish_epoch_post(&state, user_id, session_id, post, &tx).await;
        let _ = done.send(());
    });
}

/// `EpochRefused{POST, why}` for `post`.
pub(super) fn epoch_refused(tx: &ControlTx, post: &GkPost, why: u8, detail: &str) {
    let _ = send_msg(
        tx,
        &ServerMessage::EpochRefused {
            group: post.group.clone(),
            what: voipc_protocol::gk::refused_what::POST,
            why,
            detail: detail.to_string(),
        },
    );
}

/// A post the relay's own rules refused (size, budgets, the channel's): a post carrying a
/// blob is refused `EpochRefused{POST, why}` with the words in `detail`, which the app
/// shows as it drops the latest post that started a chain, this one. Any other is told as
/// the old path tells it (`ChannelError`): refused `POST`, the app would drop an earlier
/// post that went, with its chain, and the next chain's blob would be one more of the
/// epoch's two (`THIRD_BLOB`; gk/session.rs `post_check`).
pub(super) async fn rule_refused(tx: &ControlTx, post: &GkPost, why: u8, reason: &str) {
    match post.blob {
        Some(_) => epoch_refused(tx, post, why, reason),
        None => channel_error(tx, reason).await,
    }
}

/// The rest of an `EpochPost` past its budgets: the live path's rules (`post_rules`), then
/// the group key's (`post_check`: the epoch, a blob stored before the post goes), then
/// `EpochPostIn` to everyone following whole, the same bytes to each. At `OLD_EPOCH` and
/// `RATE` the app sends it again, so slow mode's clock starts only once a post goes. A post
/// taken is told to its writer (`EpochPostTaken`, `post_taken`), which files its kept copy
/// then; a refused one never is.
pub(super) async fn finish_epoch_post(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    post: GkPost,
    tx: &ControlTx,
) {
    use voipc_protocol::gk::{refused_why, GkMember};
    // The group the channel has now: one that moved (`hide_members`) is not this one. A
    // voice room's is its room's, with whether it is anonymous
    let here = state
        .channels
        .read()
        .await
        .get(&post.channel_id)
        .map(|c| match c.info.text {
            true => (state.gk_id(c), None),
            false => (state.gk.room_id(c.info.channel_id), Some(c.info.anonymous)),
        });
    let room = match here {
        Some((id, room)) if id == post.group => room,
        _ => {
            let reason = "that channel's key changed, send it again";
            return rule_refused(tx, &post, refused_why::NOT_MEMBER, reason).await;
        }
    };
    use crate::state::PostStamp;
    let channel_id = post.channel_id;
    let rules = move |stamp| state.post_rules(session_id, user_id, channel_id, stamp);
    if let Err(reason) = rules(PostStamp::Check).await {
        return rule_refused(tx, &post, refused_why::NOT_MEMBER, &reason).await;
    }
    let (gen, epoch) = (post.gen, post.epoch);
    if let Err(why) = state
        .gk
        .post_check(user_id, &post.group, gen, epoch, post.blob.clone())
        .await
    {
        return epoch_refused(tx, &post, why, "");
    }
    if let Err(reason) = rules(PostStamp::Live).await {
        return rule_refused(tx, &post, refused_why::NOT_MEMBER, &reason).await;
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    // What its writer is told once it went
    let taken = (post.group.clone(), post_digest(&post.ciphertext));
    // A voice room's writer is named by the post's epoch, gated or not, as its app names it
    // (writer.rs `writer_m`): the channel's gate now leads the head's by an opening
    if let Some(anonymous) = room {
        let by_connection = anonymous && !state.gk.room_gated(&post.group, &gen, epoch);
        if room_post(state, user_id, session_id, post, by_connection, timestamp).await {
            post_taken(tx, taken);
        }
        return;
    }
    let readers: Vec<ControlTx> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return;
        };
        channel
            .follow
            .last_post_ms
            .store(timestamp, std::sync::atomic::Ordering::Relaxed);
        channel
            .follow
            .joined
            .keys()
            .filter(|uid| **uid != user_id)
            .filter_map(|uid| Some(state.sessions.get(uid)?.control_tx.clone()))
            .collect()
    };
    let GkPost {
        group,
        blob,
        ciphertext,
        ..
    } = post;
    let Some(msg) = state.sessions.get(&session_id).map(|s| {
        let account = s.account_id();
        ServerMessage::EpochPostIn {
            channel_id,
            group,
            gen,
            epoch,
            user_id,
            username: s.username.clone(),
            account,
            is_admin: s.is_admin,
            is_moderator: s.powers.has(Powers::CHANNELS),
            writer: account.map_or(GkMember::Conn(user_id), GkMember::Account),
            blob,
            ciphertext,
            timestamp,
        }
    }) else {
        return;
    };
    if let Ok(data) = encode_server_msg(&msg).map(bytes::Bytes::from) {
        for tx in readers {
            let _ = tx.try_send(data.clone());
        }
    }
    post_taken(tx, taken);
}

/// `EpochPostTaken` to the writer: its post in `group`, named by `post_digest` of its
/// ciphertext, went to the channel's readers. The gk e2e harnesses that stand in for this
/// path tell a post taken with it too.
pub(crate) fn post_taken(tx: &ControlTx, (group, post): (String, [u8; 16])) {
    let _ = send_msg(tx, &ServerMessage::EpochPostTaken { group, post });
}

/// A voice room's `EpochPostIn` (plan part 5): to every other member of the room, each under
/// the name it may see (a pseudonym in an anonymous room, but to admins). `by_connection`: an
/// anonymous room that is not gated, whose seats are named by the connection (open choice
/// 11): the writer is its connection there, and the post names no account, admin or
/// moderator. Whether it went (the writer's session is still here).
pub(super) async fn room_post(
    state: &ServerState,
    user_id: UserId,
    session_id: SessionId,
    post: GkPost,
    by_connection: bool,
    timestamp: u64,
) -> bool {
    use voipc_protocol::gk::GkMember;
    let GkPost {
        channel_id,
        group,
        gen,
        epoch,
        blob,
        ciphertext,
    } = post;
    let Some(who) = state
        .sessions
        .get(&session_id)
        .map(|s| (s.account_id(), s.is_admin, s.powers.has(Powers::CHANNELS)))
    else {
        return false;
    };
    let (account, is_admin, is_moderator) = match by_connection {
        true => (None, false, false),
        false => who,
    };
    let writer = account.map_or(GkMember::Conn(user_id), GkMember::Account);
    let (real, alias) = state.names_of_in(channel_id, user_id).await;
    let readers: Vec<UserId> = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .map(|c| {
            c.members
                .iter()
                .copied()
                .filter(|u| *u != user_id)
                .collect()
        })
        .unwrap_or_default();
    for uid in readers {
        let Some(s) = state.sessions.get(&uid) else {
            continue;
        };
        let msg = ServerMessage::EpochPostIn {
            channel_id,
            group: group.clone(),
            gen,
            epoch,
            user_id,
            username: crate::state::pick_name(&real, &alias, s.is_admin),
            account,
            is_admin,
            is_moderator,
            writer,
            blob: blob.clone(),
            ciphertext: ciphertext.clone(),
            timestamp,
        };
        let _ = send_msg(&s.control_tx, &msg);
    }
    true
}

/// A text channel's old key path with the group key on (plan 2k): `KeyCheck`,
/// `OpenSessions`, `DistributeSenderKeys` and `SendEncryptedChannelMessage` would reach nobody
/// there, so they are dropped, and the app is told once a connection (`room_refused` for voice
/// rooms). Whether it was refused.
pub(super) async fn legacy_refused(
    state: &ServerState,
    session_id: SessionId,
    channel_id: ChannelId,
    tx: &ControlTx,
) -> bool {
    if !state.gk.on || !state.is_text_channel(channel_id).await {
        return false;
    }
    legacy_told(state, session_id, tx);
    true
}

/// A voice room's old key path with the group key on (plan 2k): its keys come from the
/// room's epoch key and its chat goes by `EpochPost`, so `DistributeMediaKey`,
/// `DistributeSenderKey` and `SendEncryptedChannelMessage` there are dropped, and the app is
/// told once a connection. A room's kept log stays on its own path (open choice 26: the
/// accounts requests, not these). Whether it was refused.
pub(super) async fn room_refused(
    state: &ServerState,
    session_id: SessionId,
    channel_id: ChannelId,
    tx: &ControlTx,
) -> bool {
    let room = channel_id != 0
        && state
            .channels
            .read()
            .await
            .get(&channel_id)
            .is_some_and(|c| !c.info.text);
    if !state.gk.on || !room {
        return false;
    }
    legacy_told(state, session_id, tx);
    true
}

/// `EpochRefused{LEGACY, LEGACY_PATH}`, once a connection.
pub(super) fn legacy_told(state: &ServerState, session_id: SessionId, tx: &ControlTx) {
    use voipc_protocol::gk::{refused_what, refused_why};
    let first = state
        .sessions
        .get_mut(&session_id)
        .is_some_and(|mut s| !std::mem::replace(&mut s.gk_legacy_told, true));
    if first {
        let _ = send_msg(
            tx,
            &ServerMessage::EpochRefused {
                group: String::new(),
                what: refused_what::LEGACY,
                why: refused_why::LEGACY_PATH,
                detail: String::new(),
            },
        );
    }
}

/// A post on the live path: to whoever its writer has been told of, so a key is always ahead
/// of its message. With what a reader would read off a roster, and the same bytes to each:
/// a text channel has no pseudonyms.
pub(super) async fn post_to_keyed(
    state: &ServerState,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    ciphertext: Vec<u8>,
    timestamp: u64,
) {
    let readers: Vec<ControlTx> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return;
        };
        channel
            .follow
            .last_post_ms
            .store(timestamp, std::sync::atomic::Ordering::Relaxed);
        channel
            .follow
            .readers_of(user_id)
            .into_iter()
            .filter_map(|uid| Some(state.sessions.get(&uid)?.control_tx.clone()))
            .collect()
    };
    let Some(msg) = state
        .sessions
        .get(&session_id)
        .map(|s| ServerMessage::TextPost {
            channel_id,
            user_id,
            username: s.username.clone(),
            account: s.account_id(),
            is_admin: s.is_admin,
            is_moderator: s.powers.has(Powers::CHANNELS),
            ciphertext,
            timestamp,
        })
    else {
        return;
    };
    if let Ok(data) = encode_server_msg(&msg).map(bytes::Bytes::from) {
        for tx in readers {
            let _ = tx.try_send(data.clone());
        }
    }
}

/// `ClientMessage::EpochPost`.
pub(super) async fn on_epoch_post(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    group: String,
    gen: [u8; 16],
    epoch: u32,
    blob: Option<Vec<u8>>,
    ciphertext: Vec<u8>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    let post = GkPost {
        channel_id,
        group,
        gen,
        epoch,
        blob,
        ciphertext,
    };
    handle_epoch_post(state, user_id, session_id, post, tx).await;
    Ok(())
}
