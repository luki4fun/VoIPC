//! The dry-run: what a Discord server would come to here, with nothing written anywhere.
//! `read` asks Discord, `layout` works out what a set of choices makes of it, and `build`
//! gives the page its `Plan`, in RAM only and with every id a string: a JS number cannot
//! hold one. A warning stops nothing; nothing here is a limit on members.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};
use voipc_protocol::discord;
use voipc_protocol::types::{
    ImportCategory, ImportChannel, ImportFacts, ImportGate, ImportOptions, ImportThread,
    Registration, MAX_EMOTES,
};

use crate::api::{Api, Fail, Transport};
use crate::fit::{self, FitRow, TOPIC_BYTES};
use crate::gates::{self, ChannelGates, HistoryOff, Server};
use crate::model::{
    self, Application, Ban, Channel, Emoji, Guild, GuildBrief, Member, Message, Overwrite, Role,
    Search, Sticker, ThreadList, User, ANNOUNCEMENT, ANNOUNCEMENT_THREAD, CATEGORY, PRIVATE_THREAD,
    PUBLIC_THREAD, STAGE,
};
use crate::names::{self, clip_bytes, clip_chars, Taken};
use crate::rewrite::Names;
use crate::Note;

/// What `/messages/search` may take, one channel after another. Past it, a count shows as
/// unknown: the estimate is not worth more of the operator's time.
const SEARCH_BUDGET: Duration = Duration::from_secs(120);
/// With the docs' 2^53: the largest number the page can hold exactly.
const SAFE_NUMBER: u64 = (1 << 53) - 1;
/// A thread's name (`voipc_archive.thread_name`).
const THREAD_NAME_CHARS: usize = 100;
/// `format_type` of a Lottie sticker, which nothing here can draw.
const LOTTIE: u8 = 3;
/// `encode(AdminReply::Groups)` of what a role makes: a group, and a twin if it has power.
const GROUP_BYTES: u64 = 70;
const TWIN_BYTES: u64 = 290;
const GROUPS_LIMIT: u64 = 60 * 1024;
/// What a row costs beyond its text, measured on each database (3-archive's table).
const ROW_SQLITE: u64 = 108;
const ROW_POSTGRES: u64 = 189;
/// When Discord has not shown one to go by.
const MEAN_BODY: u64 = 80;
/// The stored report's limits.
pub const REPORT_BYTES: usize = 40 * 1024;
const REPORT_NOTES: usize = 200;
const NOTE_CHARS: usize = 500;

fn safe(n: u64) -> u64 {
    n.min(SAFE_NUMBER)
}

fn id(n: u64) -> String {
    n.to_string()
}

/// `import_open`: what a token can reach.
#[derive(Debug, Clone, Serialize)]
pub struct Opening {
    pub bot_name: String,
    pub app_id: String,
    pub member_intent: bool,
    pub content_intent: bool,
    pub guilds: Vec<OpenGuild>,
    pub invite: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenGuild {
    pub id: String,
    pub name: String,
    pub admin: bool,
}

/// A Discord name drawn among the wizard's and the end screen's own words: nothing in it may
/// turn those around or hide (W1-38), as every name that comes over is cleaned.
fn drawn_name(raw: &str) -> String {
    let name = names::clean_chars(raw, 100);
    if name.is_empty() {
        "(no name)".to_string()
    } else {
        name
    }
}

pub async fn open<T: Transport>(api: &Api<T>) -> Result<Opening, String> {
    let me: User = must(api.get("/users/@me").await, "the bot")?;
    let app: Application = must(api.get("/applications/@me").await, "the application")?;
    let guilds: Vec<GuildBrief> = must(api.get("/users/@me/guilds").await, "its servers")?;
    Ok(Opening {
        bot_name: drawn_name(&me.username),
        app_id: id(app.id),
        member_intent: app.member_intent(),
        content_intent: app.content_intent(),
        guilds: guilds
            .into_iter()
            .map(|g| OpenGuild {
                id: id(g.id),
                name: drawn_name(&g.name),
                admin: g.permissions & discord::ADMINISTRATOR != 0,
            })
            .collect(),
        invite: format!(
            "https://discord.com/oauth2/authorize?client_id={}&scope=bot&permissions=8",
            app.id
        ),
    })
}

fn must<R>(out: Result<R, Fail>, what: &str) -> Result<R, String> {
    out.map_err(|fail| match fail {
        Fail::Stop(words) => words,
        Fail::Skip { note, .. } => format!("Could not read {what}. {note}"),
    })
}

/// A list the run can do without: a note, and on. Only a stop stops.
fn may<R: Default>(out: Result<R, Fail>, what: &str, notes: &mut Vec<Note>) -> Result<R, String> {
    match out {
        Ok(value) => Ok(value),
        Err(Fail::Stop(words)) => Err(words),
        Err(Fail::Skip { note, .. }) => {
            notes.push(Note::screen(
                "not_read",
                None,
                format!("Could not read {what}. {note}"),
            ));
            Ok(R::default())
        }
    }
}

/// Everything a dry-run read: in RAM, for as long as the wizard is open.
#[derive(Clone, Default)]
pub struct Read {
    pub guild: Guild,
    pub bot: User,
    pub app: Application,
    pub bot_roles: Vec<u64>,
    pub channels: Vec<Channel>,
    pub roles: Vec<Role>,
    /// None: Discord would not say.
    pub role_counts: Option<HashMap<u64, u64>>,
    pub emojis: Vec<Emoji>,
    pub stickers: Vec<Sticker>,
    pub bans: Vec<Ban>,
    /// Active and archived public threads, and private ones to count.
    pub threads: Vec<Channel>,
    /// A channel's messages. Missing: not known.
    pub counts: HashMap<u64, u64>,
    pub mean_body: Option<u64>,
    /// Requests a second, from Discord's own answers. None: nothing said.
    pub pace: Option<f64>,
    pub notes: Vec<Note>,
}

impl Read {
    fn bot_reads(&self, ch: &Channel) -> bool {
        gates::bot_reads(self.guild.id, &self.roles, self.bot.id, &self.bot_roles, ch)
    }
}

/// A channel's archived public threads, newest first. `not_before` stops the walk at
/// threads archived before it: a delta has read those.
pub async fn archived_threads<T: Transport>(
    api: &Api<T>,
    parent: u64,
    not_before: Option<&str>,
) -> Result<Vec<Channel>, Fail> {
    let mut all = Vec::new();
    let mut before = String::new();
    loop {
        let query = if before.is_empty() {
            String::new()
        } else {
            // An ISO date holds a `+`, which in a query would read as a space
            format!("&before={}", before.replace('+', "%2B"))
        };
        let page: ThreadList = api
            .get(&format!(
                "/channels/{parent}/threads/archived/public?limit=100{query}"
            ))
            .await?;
        let stamp = |t: &Channel| -> String {
            t.thread_metadata
                .as_ref()
                .map(|m| m.archive_timestamp.clone())
                .unwrap_or_default()
        };
        let last = page.threads.last().map(stamp).unwrap_or_default();
        let moved_on = !last.is_empty() && last != before;
        let more = page.has_more;
        for thread in page.threads {
            if not_before.is_some_and(|floor| stamp(&thread).as_str() < floor) {
                return Ok(all);
            }
            all.push(thread);
        }
        // A page with nothing to go on from would ask the same thing for ever
        if !more || !moved_on {
            return Ok(all);
        }
        before = last;
    }
}

/// All of `/bans`, ascending by id. They stay on this machine.
pub async fn all_bans<T: Transport>(api: &Api<T>, guild: u64) -> Result<Vec<Ban>, Fail> {
    let mut all: Vec<Ban> = Vec::new();
    loop {
        let after = all.last().map_or(0, |b| b.user.id);
        let page: Vec<Ban> = api
            .get(&format!("/guilds/{guild}/bans?limit=1000&after={after}"))
            .await?;
        if page.is_empty() || page.last().map(|b| b.user.id) == Some(after) {
            return Ok(all);
        }
        all.extend(page);
    }
}

/// `import_plan`'s half that asks Discord. Reads, and writes nothing.
pub async fn read<T: Transport>(api: &Api<T>, guild_id: u64) -> Result<Read, String> {
    let mut notes = Vec::new();
    let bot: User = must(api.get("/users/@me").await, "the bot")?;
    let app: Application = must(api.get("/applications/@me").await, "the application")?;
    let g = format!("/guilds/{guild_id}");
    let guild: Guild = must(
        api.get(&format!("{g}?with_counts=true")).await,
        "the server",
    )?;
    let member: Member = must(
        api.get(&format!("{g}/members/{}", bot.id)).await,
        "the bot's place in the server",
    )?;
    let channels: Vec<Channel> = must(api.get(&format!("{g}/channels")).await, "its channels")?;
    let roles: Vec<Role> = must(api.get(&format!("{g}/roles")).await, "its roles")?;
    let role_counts = role_counts_of(api, &g).await?;
    let emojis = may(
        api.get(&format!("{g}/emojis")).await,
        "its emoji",
        &mut notes,
    )?;
    let stickers = may(
        api.get(&format!("{g}/stickers")).await,
        "its stickers",
        &mut notes,
    )?;
    let bans = may(all_bans(api, guild_id).await, "its bans", &mut notes)?;
    let active: ThreadList = may(
        api.get(&format!("{g}/threads/active")).await,
        "its active threads",
        &mut notes,
    )?;

    let mut read = Read {
        guild,
        bot,
        app,
        bot_roles: member.roles,
        channels,
        roles,
        role_counts,
        emojis,
        stickers,
        bans,
        threads: active.threads,
        notes,
        ..Read::default()
    };

    let mut parents: Vec<u64> = read
        .channels
        .iter()
        .filter(|c| c.has_threads() && read.bot_reads(c))
        .map(|c| c.id)
        .collect();
    parents.sort_unstable();
    for parent in parents {
        let archived = may(
            archived_threads(api, parent, None).await,
            "a channel's archived threads",
            &mut read.notes,
        )?;
        read.threads.extend(archived);
    }
    let mut seen = HashSet::new();
    read.threads.retain(|t| seen.insert(t.id));

    count_messages(api, guild_id, &mut read).await?;
    sample(api, &mut read).await?;
    Ok(read)
}

/// None: Discord would not say.
async fn role_counts_of<T: Transport>(
    api: &Api<T>,
    guild_path: &str,
) -> Result<Option<HashMap<u64, u64>>, String> {
    match api
        .get::<HashMap<String, u64>>(&format!("{guild_path}/roles/member-counts"))
        .await
    {
        Ok(raw) => Ok(Some(model::role_counts(raw))),
        Err(Fail::Stop(words)) => Err(words),
        Err(Fail::Skip { .. }) => Ok(None),
    }
}

/// The dry-run's read, with who each channel takes as Discord has it now: a run asks this before
/// it files anything, and stops if it cannot. Only that is asked again. What comes was chosen
/// from what the dry-run showed, so a channel made since waits for the next one, and one no
/// longer listed does not come: it is gone, or closed to a bot that is no Administrator.
pub async fn as_it_is_now<T: Transport>(api: &Api<T>, read: &Read) -> Result<Read, String> {
    let g = format!("/guilds/{}", read.guild.id);
    let channels: Vec<Channel> = must(api.get(&format!("{g}/channels")).await, "its channels")?;
    let mut rules: HashMap<u64, Vec<Overwrite>> = channels
        .into_iter()
        .map(|c| (c.id, c.permission_overwrites))
        .collect();
    let roles = must(api.get(&format!("{g}/roles")).await, "its roles")?;
    let role_counts = role_counts_of(api, &g).await?;
    let mut now = read.clone();
    now.roles = roles;
    now.role_counts = role_counts;
    let mut notes = Vec::new();
    now.channels.retain_mut(|ch| {
        let Some(list) = rules.remove(&ch.id) else {
            notes.push(Note::screen(
                "gone_since",
                Some(ch.id),
                format!(
                    "#{}: Discord no longer lists it, so it did not come.",
                    ch.name
                ),
            ));
            return false;
        };
        ch.permission_overwrites = list;
        true
    });
    now.notes.extend(notes);
    Ok(now)
}

/// The choices with the messages off of each channel Discord closed since the dry-run showed it
/// open: nobody ticked that history, whatever the relay says of the channel. A new dry-run shows
/// it as it is, for a tick then.
pub fn without_closed_since(dry_run: &Read, now: &Read, choices: &Choices) -> (Choices, Vec<Note>) {
    let mut choices = choices.clone();
    let mut notes = Vec::new();
    if !effective(&choices.options).messages {
        return (choices, notes);
    }
    let then = Server::new(
        dry_run.guild.id,
        &dry_run.roles,
        dry_run.role_counts.as_ref(),
    );
    let server = Server::new(now.guild.id, &now.roles, now.role_counts.as_ref());
    let was: HashMap<u64, &Channel> = dry_run.channels.iter().map(|c| (c.id, c)).collect();
    for ch in &now.channels {
        let on = choices.messages_on.contains(&ch.id) && !choices.left_out.contains(&ch.id);
        let Some(old) = was.get(&ch.id).filter(|_| on) else {
            continue;
        };
        let (before, after) = (gates::gates_of(&then, old), gates::gates_of(&server, ch));
        let closed = after.private && !before.private;
        if closed || (after.history_off.is_some() && before.history_off.is_none()) {
            choices.messages_on.remove(&ch.id);
            let what = match after.history_off {
                Some(HistoryOff::ShutOut) if !closed => "one person was kept out of it",
                _ => "closed",
            };
            notes.push(Note::screen(
                "closed_since",
                Some(ch.id),
                format!(
                    "#{}: {what} on Discord since the dry-run, so its messages did not come. A new \
                     dry-run shows it as it is.",
                    ch.name
                ),
            ));
        }
    }
    (choices, notes)
}

/// One `/messages/search` a channel, one after another, for as long as the budget lasts.
async fn count_messages<T: Transport>(
    api: &Api<T>,
    guild: u64,
    read: &mut Read,
) -> Result<(), String> {
    let started = Instant::now();
    let readable: Vec<(u64, bool, bool)> = read
        .channels
        .iter()
        .filter(|c| c.comes_over() && read.bot_reads(c))
        .map(|c| (c.id, c.is_forum(), c.last_message_id.is_some()))
        .collect();
    for (channel, forum, has_any) in readable {
        if forum {
            // Its posts are threads, and those come with a count of their own
            continue;
        }
        if !has_any {
            read.counts.insert(channel, 0);
            continue;
        }
        if started.elapsed() > SEARCH_BUDGET {
            continue;
        }
        let path = format!(
            "/guilds/{guild}/messages/search?channel_id={channel}&limit=1&include_nsfw=true"
        );
        for attempt in 0..2 {
            let found = match api.get::<Search>(&path).await {
                Ok(found) => found,
                Err(Fail::Stop(words)) => return Err(words),
                Err(Fail::Skip { .. }) => break,
            };
            if let Some(total) = found.total_results {
                read.counts.insert(channel, total);
                break;
            }
            // 202: not indexed yet. One wait, then it stays unknown
            if attempt == 0 {
                let secs = found.retry_after.clamp(0.0, 30.0);
                tokio::time::sleep(Duration::from_secs_f64(secs.max(0.5))).await;
            }
        }
    }
    Ok(())
}

/// One real page, for how long messages run and how fast Discord will go. Only those
/// two numbers are kept of it.
async fn sample<T: Transport>(api: &Api<T>, read: &mut Read) -> Result<(), String> {
    let busiest = read
        .channels
        .iter()
        .filter(|c| c.comes_over() && !c.is_forum() && c.last_message_id.is_some())
        .filter(|c| read.bot_reads(c))
        .max_by_key(|c| read.counts.get(&c.id).copied().unwrap_or(0))
        .map(|c| c.id);
    let Some(channel) = busiest else {
        return Ok(());
    };
    let resp = match api
        .get_raw(&format!("/channels/{channel}/messages?limit=100"))
        .await
    {
        Ok(resp) => resp,
        Err(Fail::Stop(words)) => return Err(words),
        Err(Fail::Skip { .. }) => return Ok(()),
    };
    let per_window: Option<f64> = resp
        .header("x-ratelimit-limit")
        .and_then(|v| v.parse().ok());
    let window: Option<f64> = resp
        .header("x-ratelimit-reset-after")
        .and_then(|v| v.parse().ok());
    if let (Some(limit), Some(window)) = (per_window, window) {
        if window > 0.0 {
            // Four walkers at a time
            read.pace = Some(40f64.min(4.0 * limit / window));
        }
    }
    if let Ok(page) = model::parse::<Vec<Message>>(&resp.body) {
        if !page.is_empty() {
            let total: usize = page.iter().map(|m| m.content.len()).sum();
            read.mean_body = Some((total / page.len()) as u64);
        }
    }
    Ok(())
}

/// What the relay and the machine can say about earlier runs.
#[derive(Debug, Clone)]
pub struct Here {
    pub facts: ImportFacts,
    /// `(name, is text)` of each channel on the relay now.
    pub channels: Vec<(String, bool)>,
    /// Emote names on the relay now.
    pub emote_names: Vec<String>,
    /// `ImportCursors`, all pages of it. A channel made by a run with 0: never walked.
    pub cursors: HashMap<u64, u64>,
    /// When the newest run not undone started, in Unix milliseconds. None: first run.
    pub last_started_ms: Option<i64>,
}

/// Ids as strings, for the page.
mod id_strings {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashSet;

    pub fn serialize<S: Serializer>(ids: &HashSet<u64>, s: S) -> Result<S::Ok, S::Error> {
        let mut ids: Vec<u64> = ids.iter().copied().collect();
        ids.sort_unstable();
        let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
        ids.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<HashSet<u64>, D::Error> {
        Vec::<String>::deserialize(d)?
            .iter()
            .map(|id| id.parse().map_err(D::Error::custom))
            .collect()
    }
}

/// What the wizard's toggles came to. It stays on this machine: only `options` reach the
/// relay, and nothing about a channel left out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choices {
    pub options: ImportOptions,
    #[serde(with = "id_strings")]
    pub left_out: HashSet<u64>,
    /// Whose messages come. A list of yes: a channel on it by mistake is one the operator
    /// sees ticked, and one missing from it stays where it is, on Discord.
    #[serde(with = "id_strings")]
    pub messages_on: HashSet<u64>,
}

/// What needs what: messages need channels; threads, pins and reactions need messages;
/// permissions need channels. Else every frame would be refused for a channel that is not
/// there.
pub fn effective(options: &ImportOptions) -> ImportOptions {
    let mut o = options.clone();
    o.messages &= o.channels;
    o.permissions &= o.channels;
    o.threads &= o.messages;
    o.pins &= o.messages;
    o.reactions &= o.messages;
    o
}

/// One channel, as it would be made. In the order of the list.
#[derive(Debug, Clone)]
pub struct Planned {
    pub row: ImportChannel,
    pub kind: u8,
    /// Its messages come, and its threads' too.
    pub walk: bool,
    /// An earlier run made it. The relay leaves it alone, whatever the row says.
    pub in_ledger: bool,
    pub last_message_id: Option<u64>,
}

/// An emote or sticker that would come, in the order it would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedEmote {
    pub id: u64,
    /// Discord's.
    pub raw: String,
    /// Its name here.
    pub name: String,
    pub sticker: bool,
}

/// What a set of choices makes of a server.
#[derive(Debug, Clone)]
pub struct Layout {
    pub options: ImportOptions,
    pub categories: Vec<ImportCategory>,
    pub channels: Vec<Planned>,
    /// By choice, or because no list would hold them.
    pub left_out: HashSet<u64>,
    /// Topics that lost some of their words to fit.
    pub clipped: u32,
    /// Named in the report, on the screen only.
    pub no_room: Vec<u64>,
    pub emotes: Vec<PlannedEmote>,
    pub notes: Vec<Note>,
}

impl Layout {
    /// What a `<#id>` may name: only channels that come and that anyone can see.
    pub fn open_names(&self) -> HashMap<u64, String> {
        self.channels
            .iter()
            .filter(|c| c.row.see == ImportGate::Open)
            .map(|c| (c.row.dc_id, c.row.name.clone()))
            .collect()
    }

    /// What rows may call things: only what comes, and of channels only what anyone can see.
    /// Members and who is left out are the run's to add, once it has read them.
    pub fn names(&self, read: &Read, here: &Here) -> Names {
        let mut names = Names {
            channels: self.open_names(),
            anonymise: self.options.anonymise,
            ..Names::default()
        };
        if self.options.roles {
            for role in read
                .roles
                .iter()
                .filter(|r| !r.is_bots() && r.id != read.guild.id)
            {
                names.add_role(role.id, &role.name);
            }
        }
        if self.options.emotes {
            for emoji in &read.emojis {
                // One an earlier run made goes by its own name, near enough
                if here.cursors.contains_key(&emoji.id) {
                    if let Some(name) = names::emote_name(&emoji.name, emoji.id, |_| false) {
                        names.emotes.insert(emoji.id, name);
                    }
                }
            }
            for emote in &self.emotes {
                names.emotes.insert(emote.id, emote.name.clone());
            }
        }
        names
    }

    /// Public threads to tell the relay of. Only of a channel whose messages come: a thread's
    /// name is what the tick is for, as much as its messages are.
    pub fn threads_of(&self, read: &Read, names: &Names) -> Vec<ImportThread> {
        if !self.options.threads {
            return Vec::new();
        }
        let parents: HashSet<u64> = self
            .channels
            .iter()
            .filter(|c| c.walk)
            .map(|c| c.row.dc_id)
            .collect();
        read.threads
            .iter()
            .filter(|t| matches!(t.kind, ANNOUNCEMENT_THREAD | PUBLIC_THREAD))
            .filter(|t| t.parent_id.is_some_and(|p| parents.contains(&p)))
            .map(|t| {
                let parent = t.parent_id.unwrap_or(0);
                ImportThread {
                    id: t.id,
                    parent,
                    owner: t.owner_id.and_then(|o| names.thread_owner(o, parent, t.id)),
                    name: names::clean_chars(&t.name, THREAD_NAME_CHARS),
                    replies: t.message_count,
                }
            })
            .collect()
    }

    /// The report so far: the run adds what it counts and meets.
    pub fn report(&self) -> Report {
        Report {
            notes: self.notes.clone(),
            left_out: self.left_out.clone(),
            ..Report::default()
        }
    }
}

/// How a channel starts out in the wizard.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Start {
    /// Why it is left out, if it is.
    left_out: Option<String>,
    /// Why its messages are off, if they are.
    messages_off: Option<String>,
}

/// Whether a channel missing from the ledger was left out by anyone: only if the last run was
/// making channels and got to some of this server's. Otherwise this is as good as a first run.
fn runs_made_channels(read: &Read, here: &Here) -> bool {
    here.facts.last_options.as_ref().is_some_and(|o| o.channels)
        && read
            .channels
            .iter()
            .any(|c| here.cursors.contains_key(&c.id))
}

/// A delta remembers with no new data on either side: what is in the ledger, how far it was
/// walked, and when the channel was made, against when the last run started.
fn start_of(
    ch: &Channel,
    private: &ChannelGates,
    reads: bool,
    made_channels: bool,
    here: &Here,
) -> Start {
    let high = here.cursors.get(&ch.id).copied();
    let left_out = match (high, here.last_started_ms) {
        (None, Some(started)) if made_channels && discord::snowflake_ms(ch.id as i64) < started => {
            Some(if here.facts.unfinished.is_some() {
                "Left out last time, or the last run did not reach it.".to_string()
            } else {
                "Left out last time.".to_string()
            })
        }
        _ => None,
    };
    let messages_off = if !reads {
        Some("The bot cannot read its history.".to_string())
    } else if high == Some(0) {
        Some(if here.facts.unfinished.is_some() {
            "Off last time, or the last run did not reach it.".to_string()
        } else {
            "Off last time.".to_string()
        })
    } else if private.private {
        // On every run, cursor or not: how far it was read is the relay's word, which must not
        // stand in for the operator's tick. `Go on` keeps the ticks it was given in `job`.
        Some(private.private_why.clone())
    } else {
        // A cursor does not settle this one: closing the history alone leaves `see` open, so
        // the relay's refusal of a channel closed since never sees it.
        private.history_off.map(|off| match off {
            HistoryOff::SeenUnread => "Some could see it without reading its history.".to_string(),
            HistoryOff::ShutOut => {
                "One person was kept out of it by name, and could read it here.".to_string()
            }
        })
    };
    Start {
        left_out,
        messages_off,
    }
}

fn gates_with_toggles(server: &Server, ch: &Channel, o: &ImportOptions) -> ChannelGates {
    let mut g = gates::gates_of(server, ch);
    gates::with_toggles(&mut g, o.permissions, o.roles, ch);
    g
}

/// In the order of the list here: categories by Discord's place, and in each, text before
/// voice.
fn in_order(read: &Read) -> Vec<&Channel> {
    let mut categories: Vec<&Channel> = read
        .channels
        .iter()
        .filter(|c| c.kind == CATEGORY)
        .collect();
    categories.sort_by_key(|c| (c.position, c.id));
    let place: HashMap<u64, usize> = categories
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id, i + 1))
        .collect();
    let mut channels: Vec<&Channel> = read.channels.iter().filter(|c| c.comes_over()).collect();
    channels.sort_by_key(|c| {
        (
            c.parent_id
                .and_then(|p| place.get(&p).copied())
                .unwrap_or(0),
            c.is_voice(),
            c.position,
            c.id,
        )
    });
    channels
}

/// What these choices would make: the same for the preview and for the run.
pub fn layout(read: &Read, here: &Here, choices: &Choices) -> Layout {
    let options = effective(&choices.options);
    let mut notes = read.notes.clone();
    let server = Server::new(read.guild.id, &read.roles, read.role_counts.as_ref());
    let ordered = in_order(read);
    let mut left_out = choices.left_out.clone();

    for ch in &read.channels {
        if !ch.comes_over() && ch.kind != CATEGORY {
            notes.push(Note::screen(
                "skipped_kind",
                Some(ch.id),
                format!("#{}: this kind of channel does not come.", ch.name),
            ));
        }
    }

    let mut taken = Taken::new(here.channels.iter().map(|(n, t)| (n.as_str(), *t)));
    for ch in &ordered {
        if here.cursors.contains_key(&ch.id) {
            taken.hold(
                &Taken::base_name(&ch.name, ch.id, !ch.is_voice()),
                !ch.is_voice(),
            );
        }
    }
    let mut rows: Vec<(&Channel, String, String, ChannelGates)> = Vec::new();
    if options.channels {
        for ch in &ordered {
            if left_out.contains(&ch.id) {
                continue;
            }
            let text = !ch.is_voice();
            let name = if here.cursors.contains_key(&ch.id) {
                Taken::base_name(&ch.name, ch.id, text)
            } else {
                taken.channel_name(&ch.name, ch.id, text)
            };
            let topic = names::clean_topic(&ch.topic);
            rows.push((ch, name, topic, gates_with_toggles(&server, ch, &options)));
        }
    }

    // A channel that was here before is on the relay's list already
    let fresh: Vec<FitRow> = rows
        .iter()
        .filter(|(ch, ..)| !here.cursors.contains_key(&ch.id))
        .map(|(ch, name, topic, _)| FitRow {
            id: ch.id,
            name: name.clone(),
            topic: topic.clone(),
            text: !ch.is_voice(),
        })
        .collect();
    let fitted = fit::fit(
        &fresh,
        here.facts.channel_list_bytes as usize,
        here.facts.channel_list_limit as usize,
    );
    for gone in &fitted.left_out {
        left_out.insert(*gone);
        if let Some((_, name, ..)) = rows.iter().find(|(ch, ..)| ch.id == *gone) {
            notes.push(Note::screen(
                "no_room",
                Some(*gone),
                format!("#{name}: one channel list cannot hold it, so it stays out."),
            ));
        }
    }

    let mut channels = Vec::with_capacity(rows.len());
    for (ch, name, topic, gate) in rows {
        if fitted.left_out.contains(&ch.id) {
            continue;
        }
        let description = match fitted.topics.get(&ch.id) {
            Some(fit) => fit.clone(),
            None => clip_bytes(&topic, TOPIC_BYTES).trim_end().to_string(),
        };
        if ch.is_forum() {
            notes.push(Note::kept(
                "forum",
                Some(ch.id),
                format!("#{name}: a text channel here, its posts threads in its archive. Tags do not come."),
            ));
        }
        if ch.kind == STAGE {
            notes.push(Note::kept(
                "stage",
                Some(ch.id),
                format!("#{name}: a voice channel here, where a stage's moderators may speak."),
            ));
        }
        // What these say of its gate holds only of one made now: the relay leaves its own as it is
        if !here.cursors.contains_key(&ch.id) {
            // They name roles, which the relay is not told of with roles off
            notes.extend(gate.notes.iter().map(|n| Note {
                keep: n.keep && options.roles,
                ..n.clone()
            }));
        }
        channels.push(Planned {
            walk: options.messages && choices.messages_on.contains(&ch.id),
            in_ledger: here.cursors.contains_key(&ch.id),
            kind: ch.kind,
            last_message_id: ch.last_message_id,
            row: ImportChannel {
                dc_id: ch.id,
                name,
                description,
                text: !ch.is_voice(),
                category: ch.parent_id,
                max_users: ch.user_limit,
                slow_mode_secs: ch.rate_limit_per_user.min(voipc_max_slow()),
                nsfw: ch.nsfw,
                announce: ch.kind == ANNOUNCEMENT,
                screen_share: gate.screen_share,
                see: gate.see,
                speak: gate.speak,
            },
        });
    }

    // A category only of channels left out would say what it was hiding, as a name
    let mut categories: Vec<&Channel> = if options.channels {
        read.channels
            .iter()
            .filter(|c| c.kind == CATEGORY)
            .collect()
    } else {
        Vec::new()
    };
    categories.sort_by_key(|c| (c.position, c.id));
    let categories = categories
        .into_iter()
        .filter(|cat| {
            let has_some = read.channels.iter().any(|c| c.parent_id == Some(cat.id));
            let has_kept = channels.iter().any(|c| c.row.category == Some(cat.id));
            !has_some || has_kept
        })
        .map(|c| ImportCategory {
            dc_id: c.id,
            name: names::category_name(&c.name, c.id),
        })
        .collect();

    role_notes(read, &options, &mut notes);
    let emotes = plan_emotes(read, here, &options, &mut notes);
    Layout {
        options,
        categories,
        channels,
        left_out,
        clipped: fitted.clipped,
        no_room: fitted.left_out,
        emotes,
        notes,
    }
}

/// `MAX_SLOW_MODE_SECS` on the relay, and Discord's own maximum.
const fn voipc_max_slow() -> u32 {
    6 * 60 * 60
}

fn role_notes(read: &Read, options: &ImportOptions, notes: &mut Vec<Note>) {
    for role in &read.roles {
        if role.id == read.guild.id {
            let scopes = discord::scopes_of(role.permissions);
            if !scopes.is_empty() {
                notes.push(Note::kept(
                    "everyone_power",
                    None,
                    "@everyone could do more on Discord than a member can here by default: \
                     that comes to nothing."
                        .to_string(),
                ));
            }
        } else if role.is_bots() {
            notes.push(Note::screen(
                "bots_role",
                None,
                format!(
                    "@{}: a bot's own role, which does not come.",
                    drawn_name(&role.name)
                ),
            ));
        } else {
            let lost = discord::lossy(role.permissions);
            if !lost.is_empty() {
                let text = format!(
                    "@{}: nothing here for {}.",
                    drawn_name(&role.name),
                    lost.join(", ")
                );
                notes.push(if options.roles {
                    Note::kept("lossy", None, text)
                } else {
                    Note::screen("lossy", None, text)
                });
            }
        }
    }
    notes.push(Note::kept(
        "owner",
        None,
        "The Discord server's owner had power by owning it, not by a role: nothing waits for \
         them."
            .to_string(),
    ));
    let private = read
        .threads
        .iter()
        .filter(|t| t.kind == PRIVATE_THREAD)
        .count();
    if private > 0 {
        notes.push(Note::kept(
            "private_threads",
            None,
            format!("Private threads do not come, {private} of them: no gate here can say who was in one."),
        ));
    }
}

fn plan_emotes(
    read: &Read,
    here: &Here,
    options: &ImportOptions,
    notes: &mut Vec<Note>,
) -> Vec<PlannedEmote> {
    if !options.emotes {
        return Vec::new();
    }
    let room = MAX_EMOTES.saturating_sub(here.facts.emotes as usize);
    let mut names_here: HashSet<String> = here.emote_names.iter().cloned().collect();
    let mut out = Vec::new();
    let mut add = |id: u64, raw: &str, sticker: bool, notes: &mut Vec<Note>| -> bool {
        // One an earlier run made has a cursor, and one removed by hand stays removed
        if here.cursors.contains_key(&id) {
            return false;
        }
        if out.len() >= room {
            notes.push(Note::screen(
                "emote_no_room",
                None,
                format!(":{raw}: did not fit: a server has {MAX_EMOTES} at most."),
            ));
            return false;
        }
        let Some(name) = names::emote_name(raw, id, |n| names_here.contains(n)) else {
            return false;
        };
        names_here.insert(name.clone());
        out.push(PlannedEmote {
            id,
            raw: raw.to_string(),
            name,
            sticker,
        });
        true
    };
    for e in &read.emojis {
        if !add(e.id, &e.name, false, notes) {
            continue;
        }
        if !e.roles.is_empty() {
            notes.push(Note::kept(
                "emoji_roles",
                None,
                format!(
                    ":{}: only some roles had it. Here every member has it.",
                    e.name
                ),
            ));
        }
        if e.available == Some(false) {
            notes.push(Note::kept(
                "emoji_unavailable",
                None,
                format!(":{}: Discord had it switched off. Here it works.", e.name),
            ));
        }
    }
    for s in &read.stickers {
        if s.format_type == LOTTIE {
            notes.push(Note::screen(
                "lottie",
                None,
                format!("{}: a Lottie sticker cannot come.", s.name),
            ));
            continue;
        }
        add(s.id, &s.name, true, notes);
    }
    out
}

/// What the toggles start at: as last time, and every one on the first time. The tick for
/// what copying people's messages means is always given again. So is Anonymise, on: "last time"
/// is the relay's word, and of the toggles only this one lowers someone else's privacy.
pub fn default_options(here: &Here) -> ImportOptions {
    let mut options = here.facts.last_options.clone().unwrap_or(ImportOptions {
        channels: true,
        roles: true,
        permissions: true,
        members: true,
        bans: true,
        emotes: true,
        messages: true,
        threads: true,
        pins: true,
        reactions: true,
        anonymise: true,
        acknowledged: false,
    });
    options.acknowledged = false;
    options.anonymise = true;
    options
}

/// What the wizard starts with: on a first run all but the private channels' history, on a
/// later one what the last one chose, and on for anything new.
pub fn default_choices(read: &Read, here: &Here) -> Choices {
    let server = Server::new(read.guild.id, &read.roles, read.role_counts.as_ref());
    let made_channels = runs_made_channels(read, here);
    let mut left_out = HashSet::new();
    let mut messages_on = HashSet::new();
    for ch in in_order(read) {
        let raw = gates::gates_of(&server, ch);
        let start = start_of(ch, &raw, read.bot_reads(ch), made_channels, here);
        if start.left_out.is_some() {
            left_out.insert(ch.id);
        }
        if start.messages_off.is_none() {
            messages_on.insert(ch.id);
        }
    }
    Choices {
        options: default_options(here),
        left_out,
        messages_on,
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GateView {
    pub open: bool,
    /// Discord's role ids. Empty and not open: closed to all but admins.
    pub roles: Vec<String>,
}

impl From<&ImportGate> for GateView {
    fn from(gate: &ImportGate) -> Self {
        match gate {
            ImportGate::Open => GateView {
                open: true,
                roles: Vec::new(),
            },
            ImportGate::Closed => GateView::default(),
            ImportGate::Roles(roles) => GateView {
                open: false,
                roles: roles.iter().copied().map(id).collect(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanGuild {
    pub id: String,
    pub name: String,
    pub members: u64,
    pub online: u64,
    pub mfa: bool,
    /// Where a move post goes first.
    pub post_channel: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanBot {
    pub admin: bool,
    pub member_intent: bool,
    pub content_intent: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanChannel {
    pub id: String,
    pub name: String,
    pub final_name: String,
    #[serde(rename = "type")]
    pub kind: u8,
    pub category: Option<String>,
    pub private: bool,
    pub private_why: String,
    pub bot_can_read: bool,
    /// None: not known.
    pub messages: Option<u64>,
    /// An earlier run made it, so the relay leaves its gate as it stands there: `see` and
    /// `speak` say what would be made, and only that.
    pub in_ledger: bool,
    pub see: GateView,
    pub speak: GateView,
    pub lossy: Vec<String>,
    /// What its two toggles start at, and why.
    pub left_out: bool,
    pub left_out_why: String,
    pub messages_on: bool,
    pub messages_why: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanCategory {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanRole {
    pub id: String,
    pub name: String,
    /// None: not known.
    pub members: Option<u64>,
    pub power: Vec<String>,
    pub unmapped: Vec<String>,
    /// A bot's own: it does not come.
    pub managed: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PlanThreads {
    pub active: u32,
    pub archived: u32,
    pub private_skipped: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Estimate {
    pub messages: u64,
    /// Some channel's count is not known, so all of this is at least.
    pub at_least: bool,
    pub requests: u64,
    pub secs_low: u64,
    pub secs_high: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Red,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub level: Level,
    pub code: &'static str,
    pub text: String,
}

/// A toggle that cannot be on, or `run`: nothing can start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Block {
    pub toggle: &'static str,
    pub text: String,
}

/// The dry-run, for the page.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub guild: PlanGuild,
    pub bot: PlanBot,
    /// What the toggles start at.
    pub options: ImportOptions,
    /// An earlier run stands, so this is a delta and takes new messages only.
    pub delta: bool,
    pub channels: Vec<PlanChannel>,
    pub categories: Vec<PlanCategory>,
    pub roles: Vec<PlanRole>,
    pub emojis: u32,
    pub stickers: u32,
    pub emote_room: u32,
    pub bans: u32,
    pub threads: PlanThreads,
    pub estimate: Estimate,
    pub warnings: Vec<Warning>,
    pub blocks: Vec<Block>,
    pub report_preview: Vec<String>,
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn estimate(read: &Read, here: &Here, layout: &Layout) -> Estimate {
    let mut messages = 0u64;
    let mut at_least = false;
    for c in layout
        .channels
        .iter()
        .filter(|c| c.walk && !model_is_forum(c.kind))
    {
        match read.counts.get(&c.row.dc_id) {
            Some(n) => messages = messages.saturating_add(*n),
            None => at_least = true,
        }
    }
    let threads = layout.threads_of(read, &Names::default());
    for t in &threads {
        messages = messages.saturating_add(u64::from(t.replies));
    }
    let requests = messages / 100 + threads.len() as u64 + read.channels.len() as u64;
    let pace = read.pace.unwrap_or(40.0).clamp(0.1, 40.0);
    let secs = (requests as f64 / pace).ceil() as u64;
    let per_row = if here.facts.backup_here {
        ROW_SQLITE
    } else {
        ROW_POSTGRES
    };
    let mean = read.mean_body.unwrap_or(MEAN_BODY);
    Estimate {
        messages: safe(messages),
        at_least,
        requests: safe(requests),
        secs_low: safe(secs),
        secs_high: safe(secs.saturating_mul(2)),
        bytes: safe(messages.saturating_mul(per_row + mean)),
    }
}

fn model_is_forum(kind: u8) -> bool {
    matches!(kind, model::FORUM | model::MEDIA)
}

fn warnings(read: &Read, here: &Here, layout: &Layout, est: &Estimate) -> Vec<Warning> {
    let f = &here.facts;
    let online = read.guild.approximate_presence_count;
    let members = read.guild.approximate_member_count;
    let mut out = Vec::new();
    let mut say = |level: Level, code: &'static str, text: String| {
        out.push(Warning {
            level,
            code,
            text: crate::words_only(text),
        });
    };
    if online >= 789 {
        say(
            Level::Warn,
            "member_list",
            "One member list holds 789 accounts with three badges (1598 with none). Past that in \
             one channel the list never arrives and people start in General."
                .to_string(),
        );
    }
    if online >= 500 {
        say(
            Level::Warn,
            "join_burst",
            "Joining takes the client 3N control messages at 50 a second: 30 s at 500, 120 s at \
             2000."
                .to_string(),
        );
    }
    if online > 2000 {
        say(
            Level::Warn,
            "unmeasured",
            "Measured up to 2000 connections on one relay. Past that is unmeasured. Each costs \
             about 0.3 MiB."
                .to_string(),
        );
    }
    if f.max_users > 0 && online > u64::from(f.max_users) {
        say(
            Level::Red,
            "max_users",
            format!(
                "max_users is {}: the rest are turned away. Raise it in server.toml.",
                f.max_users
            ),
        );
    }
    if members > 256 {
        say(
            Level::Info,
            "history_256",
            "Kept history is for 256 members a channel. Imported history is not bound by it."
                .to_string(),
        );
    }
    if members > 650 {
        say(
            Level::Info,
            "pins_650",
            "A person's pins fit about 650 accounts.".to_string(),
        );
    }
    if layout.clipped > 0 {
        say(
            Level::Warn,
            "topics_clipped",
            format!(
                "One channel list holds all of this only with {} topics clipped.",
                layout.clipped
            ),
        );
    }
    if !layout.no_room.is_empty() {
        say(
            Level::Warn,
            "channels_no_room",
            format!(
                "{} channels do not fit one channel list here, and stay out. The report names them.",
                layout.no_room.len()
            ),
        );
    }
    let room_for_categories = f.max_categories.saturating_sub(f.categories) as usize;
    if layout.categories.len() > room_for_categories {
        say(
            Level::Warn,
            "categories",
            format!(
                "A server has {} categories at most. The rest stay outside any category.",
                f.max_categories
            ),
        );
    }
    let room = MAX_EMOTES.saturating_sub(f.emotes as usize);
    if read.emojis.len() + read.stickers.len() > room {
        say(
            Level::Warn,
            "emotes",
            format!("Room for {room} emotes and stickers. The rest are named, not fetched."),
        );
    }
    if members >= 10_000 {
        say(
            Level::Warn,
            "intent_review",
            "Over 10,000 users Discord tells you in the Developer Portal and you have 90 days to \
             apply; intents keep working during review. Toggle both on before inviting the bot."
                .to_string(),
        );
    }
    if !is_admin(read) {
        say(
            Level::Red,
            "not_admin",
            "The bot is not an Administrator. Private channels are invisible from 2026-11-16 and \
             nothing tells you which. Run stays possible for public ones."
                .to_string(),
        );
    }
    match f.registration {
        Registration::Open => say(
            Level::Info,
            "registration",
            "Moved members sign in with Discord whatever this is; newcomers can sign up freely."
                .to_string(),
        ),
        Registration::Invite => say(
            Level::Info,
            "registration",
            "Moved members sign in with Discord whatever this is; newcomers need an invite."
                .to_string(),
        ),
        Registration::Closed => say(
            Level::Info,
            "registration",
            "Moved members sign in with Discord whatever this is; sign-up is closed to newcomers."
                .to_string(),
        ),
    }
    if f.accounts > 0 {
        say(
            Level::Info,
            "accounts_here",
            format!(
                "{} accounts exist here: anyone who has one should link Discord first.",
                f.accounts
            ),
        );
    }
    let group_bytes: u64 = read
        .roles
        .iter()
        .filter(|r| r.id != read.guild.id && !r.is_bots())
        .map(|r| {
            GROUP_BYTES
                + if discord::scopes_of(r.permissions).is_empty() {
                    0
                } else {
                    TWIN_BYTES
                }
        })
        .sum();
    if group_bytes > GROUPS_LIMIT {
        say(
            Level::Warn,
            "groups",
            "These roles are past what one group list holds. Top roles are kept, the rest named. \
             This is not a limit on members."
                .to_string(),
        );
    }
    if !f.backup_here {
        say(
            Level::Info,
            "postgres",
            "Run pg_dump now; there is no copy from here.".to_string(),
        );
    }
    if f.takes_guests {
        say(
            Level::Info,
            "guests",
            "Public channels will be open to guests. The archive is not.".to_string(),
        );
    }
    let lossy = read
        .roles
        .iter()
        .filter(|r| {
            r.id != read.guild.id && !r.is_bots() && !discord::lossy(r.permissions).is_empty()
        })
        .count();
    if lossy > 0 {
        say(
            Level::Info,
            "lossy",
            format!("{lossy} roles could do things with no match here: the list is below."),
        );
    }
    if f.unfinished.is_some() {
        say(
            Level::Warn,
            "unfinished",
            "The last run did not finish. A channel shown left out or with its messages off \
             was either set that way, or the run never reached it: set the ones you want."
                .to_string(),
        );
    }
    if !f.cloud && layout.options.messages {
        say(
            Level::Warn,
            "cloud_off",
            "This server keeps no messages: set cloud = true first, or turn messages off."
                .to_string(),
        );
    }
    say(
        Level::Info,
        "disk",
        format!(
            "{}Needs about {} on the relay's disk: check it. A copy of the database for a backup \
             needs as much again.",
            match f.db_bytes {
                Some(now) => format!("The database is {} now. ", human_bytes(now)),
                None => String::new(),
            },
            human_bytes(est.bytes)
        ),
    );
    out
}

fn is_admin(read: &Read) -> bool {
    read.roles
        .iter()
        .filter(|r| read.bot_roles.contains(&r.id) || r.id == read.guild.id)
        .any(|r| r.permissions & discord::ADMINISTRATOR != 0)
}

fn blocks(read: &Read, here: &Here) -> Vec<Block> {
    let mut out = Vec::new();
    if !read.app.content_intent() {
        out.push(Block {
            toggle: "messages",
            text: "Message Content is off for this bot: every message would come back blank. Turn \
                   it on in the Developer Portal."
                .to_string(),
        });
    }
    if !read.app.member_intent() {
        out.push(Block {
            toggle: "members",
            text: "Server Members is off for this bot: no member list can be read. Turn it on in \
                   the Developer Portal."
                .to_string(),
        });
        out.push(Block {
            toggle: "anonymise",
            text: "Telling ex-members from members takes the member list. Turn Server Members on, \
                   or turn this off."
                .to_string(),
        });
    }
    if !here.facts.discord_sign_in {
        out.push(Block {
            toggle: "run",
            text:
                "Nobody could claim anything: this server has no Discord sign-in. Set public_url \
                   and the Discord app."
                    .to_string(),
        });
    }
    out
}

/// `import_plan`'s other half, with nothing asked of anyone.
pub fn build(read: &Read, here: &Here) -> Plan {
    let choices = default_choices(read, here);
    // The preview shows the list with nothing left out, so that one can be put back
    let shown = layout(
        read,
        here,
        &Choices {
            left_out: HashSet::new(),
            ..choices.clone()
        },
    );
    let made = layout(read, here, &choices);
    let server = Server::new(read.guild.id, &read.roles, read.role_counts.as_ref());
    let made_channels = runs_made_channels(read, here);
    let channels = in_order(read)
        .into_iter()
        .map(|ch| {
            let planned = shown.channels.iter().find(|p| p.row.dc_id == ch.id);
            let raw = gates::gates_of(&server, ch);
            let reads = read.bot_reads(ch);
            let start = start_of(ch, &raw, reads, made_channels, here);
            let messages = if ch.is_forum() {
                Some(safe(
                    read.threads
                        .iter()
                        .filter(|t| t.parent_id == Some(ch.id) && t.kind != PRIVATE_THREAD)
                        .map(|t| u64::from(t.message_count))
                        .sum(),
                ))
            } else {
                read.counts.get(&ch.id).copied().map(safe)
            };
            PlanChannel {
                id: id(ch.id),
                name: drawn_name(&ch.name),
                final_name: planned.map_or_else(|| ch.name.clone(), |p| p.row.name.clone()),
                kind: ch.kind,
                category: ch.parent_id.map(id),
                private: raw.private,
                private_why: raw.private_why.clone(),
                bot_can_read: reads,
                messages,
                in_ledger: here.cursors.contains_key(&ch.id),
                see: planned.map_or_else(|| (&raw.see).into(), |p| (&p.row.see).into()),
                speak: planned.map_or_else(|| (&raw.speak).into(), |p| (&p.row.speak).into()),
                lossy: raw.notes.iter().map(|n| n.text.clone()).collect(),
                left_out: start.left_out.is_some(),
                left_out_why: start.left_out.unwrap_or_default(),
                messages_on: start.messages_off.is_none(),
                messages_why: start.messages_off.unwrap_or_default(),
            }
        })
        .collect();
    let mut categories: Vec<&Channel> = read
        .channels
        .iter()
        .filter(|c| c.kind == CATEGORY)
        .collect();
    categories.sort_by_key(|c| (c.position, c.id));
    let categories = categories
        .into_iter()
        .map(|c| PlanCategory {
            id: id(c.id),
            name: names::category_name(&c.name, c.id),
        })
        .collect();
    let mut roles: Vec<&Role> = read
        .roles
        .iter()
        .filter(|r| r.id != read.guild.id)
        .collect();
    roles.sort_by_key(|r| (std::cmp::Reverse(r.position), r.id));
    let roles = roles
        .into_iter()
        .map(|r| PlanRole {
            id: id(r.id),
            name: drawn_name(&r.name),
            members: read
                .role_counts
                .as_ref()
                .map(|c| safe(c.get(&r.id).copied().unwrap_or(0))),
            power: discord::scopes_of(r.permissions)
                .iter()
                .map(|s| s.to_string())
                .collect(),
            unmapped: discord::lossy(r.permissions)
                .iter()
                .map(|s| s.to_string())
                .collect(),
            managed: r.is_bots(),
        })
        .collect();
    let is_public = |t: &&Channel| t.kind != PRIVATE_THREAD;
    let is_archived = |t: &&Channel| t.thread_metadata.as_ref().is_some_and(|m| m.archived);
    let threads = PlanThreads {
        active: read
            .threads
            .iter()
            .filter(is_public)
            .filter(|t| !is_archived(t))
            .count() as u32,
        archived: read
            .threads
            .iter()
            .filter(is_public)
            .filter(is_archived)
            .count() as u32,
        private_skipped: read
            .threads
            .iter()
            .filter(|t| t.kind == PRIVATE_THREAD)
            .count() as u32,
    };
    let est = estimate(read, here, &made);
    let warnings = warnings(read, here, &made, &est);
    let blocks = blocks(read, here);
    Plan {
        guild: PlanGuild {
            id: id(read.guild.id),
            name: drawn_name(&read.guild.name),
            members: safe(read.guild.approximate_member_count),
            online: safe(read.guild.approximate_presence_count),
            mfa: read.guild.mfa_level != 0,
            post_channel: read
                .guild
                .rules_channel_id
                .or(read.guild.system_channel_id)
                .map(id),
        },
        bot: PlanBot {
            admin: is_admin(read),
            member_intent: read.app.member_intent(),
            content_intent: read.app.content_intent(),
        },
        options: choices.options.clone(),
        delta: here.last_started_ms.is_some(),
        channels,
        categories,
        roles,
        emojis: read.emojis.len() as u32,
        stickers: read.stickers.len() as u32,
        emote_room: MAX_EMOTES.saturating_sub(here.facts.emotes as usize) as u32,
        bans: read.bans.len() as u32,
        threads,
        estimate: est,
        warnings,
        blocks,
        report_preview: made.report().end_screen(),
    }
}

/// What a run has to say at its end. Two forms: all of it for the screen, in RAM, and what
/// may be stored on the relay, which names no person and nothing left out.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub counts: BTreeMap<String, u64>,
    pub notes: Vec<Note>,
    pub left_out: HashSet<u64>,
}

impl Report {
    /// All of it, for the end screen. No save button: this holds what must not be kept.
    pub fn end_screen(&self) -> Vec<String> {
        self.notes.iter().map(|n| n.text.clone()).collect()
    }

    fn may_keep(&self, note: &Note) -> bool {
        note.keep && !note.channel.is_some_and(|c| self.left_out.contains(&c))
    }

    /// For `ImportEnd.report`: JSON, at most `REPORT_BYTES`, counts and notes about what was
    /// imported and nothing else.
    pub fn kept(&self) -> String {
        let room = REPORT_BYTES - 4096;
        let mut notes = Vec::new();
        let mut bytes = 0;
        let mut more: BTreeMap<&str, u32> = BTreeMap::new();
        for note in self.notes.iter().filter(|n| self.may_keep(n)) {
            let text = clip_chars(&note.text, NOTE_CHARS);
            // As it will be in the JSON, where a quote or a control character grows
            let cost = serde_json::to_string(text).map_or(usize::MAX, |t| t.len() + 1);
            if notes.len() >= REPORT_NOTES || cost > room - bytes {
                *more.entry(note.kind).or_default() += 1;
                continue;
            }
            bytes += cost;
            notes.push(text.to_string());
        }
        for (kind, n) in more {
            let mut line = String::new();
            let _ = write!(line, "and {n} more of this kind: {kind}");
            notes.push(line);
        }
        serde_json::json!({ "counts": self.counts, "notes": notes }).to_string()
    }
}

#[cfg(test)]
mod tests;
