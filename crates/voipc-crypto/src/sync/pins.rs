//! An account's pins on a relay at protocol 21, as `AccountSync` runs them. One vault item
//! holds about 560 people, because the vault travels in one frame at sign-in. Past that a
//! named reader's key could be swapped at the next connect with nobody told, so the pins go
//! in pages `pins.N` outside that frame, and `item.pins` says which pages there are and the
//! generation each was last saved at.
//!
//! The rules that carry the security:
//!
//! - No pin decision and no key job before the pages are in (`pins_in`): an empty set of pins
//!   passes any key as new.
//! - A page missing, or older than this device saw or than the index says, is the same
//!   `VaultProblem` as any other item's, and nothing of the pins is saved over after it.
//! - A page goes before the index that names it. So an index never promises a generation
//!   no page holds, which would read as a rollback for good.
//! - Nothing is evicted. A pin that does not fit lasts this connection, and pins of people
//!   met only in open channels stop at half the room, so a relay naming strangers there
//!   cannot use up the room of people this person writes to.
//!
//! Chronological, so a new pin dirties only the newest page. A new pin goes out at most once
//! per `SAVE_EVERY_MS` and at sign-out, since people come one at a time and a save per person
//! is quadratic in the upload: a crash loses those people, who are simply new again.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use voipc_protocol::messages::{AccountReply, AccountRequest, ClientMessage};
use voipc_protocol::types::{VaultBlob, PIN_PAGES, VAULT_PAGES_SINCE};

use super::{ask, AccountSync, Event, LOST_AFTER_TICKS, SLOW_DOWN};
use crate::account::{Item, PinCheck, Pins, VaultError, ITEM_PINS};

type Id = [u8; 16];

/// `item.pins` as an index. An older build leaves such an item alone.
pub(super) const PIN_INDEX_FORMAT: u16 = 2;
const SAVE_EVERY_MS: u64 = 300_000;
/// What a page holds, under the relay's 48 KiB an item with room for its sealing.
const PAGE_BYTES: usize = 47 * 1024;
/// One person's pin at most, in bytes. A relay chooses names, and one this long stays in memory.
const PIN_MOST_BYTES: usize = 256;
const OPEN_PAGES: usize = PIN_PAGES as usize / 2;
/// Replies held for the pages: more than the asks that bring them, only from a relay.
const HELD_MOST: usize = 1024;
/// Ticks of about two seconds the pages may stay out before the person is told: all 56 take
/// about 22 s on 1 Mbit.
const PAGES_SAID_AFTER_TICKS: u32 = 15;

/// What `item.pins` holds on such a relay.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PinIndex {
    /// Each page's generation, by its number.
    pages: Vec<u64>,
}

impl PinIndex {
    pub(super) fn from_bytes(bytes: &[u8]) -> Option<PinIndex> {
        let index: PinIndex = postcard::from_bytes(bytes).ok()?;
        (index.pages.len() <= PIN_PAGES as usize).then_some(index)
    }
}

/// One page as this device holds it.
#[derive(Default, Clone)]
struct Page {
    gen: u64,
    /// The relay's compare-and-set number.
    version: i64,
    bytes: usize,
    /// Holds something the relay does not.
    dirty: bool,
    /// The generation of the write out: one at a time.
    writing: Option<u64>,
}

#[derive(Default, Clone)]
pub(super) struct PinBook {
    pub(super) paged: bool,
    /// What `item.pins` said, once it is an index.
    index: Option<PinIndex>,
    pages: Vec<Page>,
    page_of: HashMap<Id, u16>,
    /// Pins on no page, with the bytes of their names: new, or past their half.
    unplaced: BTreeMap<Id, usize>,
    /// People who keep the half open channels cannot fill: direct conversations, gated
    /// channels, whoever was verified.
    reserved: HashSet<Id>,
    to_read: VecDeque<u16>,
    asked: Option<u16>,
    idle: u32,
    /// Ticks since this connection began waiting for pages.
    out_ticks: u32,
    /// Read so far: taken in together, lowest first, so what was pinned last wins however
    /// the answers came.
    read: BTreeMap<u16, Pins>,
    /// Pins already in hand, which a page that disagrees is a change to.
    warn_on_read: bool,
    held: Vec<AccountReply>,
    /// Holds the old single item, for pages.
    fold: bool,
    index_due: bool,
    /// Refused for now: goes again at the next tick.
    retry: bool,
    /// The relay has no more room: nothing more this connection.
    full: bool,
    saved_at: u64,
}

impl PinBook {
    /// What `item.pins` said at sign-in.
    pub(super) fn reading(index: Option<PinIndex>) -> PinBook {
        PinBook {
            index,
            ..PinBook::default()
        }
    }

    fn settled(&self) -> bool {
        self.asked.is_none()
            && self.to_read.is_empty()
            && self.pages.iter().all(|p| p.writing.is_none())
    }

    pub(super) fn index_bytes(&self) -> Vec<u8> {
        let mut pages: Vec<u64> = self.pages.iter().map(|p| p.gen).collect();
        while pages.last() == Some(&0) {
            pages.pop();
        }
        postcard::to_allocvec(&PinIndex { pages }).expect("an index encodes")
    }

    fn page_mut(&mut self, n: u16) -> &mut Page {
        let at = n as usize;
        if self.pages.len() <= at {
            self.pages.resize(at + 1, Page::default());
        }
        &mut self.pages[at]
    }

    fn taken_in(&mut self, page: &Pins, n: u16) {
        for account in page.accounts() {
            self.page_of.insert(*account, n);
            self.unplaced.remove(account);
        }
    }
}

/// What one connection of an account hands the next: every page, and the pins not saved yet.
pub struct KeptPins {
    pins: Pins,
    book: PinBook,
}

fn page_name(n: u16) -> String {
    format!("pins.{n}")
}

fn page_number(k: &str) -> Option<u16> {
    k.strip_prefix("pins.")?
        .parse()
        .ok()
        .filter(|n| *n < PIN_PAGES)
}

fn slowed_down(reason: &str) -> bool {
    reason.contains(SLOW_DOWN)
}

impl AccountSync {
    /// The relay's protocol. At an older one the old single item stays, and an index there
    /// is pins truly out of reach: the pages are there, and that relay cannot hand them over.
    pub(super) fn pins_on_protocol(&mut self, proto: u32) {
        if proto < VAULT_PAGES_SINCE {
            if self.book.index.is_some() {
                self.pins_problem("hidden");
            }
            return;
        }
        if self.book.paged {
            return;
        }
        self.book.paged = true;
        self.book.saved_at = crate::time::now_millis();
        // And any page this device saw that no index names: saved in a moment that lost the
        // index's write, or a page a relay would rather it forgot
        let listed = self.book.index.as_ref().map_or(0, |i| i.pages.len());
        let seen = self
            .gens
            .keys()
            .filter_map(|k| page_number(k))
            .max()
            .map_or(0, |n| n as usize + 1);
        self.book.to_read = (0..listed.max(seen) as u16).collect();
        if self.book.index.is_none() && !self.pins.is_empty() {
            self.book.fold = true;
            let names = self.pins.name_bytes();
            let accounts: Vec<Id> = self.pins.accounts().copied().collect();
            for a in accounts {
                let bytes = names.get(&a).copied().unwrap_or(0);
                self.book.unplaced.insert(a, bytes);
            }
        }
    }

    /// Whether the pages are in: no pin decision and no key job runs before they are.
    pub fn pins_in(&self) -> bool {
        !self.book.paged
            || (self.book.asked.is_none()
                && self.book.to_read.is_empty()
                && self.book.read.is_empty())
    }

    /// What goes first after sign-in: the pages, or the old item's pins as pages.
    pub fn pins_first(&mut self) -> Vec<ClientMessage> {
        let asks = self.ask_next_page();
        if asks.is_empty() && std::mem::take(&mut self.book.fold) {
            return self.flush_pins();
        }
        asks
    }

    /// Takes over what an earlier connection of this account kept, before `pins_first`. Of
    /// the pages only those whose generation moved are read again.
    pub fn adopt_pins(&mut self, kept: KeptPins) {
        let Some(index) = self.book.index.clone().filter(|_| self.book.paged) else {
            return;
        };
        let KeptPins { pins, mut book } = kept;
        for page in &mut book.pages {
            if page.writing.take().is_some() {
                page.dirty = true;
            }
        }
        book.to_read = (0..index.pages.len())
            .filter(|n| index.pages[*n] > book.pages.get(*n).map_or(0, |p| p.gen))
            .map(|n| n as u16)
            .collect();
        // A page saved in a moment that lost its index's write
        book.index_due = book
            .pages
            .iter()
            .enumerate()
            .any(|(n, p)| p.gen > index.pages.get(n).copied().unwrap_or(0));
        book.index = Some(index);
        book.paged = true;
        book.asked = None;
        book.idle = 0;
        book.out_ticks = 0;
        book.read.clear();
        book.held.clear();
        book.warn_on_read = true;
        book.retry = false;
        book.full = false;
        self.pins = pins;
        self.book = book;
    }

    /// What this connection hands the next, if it is on pages.
    pub fn keep_pins(&self) -> Option<KeptPins> {
        self.book.paged.then(|| KeptPins {
            pins: self.pins.clone(),
            book: self.book.clone(),
        })
    }

    fn ask_next_page(&mut self) -> Vec<ClientMessage> {
        if self.book.asked.is_some() {
            return Vec::new();
        }
        let Some(n) = self.book.to_read.pop_front() else {
            return Vec::new();
        };
        self.book.asked = Some(n);
        self.book.idle = 0;
        vec![ask(AccountRequest::VaultPage { k: page_name(n) })]
    }

    /// A reply that decides pins, while the pages are out: `true` if it waits for them.
    pub(super) fn holds_for_pages(&mut self, reply: &AccountReply) -> bool {
        let decides = matches!(
            reply,
            AccountReply::LogKeysFound { .. } | AccountReply::LogMembersFound { .. }
        );
        if !decides || self.pins_in() {
            return false;
        }
        if self.book.held.len() >= HELD_MOST {
            self.book.held.remove(0);
        }
        self.book.held.push(reply.clone());
        true
    }

    /// Told once: pins that are out of use stay so for this connection, and nothing goes over them.
    pub(super) fn pins_problem(&mut self, problem: &'static str) {
        self.dirty.remove(ITEM_PINS);
        if self.read_only.insert(ITEM_PINS) {
            self.later.push(Event::VaultProblem {
                item: ITEM_PINS,
                problem,
            });
        }
    }

    /// `VaultPageFound`: a page, or none.
    pub(super) fn on_pin_page(
        &mut self,
        k: &str,
        blob: Option<&VaultBlob>,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        let Some(n) = page_number(k).filter(|n| self.book.asked == Some(*n)) else {
            return;
        };
        self.book.asked = None;
        let seen = self.gens.get(k).copied().unwrap_or(0);
        let listed = self
            .book
            .index
            .as_ref()
            .and_then(|i| i.pages.get(n as usize).copied())
            .unwrap_or(0);
        let known = self.book.pages.get(n as usize).map_or(0, |p| p.gen);
        let expect = seen.max(listed).max(known);
        match blob {
            None if expect == 0 => {}
            None => self.pins_problem("missing"),
            Some(b) => match self.vault.open_item(std::slice::from_ref(b), k) {
                Ok(item) => match Pins::from_bytes(&item.payload) {
                    Some(pins) => {
                        // What it holds is still of use for checking, as at `start`: only
                        // nothing goes over it
                        self.book.read.insert(n, pins);
                        let page = self.book.page_mut(n);
                        page.version = b.version;
                        page.bytes = item.payload.len();
                        if item.gen < expect {
                            self.pins_problem("older");
                        } else {
                            self.book.index_due |= item.gen > listed;
                            self.book.page_mut(n).gen = item.gen;
                            self.gens.insert(k.to_string(), item.gen);
                            self.memory_changed = true;
                        }
                    }
                    None => self.pins_problem("unreadable"),
                },
                Err(VaultError::Newer) => self.pins_problem("newer"),
                Err(_) => self.pins_problem("unreadable"),
            },
        }
        self.pages_go_on(out, events);
    }

    /// `VaultPage` was refused.
    pub(super) fn on_page_refused(
        &mut self,
        reason: &str,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        let Some(n) = self.book.asked.take() else {
            return;
        };
        if slowed_down(reason) {
            self.book.to_read.push_front(n);
            return;
        }
        self.pins_problem("missing");
        self.pages_go_on(out, events);
    }

    fn pages_go_on(&mut self, out: &mut Vec<ClientMessage>, events: &mut Vec<Event>) {
        out.extend(self.ask_next_page());
        if self.book.asked.is_some() {
            return;
        }
        let warn = self.book.warn_on_read;
        for (n, page) in std::mem::take(&mut self.book.read) {
            self.book.taken_in(&page, n);
            let changed = self.pins.merge(page);
            if warn {
                self.later
                    .extend(
                        changed
                            .into_iter()
                            .map(|(account, name)| Event::IdentityChanged {
                                account,
                                name,
                                replaced: false,
                            }),
                    );
            }
        }
        self.book.warn_on_read = true;
        // What waited for them, in the order it came
        for reply in std::mem::take(&mut self.book.held) {
            if let Some((send, more)) = self.on_reply(&reply) {
                out.extend(send);
                events.extend(more);
            }
        }
        if std::mem::take(&mut self.book.fold) {
            out.extend(self.flush_pins());
        }
        out.extend(self.save_index_when_settled());
        out.extend(self.flush());
        out.extend(self.answer());
        out.extend(self.advance_waiting());
    }

    /// While the pages are out, every couple of seconds: one lost or refused for now goes again.
    /// A relay can go on not answering for as long as it likes, and nothing pairwise goes
    /// meanwhile, so the person is told once. Nothing is out of use yet: the pages may come.
    pub(super) fn pins_wait_tick(&mut self) -> Vec<ClientMessage> {
        self.book.out_ticks += 1;
        if self.book.out_ticks == PAGES_SAID_AFTER_TICKS {
            self.later.push(Event::VaultProblem {
                item: ITEM_PINS,
                problem: "withheld",
            });
        }
        if let Some(n) = self.book.asked {
            self.book.idle += 1;
            if self.book.idle < LOST_AFTER_TICKS {
                return Vec::new();
            }
            self.book.asked = None;
            self.book.to_read.push_front(n);
        }
        self.ask_next_page()
    }

    /// `check_peer`'s answer, on pages. A warned change goes at once: a crash must not lose
    /// the one thing that says it was told. A new pin waits for the next save.
    pub(super) fn pin_noted(
        &mut self,
        account: &Id,
        name_bytes: usize,
        name_was: Option<Id>,
        check: PinCheck,
    ) -> Vec<ClientMessage> {
        if check == PinCheck::Same {
            return Vec::new();
        }
        let mut touched = vec![*account];
        // A name that moved leaves the page of whose it was
        touched.extend(name_was.filter(|was| was != account));
        for a in touched {
            if let Some(n) = self.book.page_of.get(&a).copied() {
                self.book.page_mut(n).dirty = true;
            }
        }
        if !self.book.page_of.contains_key(account) {
            self.book.unplaced.insert(*account, name_bytes);
        }
        if check.warns() {
            return self.flush_pins();
        }
        Vec::new()
    }

    /// This person's pin keeps the half open channels cannot fill.
    pub fn reserve_pin(&mut self, account: Id) {
        self.book.reserved.insert(account);
    }

    /// The person verified them: kept, and now.
    pub fn verified_pin(&mut self, account: Id) -> Vec<ClientMessage> {
        self.reserve_pin(account);
        self.flush_pins()
    }

    /// Every couple of seconds, once the pages are in.
    pub(super) fn pins_tick(&mut self, now: u64) -> Vec<ClientMessage> {
        if !self.book.paged {
            return Vec::new();
        }
        let waiting = !self.book.unplaced.is_empty() || self.book.pages.iter().any(|p| p.dirty);
        let due = now.saturating_sub(self.book.saved_at) >= SAVE_EVERY_MS;
        if self.book.retry || (waiting && due) {
            return self.flush_pins();
        }
        self.save_index_when_settled()
    }

    /// New pins onto their pages, and every page with news out. At sign-out too.
    pub fn flush_pins(&mut self) -> Vec<ClientMessage> {
        if !self.book.paged
            || !self.pins_in()
            || self.book.full
            || self.read_only.contains(ITEM_PINS)
        {
            return Vec::new();
        }
        self.book.saved_at = crate::time::now_millis();
        self.book.retry = false;
        self.place_new();
        let mut out = self.write_pages();
        out.extend(self.save_index_when_settled());
        out
    }

    /// Whether anything of the pins is still on its way. A sign-out waits a moment for this.
    pub fn pins_saved(&self) -> bool {
        !self.book.paged
            || (self.book.settled() && !self.book.index_due && !self.saving.contains(ITEM_PINS))
    }

    /// Those with a claim on the reserved half first. Whoever does not fit lasts this
    /// connection, and gets another look at the next save: they may have a claim by then.
    fn place_new(&mut self) {
        let book = &mut self.book;
        let (first, then): (Vec<_>, Vec<_>) = book
            .unplaced
            .iter()
            .map(|(a, bytes)| (*a, *bytes))
            .partition(|(a, _)| book.reserved.contains(a));
        for (account, name_bytes) in first.into_iter().chain(then) {
            let Some(key) = self.pins.get(&account) else {
                book.unplaced.remove(&account);
                continue;
            };
            let size = 16 + 1 + key.len() + 1 + name_bytes + 16;
            if size > PIN_MOST_BYTES {
                continue;
            }
            let limit = if book.reserved.contains(&account) {
                PIN_PAGES as usize
            } else {
                OPEN_PAGES
            };
            let n = match book.pages.last() {
                Some(p) if p.bytes + size <= PAGE_BYTES => book.pages.len() - 1,
                _ => book.pages.len(),
            };
            if n >= limit {
                continue;
            }
            let page = book.page_mut(n as u16);
            page.bytes += size;
            page.dirty = true;
            book.page_of.insert(account, n as u16);
            book.unplaced.remove(&account);
        }
    }

    /// Every page with news, each one write at a time. A page that came to too much, from two
    /// devices filling it at once, hands what is over to the next save.
    fn write_pages(&mut self) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        for at in 0..self.book.pages.len() {
            let page = &self.book.pages[at];
            if !page.dirty || page.writing.is_some() {
                continue;
            }
            let n = at as u16;
            let k = page_name(n);
            let page_of = &self.book.page_of;
            let (part, over) = self.pins.part(|a| page_of.get(a) == Some(&n), PAGE_BYTES);
            for account in over {
                self.book.page_of.remove(&account);
                self.book.unplaced.insert(account, 0);
            }
            let bytes = part.to_bytes();
            let gen = self
                .gens
                .get(&k)
                .copied()
                .unwrap_or(0)
                .max(self.book.pages[at].gen)
                + 1;
            let blob = self.vault.seal_item(&k, gen, &bytes);
            let page = &mut self.book.pages[at];
            page.dirty = false;
            page.writing = Some(gen);
            page.bytes = bytes.len();
            out.push(ask(AccountRequest::VaultPut {
                k,
                v: blob.v,
                expect: page.version,
            }));
        }
        out
    }

    /// The index, once no page is out: it may promise only what the pages hold.
    fn save_index_when_settled(&mut self) -> Vec<ClientMessage> {
        if !self.book.paged || !self.book.index_due || !self.book.settled() {
            return Vec::new();
        }
        self.book.index_due = false;
        self.save(ITEM_PINS)
    }

    /// `VaultStored` for a page.
    pub(super) fn on_page_stored(&mut self, k: &str, version: i64) -> Vec<ClientMessage> {
        let Some(n) = page_number(k) else {
            return Vec::new();
        };
        let page = self.book.page_mut(n);
        page.version = version;
        if let Some(gen) = page.writing.take() {
            page.gen = gen;
            self.gens.insert(k.to_string(), gen);
            self.memory_changed = true;
            self.book.index_due = true;
        }
        let mut out = if self.book.full || self.read_only.contains(ITEM_PINS) {
            Vec::new()
        } else {
            self.write_pages()
        };
        out.extend(self.save_index_when_settled());
        out
    }

    /// `VaultConflict` for a page: another device wrote it first, and pins join.
    pub(super) fn on_page_conflict(
        &mut self,
        k: &str,
        theirs: Option<&VaultBlob>,
    ) -> Vec<ClientMessage> {
        let Some(n) = page_number(k) else {
            return Vec::new();
        };
        self.book.page_mut(n).writing = None;
        let seen = self
            .gens
            .get(k)
            .copied()
            .unwrap_or(0)
            .max(self.book.page_mut(n).gen);
        match theirs {
            None if seen > 0 => self.pins_problem("missing"),
            None => {
                let page = self.book.page_mut(n);
                page.version = 0;
                page.dirty = true;
            }
            Some(b) => match self.vault.open_item(std::slice::from_ref(b), k) {
                Ok(item) if item.gen < seen => self.pins_problem("older"),
                Ok(item) => match Pins::from_bytes(&item.payload) {
                    Some(pins) => {
                        self.book.taken_in(&pins, n);
                        for (account, name) in self.pins.merge(pins) {
                            self.later.push(Event::IdentityChanged {
                                account,
                                name,
                                replaced: false,
                            });
                        }
                        self.gens.insert(k.to_string(), item.gen);
                        self.memory_changed = true;
                        let page = self.book.page_mut(n);
                        page.gen = item.gen;
                        page.version = b.version;
                        page.dirty = true;
                    }
                    None => self.pins_problem("unreadable"),
                },
                Err(VaultError::Newer) => self.pins_problem("newer"),
                Err(_) => self.pins_problem("unreadable"),
            },
        }
        let mut out = if self.read_only.contains(ITEM_PINS) {
            Vec::new()
        } else {
            self.write_pages()
        };
        out.extend(self.save_index_when_settled());
        out
    }

    /// `VaultConflict` for `item.pins` itself. An index: the pages that moved are read, and
    /// joined. The old single item, from a device that has not moved yet: joined as it is.
    pub(super) fn on_pins_conflict(&mut self, item: Item) {
        if item.format == PIN_INDEX_FORMAT {
            let Some(index) = PinIndex::from_bytes(&item.payload).filter(|_| self.book.paged)
            else {
                let problem = if self.book.paged {
                    "unreadable"
                } else {
                    "hidden"
                };
                self.pins_problem(problem);
                return;
            };
            for (n, gen) in index.pages.iter().enumerate() {
                let known = self.book.pages.get(n).map_or(0, |p| p.gen);
                if *gen > known {
                    self.book.to_read.push_back(n as u16);
                }
            }
            self.book.index = Some(index);
            self.book.index_due = true;
            return;
        }
        let Some(theirs) = Pins::from_bytes(&item.payload) else {
            return;
        };
        for (account, name) in self.pins.merge(theirs) {
            self.later.push(Event::IdentityChanged {
                account,
                name,
                replaced: false,
            });
        }
        if self.book.paged {
            let names = self.pins.name_bytes();
            let accounts: Vec<Id> = self.pins.accounts().copied().collect();
            for a in accounts {
                if !self.book.page_of.contains_key(&a) {
                    let bytes = names.get(&a).copied().unwrap_or(0);
                    self.book.unplaced.insert(a, bytes);
                }
            }
            self.book.index_due = true;
        } else {
            self.dirty.insert(ITEM_PINS);
        }
    }

    /// A write was refused: for now, it goes again; otherwise the relay has no room, and is
    /// not asked again this connection.
    pub(super) fn pin_write_refused(&mut self, reason: &str) {
        if !self.book.paged {
            return;
        }
        let mut ours = false;
        for page in &mut self.book.pages {
            if page.writing.take().is_some() {
                page.dirty = true;
                ours = true;
            }
        }
        if slowed_down(reason) {
            self.book.retry = true;
            self.book.index_due = true;
        } else if ours {
            self.book.full = true;
        }
    }

    /// After a conflict on the index: the pages that moved, and then the index again.
    pub(super) fn pins_read_more(&mut self) -> Vec<ClientMessage> {
        let mut out = self.ask_next_page();
        out.extend(self.save_index_when_settled());
        out
    }
}

#[cfg(test)]
mod tests;
