//! The run: what the wizard chose, read from Discord and sent to the relay. The page has
//! begun it (`ImportBegin`, with its code and the relay's copy); this does the rest, in the
//! order the relay needs: roles, categories, channels, members, bans, emotes, threads,
//! messages, the end.
//!
//! One frame is in flight at a time and the control stream is reliable, so there are no
//! sequence numbers and nothing is sent twice. A frame answered is stored; one that was not
//! is read again by the next run, which starts from the relay's cursors. So everything that
//! stops a run, a cut or the Stop button included, loses nothing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, sleep_until, timeout, Duration, Instant};
use voipc_protocol::discord;
use voipc_protocol::messages::{AdminOp, AdminReply};
use voipc_protocol::types::{
    ImportFacts, ImportMember, ImportOptions, ImportThread, MoveAccount, MoveFilter,
    THREAD_TAKEN_BACK,
};

use crate::api::{Api, Fail, Transport};
use crate::batch;
use crate::model::{Application, Ban, Member, Message, User, FORUM, MEDIA};
use crate::plan::{self, Choices, Here, Layout, PlannedEmote, Read, Report};
use crate::rewrite::{
    ban_row, blank_page_proves_it, member_row, page_is_blank, role_row, row_of, Names,
};
use crate::Note;

/// Channels or threads walked at once, over the one writer.
const WALKERS: usize = 4;
/// Frames waiting for the writer. With a page being split per walker, this is all a run
/// holds of anyone's messages, and in RAM.
const FRAMES_WAITING: usize = 8;
/// One frame every so long: 8 a second, under the relay's `account_rate` (burst 30, 10 a
/// second), so a panel click beside a run still gets through.
pub const FRAME_PACE: Duration = Duration::from_millis(125);
/// No answer in this long: the connection is gone in all but name.
const REPLY_WAIT: Duration = Duration::from_secs(120);
/// How long `Too many requests` takes to pass.
const SLOW_DOWN: Duration = Duration::from_secs(1);
/// `handle_request`'s refusal, ahead of any op: the one thing that sends a frame again.
const SLOW_DOWN_SAYS: &str = "Too many requests";
/// Rows of the member list asked for at once: Discord's most.
const MEMBERS_PAGE: usize = 1000;
/// Off by more than this against Discord's own count, in percent: worth a line.
const COUNT_OFF_PERCENT: u64 = 2;
/// How far ahead this machine's clock may be, against Discord's ids. Going back further only
/// costs a question about someone who posted just before the member list was read.
const CLOCK_SLACK_MS: i64 = 10 * 60 * 1000;

const STOPPED: &str = "Stopped. Nothing is lost: run it again to go on from here.";
const NOT_ACKNOWLEDGED: &str = "Tick what copying members' messages means first.";
const NO_REPLY: &str = "The server stopped answering. Nothing is lost: run it again to go on.";
const ODD_REPLY: &str =
    "The server answered something else. Nothing is lost: run it again to go on.";
const NO_MEMBERS: &str = "The member list would not come, and without it everyone would go in \
                          as a former member. Run it again, or turn Anonymise off.";

/// Why a channel's first page stopped the run.
fn blank(name: &str) -> String {
    format!(
        "#{name}: Discord is sending blank messages: Message Content is off. Turn it on in the \
         Developer Portal, then run this again."
    )
}

/// Why the relay did not answer a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// `AccountReply::Error`: it said no, in words.
    Said(String),
    /// The connection is gone.
    Gone(String),
}

/// The way to the relay: one frame at a time, its reply back.
pub trait RelayLink: Send {
    fn call(&mut self, op: AdminOp) -> impl Future<Output = Result<AdminReply, Stop>> + Send;
}

/// Where an emote or a sticker goes: into the relay's own store, by the way any other does.
/// `Err`: why it did not, and the run goes on without it.
pub trait EmoteSink: Send {
    /// Into the relay's store. `Ok`: the name it is listed under, `emote.name` unless an
    /// earlier run put it there under another (W2-27).
    fn add(&mut self, emote: &PlannedEmote) -> impl Future<Output = Result<String, String>> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Starting,
    Roles,
    Channels,
    Members,
    Bans,
    Emotes,
    Threads,
    Messages,
    Ending,
}

/// What the page shows of a run: counts and a channel's name, never anything anyone wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    /// 0: not known.
    pub total: u64,
    pub channel: String,
}

impl Default for Progress {
    fn default() -> Self {
        Progress {
            phase: Phase::Starting,
            done: 0,
            total: 0,
            channel: String::new(),
        }
    }
}

/// One run, as the wizard left it.
pub struct Job {
    pub run: i64,
    pub choices: Choices,
    /// `FRAME_PACE`, but for a test.
    pub pace: Duration,
    /// True: stop.
    pub stop: watch::Receiver<bool>,
    pub progress: watch::Sender<Progress>,
}

impl Job {
    fn say(&self, phase: Phase, done: u64, total: u64, channel: &str) {
        self.progress.send_replace(Progress {
            phase,
            done,
            total,
            channel: channel.to_string(),
        });
    }
}

/// How a run came out. The report is what it has so far, either way.
#[derive(Debug)]
pub struct Outcome {
    pub report: Report,
    /// None: it finished. Otherwise why not, and everything stored stays.
    pub stopped: Option<String>,
}

/// One frame in flight, paced.
struct Writer<'a, L> {
    link: &'a mut L,
    pace: Duration,
    next: Instant,
}

impl<L: RelayLink> Writer<'_, L> {
    /// The answer to a frame. `ImportRefused` with no channel is an `Err`: it stops the run.
    async fn ask(&mut self, op: AdminOp) -> Result<AdminReply, String> {
        loop {
            sleep_until(self.next).await;
            self.next = Instant::now() + self.pace;
            match timeout(REPLY_WAIT, self.link.call(op.clone())).await {
                Err(_) => return Err(NO_REPLY.into()),
                Ok(Err(Stop::Gone(words))) => return Err(words),
                Ok(Err(Stop::Said(reason))) if reason.starts_with(SLOW_DOWN_SAYS) => {
                    sleep(SLOW_DOWN).await;
                }
                Ok(Err(Stop::Said(reason))) => return Err(reason),
                Ok(Ok(AdminReply::ImportRefused {
                    reason,
                    channel: None,
                })) => return Err(reason),
                Ok(Ok(reply)) => return Ok(reply),
            }
        }
    }
}

async fn facts_of<L: RelayLink>(w: &mut Writer<'_, L>) -> Result<ImportFacts, String> {
    match w.ask(AdminOp::ImportFacts).await? {
        AdminReply::ImportFacts { facts } => Ok(facts),
        _ => Err(ODD_REPLY.into()),
    }
}

/// All pages of `ImportCursors`.
async fn cursors_of<L: RelayLink>(w: &mut Writer<'_, L>) -> Result<HashMap<u64, u64>, String> {
    let mut all = HashMap::new();
    let mut after = 0;
    loop {
        match w.ask(AdminOp::ImportCursors { after }).await? {
            AdminReply::ImportCursors { rows, more } => {
                after = rows.last().map_or(after, |(uid, _)| *uid);
                let empty = rows.is_empty();
                all.extend(rows);
                if !more || empty {
                    return Ok(all);
                }
            }
            _ => return Err(ODD_REPLY.into()),
        }
    }
}

/// When the newest run of this guild that was not undone started: a delta goes by it.
async fn last_started_ms<L: RelayLink>(
    w: &mut Writer<'_, L>,
    guild: u64,
) -> Result<Option<i64>, String> {
    match w.ask(AdminOp::MoveStatus).await? {
        AdminReply::MoveStatus { runs, .. } => {
            let guild = guild.to_string();
            Ok(runs
                .iter()
                .filter(|r| r.undone_at.is_none() && r.guild_id == guild)
                .map(|r| r.started_at.saturating_mul(1000))
                .max())
        }
        _ => Err(ODD_REPLY.into()),
    }
}

/// What the relay can say for a dry-run. `channels` and `emote_names` are what the app holds
/// already: `(name, is text)` of each channel, and each emote's name.
pub async fn here_of<L: RelayLink>(
    link: &mut L,
    guild: u64,
    channels: Vec<(String, bool)>,
    emote_names: Vec<String>,
) -> Result<Here, String> {
    let mut w = Writer {
        link,
        pace: Duration::ZERO,
        next: Instant::now(),
    };
    Ok(Here {
        facts: facts_of(&mut w).await?,
        channels,
        emote_names,
        cursors: cursors_of(&mut w).await?,
        last_started_ms: last_started_ms(&mut w, guild).await?,
    })
}

/// All pages of `MoveAccounts` for one filter.
async fn accounts_of<L: RelayLink>(
    w: &mut Writer<'_, L>,
    filter: MoveFilter,
) -> Result<Vec<MoveAccount>, String> {
    let mut all = Vec::new();
    loop {
        let reply = w
            .ask(AdminOp::MoveAccounts {
                search: String::new(),
                offset: all.len() as u32,
                filter,
            })
            .await?;
        let AdminReply::MoveAccounts { rows, total, .. } = reply else {
            return Err(ODD_REPLY.into());
        };
        let empty = rows.is_empty();
        all.extend(rows);
        if empty || all.len() >= total as usize {
            return Ok(all);
        }
    }
}

/// Who no import takes, as the relay has it now.
async fn excluded<L: RelayLink>(w: &mut Writer<'_, L>, names: &mut Names) -> Result<(), String> {
    let mut after = String::new();
    loop {
        match w
            .ask(AdminOp::MoveExcluded {
                after: after.clone(),
            })
            .await?
        {
            AdminReply::MoveExcluded { ids, more } => {
                for (id, own, erase, _) in &ids {
                    names.add_excluded(id, *own, *erase);
                }
                match ids.last() {
                    Some((last, ..)) if more => after.clone_from(last),
                    _ => return Ok(()),
                }
            }
            _ => return Err(ODD_REPLY.into()),
        }
    }
}

/// All that people said of their rows: in RAM, for what cannot carry an id. Without anonymise
/// every row has one, and the relay goes by these itself.
async fn wishes<L: RelayLink>(w: &mut Writer<'_, L>, names: &mut Names) -> Result<(), String> {
    let mut after = None;
    loop {
        let reply = w
            .ask(AdminOp::ArchiveWishes {
                after: after.clone(),
            })
            .await?;
        let AdminReply::ArchiveWishes { rows, more } = reply else {
            return Err(ODD_REPLY.into());
        };
        after = rows.last().cloned();
        for wish in rows {
            names.wishes.entry(wish.author).or_default().push(wish);
        }
        if !more || after.is_none() {
            return Ok(());
        }
    }
}

fn add(report: &mut Report, count: &str, n: u64) {
    if n > 0 {
        *report.counts.entry(count.to_string()).or_default() += n;
    }
}

/// Top roles first: what one group list cannot hold is the bottom of Discord's list.
async fn send_roles<L: RelayLink>(
    w: &mut Writer<'_, L>,
    read: &Read,
    run: i64,
    report: &mut Report,
) -> Result<(), String> {
    let mut rows: Vec<_> = read
        .roles
        .iter()
        .filter_map(|r| role_row(r, read.guild.id))
        .collect();
    rows.sort_by_key(|r| (std::cmp::Reverse(r.position), r.dc_id));
    for op in batch::roles(run, rows) {
        let AdminReply::ImportRolesDone {
            made,
            updated,
            skipped,
            power_changed,
        } = w.ask(op).await?
        else {
            return Err(ODD_REPLY.into());
        };
        add(report, "groups_made", u64::from(made));
        add(report, "groups_updated", u64::from(updated));
        for role in skipped {
            report.notes.push(Note::screen(
                "role_no_room",
                None,
                format!("@{role}: it did not come. Either one group list cannot hold it, or someone deleted its group here. A gate naming it stays closed."),
            ));
        }
        for role in power_changed {
            report.notes.push(Note::kept(
                "power_changed",
                None,
                format!(
                    "@{role}: what it can do on Discord changed. Here that stays yours to change."
                ),
            ));
        }
    }
    Ok(())
}

/// Categories and channels. What the relay would not make or no longer has is not walked.
async fn send_channels<L: RelayLink>(
    w: &mut Writer<'_, L>,
    layout: &Layout,
    run: i64,
    report: &mut Report,
) -> Result<HashSet<u64>, String> {
    let category: HashMap<u64, &str> = layout
        .categories
        .iter()
        .map(|c| (c.dc_id, c.name.as_str()))
        .collect();
    for op in batch::categories(run, layout.categories.clone()) {
        let AdminReply::ImportChannelsDone { refused } = w.ask(op).await? else {
            return Err(ODD_REPLY.into());
        };
        for (id, why) in refused {
            let name = category.get(&id).copied().unwrap_or("a category");
            report.notes.push(Note::screen(
                "category_refused",
                None,
                format!("{name}: {why} Its channels sit outside any category."),
            ));
        }
    }
    let name: HashMap<u64, &str> = layout
        .channels
        .iter()
        .map(|c| (c.row.dc_id, c.row.name.as_str()))
        .collect();
    let rows = layout.channels.iter().map(|c| c.row.clone()).collect();
    let mut gone = HashSet::new();
    for op in batch::channels(run, rows) {
        let AdminReply::ImportChannelsDone { refused } = w.ask(op).await? else {
            return Err(ODD_REPLY.into());
        };
        for (id, why) in refused {
            let name = name.get(&id).copied().unwrap_or("a channel");
            report.notes.push(Note::screen(
                "channel_refused",
                Some(id),
                format!("#{name}: {why}"),
            ));
            report.left_out.insert(id);
            gone.insert(id);
        }
    }
    let new = layout
        .channels
        .iter()
        .filter(|c| !c.in_ledger && !gone.contains(&c.row.dc_id))
        .count();
    add(report, "channels", new as u64);
    Ok(gone)
}

/// All of `/members`, whatever comes of it: telling a member from an ex-member takes it, and
/// so does saying who a mention was. Nobody left out, no bot and nobody in screening is sent.
/// True: that was the whole list, beyond doubt, so whoever is not in `names.members` is not
/// on that server. Discord can fail with 200 and nothing, so an empty page ends the list only
/// after one that was not full, and each row has to say who it is.
async fn members<T: Transport, L: RelayLink>(
    api: &Api<T>,
    w: &mut Writer<'_, L>,
    guild: u64,
    layout: &Layout,
    run: i64,
    names: &mut Names,
    report: &mut Report,
) -> Result<bool, String> {
    let (send, anonymise) = (layout.options.members, layout.options.anonymise);
    if !send && !anonymise {
        return Ok(false);
    }
    let mut after = 0;
    let (mut all_named, mut last_was_full) = (true, true);
    loop {
        let path = format!("/guilds/{guild}/members?limit={MEMBERS_PAGE}&after={after}");
        let page: Vec<Member> = match api.get(&path).await {
            Ok(page) => page,
            Err(Fail::Stop(words)) => return Err(words),
            Err(Fail::Skip { .. }) if anonymise => return Err(NO_MEMBERS.into()),
            Err(Fail::Skip { note, .. }) => {
                report.notes.push(Note::screen(
                    "members_not_read",
                    None,
                    format!("Some of the member list did not come. {note}"),
                ));
                return Ok(false);
            }
        };
        let high = page
            .iter()
            .filter_map(|m| m.user.as_ref().map(|u| u.id))
            .max();
        let Some(high) = high.filter(|h| *h > after) else {
            // The bot is a member itself, so nobody at all is not the list
            if after == 0 && anonymise {
                return Err(NO_MEMBERS.into());
            }
            return Ok(page.is_empty() && all_named && !last_was_full);
        };
        for member in &page {
            names.add_member(member);
        }
        all_named &= page
            .iter()
            .all(|m| m.user.as_ref().is_some_and(|u| u.id != 0));
        last_was_full = page.len() >= MEMBERS_PAGE;
        if send {
            let rows = page.iter().filter_map(|m| member_row(m, names)).collect();
            for op in batch::members(run, rows) {
                let AdminReply::ImportMembersDone {
                    made,
                    updated,
                    left_out,
                    nicknames_dropped,
                    unlinked,
                    kept_power,
                    failed,
                } = w.ask(op).await?
                else {
                    return Err(ODD_REPLY.into());
                };
                add(report, "accounts_made", u64::from(made));
                add(report, "accounts_updated", u64::from(updated));
                add(report, "accounts_left_out", u64::from(left_out));
                add(report, "nicknames_dropped", u64::from(nicknames_dropped));
                add(report, "accounts_unlinked", u64::from(unlinked));
                add(report, "accounts_kept_power", u64::from(kept_power));
                for who in failed {
                    report.notes.push(Note::screen(
                        "account_failed",
                        None,
                        format!("{who}: could not be made here."),
                    ));
                }
            }
        }
        after = high;
    }
}

/// Who an earlier run brought and who is not on the member list any more: they left, or were
/// kicked, and what their roles opened here has to close. One still to be opened goes in again
/// without roles, and the relay takes the groups. One opened since is a person here, who may
/// have moved over for good: those are counted, for the owner to judge.
///
/// Only after the whole list (`members`): on part of one, everybody missing would lose theirs.
async fn left_since<L: RelayLink>(
    w: &mut Writer<'_, L>,
    run: i64,
    whole: bool,
    names: &Names,
    report: &mut Report,
) -> Result<(), String> {
    if !whole {
        report.notes.push(Note::screen(
            "members_not_read",
            None,
            "The member list may not be complete, so nobody lost a group for having left \
             Discord. The next run looks again."
                .to_string(),
        ));
        return Ok(());
    }
    // An id that does not read as one is nobody's, and no reason to take anything
    let gone = |row: &MoveAccount| {
        let id: u64 = row.dc_id.parse().ok()?;
        (!names.members.contains_key(&id) && !names.excluded(id)).then_some(id)
    };
    let rows: Vec<ImportMember> = accounts_of(w, MoveFilter::Waiting)
        .await?
        .into_iter()
        .filter_map(|row| {
            Some(ImportMember {
                dc_id: gone(&row)?,
                username: row.user.name,
                shown_as: String::new(),
                joined_at: 0,
                roles: Vec::new(),
            })
        })
        .collect();
    let waiting = rows.len();
    for op in batch::members(run, rows) {
        let AdminReply::ImportMembersDone { .. } = w.ask(op).await? else {
            return Err(ODD_REPLY.into());
        };
    }
    if waiting > 0 {
        report.notes.push(Note::kept(
            "left_waiting",
            None,
            format!(
                "Still to sign in here, and not on this Discord server: {waiting}. Their \
                 accounts stay, without the groups they had from it."
            ),
        ));
    }
    let opened = accounts_of(w, MoveFilter::Claimed).await?;
    let opened = opened.iter().filter_map(gone).count();
    if opened > 0 {
        report.notes.push(Note::kept(
            "left_opened",
            None,
            format!(
                "Signed in here, and not on this Discord server: {opened}. They keep their \
                 accounts and groups. If someone should not, take the groups away under Users."
            ),
        ));
    }
    Ok(())
}

/// Bans, as an id each. Names and reasons stay on this screen. Someone no longer banned on
/// Discord is only said: lifting one is the owner's to do.
async fn bans<T: Transport, L: RelayLink>(
    api: &Api<T>,
    w: &mut Writer<'_, L>,
    guild: u64,
    run: i64,
    names: &Names,
    report: &mut Report,
) -> Result<(), String> {
    let list: Vec<Ban> = match plan::all_bans(api, guild).await {
        Ok(list) => list,
        Err(Fail::Stop(words)) => return Err(words),
        Err(Fail::Skip { note, .. }) => {
            // Not an empty list: nobody here may read as no longer banned there
            report.notes.push(Note::screen(
                "bans_not_read",
                None,
                format!("The ban list did not come, so no ban did. {note}"),
            ));
            return Ok(());
        }
    };
    let rows = list.iter().filter_map(|b| ban_row(b, names)).collect();
    for op in batch::bans(run, rows) {
        let AdminReply::ImportBansDone {
            made,
            converted,
            claimed,
            names_kept,
        } = w.ask(op).await?
        else {
            return Err(ODD_REPLY.into());
        };
        add(report, "bans_made", u64::from(made));
        add(report, "bans_converted", u64::from(converted));
        for who in claimed {
            report.notes.push(Note::screen(
                "ban_of_a_claimed_account",
                None,
                format!("{who} is banned on Discord and has opened their account here. It is left alone: yours to judge."),
            ));
        }
        for who in names_kept {
            report.notes.push(Note::screen(
                "ban_kept_a_name",
                None,
                format!("{who} is banned on Discord and keeps that name here: every other was taken. Anyone who can read the Users tab sees it."),
            ));
        }
    }
    let banned: HashSet<String> = list.iter().map(|b| b.user.id.to_string()).collect();
    for row in accounts_of(w, MoveFilter::Banned).await? {
        if !banned.contains(&row.dc_id) {
            report.notes.push(Note::screen(
                "no_longer_banned",
                None,
                format!(
                    "{}: no longer banned on Discord, still banned here. Lifting it is yours to do.",
                    row.user.name
                ),
            ));
        }
    }
    Ok(())
}

/// Each into the relay's store, and only then in the ledger: one that did not come is tried
/// again next time. `adding` holds off Stop: an emote the relay has listed and its ledger frame
/// go together, or no undo would ever remove it. Stop is taken here, between two.
async fn emotes<L: RelayLink, E: EmoteSink>(
    w: &mut Writer<'_, L>,
    sink: &mut E,
    job: &Job,
    layout: &Layout,
    names: &mut Names,
    adding: &watch::Sender<bool>,
    report: &mut Report,
) -> Result<(), String> {
    let total = layout.emotes.len() as u64;
    for (done, emote) in layout.emotes.iter().enumerate() {
        if *job.stop.borrow() {
            return Err(STOPPED.into());
        }
        job.say(Phase::Emotes, done as u64, total, "");
        adding.send_replace(true);
        let listed = match sink.add(emote).await {
            Ok(listed) => listed,
            Err(why) => {
                adding.send_replace(false);
                report.notes.push(Note::screen(
                    "emote_failed",
                    None,
                    format!(":{}: did not come. {why}", emote.raw),
                ));
                continue;
            }
        };
        // A run cut before its ledger frame left it listed under the name an earlier read
        // gave it, and a new read named it anew: the ledger and the posts go by the first
        if listed != emote.name {
            names.emotes.insert(emote.id, listed.clone());
        }
        let op = AdminOp::ImportEmote {
            run: job.run,
            dc_id: emote.id,
            name: listed,
        };
        let reply = w.ask(op).await;
        adding.send_replace(false);
        let AdminReply::ImportAcked { stored, .. } = reply? else {
            return Err(ODD_REPLY.into());
        };
        add(report, "emotes", u64::from(stored));
    }
    Ok(())
}

/// One channel's own messages, or one thread's.
struct Walk {
    channel: u64,
    thread: Option<u64>,
    name: Arc<str>,
    last: Option<u64>,
    after: u64,
    /// What Discord says it holds, for one read from the start.
    counted: Option<u64>,
}

/// What the walkers tell the writer.
enum Walked {
    Frame {
        op: AdminOp,
        name: Arc<str>,
    },
    /// Threads whose first message does not come. Counted when the threads went.
    TakenBack(AdminOp),
    Note(Note),
    /// A channel's own messages were read from the start to the end, this many.
    Read {
        walk: Walk,
        read: u64,
    },
    Stop(String),
}

struct Walkers<T> {
    api: Arc<Api<T>>,
    names: Arc<Names>,
    options: ImportOptions,
    run: i64,
    guild: u64,
    queue: Arc<Mutex<VecDeque<Walk>>>,
    /// The threads the relay was told of, and how many replies each holds.
    threads: Arc<HashMap<u64, u32>>,
    /// Channels the relay refused: nothing more of them.
    skip: Arc<Mutex<HashSet<u64>>>,
    /// Who has been asked after. Held across the question: nobody is asked twice, and a walker
    /// with a row of theirs waits for the answer.
    asked: Arc<tokio::sync::Mutex<HashSet<u64>>>,
    tx: mpsc::Sender<Walked>,
}

fn locked<V>(mutex: &Mutex<V>) -> MutexGuard<'_, V> {
    // Held across no await, and nothing under it panics
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T: Transport + 'static> Walkers<T> {
    fn clone_of(&self) -> Self {
        Walkers {
            api: self.api.clone(),
            names: self.names.clone(),
            options: self.options.clone(),
            run: self.run,
            guild: self.guild,
            queue: self.queue.clone(),
            threads: self.threads.clone(),
            skip: self.skip.clone(),
            asked: self.asked.clone(),
            tx: self.tx.clone(),
        }
    }

    /// Until the queue is empty, or the writer is gone, which only happens when it stopped.
    async fn work(self) {
        loop {
            let next = locked(&self.queue).pop_front();
            let Some(walk) = next else { return };
            if locked(&self.skip).contains(&walk.channel) {
                continue;
            }
            if self.walk(walk).await.is_none() {
                return;
            }
        }
    }

    /// `high` 1 says it was walked and found empty: 0 would read as messages off, next time.
    async fn found_empty(&self, walk: &Walk) -> Option<()> {
        if walk.thread.is_some() || walk.after != 0 {
            return Some(());
        }
        let op = batch::walked_empty(self.run, walk.channel, None);
        self.send(Walked::Frame {
            op,
            name: walk.name.clone(),
        })
        .await
    }

    async fn send(&self, walked: Walked) -> Option<()> {
        self.tx.send(walked).await.ok()
    }

    /// Why a first page stops the run, if it does. Few rows prove nothing, as a quiet channel's
    /// only post may be empty for reasons of its own, so then Discord says. Stopping loses
    /// nothing and a blank is stored for good, so one that will not say stops it too.
    async fn blank_page_stops(&self, page: &[Message], name: &str) -> Option<String> {
        if !page_is_blank(page) {
            return None;
        }
        if blank_page_proves_it(page) {
            return Some(blank(name));
        }
        match self.api.get::<Application>("/applications/@me").await {
            Ok(app) if app.content_intent() => None,
            Err(Fail::Stop(words)) => Some(words),
            _ => Some(blank(name)),
        }
    }

    /// Whoever wrote this page since the member list was read, or was mentioned in it, and is
    /// not on the list, may have joined since. Only a 404 says they have left. None: the run is
    /// over, or stopping.
    async fn ask_who_joined(&self, page: &[Message], walk: &Walk) -> Option<()> {
        let people: Vec<&User> = page
            .iter()
            .flat_map(|m| {
                let wrote = self.names.may_have_joined_since(m).then_some(&m.author);
                wrote.into_iter().chain(self.names.mentioned_since(m))
            })
            .collect();
        for who in people {
            let mut asked = self.asked.lock().await;
            if !asked.insert(who.id) {
                continue;
            }
            let path = format!("/guilds/{}/members/{}", self.guild, who.id);
            match self.api.get::<Member>(&path).await {
                Ok(member) => self.names.add_late(&member, who),
                Err(Fail::Stop(words)) => {
                    let _ = self.send(Walked::Stop(words)).await;
                    return None;
                }
                Err(Fail::Skip {
                    status: Some(404), ..
                }) => {}
                Err(Fail::Skip { note, .. }) => {
                    let text = format!(
                        "#{}: Discord would not say whether someone who wrote or was mentioned \
                         during the run is a member, so they went in as a former member. {note}",
                        walk.name
                    );
                    let note = Note::screen("member_not_asked", Some(walk.channel), text);
                    self.send(Walked::Note(note)).await?;
                }
            }
        }
        Some(())
    }

    /// A thread's first message that does not come leaves the thread's name to be taken back
    /// here, as `archive_put` does for a row it drops. Ahead of the page's frames: its cursor
    /// goes past this message, and no later run reads it again.
    async fn take_back_threads(&self, page: &[Message], walk: &Walk) -> Option<()> {
        let rows = page
            .iter()
            .filter(|m| self.names.taken_back(m, walk.channel))
            .filter_map(|m| {
                Some(ImportThread {
                    id: m.id,
                    parent: walk.channel,
                    owner: None,
                    name: THREAD_TAKEN_BACK.to_string(),
                    replies: *self.threads.get(&m.id)?,
                })
            })
            .collect();
        for op in batch::threads(self.run, rows) {
            self.send(Walked::TakenBack(op)).await?;
        }
        Some(())
    }

    /// None: the run is over, or stopping.
    async fn walk(&self, walk: Walk) -> Option<()> {
        let uid = walk.thread.unwrap_or(walk.channel);
        // It may point at nothing, the docs say: so it may skip a walk and never ends one
        if walk.last.is_none_or(|last| last <= walk.after) {
            return self.found_empty(&walk).await;
        }
        let mut after = walk.after;
        let mut read = 0;
        loop {
            if locked(&self.skip).contains(&walk.channel) {
                return Some(());
            }
            let path = format!("/channels/{uid}/messages?limit=100&after={after}");
            let page: Vec<Message> = match self.api.get(&path).await {
                Ok(page) => page,
                Err(Fail::Stop(words)) => {
                    let _ = self.send(Walked::Stop(words)).await;
                    return None;
                }
                Err(Fail::Skip { note, .. }) => {
                    let text = format!("#{}: {note}", walk.name);
                    let note = Note::kept("walk_skipped", Some(walk.channel), text);
                    self.send(Walked::Note(note)).await?;
                    // Its cursor stays. But 0 would read as messages off, and the next run is
                    // what is to take this: 1 reads all of it, as 0 does
                    return if read == 0 {
                        self.found_empty(&walk).await
                    } else {
                        Some(())
                    };
                }
            };
            if read == 0 {
                if let Some(words) = self.blank_page_stops(&page, &walk.name).await {
                    let _ = self.send(Walked::Stop(words)).await;
                    return None;
                }
            }
            // Past the cursor, or it would ask the same thing for ever
            let Some(high) = page.iter().map(|m| m.id).max().filter(|h| *h > after) else {
                break;
            };
            read += page.len() as u64;
            self.ask_who_joined(&page, &walk).await?;
            self.take_back_threads(&page, &walk).await?;
            let rows = page
                .iter()
                .filter(|m| !self.names.wished_away(m, walk.channel))
                .filter_map(|m| row_of(m, &self.names, &self.options))
                .collect();
            drop(page);
            let frames = batch::messages(self.run, walk.channel, walk.thread, rows, high);
            for op in frames {
                self.send(Walked::Frame {
                    op,
                    name: walk.name.clone(),
                })
                .await?;
            }
            after = high;
        }
        if read == 0 {
            self.found_empty(&walk).await?;
        }
        if walk.counted.is_some() {
            self.send(Walked::Read { walk, read }).await?;
        }
        Some(())
    }
}

fn is_forum(kind: u8) -> bool {
    matches!(kind, FORUM | MEDIA)
}

/// What comes of the channels that are walked: their threads, the walks, and the forums to
/// close when those are done. A forum has no messages of its own, and it must still say it
/// was walked, or the next delta reads it as messages off and its threads stop coming.
fn walks_of(
    read: &Read,
    here: &Here,
    layout: &Layout,
    names: &Names,
    gone: &HashSet<u64>,
) -> (Vec<ImportThread>, Vec<Walk>, Vec<u64>) {
    let after = |uid: u64| here.cursors.get(&uid).copied().unwrap_or(0);
    let threads: Vec<ImportThread> = layout
        .threads_of(read, names)
        .into_iter()
        .filter(|t| !gone.contains(&t.parent))
        .collect();
    let mut name_of: HashMap<u64, Arc<str>> = HashMap::new();
    let mut walks = Vec::new();
    let mut forums = Vec::new();
    for planned in layout.channels.iter().filter(|c| c.walk) {
        let id = planned.row.dc_id;
        if gone.contains(&id) {
            continue;
        }
        let name: Arc<str> = planned.row.name.as_str().into();
        name_of.insert(id, name.clone());
        if is_forum(planned.kind) {
            if after(id) == 0 {
                forums.push(id);
            }
            continue;
        }
        walks.push(Walk {
            channel: id,
            thread: None,
            name,
            last: planned.last_message_id,
            after: after(id),
            counted: if after(id) == 0 {
                read.counts.get(&id).copied()
            } else {
                None
            },
        });
    }
    let last_of: HashMap<u64, Option<u64>> = read
        .threads
        .iter()
        .map(|t| (t.id, t.last_message_id))
        .collect();
    for thread in &threads {
        let Some(name) = name_of.get(&thread.parent) else {
            continue;
        };
        walks.push(Walk {
            channel: thread.parent,
            thread: Some(thread.id),
            name: name.clone(),
            last: last_of.get(&thread.id).copied().flatten(),
            after: after(thread.id),
            counted: None,
        });
    }
    (threads, walks, forums)
}

/// About as many as will come: only what a walk reads from the start is known.
fn total_of(read: &Read, walks: &[Walk]) -> u64 {
    let replies: HashMap<u64, u64> = read
        .threads
        .iter()
        .map(|t| (t.id, u64::from(t.message_count)))
        .collect();
    walks
        .iter()
        .filter(|w| w.after == 0)
        .map(|w| match w.thread {
            Some(thread) => replies.get(&thread).copied().unwrap_or(0),
            None => w.counted.unwrap_or(0),
        })
        .sum()
}

/// The walkers read and split; this alone talks to the relay, one frame at a time.
#[allow(clippy::too_many_arguments)]
async fn messages<T: Transport + 'static, L: RelayLink>(
    api: &Arc<Api<T>>,
    w: &mut Writer<'_, L>,
    job: &Job,
    layout: &Layout,
    names: Names,
    guild: u64,
    walks: Vec<Walk>,
    threads: HashMap<u64, u32>,
    total: u64,
    report: &mut Report,
) -> Result<HashSet<u64>, String> {
    let (tx, mut rx) = mpsc::channel(FRAMES_WAITING);
    let skip = Arc::new(Mutex::new(HashSet::new()));
    let walkers = Walkers {
        api: api.clone(),
        names: Arc::new(names),
        options: layout.options.clone(),
        run: job.run,
        guild,
        queue: Arc::new(Mutex::new(walks.into())),
        threads: Arc::new(threads),
        skip: skip.clone(),
        asked: Arc::default(),
        tx,
    };
    let mut pool = JoinSet::new();
    for _ in 1..WALKERS {
        pool.spawn(walkers.clone_of().work());
    }
    pool.spawn(walkers.work());
    let mut done = 0u64;
    while let Some(walked) = rx.recv().await {
        match walked {
            Walked::Stop(words) => return Err(words),
            Walked::Note(note) => report.notes.push(note),
            Walked::TakenBack(op) => {
                let AdminReply::ImportAcked { .. } = w.ask(op).await? else {
                    return Err(ODD_REPLY.into());
                };
            }
            Walked::Read { walk, read } => {
                let counted = walk.counted.unwrap_or(read);
                let off = counted.abs_diff(read);
                if off * 100 > counted.max(1) * COUNT_OFF_PERCENT {
                    report.notes.push(Note::kept(
                        "count_differs",
                        Some(walk.channel),
                        format!(
                            "#{}: read {read} messages, and Discord counted {counted}.",
                            walk.name
                        ),
                    ));
                }
            }
            Walked::Frame { op, name } => {
                let channel = match &op {
                    AdminOp::ImportMessages { channel, .. } => *channel,
                    _ => 0,
                };
                // Split before the refusal, and still in the queue: it goes no further
                if locked(&skip).contains(&channel) {
                    continue;
                }
                match w.ask(op).await? {
                    AdminReply::ImportAcked { stored, skipped } => {
                        add(report, "messages", u64::from(stored));
                        add(report, "messages_skipped", u64::from(skipped));
                        done += u64::from(stored) + u64::from(skipped);
                        job.say(Phase::Messages, done, total, &name);
                    }
                    AdminReply::ImportRefused {
                        reason,
                        channel: Some(refused),
                    } => {
                        locked(&skip).insert(refused);
                        report.left_out.insert(refused);
                        report.notes.push(Note::screen(
                            "channel_refused",
                            Some(refused),
                            format!("#{name}: {reason}"),
                        ));
                    }
                    _ => return Err(ODD_REPLY.into()),
                }
            }
        }
    }
    // The queue ran out, unless a walker died, and then it did not
    while let Some(walker) = pool.join_next().await {
        walker.map_err(|_| ODD_REPLY.to_string())?;
    }
    let skipped = locked(&skip).clone();
    Ok(skipped)
}

/// Where someone off the member list starts to be worth asking about: from before it began to
/// be read, or someone who joined once it was past their place would read as gone.
fn list_read_from_now() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    discord::snowflake_floor(now - CLOCK_SLACK_MS) as u64
}

#[allow(clippy::too_many_arguments)]
async fn drive<T: Transport + 'static, L: RelayLink, E: EmoteSink>(
    api: &Arc<Api<T>>,
    w: &mut Writer<'_, L>,
    sink: &mut E,
    dry_run: &Read,
    mut here: Here,
    job: &Job,
    adding: &watch::Sender<bool>,
    report: &mut Report,
) -> Result<(), String> {
    let run = job.run;
    let guild = dry_run.guild.id;
    job.say(Phase::Starting, 0, 0, "");
    // What the relay says now, not when the dry-run asked: a resume starts from these
    here.facts = facts_of(w).await?;
    here.cursors = cursors_of(w).await?;
    let delta = !here.cursors.is_empty();
    // And what Discord says now: a dry-run kept for an hour, or through a cut, says what was
    let read = &plan::as_it_is_now(api, dry_run).await?;
    let (choices, closed_since) = plan::without_closed_since(dry_run, read, &job.choices);
    let layout = plan::layout(read, &here, &choices);
    *report = layout.report();
    report.notes.extend(closed_since);
    if delta {
        report.notes.push(Note::kept(
            "delta",
            None,
            "New messages only: edits, deletions, reactions and pins on older ones stay as \
             first read."
                .to_string(),
        ));
    }
    let mut names = layout.names(read, &here);
    excluded(w, &mut names).await?;
    if names.anonymise {
        wishes(w, &mut names).await?;
    }
    if layout.options.roles {
        job.say(Phase::Roles, 0, 0, "");
        send_roles(w, read, run, report).await?;
    }
    job.say(Phase::Channels, 0, 0, "");
    let gone = send_channels(w, &layout, run, report).await?;
    job.say(Phase::Members, 0, 0, "");
    names.list_read = list_read_from_now();
    let whole = members(api, w, guild, &layout, run, &mut names, report).await?;
    // Before this server's first run nobody here has a group of its, and a row would only cost
    // someone from another Discord server their nickname
    if layout.options.members && here.last_started_ms.is_some() {
        left_since(w, run, whole, &names, report).await?;
    }
    if layout.options.bans {
        job.say(Phase::Bans, 0, 0, "");
        bans(api, w, guild, run, &names, report).await?;
    }
    if layout.options.emotes {
        emotes(w, sink, job, &layout, &mut names, adding, report).await?;
    }
    if layout.options.messages {
        let (threads, walks, forums) = walks_of(read, &here, &layout, &names, &gone);
        let replies = threads.iter().map(|t| (t.id, t.replies)).collect();
        job.say(Phase::Threads, 0, 0, "");
        for op in batch::threads(run, threads) {
            // A thread its parent may not take is `skipped` here, and the reason comes with
            // that channel's messages: one reply could name only one of a frame's channels
            let AdminReply::ImportAcked { stored, .. } = w.ask(op).await? else {
                return Err(ODD_REPLY.into());
            };
            add(report, "threads", u64::from(stored));
        }
        let total = total_of(read, &walks);
        job.say(Phase::Messages, 0, total, "");
        let refused = messages(
            api, w, job, &layout, names, guild, walks, replies, total, report,
        )
        .await?;
        for forum in forums {
            if refused.contains(&forum) {
                continue;
            }
            match w.ask(batch::walked_empty(run, forum, None)).await? {
                AdminReply::ImportAcked { .. } => {}
                AdminReply::ImportRefused { reason, .. } => {
                    report.left_out.insert(forum);
                    report.notes.push(Note::screen(
                        "channel_refused",
                        Some(forum),
                        format!("A forum: {reason}"),
                    ));
                }
                _ => return Err(ODD_REPLY.into()),
            }
        }
    }
    job.say(Phase::Ending, 0, 0, "");
    let end = AdminOp::ImportEnd {
        run,
        report: report.kept(),
    };
    match w.ask(end).await? {
        AdminReply::ImportEnded { .. } => Ok(()),
        _ => Err(ODD_REPLY.into()),
    }
}

async fn pressed(stop: &mut watch::Receiver<bool>, adding: &mut watch::Receiver<bool>) {
    // With nobody left to press it, it stays unpressed
    if stop.wait_for(|on| *on).await.is_err() {
        std::future::pending::<()>().await;
    }
    let _ = adding.wait_for(|busy| !*busy).await;
}

/// A run, from the frame after `ImportBegin` to `ImportEnd`, or to whatever stops it first.
/// `read` is the dry-run's; everything the relay knows is asked again here, because this may
/// be a resume, and so is who Discord lets into each channel. A channel closed once this has
/// asked is not noticed. The rows stay in RAM, and nothing goes to a file or a log.
pub async fn run<T: Transport + 'static, L: RelayLink, E: EmoteSink>(
    api: Arc<Api<T>>,
    link: &mut L,
    sink: &mut E,
    read: &Read,
    here: Here,
    job: Job,
) -> Outcome {
    let options = plan::effective(&job.choices.options);
    let mut report = Report::default();
    if options.messages && !options.acknowledged {
        return Outcome {
            report,
            stopped: Some(NOT_ACKNOWLEDGED.into()),
        };
    }
    let mut stop = job.stop.clone();
    let (adding, mut adding_seen) = watch::channel(false);
    let mut w = Writer {
        link,
        pace: job.pace,
        next: Instant::now(),
    };
    let stopped = tokio::select! {
        biased;
        () = pressed(&mut stop, &mut adding_seen) => Some(STOPPED.to_string()),
        out = drive(&api, &mut w, sink, read, here, &job, &adding, &mut report) => out.err(),
    };
    Outcome { report, stopped }
}

#[cfg(test)]
mod tests;
