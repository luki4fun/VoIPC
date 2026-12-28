//! A message as it reaches the relay. Discord's tokens become plain words for the archive
//! pane, which draws them as text and never as a live mention. A hand parser with no
//! backtracking: a message is someone's input, and it stays linear on anything.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock};

use voipc_protocol::types::{
    ArchiveWish, ImportAttachment, ImportBan, ImportMember, ImportMessage, ImportOptions,
    ImportReaction, ImportRole, IMPORT_BODY_BYTES,
};

use crate::model::{self, Ban, Member, Message, Role, User, SUPPRESS_EMBEDS, TEXT};
use crate::names::{bad_name_char, clip_bytes, clip_chars, display_name};

/// The name an ex-member's posts go under when they are anonymised.
pub const FORMER_MEMBER: &str = "Former member";
/// What stands behind the name a webhook's post came under.
const WEBHOOK: &str = " (webhook)";
/// Kinds of message that give a row: default, reply, slash command, context menu.
const KEPT_KINDS: [u8; 4] = [TEXT, 19, 20, 23];
/// What the relay takes of a row (`archive_put`).
const MAX_REACTIONS: usize = 20;
const MAX_ATTACHMENTS: usize = 20;
const ATTACHMENT_NAME_CHARS: usize = 128;
const MIME_CHARS: usize = 64;
const MAX_ROLES: usize = 250;
const ROLE_NAME_CHARS: usize = 100;
/// `MAX_EMOJI_BYTES`.
const EMOJI_BYTES: usize = 32;
const BADGE_CHARS: usize = 32;
/// Discord's own limit on an emoji's name.
const EMOJI_NAME_BYTES: usize = 32;
/// More digits than a u64 has, so a run of digits stops being read here.
const ID_DIGITS: usize = 20;
/// Plain rows that say Message Content is off without asking anyone: fewer may just be quiet.
const BLANK_PAGE_PROVES: usize = 20;

/// What a token may turn into. Only what the relay is told of anyway belongs in here.
#[derive(Debug, Default, Clone)]
pub struct Names {
    /// Everyone read from `/members` this run, bots too, as they are shown.
    pub members: HashMap<u64, String>,
    /// Asked to be out, or deleted their account: no account, and no row of theirs.
    pub erased: HashSet<u64>,
    /// Lifted ban, or held while they link: no account, and their posts stay.
    pub held: HashSet<u64>,
    /// Those of both whose own doing it is, in deleting their account: that stops no ban.
    pub own_exit: HashSet<u64>,
    /// What people said of their rows, by author. Read only where anonymising needs it: with
    /// an id on a row, the relay goes by these itself.
    pub wishes: HashMap<u64, Vec<ArchiveWish>>,
    /// Ids at or past this were written since the member list began to be read.
    pub list_read: u64,
    /// Who joined since then, as they are shown: found by asking, by any of the walkers.
    pub late: Arc<RwLock<HashMap<u64, String>>>,
    /// Roles that come, as their badge reads.
    pub roles: HashMap<u64, String>,
    /// Channels that come and that anyone can see, by the name they have here. A public
    /// message must not say what a private channel or one left out is called.
    pub channels: HashMap<u64, String>,
    /// Emotes that come, by the name they have here.
    pub emotes: HashMap<u64, String>,
    pub anonymise: bool,
}

impl Names {
    pub fn excluded(&self, id: u64) -> bool {
        self.erased.contains(&id) || self.held.contains(&id)
    }

    /// Someone read from `/members`, whatever else becomes of them.
    pub fn add_member(&mut self, m: &Member) {
        if let Some(user) = &m.user {
            self.members
                .insert(user.id, shown_as(m.nick.as_deref(), user));
        }
    }

    /// A row of `AdminReply::MoveExcluded`. None: not an id, which the relay would not send.
    pub fn add_excluded(&mut self, dc_id: &str, own: bool, erase: bool) -> Option<()> {
        let id = dc_id.parse().ok()?;
        if own {
            self.own_exit.insert(id);
        }
        if erase {
            self.erased.insert(id);
        } else {
            self.held.insert(id);
        }
        Some(())
    }

    /// Someone found after the list was read. `who` in case Discord leaves `user` out.
    pub fn add_late(&self, m: &Member, who: &User) {
        let user = m.user.as_ref().unwrap_or(who);
        self.late
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(who.id, shown_as(m.nick.as_deref(), user));
    }

    /// The name of someone a member, however that came to be known.
    fn member(&self, id: u64) -> Option<String> {
        self.members.get(&id).cloned().or_else(|| {
            self.late
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
                .cloned()
        })
    }

    /// Would this row go in with no name on it?
    fn anonymises(&self, m: &Message) -> bool {
        self.anonymise
            && m.webhook_id.is_none()
            && !m.author.bot
            && self.member(m.author.id).is_none()
    }

    /// A wish of `author`'s reaches this row, as the relay's `verdict` has it.
    fn wished(&self, author: u64, channel: u64, id: u64) -> bool {
        self.wishes.get(&author).is_some_and(|list| {
            list.iter()
                .any(|w| (w.channel == 0 || w.channel == channel) && (w.low..=w.high).contains(&id))
        })
    }

    /// A row its author has hidden or deleted, which would go in with no name on it. There no
    /// wish could reach it any more, so it does not come, for a hide too: an anonymised row
    /// cannot be hidden from all but its author. `channel` is what a wish holds: a thread's
    /// parent, for a thread's rows.
    pub fn wished_away(&self, m: &Message, channel: u64) -> bool {
        self.anonymises(m) && self.wished(m.author.id, channel, m.id)
    }

    /// A row that does not come because of what its author asked. If a thread opens on it, the
    /// thread's name may be its words, and the relay never hears of the row to take them back.
    pub fn taken_back(&self, m: &Message, channel: u64) -> bool {
        self.wished_away(m, channel)
            || (m.webhook_id.is_none() && self.erased.contains(&m.author.id))
    }

    /// Who a thread may say started it, by the rule for a row's author: not an ex-member under
    /// anonymise, unless something of theirs covers it, of which the relay holds the id already
    /// and which only reaches the row by that id.
    pub fn thread_owner(&self, owner: u64, parent: u64, thread: u64) -> Option<u64> {
        (!self.anonymise
            || self.member(owner).is_some()
            || self.erased.contains(&owner)
            || self.wished(owner, parent, thread))
        .then_some(owner)
    }

    /// Worth asking Discord who wrote this: it is newer than the member list, so its author
    /// not being on that list says nothing yet.
    pub fn may_have_joined_since(&self, m: &Message) -> bool {
        KEPT_KINDS.contains(&m.kind)
            && m.id >= self.list_read
            && self.anonymises(m)
            && !self.erased.contains(&m.author.id)
    }

    /// Those a row names, by the same rule: a mention of a newcomer has no other way to be right,
    /// as a later delta does not read the row again. A bot goes by its name either way, and
    /// someone left out reads as unknown.
    pub fn mentioned_since<'a>(&'a self, m: &'a Message) -> impl Iterator<Item = &'a User> {
        let may = self.anonymise && KEPT_KINDS.contains(&m.kind) && m.id >= self.list_read;
        m.mentions
            .iter()
            .filter(move |u| may && !u.bot && !self.excluded(u.id) && self.member(u.id).is_none())
    }

    pub fn add_role(&mut self, id: u64, name: &str) {
        let badge = display_name(name);
        self.roles
            .insert(id, clip_chars(&badge, BADGE_CHARS).to_string());
    }
}

/// The name a member goes by: nick, else `global_name`, else `username`.
pub fn shown_as(nick: Option<&str>, user: &User) -> String {
    let wanted = nick.or(user.global_name.as_deref()).unwrap_or_default();
    let name = display_name(wanted);
    if !name.is_empty() {
        return name;
    }
    display_name(&user.username)
}

fn digits(s: &str) -> Option<(u64, usize)> {
    let len = s
        .bytes()
        .take(ID_DIGITS)
        .take_while(u8::is_ascii_digit)
        .count();
    if len == 0 {
        return None;
    }
    Some((s[..len].parse().ok()?, len))
}

/// A token's id and what closes it, from just past its opening.
fn id_then_close(s: &str) -> Option<(u64, usize)> {
    let (id, len) = digits(s)?;
    (s.as_bytes().get(len) == Some(&b'>')).then_some((id, len + 1))
}

/// One of Discord's tokens, once it is sure to be one.
enum Token<'a> {
    Member(u64),
    Role(u64),
    Channel(u64),
    Emoji(u64, &'a str),
    Time(String),
}

/// `name:id>`, the end of `<:name:id>` or `<a:name:id>`.
fn custom_emoji(s: &str) -> Option<(Token<'_>, usize)> {
    let len = s
        .bytes()
        .take(EMOJI_NAME_BYTES + 1)
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if len == 0 || len > EMOJI_NAME_BYTES || s.as_bytes().get(len) != Some(&b':') {
        return None;
    }
    let (id, end) = id_then_close(&s[len + 1..])?;
    Some((Token::Emoji(id, &s[..len]), len + 1 + end))
}

/// `123>` or `123:R>`, the end of `<t:123>` or `<t:123:R>`.
fn timestamp(s: &str) -> Option<(Token<'_>, usize)> {
    let (secs, len) = digits(s)?;
    let bytes = s.as_bytes();
    let end = match bytes.get(len)? {
        b'>' => len + 1,
        b':' if bytes.get(len + 1)?.is_ascii_alphabetic() && bytes.get(len + 2)? == &b'>' => {
            len + 3
        }
        _ => return None,
    };
    Some((Token::Time(model::iso_of(i64::try_from(secs).ok()?)?), end))
}

/// A token at the start of `s`, which starts with `<`, and how long it is. Reads only as far
/// as a token can go, so a text of nothing but false starts stays linear.
fn token(s: &str) -> Option<(Token<'_>, usize)> {
    let rest = &s[1..];
    let (tok, opening, end) = if let Some(after) = rest.strip_prefix("@&") {
        let (id, end) = id_then_close(after)?;
        (Token::Role(id), 3, end)
    } else if let Some(after) = rest.strip_prefix("@!") {
        let (id, end) = id_then_close(after)?;
        (Token::Member(id), 3, end)
    } else if let Some(after) = rest.strip_prefix('@') {
        let (id, end) = id_then_close(after)?;
        (Token::Member(id), 2, end)
    } else if let Some(after) = rest.strip_prefix('#') {
        let (id, end) = id_then_close(after)?;
        (Token::Channel(id), 2, end)
    } else if let Some(after) = rest.strip_prefix(':') {
        let (tok, end) = custom_emoji(after)?;
        (tok, 2, end)
    } else if let Some(after) = rest.strip_prefix("a:") {
        let (tok, end) = custom_emoji(after)?;
        (tok, 3, end)
    } else {
        let (tok, end) = timestamp(rest.strip_prefix("t:")?)?;
        (tok, 3, end)
    };
    Some((tok, opening + end))
}

/// Whether the `.` or `:` at `at` is what makes a bare address a link in the pane's Markdown:
/// `www.` anywhere in a word, as much as at its start, and a scheme's `://`.
fn makes_a_bare_link(name: &str, at: usize) -> bool {
    let (written, rest) = name.split_at(at);
    let www = written.as_bytes().rchunks(3).next();
    rest.starts_with("://")
        || (rest.starts_with('.') && www.is_some_and(|w| w.eq_ignore_ascii_case(b"www")))
}

/// A name going in a body, which the pane draws as Markdown: someone's nickname must not
/// become a link in another's row, or change how the rest of it is drawn. An `_` between two
/// letters does nothing there and stays as it is, so that `dan_d` can still be searched for.
fn push_name(name: &str, out: &mut String) {
    let mut before = None;
    let mut rest = name.char_indices().peekable();
    while let Some((at, c)) = rest.next() {
        let inert = c == '_'
            && before.is_some_and(char::is_alphanumeric)
            && rest.peek().is_some_and(|(_, next)| next.is_alphanumeric());
        let special = matches!(
            c,
            '\\' | '`' | '*' | '_' | '~' | '|' | '[' | ']' | '(' | ')' | '<' | '>'
        );
        // `@` too: `ceo@evil.xy` is a mailto link there (W1-37)
        if (special && !inert) || c == '@' || makes_a_bare_link(name, at) {
            out.push('\\');
        }
        out.push(c);
        before = Some(c);
    }
}

fn write_member(id: u64, names: &Names, mentions: &[User], out: &mut String) {
    out.push('@');
    if names.excluded(id) {
        out.push_str("unknown");
    } else if let Some(name) = names.member(id) {
        push_name(&name, out);
    } else {
        match mentions.iter().find(|u| u.id == id) {
            Some(u) if !names.anonymise || u.bot => push_name(&shown_as(None, u), out),
            Some(_) => out.push_str(FORMER_MEMBER),
            None => out.push_str("unknown"),
        }
    }
}

fn write_token(tok: Token, names: &Names, mentions: &[User], out: &mut String) {
    let or_unknown = |name: Option<&String>| name.map_or("unknown", |n| n.as_str()).to_string();
    match tok {
        Token::Member(id) => write_member(id, names, mentions, out),
        Token::Role(id) => {
            out.push_str("@&");
            push_name(&or_unknown(names.roles.get(&id)), out);
        }
        Token::Channel(id) => {
            out.push('#');
            push_name(&or_unknown(names.channels.get(&id)), out);
        }
        Token::Emoji(id, written) => {
            out.push(':');
            out.push_str(names.emotes.get(&id).map_or(written, |n| n.as_str()));
            out.push(':');
        }
        Token::Time(iso) => out.push_str(&iso),
    }
}

fn rewrite_words(part: &str, names: &Names, mentions: &[User], out: &mut String) {
    let mut from = 0;
    let mut at = 0;
    while let Some(found) = part[at..].find('<') {
        let start = at + found;
        match token(&part[start..]) {
            Some((tok, len)) => {
                out.push_str(&part[from..start]);
                write_token(tok, names, mentions, out);
                at = start + len;
                from = at;
            }
            None => at = start + 1,
        }
    }
    out.push_str(&part[from..]);
}

/// How long the code starting at `s`'s first byte is, as `CODE` in emote-rules.ts reads
/// it: fenced by ``` or ~~~ up to its close or the end, or inline on one line.
fn code_len(s: &str) -> Option<usize> {
    for fence in ["```", "~~~"] {
        if let Some(rest) = s.strip_prefix(fence) {
            return Some(rest.find(fence).map_or(s.len(), |end| end + 6));
        }
    }
    if let Some(rest) = s.strip_prefix("``") {
        let line = rest.find('\n').unwrap_or(rest.len());
        if let Some(end) = rest[..line].find("``") {
            return Some(end + 4);
        }
    }
    let rest = s.strip_prefix('`')?;
    let next = rest.find(['`', '\n'])?;
    (rest.as_bytes()[next] == b'`').then_some(next + 2)
}

/// `content` with its tokens turned to words. Code is left as it was written.
pub fn rewrite(content: &str, names: &Names, mentions: &[User]) -> String {
    let mut out = String::with_capacity(content.len());
    let mut from = 0;
    let mut at = 0;
    while let Some(found) = content[at..].find(['`', '~']) {
        let start = at + found;
        match code_len(&content[start..]) {
            Some(len) => {
                rewrite_words(&content[from..start], names, mentions, &mut out);
                out.push_str(&content[start..start + len]);
                at = start + len;
                from = at;
            }
            None => at = start + 1,
        }
    }
    rewrite_words(&content[from..], names, mentions, &mut out);
    out
}

/// A name going in a line such as `[attachment: name]`. It loses what could turn that line
/// into a link or a definition when the pane draws it.
pub fn label(raw: &str, max_chars: usize) -> String {
    let kept: String = raw
        .chars()
        .filter(|c| {
            !matches!(c, '[' | ']' | '(' | ')' | '<' | '>' | '\\' | '`') && !bad_name_char(*c)
        })
        .collect();
    let kept = clip_chars(kept.trim(), max_chars).trim();
    if kept.is_empty() {
        "unnamed".to_string()
    } else {
        kept.to_string()
    }
}

/// `label`, for a line of the body, which the pane draws as Markdown: an address in it is
/// words, not a link (W1-37). The file's own name and type keep `label`, since no Markdown
/// draws them.
fn label_line(raw: &str, max_chars: usize) -> String {
    let kept = label(raw, max_chars);
    let mut out = String::with_capacity(kept.len() + 4);
    for (at, c) in kept.char_indices() {
        if c == '@' || makes_a_bare_link(&kept, at) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn push_line(out: &mut String, line: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(line);
}

/// A message's text, whatever it was made of: at most `IMPORT_BODY_BYTES`.
fn body_of(m: &Message, names: &Names) -> String {
    let mut body = rewrite(&m.content, names, &m.mentions);
    if m.content.is_empty() {
        if let Some(embed) = m.embeds.first() {
            let mut text = rewrite(&embed.title, names, &m.mentions);
            let description = rewrite(&embed.description, names, &m.mentions);
            if !description.is_empty() {
                push_line(&mut text, &description);
            }
            push_line(&mut body, if text.is_empty() { "[embed]" } else { &text });
        }
    }
    for snapshot in &m.message_snapshots {
        push_line(&mut body, "[forwarded]");
        let text = rewrite(&snapshot.message.content, names, &snapshot.message.mentions);
        if !text.is_empty() {
            push_line(&mut body, &text);
        }
    }
    for a in &m.attachments {
        let name = label_line(&a.filename, ATTACHMENT_NAME_CHARS);
        push_line(&mut body, &format!("[attachment: {name}]"));
    }
    for s in &m.sticker_items {
        let name = label_line(&s.name, ATTACHMENT_NAME_CHARS);
        push_line(&mut body, &format!("[sticker: {name}]"));
    }
    if let Some(poll) = &m.poll {
        let question = label_line(&poll.question.text, ATTACHMENT_NAME_CHARS);
        push_line(&mut body, &format!("[poll: {question}]"));
    }
    body.truncate(clip_bytes(&body, IMPORT_BODY_BYTES).len());
    body
}

/// Who a row says wrote it. None: the row does not come.
fn author_of(m: &Message, names: &Names) -> Option<(Option<u64>, String)> {
    if m.webhook_id.is_some() {
        // Whoever has its address names each post, so it says what it is: a member's name would
        // stand there like the member's own
        let name = clip_chars(&display_name(&m.author.username), 64 - WEBHOOK.len()).to_string();
        return Some((
            None,
            if name.is_empty() {
                "Webhook".into()
            } else {
                name + WEBHOOK
            },
        ));
    }
    if names.erased.contains(&m.author.id) {
        return None;
    }
    if let Some(name) = names.member(m.author.id) {
        return Some((Some(m.author.id), name));
    }
    // Not in the list read this run, so they left or their account is gone. Done here,
    // before the row leaves this machine: the relay never holds that id or name.
    if names.anonymise && !m.author.bot {
        return Some((None, FORMER_MEMBER.to_string()));
    }
    let name = shown_as(None, &m.author);
    Some((
        Some(m.author.id),
        if name.is_empty() {
            "unknown".into()
        } else {
            name
        },
    ))
}

fn reactions_of(m: &Message, names: &Names) -> Vec<ImportReaction> {
    m.reactions
        .iter()
        .filter_map(|r| {
            let emoji = match r.emoji.id {
                Some(id) => match names.emotes.get(&id) {
                    Some(name) => format!(":{name}:"),
                    None => format!(":{}:", r.emoji.name),
                },
                None => r.emoji.name.clone(),
            };
            let emoji = clip_bytes(&emoji, EMOJI_BYTES);
            (!emoji.is_empty() && emoji != "::").then(|| ImportReaction {
                emoji: emoji.to_string(),
                count: r.count,
            })
        })
        .take(MAX_REACTIONS)
        .collect()
}

/// The row of one message. None: no row, and it still counts as read. A system message
/// gives none, nor does one by somebody whose posts must not come.
pub fn row_of(m: &Message, names: &Names, options: &ImportOptions) -> Option<ImportMessage> {
    if !KEPT_KINDS.contains(&m.kind) {
        return None;
    }
    let (author, author_name) = author_of(m, names)?;
    Some(ImportMessage {
        id: m.id,
        author,
        author_name,
        body: body_of(m, names),
        reply_to: (m.kind == 19)
            .then(|| m.message_reference.as_ref()?.message_id)
            .flatten(),
        pinned: options.pins && m.pinned,
        reactions: if options.reactions {
            reactions_of(m, names)
        } else {
            Vec::new()
        },
        attachments: m
            .attachments
            .iter()
            .take(MAX_ATTACHMENTS)
            .map(|a| ImportAttachment {
                id: a.id,
                name: label(&a.filename, ATTACHMENT_NAME_CHARS),
                bytes: a.size,
                mime: label(&a.content_type, MIME_CHARS),
            })
            .collect(),
    })
}

/// Whether the docs' silent failure has struck: without Message Content, every message
/// comes back with its text gone, and no error says so.
fn looks_blank(m: &Message) -> bool {
    m.kind == TEXT
        && !empty_of_itself(m)
        && m.content.is_empty()
        && m.attachments.is_empty()
        && m.embeds.is_empty()
        && m.sticker_items.is_empty()
        && m.message_snapshots.is_empty()
        && m.poll.is_none()
        && m.components.is_empty()
}

/// Holds no words with Message Content on too, so it says nothing either way: a Rich Presence
/// invite, or a bot's post with its embeds taken off.
fn empty_of_itself(m: &Message) -> bool {
    m.activity.is_some() || m.flags & SUPPRESS_EMBEDS != 0
}

fn plain_rows(page: &[Message]) -> usize {
    page.iter()
        .filter(|m| m.kind == TEXT && !empty_of_itself(m))
        .count()
}

/// Over 95% of a first page's plain messages hold nothing: otherwise an archive of blanks is
/// stored, with a cursor saying that part is done.
pub fn page_is_blank(page: &[Message]) -> bool {
    let blank = page.iter().filter(|m| looks_blank(m)).count();
    blank * 100 > plain_rows(page) * 95
}

/// A page that is blank has enough rows to say so alone. With fewer, ask Discord.
pub fn blank_page_proves_it(page: &[Message]) -> bool {
    plain_rows(page) >= BLANK_PAGE_PROVES
}

/// A member's row. None for a bot, someone still in Membership Screening, or someone left
/// out, of either kind: the relay never gets to skip them.
pub fn member_row(m: &Member, names: &Names) -> Option<ImportMember> {
    let user = m.user.as_ref()?;
    if user.id == 0 || user.bot || m.pending || names.excluded(user.id) {
        return None;
    }
    let shown = m.nick.as_deref().or(user.global_name.as_deref());
    let mut roles = m.roles.clone();
    roles.truncate(MAX_ROLES);
    Some(ImportMember {
        dc_id: user.id,
        username: user.username.clone(),
        shown_as: shown.map(display_name).unwrap_or_default(),
        joined_at: m.joined_at.as_deref().and_then(model::unix_of).unwrap_or(0),
        roles,
    })
}

/// A ban's row: the id and nothing else. None for someone left out, unless it is their own
/// doing: having deleted an account does not stop a ban, and the relay knows what to do.
pub fn ban_row(b: &Ban, names: &Names) -> Option<ImportBan> {
    let id = b.user.id;
    (id != 0 && (!names.excluded(id) || names.own_exit.contains(&id)))
        .then_some(ImportBan { dc_id: id })
}

/// A role's row. None for @everyone and for a bot's own role.
pub fn role_row(r: &Role, guild: u64) -> Option<ImportRole> {
    if r.id == guild || r.is_bots() {
        return None;
    }
    Some(ImportRole {
        dc_id: r.id,
        name: clip_chars(&r.name, ROLE_NAME_CHARS).to_string(),
        color: if r.colors.primary_color != 0 {
            r.colors.primary_color
        } else {
            r.color
        },
        position: r.position,
        hoist: r.hoist,
        permissions: r.permissions,
    })
}

#[cfg(test)]
mod tests;
