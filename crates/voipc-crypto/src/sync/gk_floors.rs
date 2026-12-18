//! The group key's floors and counters in an account's vault (docs/GROUP-KEY.md §5.7, §5.11),
//! as `AccountSync` runs them on a relay that keeps group keys.
//!
//! - `item.gk_floors`, in the sign-in frame, is the index: each page's generation.
//! - Pages `gkf.N` (N < 16) hold each stored group's rollback floor and names floor, with the
//!   time this account last used the group. Only `c:` groups: memory-only ones never reach the
//!   vault (§5.12).
//! - Pages `gkc.N` (N < 32) hold per account the highest seat-key counter seen, with its
//!   endorsement's `made`, and when this account first saw that account's pin
//!   (`pinned_since`). `account::Pins` keeps no times, and older apps still read its format.
//!
//! The rules that carry the security are the pins' (`sync::pins`):
//!
//! - Nothing is answered before the pages are in (`Pending`), for any group, voice rooms
//!   too: "not read yet" must never pass for "never seen".
//! - A page missing, or older than this device saw or than the index says, is a
//!   `VaultProblem`, and nothing here is saved over after it. What it holds is still used.
//!   A later connection of the same process reads it again and says so again.
//! - A page goes before the index that names it.
//!
//! Unlike the pins, rows leave the pages when they are full: the group used least recently,
//! the account whose counter is oldest. Like a pin that does not fit, such a row lasts this
//! connection in memory. A device that lost a floor falls back to the rule for no floor
//! (§5.7).
//!
//! Two devices merge per group: `Floor::merge`, and for names floors the later generation,
//! then the higher `(epoch, join)`. Counters keep the higher `n`, and of one `n` the `made` of
//! the vault-seat rotation (0x01) that raised it once that is seen, else the earliest
//! (`Counter`). A pin time belongs to one pin: of the same pin the earliest, else the later.
//!
//! Pin times: every pin the account holds is timed once the pages are in (`pins_held`), so a
//! pin met before group keys is checked from the first sign-in on. A pin made or changed
//! later is timed then (`pin_seen`). No pin time is earlier than the newest header this
//! account took, less a header clock's slack, so a clock running behind cannot date a pin
//! before it was the pin.
//!
//! A floor moving to a new generation is saved at once; anything else at most once a minute.
//! Times are unix seconds, as in headers.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, VecDeque};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use voipc_protocol::messages::{AccountRequest, ClientMessage};
use voipc_protocol::types::VaultBlob;

use super::{ask, Event, LOST_AFTER_TICKS, SLOW_DOWN};
use crate::account::{Vault, VaultError};
use crate::group_key::{
    tag, valid_group_id, Floor, NamesFloor, PinThen, Seen, CLOCK_SLACK, RECENT_GENS,
};

type Id = [u8; 16];
/// Rows by age, the oldest on top.
type Oldest<K> = BinaryHeap<Reverse<(u64, K)>>;

/// The index of the pages, in the main vault.
pub const ITEM_GK_FLOORS: &str = "item.gk_floors";
pub const FLOOR_PAGES: u16 = 16;
pub const COUNTER_PAGES: u16 = 32;
const FLOOR_PREFIX: &str = "gkf.";
const COUNTER_PREFIX: &str = "gkc.";
const INDEX_FORMAT: u16 = 1;
/// What a page holds, under the relay's 48 KiB an item with room for its sealing.
const PAGE_BYTES: usize = 47 * 1024;
/// A page's row count as postcard writes it, at most.
const LIST_BYTES: usize = 3;
/// Saves that are not a new generation wait this long.
const SAVE_EVERY: u64 = 60;
/// A group's last use is written again only when it moved by this much.
const TOUCH_EVERY: u64 = 24 * 60 * 60;
/// Ticks of about two seconds the pages may stay out before the person is told.
const PAGES_SAID_AFTER_TICKS: u32 = 15;

/// A group's rollback floor and names floor.
pub type FloorPair = (Floor, Option<NamesFloor>);

/// The pages are not all in yet (or, for pin times, the pins not yet timed): an empty book
/// would pass an old seat or a swapped key as never seen. The host takes no header that
/// needs the answer, in any group, until it comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pending;

/// What `item.gk_floors` holds.
#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GkIndex {
    pub format: u16,
    /// Each `gkf.N` page's generation, by its number.
    pub floor_pages: Vec<u64>,
    /// Each `gkc.N` page's generation.
    pub counter_pages: Vec<u64>,
}

impl GkIndex {
    /// The index, or the problem it is.
    pub fn from_bytes(bytes: &[u8]) -> Result<GkIndex, &'static str> {
        let (format, _) = postcard::take_from_bytes::<u16>(bytes).map_err(|_| "unreadable")?;
        if format > INDEX_FORMAT {
            return Err("newer");
        }
        let index: GkIndex = postcard::from_bytes(bytes).map_err(|_| "unreadable")?;
        let fits = index.format == INDEX_FORMAT
            && index.floor_pages.len() <= FLOOR_PAGES as usize
            && index.counter_pages.len() <= COUNTER_PAGES as usize;
        fits.then_some(index).ok_or("unreadable")
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("an index encodes")
    }
}

/// One stored group, as a `gkf.N` page holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloorRow {
    pub group: String,
    pub floor: Floor,
    pub names: Option<NamesFloor>,
    pub last_used: u64,
}

/// The highest seat-key counter seen for an account (P3 finding 5): its `n`, and the `made`
/// of the vault-seat rotation (0x01) that raised it, where this device saw that endorsement
/// (`rotation`). A connection or desktop pair (0x02, 0x03) is made under an existing `n`,
/// after its rotation: its `made` stands in only until the rotation's own is seen, and never
/// moves one that is. Neither the earliest `made` under `n` (a device with a slow clock would
/// fail others' folds) nor the latest (every connection would push it on, and rule 8 would
/// never flag) is the rotation's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counter {
    pub n: u32,
    pub made: u64,
    pub rotation: bool,
}

impl Counter {
    pub fn seen(&self) -> Seen {
        Seen {
            n: self.n,
            made: self.made,
        }
    }
}

/// One account, as a `gkc.N` page holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterRow {
    pub account: Id,
    /// The highest seat-key counter seen (`Counter`).
    pub counter: Option<Counter>,
    /// When this account first saw the account's pin, with `tag` of that pin's `IK`: a time
    /// says nothing of another pin.
    pub pin: Option<(u64, [u8; 8])>,
}

/// The higher of two floor pairs: the local and the vault floor, or two devices'.
pub fn higher(a: &FloorPair, b: &FloorPair) -> FloorPair {
    let floor = Floor::merge(&a.0, &b.0);
    let names = match (a.1, b.1) {
        (Some(x), Some(y)) => Some(later_names(x, y, &floor)),
        (x, None) => x,
        (None, y) => y,
    };
    (floor, names)
}

/// The later generation by its `gen_time` in the merged floor, then the higher `(epoch, join)`.
fn later_names(x: NamesFloor, y: NamesFloor, floor: &Floor) -> NamesFloor {
    if x.gen == y.gen {
        return if (y.epoch, y.join) > (x.epoch, x.join) {
            y
        } else {
            x
        };
    }
    let at = |g: [u8; 16]| floor.gens.iter().find(|(id, _)| *id == g).map(|(_, t)| *t);
    if (at(y.gen), y.time) > (at(x.gen), x.time) {
        y
    } else {
        x
    }
}

/// Only stored groups reach the vault.
fn is_stored(group: &str) -> bool {
    group.starts_with("c:") && valid_group_id(group)
}

/// The higher `n`; of one `n`, the rotation's `made` over a pair's, else the earlier of two
/// alike. The same whichever is which.
pub fn higher_counter(a: Option<Counter>, b: Option<Counter>) -> Option<Counter> {
    match (a, b) {
        (Some(x), Some(y)) if x.n == y.n => Some(match (x.rotation, y.rotation) {
            (true, false) => x,
            (false, true) => y,
            _ => Counter {
                made: x.made.min(y.made),
                ..x
            },
        }),
        (Some(x), Some(y)) => Some(if x.n > y.n { x } else { y }),
        (x, None) => x,
        (None, y) => y,
    }
}

fn merged_pin(a: Option<(u64, [u8; 8])>, b: Option<(u64, [u8; 8])>) -> Option<(u64, [u8; 8])> {
    match (a, b) {
        (Some(x), Some(y)) if x.1 == y.1 => Some((x.0.min(y.0), x.1)),
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// What both kinds of row have in common.
trait Row: Clone + PartialEq + Serialize + DeserializeOwned {
    type Key: Ord + Clone;
    fn key(&self) -> Self::Key;
    /// Ours and theirs as one, the same whichever is which.
    fn merged(&self, theirs: &Self) -> Self;
    /// The lowest drops first once every page is full.
    fn age(&self) -> u64;
    /// What a page may hold.
    fn valid(&self) -> bool;
}

impl Row for FloorRow {
    type Key = String;

    fn key(&self) -> String {
        self.group.clone()
    }

    fn merged(&self, theirs: &FloorRow) -> FloorRow {
        let (floor, names) = higher(
            &(self.floor.clone(), self.names),
            &(theirs.floor.clone(), theirs.names),
        );
        FloorRow {
            group: self.group.clone(),
            floor,
            names,
            last_used: self.last_used.max(theirs.last_used),
        }
    }

    fn age(&self) -> u64 {
        self.last_used
    }

    fn valid(&self) -> bool {
        is_stored(&self.group) && self.floor.gens.len() <= RECENT_GENS
    }
}

impl Row for CounterRow {
    type Key = Id;

    fn key(&self) -> Id {
        self.account
    }

    fn merged(&self, theirs: &CounterRow) -> CounterRow {
        CounterRow {
            account: self.account,
            counter: higher_counter(self.counter, theirs.counter),
            pin: merged_pin(self.pin, theirs.pin),
        }
    }

    /// The counter's `made`; with no counter, the pin's time.
    fn age(&self) -> u64 {
        self.counter
            .map(|c| c.made)
            .or(self.pin.map(|(since, _)| since))
            .unwrap_or(0)
    }

    fn valid(&self) -> bool {
        self.counter.is_some() || self.pin.is_some()
    }
}

fn row_size<R: Row>(row: &R) -> usize {
    postcard::to_allocvec(row).expect("a row encodes").len()
}

#[derive(Clone)]
struct Held<R> {
    row: R,
    size: usize,
    page: Option<u16>,
}

/// One page as this device holds it.
#[derive(Clone)]
struct Page {
    gen: u64,
    /// The relay's compare-and-set number.
    version: i64,
    /// What it comes to written, at most.
    bytes: usize,
    /// Holds something the relay does not.
    dirty: bool,
    /// A save wanted it out while a write was in flight: it goes when that settles.
    owed: bool,
    /// The generation of the write out: one at a time.
    writing: Option<u64>,
}

impl Default for Page {
    fn default() -> Page {
        Page {
            gen: 0,
            version: 0,
            bytes: LIST_BYTES,
            dirty: false,
            owed: false,
            writing: None,
        }
    }
}

/// What a page from the relay came to.
struct Took<K> {
    /// The keys whose value moved.
    moved: Vec<K>,
    problem: Option<&'static str>,
    /// Newer than the index says.
    index_due: bool,
    gens_moved: bool,
}

impl<K> Took<K> {
    fn problem(problem: &'static str) -> Took<K> {
        Took {
            moved: Vec::new(),
            problem: Some(problem),
            index_due: false,
            gens_moved: false,
        }
    }

    fn nothing() -> Took<K> {
        Took {
            moved: Vec::new(),
            problem: None,
            index_due: false,
            gens_moved: false,
        }
    }
}

/// One kind of row, on its pages.
#[derive(Clone)]
struct Paged<R: Row> {
    prefix: &'static str,
    most: u16,
    rows: BTreeMap<R::Key, Held<R>>,
    pages: Vec<Page>,
    /// Held on no page: new, grown out of its page, or another device's.
    unplaced: BTreeSet<R::Key>,
    /// Held on no page because every page is full of newer rows: known this connection
    /// only, and tried again once it moves.
    spilled: BTreeSet<R::Key>,
}

impl<R: Row> Paged<R> {
    fn new(prefix: &'static str, most: u16) -> Paged<R> {
        Paged {
            prefix,
            most,
            rows: BTreeMap::new(),
            pages: Vec::new(),
            unplaced: BTreeSet::new(),
            spilled: BTreeSet::new(),
        }
    }

    fn name(&self, n: u16) -> String {
        format!("{}{n}", self.prefix)
    }

    fn number(&self, k: &str) -> Option<u16> {
        let n: u16 = k.strip_prefix(self.prefix)?.parse().ok()?;
        (n < self.most && self.name(n) == k).then_some(n)
    }

    fn page_mut(&mut self, n: u16) -> &mut Page {
        let at = n as usize;
        if self.pages.len() <= at {
            self.pages.resize_with(at + 1, Page::default);
        }
        &mut self.pages[at]
    }

    fn gen_of(&self, n: u16) -> u64 {
        self.pages.get(n as usize).map_or(0, |p| p.gen)
    }

    /// Each page's generation, for the index.
    fn gens(&self) -> Vec<u64> {
        let mut gens: Vec<u64> = self.pages.iter().map(|p| p.gen).collect();
        while gens.last() == Some(&0) {
            gens.pop();
        }
        gens
    }

    /// Pages this device saw, by `LogMemory::vault_gens`.
    fn seen_pages(&self, gens: &HashMap<String, u64>) -> usize {
        gens.keys()
            .filter_map(|k| self.number(k))
            .max()
            .map_or(0, |n| n as usize + 1)
    }

    /// Pages whose generation, by the index or as this device saw it, is past the one held.
    fn behind(&self, listed: &[u64], gens: &HashMap<String, u64>) -> Vec<u16> {
        let pages = listed.len().max(self.seen_pages(gens));
        (0..pages as u16)
            .filter(|n| {
                let at = listed.get(*n as usize).copied().unwrap_or(0);
                let seen = gens.get(&self.name(*n)).copied().unwrap_or(0);
                at.max(seen) > self.gen_of(*n)
            })
            .collect()
    }

    fn settled(&self) -> bool {
        self.pages.iter().all(|p| p.writing.is_none())
    }

    fn news(&self) -> bool {
        !self.unplaced.is_empty() || self.pages.iter().any(|p| p.dirty)
    }

    fn home(&mut self, key: &R::Key, n: u16) {
        self.page_mut(n);
        let Some(h) = self.rows.get_mut(key) else {
            return;
        };
        h.page = Some(n);
        self.pages[n as usize].bytes += h.size;
        self.unplaced.remove(key);
        self.spilled.remove(key);
    }

    fn unhome(&mut self, key: &R::Key) {
        let Some(h) = self.rows.get_mut(key) else {
            return;
        };
        if let Some(n) = h.page.take() {
            let page = &mut self.pages[n as usize];
            page.bytes -= h.size;
            page.dirty = true;
        }
        self.unplaced.insert(key.clone());
    }

    /// Off the pages for want of room, still held: what the pages drop, this connection
    /// still knows (§5.11: the highest counter seen is kept).
    fn spill(&mut self, key: &R::Key) {
        let Some(h) = self.rows.get_mut(key) else {
            return;
        };
        if let Some(n) = h.page.take() {
            let page = &mut self.pages[n as usize];
            page.bytes -= h.size;
            page.dirty = true;
        }
        self.unplaced.remove(key);
        self.spilled.insert(key.clone());
    }

    /// `row` in place of what is held under its key, its page's bytes kept up. No page is
    /// dirtied: the caller says which.
    fn replace(&mut self, row: R) {
        let key = row.key();
        let size = row_size(&row);
        match self.rows.get_mut(&key) {
            Some(h) => {
                if let Some(n) = h.page {
                    let page = &mut self.pages[n as usize];
                    page.bytes = page.bytes - h.size + size;
                }
                h.row = row;
                h.size = size;
            }
            None => {
                self.rows.insert(
                    key.clone(),
                    Held {
                        row,
                        size,
                        page: None,
                    },
                );
                self.unplaced.insert(key);
            }
        }
    }

    /// Ours merged with `row`: whether what is held moved. A row that grew past its page
    /// leaves it, for one with room at the next save.
    fn put(&mut self, row: R) -> bool {
        let key = row.key();
        let merged = match self.rows.get(&key) {
            Some(h) => h.row.merged(&row),
            None => row,
        };
        self.set(merged)
    }

    /// `row` as it is: whether that moved what is held.
    fn set(&mut self, row: R) -> bool {
        let key = row.key();
        if self.rows.get(&key).is_some_and(|h| h.row == row) {
            return false;
        }
        self.replace(row);
        if let Some(n) = self.rows[&key].page {
            self.pages[n as usize].dirty = true;
            if self.pages[n as usize].bytes > PAGE_BYTES {
                self.unhome(&key);
            }
        } else if self.spilled.remove(&key) {
            // Newer now, it may make the pages at the next save
            self.unplaced.insert(key);
        }
        true
    }

    /// Rows off page `n` until it fits: they go on another page at the next save.
    fn fit(&mut self, n: u16) {
        while self.pages[n as usize].bytes > PAGE_BYTES {
            let last = self
                .rows
                .iter()
                .rev()
                .find(|(_, h)| h.page == Some(n))
                .map(|(k, _)| k.clone());
            let Some(key) = last else {
                break;
            };
            self.unhome(&key);
        }
    }

    /// Page `n`'s rows taken in, from the relay or from another device's write: merged with
    /// ours, and held on `n` when held on no page. Page `n` is dirtied when it holds less than
    /// we do there, and another page when its row moved.
    fn take(&mut self, n: u16, rows: Vec<R>) -> Vec<R::Key> {
        self.page_mut(n);
        let mut moved = Vec::new();
        let mut behind = false;
        let mut on_page = BTreeSet::new();
        for theirs in rows {
            let key = theirs.key();
            if !theirs.valid() || !on_page.insert(key.clone()) {
                continue;
            }
            let ours = self.rows.get(&key).map(|h| (h.row.clone(), h.page));
            let merged = match &ours {
                Some((row, _)) => row.merged(&theirs),
                None => theirs.clone(),
            };
            let home = ours.as_ref().and_then(|(_, page)| *page);
            match &ours {
                Some((row, _)) if *row != merged => {
                    moved.push(key.clone());
                    if let Some(m) = home.filter(|m| *m != n) {
                        self.pages[m as usize].dirty = true;
                    }
                }
                Some(_) => {}
                // New here: the host may hold a lower floor of its own for it
                None => moved.push(key.clone()),
            }
            self.replace(merged.clone());
            match home {
                None => {
                    self.home(&key, n);
                    behind |= merged != theirs;
                }
                Some(m) if m == n => behind |= merged != theirs,
                // Held on another page: this copy drops when page `n` is next written
                Some(_) => {}
            }
        }
        behind |= self
            .rows
            .iter()
            .any(|(k, h)| h.page == Some(n) && !on_page.contains(k));
        if behind {
            self.pages[n as usize].dirty = true;
        }
        self.fit(n);
        moved
    }

    /// A page the relay handed over (`VaultPageFound`), `listed` by the index.
    fn found(
        &mut self,
        n: u16,
        listed: u64,
        blob: Option<&VaultBlob>,
        io: &mut Io<'_>,
    ) -> Took<R::Key> {
        let k = self.name(n);
        let seen = io.gens.get(&k).copied().unwrap_or(0);
        let expect = seen.max(listed).max(self.gen_of(n));
        let Some(b) = blob else {
            return if expect == 0 {
                Took::nothing()
            } else {
                Took::problem("missing")
            };
        };
        let item = match io.vault.open_item(std::slice::from_ref(b), &k) {
            Ok(item) => item,
            Err(VaultError::Newer) => return Took::problem("newer"),
            Err(_) => return Took::problem("unreadable"),
        };
        let Ok(rows) = postcard::from_bytes::<Vec<R>>(&item.payload) else {
            return Took::problem("unreadable");
        };
        self.page_mut(n).version = b.version;
        let moved = self.take(n, rows);
        if item.gen < expect {
            // Still of use, as at start: only nothing goes over it
            return Took {
                moved,
                ..Took::problem("older")
            };
        }
        self.page_mut(n).gen = item.gen;
        io.gens.insert(k, item.gen);
        Took {
            moved,
            problem: None,
            index_due: item.gen > listed,
            gens_moved: true,
        }
    }

    /// `VaultConflict` for page `n`: another device wrote it first, and the rows join.
    fn conflict(&mut self, n: u16, theirs: Option<&VaultBlob>, io: &mut Io<'_>) -> Took<R::Key> {
        let k = self.name(n);
        self.page_mut(n).writing = None;
        let seen = io.gens.get(&k).copied().unwrap_or(0).max(self.gen_of(n));
        let Some(b) = theirs else {
            if seen > 0 {
                return Took::problem("missing");
            }
            let page = self.page_mut(n);
            page.version = 0;
            page.dirty = true;
            page.owed = true;
            return Took::nothing();
        };
        let item = match io.vault.open_item(std::slice::from_ref(b), &k) {
            Ok(item) if item.gen < seen => return Took::problem("older"),
            Ok(item) => item,
            Err(VaultError::Newer) => return Took::problem("newer"),
            Err(_) => return Took::problem("unreadable"),
        };
        let Ok(rows) = postcard::from_bytes::<Vec<R>>(&item.payload) else {
            return Took::problem("unreadable");
        };
        let moved = self.take(n, rows);
        io.gens.insert(k, item.gen);
        let page = self.page_mut(n);
        page.gen = item.gen;
        page.version = b.version;
        page.dirty = true;
        page.owed = true;
        Took {
            moved,
            problem: None,
            index_due: false,
            gens_moved: true,
        }
    }

    /// `VaultStored` for page `n`: whether its generation moved.
    fn stored(&mut self, n: u16, version: i64, gens: &mut HashMap<String, u64>) -> bool {
        let k = self.name(n);
        let page = self.page_mut(n);
        page.version = version;
        let Some(gen) = page.writing.take() else {
            return false;
        };
        page.gen = gen;
        gens.insert(k, gen);
        true
    }

    /// Rows onto pages: the first with room, else a new page, else the oldest row on a page
    /// by `age` leaves it, which may be the new one itself. The newest go first. What leaves
    /// is still held (`spilled`). One sort and one heap, so a fold that raised 100k accounts
    /// places them at once.
    fn place(&mut self) {
        let unplaced = std::mem::take(&mut self.unplaced);
        let mut new: Vec<(u64, R::Key)> = unplaced
            .into_iter()
            .filter_map(|k| self.rows.get(&k).map(|h| (h.row.age(), k)))
            .collect();
        new.sort_by_key(|(age, _)| Reverse(*age));
        // The rows on pages, oldest first: made the first time a row finds no room
        let mut on_pages: Option<Oldest<R::Key>> = None;
        for (age, key) in new {
            let size = self.rows[&key].size;
            if size + LIST_BYTES > PAGE_BYTES {
                self.spilled.insert(key);
                continue;
            }
            loop {
                let room = self.pages.len() < self.most as usize;
                let n = self
                    .pages
                    .iter()
                    .position(|p| p.bytes + size <= PAGE_BYTES)
                    .or(room.then_some(self.pages.len()));
                if let Some(n) = n {
                    self.home(&key, n as u16);
                    self.pages[n].dirty = true;
                    if let Some(heap) = on_pages.as_mut() {
                        heap.push(Reverse((age, key)));
                    }
                    break;
                }
                let heap = on_pages.get_or_insert_with(|| {
                    self.rows
                        .iter()
                        .filter(|(_, h)| h.page.is_some())
                        .map(|(k, h)| Reverse((h.row.age(), k.clone())))
                        .collect()
                });
                match heap.peek().map(|Reverse((at, _))| *at) {
                    Some(at) if at < age => {
                        if let Some(Reverse((_, victim))) = heap.pop() {
                            self.spill(&victim);
                        }
                    }
                    _ => {
                        self.spilled.insert(key);
                        break;
                    }
                }
            }
        }
    }

    /// Every page with news (`all`), or only those owed, one write at a time each.
    fn write(
        &mut self,
        vault: &Vault,
        gens: &HashMap<String, u64>,
        all: bool,
    ) -> Vec<ClientMessage> {
        let mut due = vec![false; self.pages.len()];
        for (at, page) in self.pages.iter_mut().enumerate() {
            if !page.dirty || !(all || page.owed) {
                continue;
            }
            if page.writing.is_some() {
                page.owed = true;
                continue;
            }
            due[at] = true;
        }
        if !due.contains(&true) {
            return Vec::new();
        }
        // One pass over the rows for every page due
        let mut lists: Vec<Vec<&R>> = vec![Vec::new(); self.pages.len()];
        for h in self.rows.values() {
            if let Some(n) = h.page.filter(|n| due[*n as usize]) {
                lists[n as usize].push(&h.row);
            }
        }
        let mut out = Vec::new();
        for (at, rows) in lists.iter().enumerate() {
            if !due[at] {
                continue;
            }
            let n = at as u16;
            let bytes = postcard::to_allocvec(rows).expect("rows encode");
            debug_assert!(bytes.len() <= PAGE_BYTES);
            let k = format!("{}{n}", self.prefix);
            let gen = gens.get(&k).copied().unwrap_or(0).max(self.pages[at].gen) + 1;
            let blob = vault.seal_item(&k, gen, &bytes);
            let page = &mut self.pages[at];
            page.dirty = false;
            page.owed = false;
            page.writing = Some(gen);
            out.push(ask(AccountRequest::VaultPut {
                k,
                v: blob.v,
                expect: page.version,
            }));
        }
        out
    }
}

/// What the calls that read or write need of `AccountSync`: its vault, and
/// `LogMemory::vault_gens`.
pub struct Io<'a> {
    pub vault: &'a Vault,
    pub gens: &'a mut HashMap<String, u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    Floors(u16),
    Counters(u16),
}

/// What one connection of an account hands the next: every row and page, so only pages
/// whose generation moved are read again.
pub struct KeptGkFloors {
    floors: Paged<FloorRow>,
    counters: Paged<CounterRow>,
}

/// The floors and counters of one signed-in account.
pub struct GkFloors {
    floors: Paged<FloorRow>,
    counters: Paged<CounterRow>,
    /// What `item.gk_floors` said, at sign-in or since.
    index: Option<GkIndex>,
    index_version: i64,
    index_writing: Option<u64>,
    index_due: bool,
    /// The relay keeps group keys, and the pages were asked for.
    begun: bool,
    adopted: bool,
    pages_in: bool,
    /// Every pin the account held was timed this connection (`pins_held`).
    pins_timed: bool,
    to_read: VecDeque<Want>,
    asked: Option<Want>,
    idle: u32,
    /// Ticks since this connection began waiting for pages.
    out_ticks: u32,
    /// The relay's copy cannot be used: nothing is saved over it this connection.
    read_only: bool,
    /// The relay has no more room: nothing more this connection.
    full: bool,
    /// Refused for now: goes again at the next tick.
    retry: bool,
    /// A new generation waits to be saved.
    urgent: bool,
    saved_at: u64,
    /// Groups whose vault floor another device raised, after the pages were in.
    raised: BTreeSet<String>,
    later: Vec<Event>,
    memory_changed: bool,
}

impl GkFloors {
    /// At sign-in: `item.gk_floors` from the vault, under the rules `AccountSync::start`
    /// loads every item by.
    pub fn start(vault: &Vault, blobs: &[VaultBlob], gens: &mut HashMap<String, u64>) -> GkFloors {
        let mut s = GkFloors {
            floors: Paged::new(FLOOR_PREFIX, FLOOR_PAGES),
            counters: Paged::new(COUNTER_PREFIX, COUNTER_PAGES),
            index: None,
            index_version: blobs
                .iter()
                .find(|b| b.k == ITEM_GK_FLOORS)
                .map_or(0, |b| b.version),
            index_writing: None,
            index_due: false,
            begun: false,
            adopted: false,
            pages_in: false,
            pins_timed: false,
            to_read: VecDeque::new(),
            asked: None,
            idle: 0,
            out_ticks: 0,
            read_only: false,
            full: false,
            retry: false,
            urgent: false,
            saved_at: 0,
            raised: BTreeSet::new(),
            later: Vec::new(),
            memory_changed: false,
        };
        let seen = gens.get(ITEM_GK_FLOORS).copied().unwrap_or(0);
        match vault.open_item(blobs, ITEM_GK_FLOORS) {
            Ok(item) => match GkIndex::from_bytes(&item.payload) {
                Ok(index) => {
                    if item.gen < seen {
                        s.problem("older");
                    } else {
                        gens.insert(ITEM_GK_FLOORS.to_string(), item.gen);
                        s.memory_changed = true;
                    }
                    s.index = Some(index);
                }
                Err(problem) => s.problem(problem),
            },
            Err(VaultError::Missing) if seen == 0 => {}
            Err(VaultError::Missing) => s.problem("missing"),
            Err(VaultError::Newer) => s.problem("newer"),
            Err(_) => s.problem("unreadable"),
        }
        s
    }

    /// Whether `k` is the index or one of its pages: its vault replies come here.
    pub fn is_ours(k: &str) -> bool {
        k == ITEM_GK_FLOORS || k.starts_with(FLOOR_PREFIX) || k.starts_with(COUNTER_PREFIX)
    }

    /// Told once: nothing here is saved over for this connection.
    fn problem(&mut self, problem: &'static str) {
        if !self.read_only {
            self.read_only = true;
            self.later.push(Event::VaultProblem {
                item: ITEM_GK_FLOORS,
                problem,
            });
        }
    }

    /// Takes over what an earlier connection of this account kept, before `begin`.
    pub fn adopt(&mut self, kept: KeptGkFloors) {
        if self.begun || self.index.is_none() {
            return;
        }
        let KeptGkFloors {
            mut floors,
            mut counters,
        } = kept;
        for page in floors.pages.iter_mut().chain(counters.pages.iter_mut()) {
            if page.writing.take().is_some() {
                page.dirty = true;
                page.owed = true;
            }
        }
        self.floors = floors;
        self.counters = counters;
        self.adopted = true;
    }

    /// What this connection hands the next, once it read the pages.
    pub fn keep(&self) -> Option<KeptGkFloors> {
        self.pages_in.then(|| KeptGkFloors {
            floors: self.floors.clone(),
            counters: self.counters.clone(),
        })
    }

    /// The relay keeps group keys: the pages are read, one at a time. The host starts this
    /// once the pin pages are in, so one `VaultPage` is out at a time.
    pub fn begin(&mut self, gens: &HashMap<String, u64>, now: u64) -> Vec<ClientMessage> {
        if self.begun {
            return Vec::new();
        }
        self.begun = true;
        self.saved_at = now;
        let index = self.index.clone().unwrap_or_default();
        if self.adopted {
            // Only what moved, and the index again if it names less than is held. A page
            // this device saw at a generation the held one is short of (the last connection
            // found it missing or older) is read again, and said again: never written over.
            let floors = self.floors.behind(&index.floor_pages, gens);
            let counters = self.counters.behind(&index.counter_pages, gens);
            self.to_read.extend(floors.into_iter().map(Want::Floors));
            self.to_read
                .extend(counters.into_iter().map(Want::Counters));
            let ahead = |held: &[Page], listed: &[u64]| {
                held.iter()
                    .enumerate()
                    .any(|(n, p)| p.gen > listed.get(n).copied().unwrap_or(0))
            };
            self.index_due |= ahead(&self.floors.pages[..], &index.floor_pages[..])
                || ahead(&self.counters.pages[..], &index.counter_pages[..]);
        } else {
            // And any page this device saw that no index names: saved in a moment that lost
            // the index's write, or a page a relay would rather it forgot
            let floors = index.floor_pages.len().max(self.floors.seen_pages(gens));
            let counters = index
                .counter_pages
                .len()
                .max(self.counters.seen_pages(gens));
            self.to_read.extend((0..floors as u16).map(Want::Floors));
            self.to_read
                .extend((0..counters as u16).map(Want::Counters));
        }
        let out = self.ask_next();
        if !self.reading() {
            self.pages_in = true;
        }
        out
    }

    /// Whether the pages are in: no header of a stored group is taken before.
    pub fn pages_in(&self) -> bool {
        self.pages_in
    }

    /// Whether a `VaultPage` of ours is out: a refusal names no page.
    pub fn asking(&self) -> bool {
        self.asked.is_some()
    }

    fn reading(&self) -> bool {
        self.asked.is_some() || !self.to_read.is_empty()
    }

    fn page_name(&self, w: Want) -> String {
        match w {
            Want::Floors(n) => self.floors.name(n),
            Want::Counters(n) => self.counters.name(n),
        }
    }

    fn want_of(&self, k: &str) -> Option<Want> {
        self.floors
            .number(k)
            .map(Want::Floors)
            .or_else(|| self.counters.number(k).map(Want::Counters))
    }

    fn ask_next(&mut self) -> Vec<ClientMessage> {
        if self.asked.is_some() {
            return Vec::new();
        }
        let Some(w) = self.to_read.pop_front() else {
            return Vec::new();
        };
        self.asked = Some(w);
        self.idle = 0;
        vec![ask(AccountRequest::VaultPage {
            k: self.page_name(w),
        })]
    }

    fn go_on(&mut self, io: &mut Io<'_>) -> Vec<ClientMessage> {
        let mut out = self.ask_next();
        if self.reading() {
            return out;
        }
        self.pages_in = true;
        out.extend(self.save_index_when_settled(io));
        out
    }

    /// What a page from the relay came to, for either kind.
    fn took<K>(&mut self, t: Took<K>) -> Vec<K> {
        if let Some(problem) = t.problem {
            self.problem(problem);
        }
        self.index_due |= t.index_due;
        self.memory_changed |= t.gens_moved;
        t.moved
    }

    fn note_raised(&mut self, moved: Vec<String>) {
        if self.pages_in {
            self.raised.extend(moved);
        }
    }

    /// `VaultPageFound`: a page, or none.
    pub fn on_page(
        &mut self,
        mut io: Io<'_>,
        k: &str,
        blob: Option<&VaultBlob>,
    ) -> Vec<ClientMessage> {
        let Some(want) = self.want_of(k).filter(|w| self.asked == Some(*w)) else {
            return Vec::new();
        };
        self.asked = None;
        let index = self.index.clone().unwrap_or_default();
        let listed = |gens: &[u64], n: u16| gens.get(n as usize).copied().unwrap_or(0);
        match want {
            Want::Floors(n) => {
                let at = listed(&index.floor_pages[..], n);
                let t = self.floors.found(n, at, blob, &mut io);
                let moved = self.took(t);
                self.note_raised(moved);
            }
            Want::Counters(n) => {
                let at = listed(&index.counter_pages[..], n);
                let t = self.counters.found(n, at, blob, &mut io);
                self.took(t);
            }
        }
        self.go_on(&mut io)
    }

    /// `VaultPage` was refused.
    pub fn on_read_refused(&mut self, mut io: Io<'_>, reason: &str) -> Vec<ClientMessage> {
        let Some(w) = self.asked.take() else {
            return Vec::new();
        };
        if reason.contains(SLOW_DOWN) {
            self.to_read.push_front(w);
            return Vec::new();
        }
        self.problem("missing");
        self.go_on(&mut io)
    }

    /// Every couple of seconds while connected: a page lost or refused for now goes again,
    /// and what waits is saved when due.
    pub fn tick(&mut self, mut io: Io<'_>, now: u64) -> Vec<ClientMessage> {
        if !self.begun {
            return Vec::new();
        }
        if self.reading() {
            if !self.pages_in {
                self.out_ticks += 1;
                if self.out_ticks == PAGES_SAID_AFTER_TICKS {
                    self.later.push(Event::VaultProblem {
                        item: ITEM_GK_FLOORS,
                        problem: "withheld",
                    });
                }
            }
            if let Some(w) = self.asked {
                self.idle += 1;
                if self.idle < LOST_AFTER_TICKS {
                    return Vec::new();
                }
                self.asked = None;
                self.to_read.push_front(w);
            }
            return self.ask_next();
        }
        let news = self.floors.news() || self.counters.news();
        if self.urgent || self.retry || (news && now >= self.saved_at.saturating_add(SAVE_EVERY)) {
            return self.flush(io, now);
        }
        self.save_index_when_settled(&mut io)
    }

    /// Everything with news out now: what a new generation or a sign-out asks.
    pub fn flush(&mut self, mut io: Io<'_>, now: u64) -> Vec<ClientMessage> {
        if !self.pages_in || self.reading() || self.read_only || self.full {
            return Vec::new();
        }
        self.saved_at = now;
        self.retry = false;
        self.urgent = false;
        self.floors.place();
        self.counters.place();
        let mut out = self.floors.write(io.vault, io.gens, true);
        out.extend(self.counters.write(io.vault, io.gens, true));
        out.extend(self.save_index_when_settled(&mut io));
        out
    }

    /// Whether a save is due now rather than within the minute: a new generation.
    pub fn save_now(&self) -> bool {
        self.urgent
    }

    /// Whether anything is still on its way. A sign-out waits a moment for this.
    pub fn saved(&self) -> bool {
        !self.begun
            || (self.floors.settled()
                && self.counters.settled()
                && self.index_writing.is_none()
                && !self.index_due)
    }

    fn write_owed(&mut self, io: &mut Io<'_>) -> Vec<ClientMessage> {
        if self.read_only || self.full {
            return Vec::new();
        }
        let mut out = self.floors.write(io.vault, io.gens, false);
        out.extend(self.counters.write(io.vault, io.gens, false));
        out
    }

    pub fn index_bytes(&self) -> Vec<u8> {
        GkIndex {
            format: INDEX_FORMAT,
            floor_pages: self.floors.gens(),
            counter_pages: self.counters.gens(),
        }
        .to_bytes()
    }

    /// The index, once no page is out: it may promise only what the pages hold.
    fn save_index_when_settled(&mut self, io: &mut Io<'_>) -> Vec<ClientMessage> {
        let settled = self.floors.settled() && self.counters.settled() && !self.reading();
        if !self.begun
            || !self.index_due
            || !settled
            || self.read_only
            || self.full
            || self.index_writing.is_some()
        {
            return Vec::new();
        }
        self.index_due = false;
        let gen = io.gens.get(ITEM_GK_FLOORS).copied().unwrap_or(0) + 1;
        self.index_writing = Some(gen);
        let blob = io.vault.seal_item(ITEM_GK_FLOORS, gen, &self.index_bytes());
        vec![ask(AccountRequest::VaultPut {
            k: ITEM_GK_FLOORS.to_string(),
            v: blob.v,
            expect: self.index_version,
        })]
    }

    /// `VaultStored` for the index or a page.
    pub fn on_stored(&mut self, mut io: Io<'_>, k: &str, version: i64) -> Vec<ClientMessage> {
        if k == ITEM_GK_FLOORS {
            self.index_version = version;
            if let Some(gen) = self.index_writing.take() {
                io.gens.insert(k.to_string(), gen);
                self.memory_changed = true;
            }
            return self.save_index_when_settled(&mut io);
        }
        let moved = match self.want_of(k) {
            Some(Want::Floors(n)) => self.floors.stored(n, version, io.gens),
            Some(Want::Counters(n)) => self.counters.stored(n, version, io.gens),
            None => return Vec::new(),
        };
        if moved {
            self.index_due = true;
            self.memory_changed = true;
        }
        let mut out = self.write_owed(&mut io);
        out.extend(self.save_index_when_settled(&mut io));
        out
    }

    /// `VaultConflict` for the index or a page: another device wrote it first.
    pub fn on_conflict(
        &mut self,
        mut io: Io<'_>,
        k: &str,
        theirs: Option<&VaultBlob>,
    ) -> Vec<ClientMessage> {
        if k == ITEM_GK_FLOORS {
            return self.on_index_conflict(io, theirs);
        }
        match self.want_of(k) {
            Some(Want::Floors(n)) => {
                let t = self.floors.conflict(n, theirs, &mut io);
                let moved = self.took(t);
                self.note_raised(moved);
            }
            Some(Want::Counters(n)) => {
                let t = self.counters.conflict(n, theirs, &mut io);
                self.took(t);
            }
            None => return Vec::new(),
        }
        let mut out = self.write_owed(&mut io);
        out.extend(self.save_index_when_settled(&mut io));
        out
    }

    /// Another device's index: the pages that moved are read and joined, and the index goes
    /// again after them.
    fn on_index_conflict(
        &mut self,
        mut io: Io<'_>,
        theirs: Option<&VaultBlob>,
    ) -> Vec<ClientMessage> {
        self.index_writing = None;
        let seen = io.gens.get(ITEM_GK_FLOORS).copied().unwrap_or(0);
        match theirs.map(|b| {
            (
                b,
                io.vault.open_item(std::slice::from_ref(b), ITEM_GK_FLOORS),
            )
        }) {
            None if seen > 0 => self.problem("missing"),
            None => {
                self.index_version = 0;
                self.index_due = true;
            }
            Some((_, Ok(item))) if item.gen < seen => self.problem("older"),
            Some((b, Ok(item))) => match GkIndex::from_bytes(&item.payload) {
                Ok(index) => {
                    io.gens.insert(ITEM_GK_FLOORS.to_string(), item.gen);
                    self.memory_changed = true;
                    self.index_version = b.version;
                    for (n, gen) in index.floor_pages.iter().enumerate() {
                        if *gen > self.floors.gen_of(n as u16) {
                            self.want(Want::Floors(n as u16));
                        }
                    }
                    for (n, gen) in index.counter_pages.iter().enumerate() {
                        if *gen > self.counters.gen_of(n as u16) {
                            self.want(Want::Counters(n as u16));
                        }
                    }
                    self.index = Some(index);
                    self.index_due = true;
                }
                Err(problem) => self.problem(problem),
            },
            Some((_, Err(VaultError::Newer))) => self.problem("newer"),
            Some((_, Err(_))) => self.problem("unreadable"),
        }
        let mut out = self.ask_next();
        out.extend(self.save_index_when_settled(&mut io));
        out
    }

    fn want(&mut self, w: Want) {
        if self.asked != Some(w) && !self.to_read.contains(&w) {
            self.to_read.push_back(w);
        }
    }

    /// A `VaultPut` was refused (the refusal names no item): for now, it goes again;
    /// otherwise the relay has no room, and is not asked again this connection.
    pub fn write_refused(&mut self, reason: &str) {
        let mut ours = false;
        let pages = self
            .floors
            .pages
            .iter_mut()
            .chain(self.counters.pages.iter_mut());
        for page in pages {
            if page.writing.take().is_some() {
                page.dirty = true;
                page.owed = true;
                ours = true;
            }
        }
        if self.index_writing.take().is_some() {
            self.index_due = true;
            ours = true;
        }
        if reason.contains(SLOW_DOWN) {
            self.retry |= ours;
        } else if ours {
            self.full = true;
        }
    }

    // ── floors ──

    /// The vault floor of a stored group, once the pages are in.
    pub fn floor(&self, group: &str) -> Result<Option<FloorPair>, Pending> {
        self.pages_in.then(|| self.held(group)).ok_or(Pending)
    }

    fn held(&self, group: &str) -> Option<FloorPair> {
        self.floors
            .rows
            .get(group)
            .map(|h| (h.row.floor.clone(), h.row.names))
    }

    /// A floor `GroupKeying` took (`GkOut::vault_floors`), merged with what is held. A new
    /// generation is saved at once; the rest within the minute. Memory-only groups are not
    /// kept.
    pub fn put_floor(&mut self, group: &str, floor: Floor, names: Option<NamesFloor>, now: u64) {
        if !is_stored(group) {
            return;
        }
        let gen_of = |s: &GkFloors| s.floors.rows.get(group).map(|h| h.row.floor.gen);
        let was = gen_of(self);
        let row = FloorRow {
            group: group.to_string(),
            floor,
            names,
            last_used: now,
        };
        if self.floors.put(row) && gen_of(self) != was {
            self.urgent = true;
        }
    }

    /// The group was used: what drops when the pages are full is used least recently.
    pub fn touch(&mut self, group: &str, now: u64) {
        let Some(h) = self.floors.rows.get(group) else {
            return;
        };
        if now > h.row.last_used.saturating_add(TOUCH_EVERY) {
            let mut row = h.row.clone();
            row.last_used = now;
            self.floors.set(row);
        }
    }

    /// Groups whose vault floor another device raised since the pages came in: the floor in
    /// use is the higher of the two.
    pub fn take_raised(&mut self) -> Vec<(String, FloorPair)> {
        std::mem::take(&mut self.raised)
            .into_iter()
            .filter_map(|g| self.held(&g).map(|f| (g, f)))
            .collect()
    }

    // ── counters and pin times ──

    /// The highest counter seen for `account`, with its endorsement's `made`, once the pages
    /// are in. C1's `Counters` is only made from an answer.
    pub fn seen(&self, account: &Id) -> Result<Option<Seen>, Pending> {
        let seen = || {
            self.counters
                .rows
                .get(account)
                .and_then(|h| h.row.counter)
                .map(|c| c.seen())
        };
        self.pages_in.then(seen).ok_or(Pending)
    }

    /// The vault-seat rotation (0x01) of `account` at `seen`: whether it raised what is held.
    pub fn raise(&mut self, account: Id, seen: Seen) -> bool {
        self.raise_counter(account, seen, true)
    }

    /// An endorsement of `account` at `seen`; `rotation`: its vault-seat rotation (0x01),
    /// else a pair made under that counter (0x02, 0x03), whose time the caller checked
    /// against the header or join it came with. Whether it raised what is held.
    pub fn raise_counter(&mut self, account: Id, seen: Seen, rotation: bool) -> bool {
        self.counters.put(CounterRow {
            account,
            counter: Some(Counter {
                n: seen.n,
                made: seen.made,
                rotation,
            }),
            pin: None,
        })
    }

    /// Every pin the account holds, once the pages are in, at each connection. A pin whose
    /// row holds another pin's time changed since, and is timed now: headers before are
    /// unknown (shown, not refused). A pin with no time at all is timed 0: it was the pin for
    /// every header, whether it was met before group keys or the relay withheld the pages
    /// (or pushed the row off them), so a swapped key under it fails the fold, on a fresh
    /// device too (dive 1 F1). Pin times are not answered before this.
    pub fn pins_held(&mut self, pins: impl IntoIterator<Item = (Id, [u8; 32])>, now: u64) -> bool {
        let since = self.vouched(now);
        let mut moved = false;
        for (account, ik) in pins {
            let changed = self
                .counters
                .rows
                .get(&account)
                .and_then(|h| h.row.pin)
                .is_some_and(|(_, t)| t != tag(&ik));
            moved |= self.time_pin(account, &ik, if changed { since } else { 0 });
        }
        self.pins_timed = true;
        moved
    }

    /// `account`'s pin is `ik` from now: a pin made, changed, or merged in from another
    /// device with a change, during the connection. Not before a check: that would date the
    /// pin by the check, and an honest pin would read as unknown for every older header.
    pub fn pin_seen(&mut self, account: Id, ik: &[u8; 32], now: u64) -> bool {
        let since = self.vouched(now);
        self.time_pin(account, ik, since)
    }

    /// No clock dates a pin before the newest header this account took, less a header
    /// clock's slack: that header passed rule 7 on a device of this account, so the time is
    /// at least that. A clock running behind would date a pin before it was the pin, and
    /// every device of the account would refuse honest older names (§5.7).
    fn vouched(&self, now: u64) -> u64 {
        let newest = self.floors.rows.values().map(|h| h.row.floor.time).max();
        now.max(newest.unwrap_or(0).saturating_sub(CLOCK_SLACK))
    }

    fn time_pin(&mut self, account: Id, ik: &[u8; 32], since: u64) -> bool {
        let t = tag(ik);
        let mut row = match self.counters.rows.get(&account) {
            Some(h) if h.row.pin.is_some_and(|(_, held)| held == t) => return false,
            Some(h) => h.row.clone(),
            None => CounterRow {
                account,
                counter: None,
                pin: None,
            },
        };
        row.pin = Some((since, t));
        self.counters.set(row)
    }

    /// C1's `PinsAt` for one account whose pin is `pin`: the pin from its time on (with the
    /// slack a header's clock has), unknown before it or with no time for this pin. Only
    /// once the pages are in and the pins timed.
    pub fn pin_then(
        &self,
        account: &Id,
        pin: Option<&[u8; 32]>,
        time: u64,
    ) -> Result<PinThen, Pending> {
        if !self.pages_in || !self.pins_timed {
            return Err(Pending);
        }
        let Some(ik) = pin else {
            return Ok(PinThen::None);
        };
        let since = self
            .counters
            .rows
            .get(account)
            .and_then(|h| h.row.pin)
            .filter(|(_, t)| *t == tag(ik))
            .map(|(since, _)| since);
        Ok(match since {
            Some(since) if time > since.saturating_add(CLOCK_SLACK) => PinThen::Pin(*ik),
            _ => PinThen::Unknown,
        })
    }

    // ── for the host ──

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.later)
    }

    /// Whether `LogMemory::vault_gens` moved: the host keeps it again.
    pub fn take_memory_changed(&mut self) -> bool {
        std::mem::take(&mut self.memory_changed)
    }
}

#[cfg(test)]
mod tests;
