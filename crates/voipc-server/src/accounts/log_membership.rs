//! Who belongs to a channel's kept log: a stored post held to the channel's rules, leaving
//! or being gated out, and logs locked by a changed channel password.

use super::*;

/// A channel's stored copy is held to the channel's own rules, as the live
/// post is (`ServerState::post_rules`): written from inside the channel, by a
/// manager in an announcement channel, at slow mode's pace. A direct
/// conversation has its two parties, which `log::append` checks; a copy there
/// carries the writer's account, so none is kept behind a pseudonym, where the
/// live message goes out under the alias and the copy would tie the two.
///
/// Starts no clock. For a channel, says whose and where, so the caller can once it is filed.
pub(super) async fn kept_post_ok(
    state: &ServerState,
    session_id: u32,
    conv: &str,
) -> Result<Option<(u32, u32)>, String> {
    let user_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.user_id)
        .ok_or("Sign in with an account first.")?;
    if !conv.starts_with("c:") {
        if state.names_of(user_id).await.1.is_some() {
            return Err("nothing is kept while you write under a pseudonym.".into());
        }
        if state
            .sessions
            .get(&session_id)
            .is_some_and(|s| s.silence.direct())
        {
            return Err(crate::restrict::DIRECT_HELD.into());
        }
        return Ok(None);
    }
    let channel_id = {
        let channels = state.channels.read().await;
        channels
            .iter()
            .find(|(_, c)| {
                !c.info.log.is_empty()
                    && c.info.log == conv
                    && state.passes(session_id, &c.gate.groups)
            })
            .map(|(id, _)| *id)
    };
    // An anonymous channel, or one hiding its members, offers no log; nor does one outside
    // its gate, in the same words.
    let channel_id = channel_id.ok_or("That channel keeps no messages.")?;
    state
        .post_rules(
            session_id,
            user_id,
            channel_id,
            crate::state::PostStamp::KeptCheck,
        )
        .await?;
    Ok(Some((user_id, channel_id)))
}

/// The account behind `session_id` leaves `channel_id`'s log: kicked from
/// the channel, or it left a text channel (1.0, D10: the relay does it, so a
/// modified client cannot stay a reader), so what is written there from now
/// on is not for them. Moving between voice channels keeps a log; "Stop
/// keeping this channel" (`LogLeave`) ends it there.
pub async fn out_of_log(state: &ServerState, channel_id: u32, session_id: u32) {
    leave_log(state, channel_id, session_id, true).await;
}

/// `out_of_log` for someone a gate put out, who waits for nothing to come back
/// (`log::unseat`).
pub async fn gated_out_of_log(state: &ServerState, channel_id: u32, session_id: u32) {
    leave_log(state, channel_id, session_id, false).await;
}

pub(super) async fn leave_log(state: &ServerState, channel_id: u32, session_id: u32, waits: bool) {
    let Some(relay) = state.accounts.as_ref() else {
        return;
    };
    let Some(account) = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.user.id.0))
    else {
        return;
    };
    let conv = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .map(|c| c.info.log.clone())
        .unwrap_or_default();
    if conv.is_empty() {
        return;
    }
    // Kicked or gone of their own accord, which a stored seat's exit does not tell apart:
    // the live seat's cause comes from the follow's own end (`Groups::on_kick`)
    let cause = if waits {
        gk_cause::LEAVE
    } else {
        gk_cause::GATE
    };
    // The exit is asked first, log member or not (dive 4 F7): a stop from here on still exits
    // the account's seats at the group's next start, its log row gone or not
    let asked = relay.gk_ask_exit(&conv, &[account], cause).await;
    let out = if waits {
        log::remove(relay.store(), &conv, &account).await
    } else {
        log::unseat(relay.store(), &conv, &account).await
    };
    let Some(gk) = relay.gk() else {
        if let Err(e) = out {
            warn!("log membership after a kick: {e}");
        }
        return;
    };
    match out {
        Ok(true) => gk.exit_from_log(&conv, vec![account], cause, asked),
        // It keeps no log here: a follow alone seated it, and its session's own `Leave` (sent
        // before this) exits its seat unless another session of it holds one
        Ok(false) => {
            if let Some(at) = asked {
                gk.exit_unless_held(&conv, account, cause, at);
            }
        }
        Err(e) => {
            warn!("log membership after a kick: {e}");
            gk.exit_from_log(&conv, vec![account], cause, asked);
        }
    }
}

/// At boot: each persistent channel's password against the one its log was
/// kept under (a fingerprint in `voipc_meta`). A channel locked or given a new
/// password in channels.json while the relay was down keeps none of its
/// stored members — nobody was there to show they know the new one — and they
/// come back the next time they join it with the password.
pub async fn locked_logs_at_boot(state: &ServerState) -> Result<()> {
    let Some(relay) = state.accounts.as_ref() else {
        return Ok(());
    };
    let logs: Vec<(String, Option<String>)> = {
        let channels = state.channels.read().await;
        channels
            .values()
            // One made in the app changes its password only while running, where
            // `locked_log` has already done this: its fingerprint is never written.
            .filter(|c| c.persistent && !c.kept && !c.log_conv.is_empty())
            .map(|c| {
                (
                    c.log_conv.clone(),
                    c.password.as_ref().map(|p| p.to_string()),
                )
            })
            .collect()
    };
    for (conv, password) in logs {
        use sha2::{Digest, Sha256};
        let k = format!("pw:{}", &hex::encode(Sha256::digest(conv.as_bytes()))[..29]);
        let fp: Vec<u8> = password
            .map(|p| Sha256::digest(format!("voipc-lock/v1|{p}").as_bytes()).to_vec())
            .unwrap_or_default();
        let was: Option<Vec<u8>> = db!(relay.store(), pool => {
            sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = $1").bind(&k).fetch_optional(pool).await?
        });
        if was.as_deref().unwrap_or_default() == fp {
            continue;
        }
        if !fp.is_empty() {
            relay.log_keep_only(&conv, &[]).await?;
            info!(conv, "a channel's password changed while the server was down: its stored members join again");
        }
        db!(relay.store(), pool => {
            sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ($1, $2) ON CONFLICT (k) DO UPDATE SET v = excluded.v").bind(&k).bind(&fp[..]).execute(pool).await?;
        });
    }
    Ok(())
}

/// `channel_id` has a new password: of its log's members, only those in the
/// channel now (who were let in) stay.
pub async fn locked_log(state: &ServerState, channel_id: u32) {
    let Some(relay) = state.accounts.as_ref() else {
        return;
    };
    let (conv, users) = {
        let channels = state.channels.read().await;
        let Some(c) = channels.get(&channel_id) else {
            return;
        };
        (
            c.info.log.clone(),
            c.members.iter().copied().collect::<Vec<_>>(),
        )
    };
    if conv.is_empty() {
        return;
    }
    let keep: Vec<[u8; 16]> = users
        .iter()
        .filter_map(|u| state.sessions.contains_key(u).then_some(*u))
        .filter_map(|sid| {
            state
                .sessions
                .get(&sid)
                .and_then(|s| s.account.as_ref().map(|a| a.user.id.0))
        })
        .collect();
    if let Err(e) = relay.log_keep_only(&conv, &keep).await {
        warn!("log membership after a new password: {e}");
    }
}
