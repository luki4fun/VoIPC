//! Filing what a run sends: which rows a channel may take, each row cleaned and kept in its
//! limits, threads and their first posts, and the frame's checks.

use super::*;
use crate::accounts::db::archive::{verdict, Verdict};

use crate::accounts::db::archive::filing::{
    archive_put, archive_threads, erased_by_anyone, frame_ok, gone_from_read_part,
};

const NOT_RIGHT: &str = "That frame cannot be right.";
const NOT_ACKNOWLEDGED: &str = "This run did not say yes to copying messages: begin it again.";

/// Whether rows may be filed under this Discord channel now: `Err` says why not, and a
/// driver skips that channel. A gate opened between runs comes here too: what was private
/// on Discord must not land where everyone can read it.
pub(crate) async fn may_file(
    state: &ServerState,
    relay: &Relay,
    channel: i64,
) -> Result<Result<(), &'static str>> {
    let conv = format!("c:dc-{channel}");
    let open = match state
        .channels
        .read()
        .await
        .values()
        .find(|c| c.gate_key == conv)
    {
        Some(c) => crate::gates::open_to_all(&c.gate.groups),
        None => return Ok(Err("That channel was removed here.")),
    };
    if !relay.cloud {
        return Ok(Err(
            "This server keeps no messages: set cloud = true first.",
        ));
    }
    if open && relay.archive_private(&conv).await? {
        return Ok(Err(
            "This channel was private on Discord. Give it a gate first.",
        ));
    }
    Ok(Ok(()))
}

/// `AdminOp::ImportThreads`, past `import::frame`. One frame holds threads of many channels,
/// so one that may not take rows has its own skipped, and says why when its messages come. One
/// whose name was wished away counts as skipped and still leaves its neutral root.
pub(in super::super) async fn threads(
    state: &ServerState,
    relay: &Relay,
    run: i64,
    rows: &[ImportThread],
) -> Result<AccountReply> {
    if !relay.run_takes_messages(run).await? {
        return Ok(no_frame(NOT_ACKNOWLEDGED));
    }
    let right = |t: &ImportThread| id_ok(t.id) && id_ok(t.parent) && t.owner.is_none_or(id_ok);
    if rows.len() > IMPORT_FRAME_ROWS || !rows.iter().all(right) {
        return Ok(no_frame(NOT_RIGHT));
    }
    let wishes = relay.wishes();
    let mut allowed: HashMap<u64, bool> = HashMap::new();
    let mut read_to: HashMap<i64, Option<i64>> = HashMap::new();
    let mut filing = Vec::with_capacity(rows.len());
    let mut stored = 0;
    for t in rows {
        let may = match allowed.get(&t.parent) {
            Some(may) => *may,
            None => {
                let may = may_file(state, relay, t.parent as i64).await?.is_ok();
                allowed.insert(t.parent, may);
                may
            }
        };
        if !may {
            continue;
        }
        let (parent, id) = (t.parent as i64, t.id as i64);
        let owner = t.owner.map(|o| o as i64);
        let taken_back = verdict(&wishes, owner, parent, id) == Verdict::Erased
            || (erased_by_anyone(&wishes, parent, id)
                && gone_from_read_part(relay, &mut read_to, parent, id).await?);
        filing.push(if taken_back {
            ImportThread {
                owner: None,
                name: THREAD_TAKEN_BACK.to_string(),
                ..t.clone()
            }
        } else {
            stored += 1;
            t.clone()
        });
    }
    archive_threads(relay, run, &filing).await?;
    Ok(AccountReply::Admin(AdminReply::ImportAcked {
        stored,
        skipped: rows.len() as u32 - stored,
    }))
}

/// `AdminOp::ImportMessages`, past `import::frame`.
pub(in super::super) async fn messages(
    state: &ServerState,
    relay: &Relay,
    run: i64,
    channel: u64,
    thread: Option<u64>,
    high: u64,
    rows: &[ImportMessage],
) -> Result<AccountReply> {
    if !relay.run_takes_messages(run).await? {
        return Ok(no_frame(NOT_ACKNOWLEDGED));
    }
    if !frame_ok(channel, thread, high, rows) {
        return Ok(no_frame(NOT_RIGHT));
    }
    if let Err(reason) = may_file(state, relay, channel as i64).await? {
        return Ok(AccountReply::Admin(AdminReply::ImportRefused {
            reason: reason.into(),
            channel: Some(channel),
        }));
    }
    let uid = thread.unwrap_or(channel) as i64;
    let thread = thread.map_or(0, |t| t as i64);
    let (stored, skipped) =
        archive_put(relay, run, channel as i64, thread, rows, (uid, high as i64)).await?;
    Ok(AccountReply::Admin(AdminReply::ImportAcked {
        stored,
        skipped,
    }))
}
