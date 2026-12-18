//! Who helps run the server right now: chat moderators, report takers, and who may call
//! on everyone, kept fresh for the rosters.

use super::*;

/// Whether this session's account may call on everybody.
pub fn holds_mention_power(s: &crate::state::UserSession) -> bool {
    s.account
        .as_ref()
        .is_some_and(|a| scope::allowed(&a.scopes, MENTION_ALL))
}

/// Whether this session's switch counts on a relay with accounts. A guest, or a token
/// admin not signed in, holds no privileges.
pub fn holds_share_history(s: &crate::state::UserSession) -> bool {
    s.account
        .as_ref()
        .is_some_and(|a| scope::allowed(&a.scopes, SHARE_HISTORY))
}

/// Whether this session's account may hide messages.
pub fn holds_hide(s: &crate::state::UserSession) -> bool {
    s.account
        .as_ref()
        .is_some_and(|a| scope::allowed(&a.scopes, HIDE))
}

/// Holders of `voipc:reports` who are away and could read a sealed copy: a role
/// that grants it (not one still waiting for codes), a log key to wrap to, not
/// banned. Group by group until there are `want`, so what this reads stays small.
pub async fn takers_away(
    state: &ServerState,
    relay: &Relay,
    want: usize,
) -> Result<Vec<ReportTaker>> {
    const PER_GROUP: u32 = 8;
    let mut read = std::collections::BTreeSet::new();
    let mut away = Vec::new();
    for role in relay.store().roles().await? {
        if away.len() >= want {
            break;
        }
        if !scope::allowed(&role.scopes, REPORTS) {
            continue;
        }
        let (users, _) = relay.store().role_members(role.id, PER_GROUP, 0).await?;
        for user in users {
            let id = user.id.0;
            if !read.insert(id)
                || state.account_sessions.contains_key(&id)
                || crate::bans::account_ban(state, id).is_some()
                || !scope::allowed(&relay.accounts.effective_scopes(&user).await?, REPORTS)
                || !log::has_key(relay, &id).await?
            {
                continue;
            }
            away.push(ReportTaker {
                user_id: None,
                account: Some(id),
                name: user.username.clone(),
            });
        }
    }
    Ok(away)
}

/// Accounts one `ChatMods` lists at most: about 54 KiB, one frame.
pub(crate) const CHAT_MODS_MAX: usize = 3000;

/// Every account holding a privilege (`holds_power`), whether or not it is here,
/// by account id so that repeated reads compare equal.
pub async fn read_chat_mods(relay: &Relay) -> Result<Vec<ChatMod>> {
    let page = chat_mods_page();
    let mut read = std::collections::BTreeSet::new();
    let mut mods = std::collections::BTreeMap::new();
    for role in relay.store().roles().await? {
        if !holds_power(&role.scopes) {
            continue;
        }
        let mut offset = 0;
        loop {
            let (users, total) = relay.store().role_members(role.id, page, offset).await?;
            for user in &users {
                if !read.insert(user.id.0) {
                    continue;
                }
                // Not the group's: one waiting for codes grants nothing yet
                let scopes = relay.accounts.effective_scopes(user).await?;
                if holds_power(&scopes) {
                    let row = ChatMod {
                        account: user.id.0,
                        hide: scope::allowed(&scopes, HIDE),
                        admin: is_star(&scopes),
                    };
                    mods.insert(user.id.0, row);
                }
            }
            offset += users.len() as u32;
            if users.is_empty() || i64::from(offset) >= total {
                break;
            }
        }
    }
    if mods.len() > CHAT_MODS_MAX {
        warn!(
            held = mods.len(),
            "more accounts hold privileges than clients can be told of: \
             those past the first {CHAT_MODS_MAX} are not spared from a hide"
        );
    }
    Ok(mods.into_values().take(CHAT_MODS_MAX).collect())
}

/// Holders are read a page at a time: 500, and two in tests, to see the pages join up (a
/// measurement sets the real one with `ROUND_C_PAGE`). One function for both, so what the
/// tests run is what the relay runs.
pub(super) fn chat_mods_page() -> u32 {
    if !cfg!(test) {
        return 500;
    }
    std::env::var("ROUND_C_PAGE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2)
}

/// Reads who holds what and tells everybody, if that changed. One read at a time, so that
/// two at once cannot end with the older one's answer; a connect waits for the list only
/// while it is swapped and told, never while it is read (W2-2).
pub async fn refresh_chat_mods(state: &ServerState) {
    let Some(relay) = state.accounts.as_ref() else {
        return;
    };
    let _reading = state.chat_mods_reading.lock().await;
    #[cfg(test)]
    state
        .chat_mods_reads
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mods = match read_chat_mods(relay).await {
        Ok(mods) => mods,
        Err(e) => {
            warn!("reading who holds privileges: {e:#}");
            return;
        }
    };
    let mut held = state.chat_mods.write().await;
    if *held == mods {
        return;
    }
    *held = mods;
    match encode_server_msg(&ServerMessage::ChatMods { mods: held.clone() }) {
        Ok(data) => state.broadcast_raw_to_all(&data).await,
        Err(e) => warn!("telling who holds privileges: {e:#}"),
    }
}

/// A client that just connected: who holds what. Before it can ask for any stored
/// log, whose hides are read against this.
pub async fn chat_mods_at_connect(state: &ServerState, tx: &ControlTx) {
    let mods = state.chat_mods.read().await.clone();
    if !mods.is_empty() {
        let _ = voipc_relay_control::send_msg(tx, &ServerMessage::ChatMods { mods });
    }
}

/// A client that just connected: who may call on everybody, its own badges, and
/// to everybody else, itself if it may.
pub async fn mention_power_at_connect(
    state: &ServerState,
    session_id: u32,
    user_id: u32,
    tx: &voipc_relay_control::ControlTx,
) {
    // At every connect, before anything it sends: where its keyholder entries come from
    gk_device_at_connect(state, session_id);
    let holds = state.sessions.get(&session_id).is_some_and(|s| {
        let holds = holds_mention_power(&s);
        if holds {
            state.mention_holders.insert(user_id);
        }
        holds
    });
    let holders: Vec<u32> = state.mention_holders.iter().map(|u| *u).collect();
    if holds {
        if let Ok(data) = encode_server_msg(&ServerMessage::MentionPower {
            user_ids: vec![user_id],
            on: true,
        }) {
            state.broadcast_raw_to_all(&data).await;
        }
    }
    if !holders.is_empty() {
        let _ = voipc_relay_control::send_msg(
            tx,
            &ServerMessage::MentionPower {
                user_ids: holders,
                on: true,
            },
        );
    }
    let badges = state.sessions.get(&session_id).and_then(|s| {
        s.account
            .as_ref()
            .map(|a| a.standing.my_badges.clone())
            .filter(|b| !b.is_empty())
    });
    if let Some(badges) = badges {
        let _ = voipc_relay_control::send_msg(tx, &ServerMessage::MyBadges { badges });
    }
}
