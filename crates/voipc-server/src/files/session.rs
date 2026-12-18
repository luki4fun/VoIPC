//! Files in a member's session: which conversation a file is between and who its parties
//! are, and the messages that put, fetch and cancel one.

use super::*;

pub(super) fn party_of(session: &UserSession) -> Party {
    match session.account_id() {
        Some(id) => Party::Account(id),
        None => Party::Guest(session.user_id),
    }
}

/// The conversation `conv` names, if the session is in it, and the session's
/// address.
pub(super) async fn resolve(
    state: &ServerState,
    session_id: SessionId,
    conv: FileConv,
) -> Result<(Place, IpAddr), Why> {
    let (me, ip, user_id) = state
        .sessions
        .get(&session_id)
        .map(|s| (party_of(&s), s.peer_ip, s.user_id))
        .ok_or(NOT_HERE)?;
    let place = match conv {
        FileConv::Channel(id) => {
            // No files in the lobby, and only members. Not chat's announce
            // rule: there, a member who holds a file answers a seek for it by
            // uploading it again, and a blob registered without a message to
            // carry it shows nobody anything (R1-15)
            if id == 0 || !state.is_member(id, user_id).await {
                return Err(NOT_HERE);
            }
            Place::Channel(id)
        }
        FileConv::Direct(uid) => {
            let sid = state.sessions.contains_key(&uid).then_some(uid);
            let other = sid
                .filter(|sid| *sid != session_id)
                .and_then(|sid| state.sessions.get(&sid).map(|s| party_of(&s)))
                .ok_or(NOT_HERE)?;
            if other == me {
                return Err(NOT_HERE);
            }
            direct(me, other)
        }
        FileConv::Account(account) => {
            // A kept conversation is between two accounts that exist: an
            // account named here must be one, or anybody could file a blob
            // under made-up conversations by the dozen
            let other = Party::Account(account);
            if other == me || !matches!(me, Party::Account(_)) {
                return Err(NOT_HERE);
            }
            let Some(relay) = state.accounts.clone() else {
                return Err(NOT_HERE);
            };
            let allowed = state
                .sessions
                .get_mut(&session_id)
                .is_some_and(|mut s| s.account_rate.try_consume());
            let exists = allowed
                && relay
                    .store()
                    .user_by_id(l4f_accounts::model::AccountId(account))
                    .await
                    .is_ok_and(|u| u.is_some());
            if !exists {
                return Err(NOT_HERE);
            }
            direct(me, other)
        }
    };
    Ok((place, ip))
}

/// Whether a session that waited for a blob is still in the conversation
/// it asked in: a channel can be left, a direct conversation cannot.
pub(super) async fn still_in(state: &ServerState, session: SessionId, place: &Place) -> bool {
    let user_id = state.sessions.get(&session).map(|s| s.user_id);
    match (user_id, place) {
        (None, _) => false,
        (Some(user_id), Place::Channel(id)) => state.is_member(*id, user_id).await,
        (Some(_), Place::Direct(..)) => true,
    }
}

/// The online sessions of one side of a direct conversation. A name is a
/// guest's: an account that took the same name later is somebody else.
pub(super) fn sessions_of(state: &ServerState, party: &Party) -> Vec<SessionId> {
    let sid = match party {
        Party::Account(id) => state.account_sessions.get(id).map(|s| *s),
        Party::Guest(user_id) => state
            .sessions
            .contains_key(user_id)
            .then_some(*user_id)
            .filter(|sid| state.sessions.get(sid).is_some_and(|s| s.account.is_none())),
    };
    sid.into_iter().collect()
}

/// How a member names the conversation with `other`: by user id while they
/// are online, by account while they are away. A guest who is away cannot be
/// named at all.
pub(super) fn conv_for(state: &ServerState, other: &Party) -> Option<FileConv> {
    let online = sessions_of(state, other)
        .first()
        .and_then(|sid| state.sessions.get(sid).map(|s| s.user_id));
    match (online, other) {
        (Some(user_id), _) => Some(FileConv::Direct(user_id)),
        (None, Party::Account(id)) => Some(FileConv::Account(*id)),
        (None, Party::Guest(_)) => None,
    }
}

/// `FileWanted` to `place`'s members online, except the one asking.
pub(super) async fn want(state: &ServerState, place: &Place, hash: [u8; 32], except: SessionId) {
    let mut sends: Vec<(ControlTx, FileConv)> = Vec::new();
    let mut add = |sid: SessionId, conv: FileConv| {
        if sid != except {
            if let Some(tx) = state.sessions.get(&sid).map(|s| s.control_tx.clone()) {
                sends.push((tx, conv));
            }
        }
    };
    match place {
        Place::Channel(id) => {
            let members: Vec<UserId> = state
                .channels
                .read()
                .await
                .get(id)
                .map(|c| c.members.iter().copied().collect())
                .unwrap_or_default();
            for user_id in members {
                if let Some(sid) = state.sessions.contains_key(&user_id).then_some(user_id) {
                    add(sid, FileConv::Channel(*id));
                }
            }
        }
        Place::Direct(a, b) => {
            for (me, other) in [(a, b), (b, a)] {
                let Some(conv) = conv_for(state, other) else {
                    continue;
                };
                for sid in sessions_of(state, me) {
                    add(sid, conv);
                }
            }
        }
    }
    for (tx, conv) in sends {
        let _ = send_msg(&tx, &ServerMessage::FileWanted { conv, hash });
    }
}

pub(super) async fn refuse_now(tx: &ControlTx, hash: [u8; 32], (code, reason): Why) {
    let _ = send_msg(
        tx,
        &ServerMessage::FileRefused {
            hash,
            code,
            reason: reason.into(),
        },
    );
}

/// `ClientMessage::FileUpload`.
pub(crate) async fn handle_upload(
    state: &Arc<ServerState>,
    session_id: SessionId,
    conv: FileConv,
    size: u64,
    hash: [u8; 32],
    tx: &ControlTx,
) {
    let Some(store) = state.files.clone() else {
        return refuse_now(tx, hash, NO_FILES).await;
    };
    match resolve(state, session_id, conv).await {
        Ok((place, ip)) => {
            let out = store.upload(hash, place, size, (session_id, ip), Instant::now());
            deliver(state, out).await;
        }
        Err(reason) => refuse_now(tx, hash, reason).await,
    }
}

/// `ClientMessage::FileFetch`.
pub(crate) async fn handle_fetch(
    state: &Arc<ServerState>,
    session_id: SessionId,
    conv: FileConv,
    hash: [u8; 32],
    tx: &ControlTx,
) {
    let Some(store) = state.files.clone() else {
        return refuse_now(tx, hash, NO_FILES).await;
    };
    match resolve(state, session_id, conv).await {
        Ok((place, ip)) => {
            let out = store.fetch(hash, place, (session_id, ip), Instant::now());
            deliver(state, out).await;
        }
        Err(reason) => refuse_now(tx, hash, reason).await,
    }
}

/// `ClientMessage::FileCancel`.
pub(crate) async fn handle_cancel(state: &Arc<ServerState>, session_id: SessionId, hash: [u8; 32]) {
    if let Some(store) = state.files.clone() {
        let out = store.cancel(hash, session_id, Instant::now());
        deliver(state, out).await;
    }
}

/// A member left channel `channel_id` (`FileStore::left`).
pub(crate) fn left_channel(state: &ServerState, session_id: SessionId, channel_id: ChannelId) {
    if let Some(store) = state.files.as_ref() {
        store.left(session_id, &Place::Channel(channel_id));
    }
}

/// A channel goes, and everyone with it at once (`layout::channel_gone`).
pub(crate) fn channel_gone(state: &ServerState, channel_id: ChannelId) {
    if let Some(store) = state.files.as_ref() {
        store.place_gone(&Place::Channel(channel_id));
    }
}

/// A session's end (`cleanup_session`).
pub(crate) async fn session_ended(state: &ServerState, session_id: SessionId) {
    if let Some(store) = state.files.clone() {
        let out = store.forget_session(session_id, Instant::now());
        deliver(state, out).await;
    }
}

/// The sweep, for the task main.rs runs every `SWEEP_EVERY`.
pub async fn sweep(state: &ServerState) {
    if let Some(store) = state.files.clone() {
        let out = store.sweep(Instant::now());
        deliver(state, out).await;
    }
}

/// Send what a store operation had to say.
pub(crate) async fn deliver(state: &ServerState, out: Vec<Out>) {
    for item in out {
        match item {
            Out::To(session, msg) => {
                let tx = state.sessions.get(&session).map(|s| s.control_tx.clone());
                if let Some(tx) = tx {
                    let _ = send_msg(&tx, &msg);
                }
            }
            Out::Waited {
                session,
                place,
                hash,
                msg,
            } => {
                if still_in(state, session, &place).await {
                    let tx = state.sessions.get(&session).map(|s| s.control_tx.clone());
                    if let Some(tx) = tx {
                        let _ = send_msg(&tx, &msg);
                    }
                } else if let Some(store) = &state.files {
                    store.withdraw(hash, session);
                }
            }
            Out::Want {
                place,
                hash,
                except,
            } => want(state, &place, hash, except).await,
        }
    }
}
