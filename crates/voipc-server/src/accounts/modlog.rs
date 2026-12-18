//! `voipc_modlog` (1.10): who did what to whom, read by holders of `voipc:modlog`.
//!
//! Not l4f's audit: that is deleted with the account, reads one subject at a time
//! and needs `users:read`. A row here outlives the accounts it names, until
//! `modlog_days` takes it, and holds copies of their names. A step writes its row
//! first: no row, no step. Nothing updates a row, and the sweep is the only delete.
//! Whoever holds the database can still change it: this protects against
//! moderators, not the owner.

use std::collections::HashSet;

use anyhow::Result;
use l4f_accounts::scope;
use l4f_accounts::util;
use tracing::warn;
use voipc_protocol::codec::encode_server_msg;
use voipc_protocol::discord::snowflake_floor;
use voipc_protocol::messages::{AccountReply, AdminReply, ServerMessage};
use voipc_protocol::types::{ChannelId, ModRow, PostsMark, UserId};

use super::{holds_power, is_star, refused, Relay};
use crate::bans::Ban;
use crate::state::{is_pseudonym, pick_name, ServerState};
use voipc_relay_control::ControlTx;

use super::db::modlog::{clip, lasting, Entry, Imported};

/// Rows a page holds at most.
const PAGE_ROWS: usize = 200;
/// And bytes: a row can reach 2.7 KiB, and a reply over a frame is not sent at all.
const PAGE_BYTES: usize = 44 * 1024;
/// A row's numbers and the lengths of its strings, at most.
const ROW_OVERHEAD: usize = 64;
/// Notes one account writes in an hour. Only time ever removes a row, so a flood of
/// notes cannot push out a ban, but it could bury one.
const NOTES_PER_HOUR: i64 = 120;
/// What only the actor's own app says happened: the relay cannot see inside E2E.
const ADVISORY: [&str; 2] = ["hide", "unhide"];
/// What a moderator may remove in one go. Beyond it, or all that is kept, is `*`'s:
/// the rows are gone for good.
const REMOVAL_MAX_SECS: u32 = 7 * 86_400;
/// What one `PostsHidden` holds at most, under the frame it travels in.
const MARK_BYTES: usize = 44 * 1024;
/// A mark's numbers and the lengths of its strings, at most.
const MARK_OVERHEAD: usize = 48;

/// How far back a removal went, in words.
fn window_words(window_secs: u32) -> String {
    if window_secs == 0 {
        return "everything kept".into();
    }
    let span = lasting(u64::from(window_secs));
    format!("last {}", span.strip_prefix("1 ").unwrap_or(&span))
}

/// A step's row, written as `session_id`. `Err`: no row, so no step. A relay
/// without accounts has no database and no log.
pub async fn put(state: &ServerState, session_id: u32, entry: Entry<'_>) -> Result<()> {
    let Some(relay) = &state.accounts else {
        return Ok(());
    };
    let actor = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.user.id.0));
    let actor_name = crate::session::banned_by(state, session_id);
    relay
        .modlog_put(&Entry {
            actor,
            actor_name: &actor_name,
            ..entry
        })
        .await
}

/// Someone a step acts on, as a row names them: as anyone but an admin sees them,
/// even when an admin acts, since people who are no admin read it later. Under a
/// pseudonym there is no account, so the database does not tie the two together.
/// `channel`: where they were acted on; a server-wide step goes by any.
pub async fn target_of(
    state: &ServerState,
    target: UserId,
    channel: Option<ChannelId>,
) -> (Option<[u8; 16]>, String) {
    let (real, alias) = match channel {
        Some(c) => state.names_of_in(c, target).await,
        None => state.names_of(target).await,
    };
    let account = state
        .sessions
        .get(&target)
        .and_then(|s| s.account.as_ref().map(|a| a.user.id.0))
        .filter(|_| alias.is_none());
    (account, pick_name(&real, &alias, false))
}

/// What `AdminOp::ModLog` answers. A channel goes by name only to `*`, or to a
/// reader who can see it now. One hiding its members is `*`'s alone: a row says who
/// was in it. Why someone was restricted goes only to holders of `voipc:restrict`,
/// as it does live.
pub async fn page(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    scopes: &[String],
    before: i64,
) -> AccountReply {
    let rows = match relay.modlog_rows(before, PAGE_ROWS).await {
        Ok(rows) => rows,
        Err(e) => {
            warn!("reading the moderation log: {e:#}");
            return refused("Admin", "Could not read the moderation log.");
        }
    };
    let star = is_star(scopes);
    let reads_restrictions = scope::allowed(scopes, super::RESTRICT);
    let visible: HashSet<String> = state
        .channels
        .read()
        .await
        .values()
        .filter(|c| !c.gate_key.is_empty())
        .filter(|c| !c.info.hide_members && state.passes(session_id, &c.gate.groups))
        .map(|c| c.gate_key.clone())
        .collect();
    let mut more = rows.len() > PAGE_ROWS;
    let mut bytes = 0;
    let mut out = Vec::new();
    for (id, at, action, actor, target, key, name, mut reason, detail) in
        rows.into_iter().take(PAGE_ROWS)
    {
        let channel = name.filter(|_| star || key.is_some_and(|k| visible.contains(&k)));
        if action == "restrict" && !reads_restrictions {
            reason.clear();
        }
        bytes += ROW_OVERHEAD
            + action.len()
            + actor.len()
            + target.len()
            + channel.as_ref().map_or(0, String::len)
            + reason.len()
            + detail.len();
        if bytes > PAGE_BYTES {
            more = true;
            break;
        }
        out.push(ModRow {
            id,
            at,
            advisory: ADVISORY.contains(&action.as_str()),
            action,
            actor,
            target,
            channel,
            reason,
            detail,
        });
    }
    AccountReply::Admin(AdminReply::ModLog {
        before,
        rows: out,
        more,
        keep_days: relay.modlog_days,
    })
}

/// `AdminOp::ModNote`. It cannot accuse anyone else, since the actor is the session;
/// it can lie about its own hide, or be left out by a modified app. An anonymous
/// channel takes no note: a name in one could only be someone's pseudonym or the
/// real name behind it.
pub async fn note(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    channel_id: ChannelId,
    target: &str,
    message: &str,
    on: bool,
) -> AccountReply {
    let channel = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .filter(|c| state.passes(session_id, &c.gate.groups))
        .map(|c| (c.gate_key.clone(), c.info.name.clone(), c.info.anonymous));
    let Some((key, name, anonymous)) = channel else {
        return refused("Admin", "channel does not exist");
    };
    if anonymous {
        return refused("Admin", "An anonymous channel takes no notes.");
    }
    let actor = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.user.id.0));
    let Some(actor) = actor else {
        return refused("Admin", "Sign in with an account first.");
    };
    let kept = async {
        if relay.modlog_notes_since(actor, util::now() - 3600).await? >= NOTES_PER_HOUR {
            return Ok(false);
        }
        put(
            state,
            session_id,
            Entry {
                action: if on { "hide" } else { "unhide" },
                target_name: target,
                channel_key: &key,
                channel_name: &name,
                detail: &clip(message, 64),
                ..Default::default()
            },
        )
        .await
        .map(|()| true)
    };
    match kept.await {
        Ok(true) => AccountReply::Admin(AdminReply::ChannelDone { channel_id: None }),
        Ok(false) => refused("Admin", "Too many notes for one hour. Try again later."),
        Err(e) => {
            warn!("keeping a moderation note: {e:#}");
            refused("Admin", "That could not be kept.")
        }
    }
}

/// Who a removal is about, once it may go ahead.
pub struct Removal {
    /// Whose stored messages go. None: a guest, or a pseudonym, with none to go.
    account: Option<[u8; 16]>,
    /// The Discord ids that account has linked, for what came from there.
    discord: Vec<i64>,
    /// What the one asking knows them by, and is answered with.
    name: String,
    ban: Ban,
    window_secs: u32,
}

/// The checks of `AdminOp::RemovePosts` before it asks for a code: banned now, so that
/// no member in good standing is wiped quietly; nobody who holds a privilege unless an
/// admin asks, stricter than `scope::covers` because this cannot be undone; and how far
/// back. `Err`: why not.
///
/// Someone who is no admin goes by the name the ban shows them (`Ban::name_for`). Any
/// other name, the real one behind a pseudonym too, answers as for someone not banned,
/// so that this cannot test a guess, and nothing here hands the real name back.
pub async fn removal_of(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    scopes: &[String],
    name: &str,
    window_secs: u32,
) -> Result<Result<Removal, &'static str>> {
    let admin = state.is_admin(session_id);
    // A guest's name has a tag. An account can be called what a pseudonym is, in lower
    // case, so `guest-1234` is the account's and only `Guest-1234` the pseudonym.
    let user = match scope::normalize_username(name, &[]) {
        Ok(clean) if !is_pseudonym(name) => relay.store().user_by_username(&clean).await?,
        _ => None,
    };
    let (account, discord, name, ban) = match user {
        Some(user) => {
            let ban = crate::bans::account_ban(state, user.id.0)
                .filter(|ban| admin || ban.log_name() == user.username);
            let Some(ban) = ban else {
                return Ok(Err("Ban the account first."));
            };
            if !admin && holds_power(&relay.store().user_scopes(user.id).await?) {
                return Ok(Err(
                    "Only an admin can remove the posts of someone with privileges.",
                ));
            }
            // Whoever took Discord off first is still who those rows are filed under. Not in
            // `discord_ids`, which also says what is theirs to hide
            let mut discord = crate::accounts::db::archive::discord_ids(relay, user.id).await?;
            discord.extend(relay.placeholder_dc_id(user.id).await?);
            discord.sort_unstable();
            discord.dedup();
            (Some(user.id.0), discord, user.username, ban)
        }
        None => {
            let Some(ban) = crate::bans::address_ban_as(state, name, admin) else {
                return Ok(Err("Nobody is banned under that name."));
            };
            (None, Vec::new(), ban.name_for(admin).to_string(), ban)
        }
    };
    if (window_secs == 0 || window_secs > REMOVAL_MAX_SECS) && !is_star(scopes) {
        return Ok(Err(
            "Only an admin can remove more than the last seven days.",
        ));
    }
    Ok(Ok(Removal {
        account,
        discord,
        name,
        ban,
        window_secs,
    }))
}

/// `AdminOp::RemovePosts`, past its checks and its code. Everybody is told, whatever
/// channels they are in, and the marks stay in the log for whoever connects later.
///
/// Someone banned behind a pseudonym stays behind it: their row has that name and no
/// account, like the ban's, and that is all anybody hears, online or connecting later.
/// Only the admin who asked by the real name is answered by it.
pub async fn remove_posts(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    who: Removal,
) -> AccountReply {
    let Removal {
        account,
        discord,
        name,
        ban,
        window_secs,
    } = who;
    let before_ms = super::log::now_ms();
    let since_ms = match window_secs {
        0 => 0,
        w => (before_ms - i64::from(w) * 1000).max(0),
    };
    let target = account.filter(|_| ban.log_name() == name);
    let by = crate::session::banned_by(state, session_id);
    let row = Entry {
        action: "remove_posts",
        actor: state
            .sessions
            .get(&session_id)
            .and_then(|s| s.account.as_ref().map(|a| a.user.id.0)),
        actor_name: &by,
        target,
        target_name: ban.log_name(),
        reason: &ban.reason,
        ..Default::default()
    };
    let window = window_words(window_secs);
    // By when it was written, as the dialog says. Everything is all of it
    let (low, high) = match window_secs {
        0 => (0, i64::MAX),
        _ => (snowflake_floor(since_ms), snowflake_floor(before_ms)),
    };
    let imported = Imported {
        ids: &discord,
        low,
        high,
        say_how_many: ban.log_name() == name,
    };
    let entries = match relay
        .posts_remove(account, imported, since_ms, before_ms, &window, &row)
        .await
    {
        Ok(entries) => {
            relay.at_connect.marks.changed();
            entries
        }
        Err(e) => {
            warn!("removing posts: {e:#}");
            return refused("Admin", "That could not be kept, so nothing was removed.");
        }
    };
    if !discord.is_empty() {
        if let Err(e) = relay.archive_changed().await {
            warn!("reading the archive's wishes: {e:#}");
        }
    }
    let told = ServerMessage::PostsHidden {
        marks: vec![PostsMark {
            account: target,
            name: ban.log_name().to_string(),
            since_ms: since_ms as u64,
            before_ms: before_ms as u64,
            by,
        }],
    };
    match encode_server_msg(&told) {
        Ok(data) => state.broadcast_raw_to_all(&data).await,
        Err(e) => warn!("telling of a removal: {e:#}"),
    }
    AccountReply::Admin(AdminReply::PostsRemoved { name, entries })
}

/// `marks` in frames a client can take.
fn mark_frames(marks: Vec<PostsMark>) -> Vec<Vec<PostsMark>> {
    let mut frames = Vec::new();
    let mut frame = Vec::new();
    let mut bytes = 0;
    for mark in marks {
        let size = MARK_OVERHEAD + mark.name.len() + mark.by.len();
        if bytes + size > MARK_BYTES {
            frames.push(std::mem::take(&mut frame));
            bytes = 0;
        }
        bytes += size;
        frame.push(mark);
    }
    if !frame.is_empty() {
        frames.push(frame);
    }
    frames
}

/// A client that just connected: what this server says it removed. To guests too,
/// since a member can hand them a copy.
pub async fn send_marks(state: &ServerState, tx: &ControlTx) {
    let Some(relay) = &state.accounts else {
        return;
    };
    if send_marks_once(relay, tx).await {
        return;
    }
    // A client that missed them would show removed posts until it connects again (W2-16)
    let (relay, tx) = (relay.clone(), tx.clone());
    tokio::spawn(async move {
        for _ in 0..MARKS_RETRIES {
            tokio::time::sleep(MARKS_RETRY_AFTER).await;
            if tx.is_closed() || send_marks_once(&relay, &tx).await {
                return;
            }
        }
    });
}

/// Tries again after a failed read at connect, this often, this far apart.
const MARKS_RETRIES: usize = 5;
const MARKS_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(10);

/// The marks, read once for all who connect a while (`at_connect`). False: the read failed.
async fn send_marks_once(relay: &Relay, tx: &ControlTx) -> bool {
    let frames = relay
        .at_connect
        .marks
        .frames(|| async {
            match relay.modlog_marks().await {
                Ok(marks) => mark_frames(marks)
                    .into_iter()
                    .map(|marks| encode_server_msg(&ServerMessage::PostsHidden { marks }))
                    .collect::<Result<Vec<_>, _>>()
                    .inspect_err(|e| warn!("telling what was removed: {e:#}"))
                    .ok(),
                Err(e) => {
                    warn!("reading what was removed: {e:#}");
                    None
                }
            }
        })
        .await;
    let Some(frames) = frames else {
        return false;
    };
    for data in frames.iter() {
        let _ = tx.try_send(data.clone().into());
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::db::modlog::MARKS_AT_CONNECT;

    #[test]
    fn a_removal_says_how_far_back_in_words() {
        assert_eq!(window_words(0), "everything kept");
        assert_eq!(window_words(3600), "last hour");
        assert_eq!(window_words(86_400), "last day");
        assert_eq!(window_words(86_400 * 7), "last 7 days");
    }

    /// Everything a connect is told fits the frames it travels in, and nothing goes
    /// missing. The control: all of it in one message would not.
    #[test]
    fn the_longest_marks_fit_their_frames_and_lose_nothing() {
        let mark = |i: usize| PostsMark {
            account: Some([7; 16]),
            name: format!("{i:05}{}", "ü".repeat(59)),
            since_ms: u64::MAX,
            before_ms: u64::MAX,
            by: "ü".repeat(64),
        };
        let marks: Vec<PostsMark> = (0..MARKS_AT_CONNECT as usize).map(mark).collect();
        assert!(
            encode_server_msg(&ServerMessage::PostsHidden {
                marks: marks.clone()
            })
            .is_err(),
            "one message cannot hold them, or this tests nothing"
        );
        let frames = mark_frames(marks.clone());
        assert!(frames.len() > 1);
        for frame in &frames {
            encode_server_msg(&ServerMessage::PostsHidden {
                marks: frame.clone(),
            })
            .expect("fits a frame");
        }
        assert_eq!(frames.concat(), marks);
    }
}
