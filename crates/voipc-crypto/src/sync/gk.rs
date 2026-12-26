//! The group key (plan 3d, 3e) as an account runs it: its epochs, the seat keys, reseals, the
//! floors, and the rows kept for this account's own devices.

use super::*;

impl AccountSync {
    // ── the group key (plan 3d, 3e) ──

    /// `GroupKeys` came, at the relay's clock `relay_clock` (unix seconds): `gk_on`, with the
    /// seat keys rotated before anything else where `reset` (the first sign-in with the group
    /// key on since a reset with the recovery key, §5.11). One call, so no host can publish
    /// or hand over the keys from before the reset first.
    pub fn gk_begin(&mut self, on: bool, relay_clock: u64, reset: bool) -> Vec<ClientMessage> {
        let now = crate::time::now_millis() / 1000;
        // 0: no clock said
        self.gk.relay_offset = match relay_clock {
            0 => 0,
            t => i64::try_from(t)
                .unwrap_or(i64::MAX)
                .saturating_sub(i64::try_from(now).unwrap_or(i64::MAX)),
        };
        if on && reset && !self.gk.on {
            self.gk.rotate_due = true;
        }
        self.gk_on(on)
    }

    /// The seat keys' clocks at this device's `now`: the earlier and the later of its clock
    /// and the relay's (`gk_begin`). Keys are due by the earlier and dated ahead only past
    /// the later, so a device whose clock is off rotates no other device's keys at each
    /// sign-in or tick, and keys dated past both clocks still rotate. The relay's clock is its
    /// word: the earlier is at most a rotation's age before ours, so a relay that says its
    /// clock runs far behind holds a rotation off by 30 days at most (the later only ever
    /// rotates less, as before the relay's clock was read).
    pub(super) fn seat_clocks(&self, now: u64) -> (u64, u64) {
        let relay = now.saturating_add_signed(self.gk.relay_offset);
        let lo = now
            .min(relay)
            .max(now.saturating_sub(seat_keys::ROTATE_AFTER_SECS));
        (lo, now.max(relay))
    }

    /// `GroupKeys` came: whether this relay uses the group key. The floor pages are read once
    /// the pins are in; the seat keys are made at this first need, rotated first when 30 days
    /// old, dated more than a day ahead (`seat_keys::dated_ahead`), or after a reset
    /// (`gk_begin`), or else published as they are. Keys whose rotation's old keys are still
    /// kept, within their 7 days, are published, and rotate once those go. With it off, the
    /// seat keys the vault keeps still go to `GroupKeying` (kept history opens under them,
    /// 3i); none is made, rotated or published.
    pub fn gk_on(&mut self, on: bool) -> Vec<ClientMessage> {
        if !on {
            self.gk.handover |= self.gk.keys.is_some() && !self.gk.unsettled;
            return Vec::new();
        }
        if self.gk.on {
            return Vec::new();
        }
        self.gk.on = true;
        let now = crate::time::now_millis() / 1000;
        let mut out = match self.gk.keys.as_ref() {
            None => {
                // Above the ones a relay put back from a backup lost
                let n = self.gk.behind.map_or(1, |b| b.saturating_add(1));
                self.gk.keys = Some(SeatKeys::generate(n, now));
                self.gk.unsettled = true;
                self.save(ITEM_SEAT_KEM)
            }
            Some(k) => {
                // Dated ahead: at a sign-in only (`seat_keys::dated_ahead`)
                let (lo, hi) = self.seat_clocks(now);
                // A reset (the host's `seat_keys_rotate_first`) or keys dated ahead rotate before
                // anything is published, whatever an earlier rotation left (RV q8-q11:598, 257)
                let first = self.gk.rotate_due || seat_keys::dated_ahead(k, hi);
                let rotate = first || seat_keys::due(k, lo);
                // Old keys kept within their 7 days
                let keeps_old =
                    k.old.is_some() && now < k.made.min(now).saturating_add(OLD_KEYS_SECS);
                if !rotate {
                    self.seat_keys_settled()
                } else if !keeps_old && (first || k.old.is_none()) {
                    self.seat_keys_rotate()
                } else {
                    // Keys due by age alone, over old keys of a rotation not finished (past
                    // their 7 days or not): its re-seal runs first, and the new rotation once
                    // they go; rotating now would drop the self key its rows are sealed under
                    // (dive 3 F4)
                    // `SeatKeys::rotate` would drop the old keys: once they go (`gk_tick`)
                    self.gk.rotate_due = true;
                    self.seat_keys_settled()
                }
            }
        };
        out.extend(self.gk_go_on());
        out
    }

    /// The pages, once the pins are in (one `VaultPage` out at a time), and every pin timed
    /// once they are, at every connection.
    pub(super) fn gk_go_on(&mut self) -> Vec<ClientMessage> {
        let mut out = std::mem::take(&mut self.gk.send);
        if !self.gk.on || !self.pins_in() {
            return out;
        }
        let now = crate::time::now_millis() / 1000;
        out.extend(self.gk.floors.begin(&self.gens, now));
        if self.gk.floors.pages_in() && (!self.gk.pins_timed || self.gk.pins_moved) {
            self.gk.pins_moved = false;
            let pins: Vec<([u8; 16], [u8; 32])> = self
                .pins
                .accounts()
                .filter_map(|a| Some((*a, crate::group_state::raw_ik(self.pins.get(a)?)?)))
                .collect();
            // At every connection, and again after pins merged in: a pin whose key has no
            // time yet is timed now, one already timed is left as it is
            self.gk.floors.pins_held(pins, now);
            if !self.gk.pins_timed {
                self.gk.pins_timed = true;
                self.gk.news = true;
            }
        }
        self.later.extend(self.gk.floors.take_events());
        self.memory_changed |= self.gk.floors.take_memory_changed();
        out
    }

    pub(super) fn gk_tick(&mut self, now: u64) -> Vec<ClientMessage> {
        let mut out = self.gk_go_on();
        let io = gk_floors::Io {
            vault: &self.vault,
            gens: &mut self.gens,
        };
        out.extend(self.gk.floors.tick(io, now));
        self.later.extend(self.gk.floors.take_events());
        self.memory_changed |= self.gk.floors.take_memory_changed();
        if !self.gk.on {
            return out;
        }
        if std::mem::take(&mut self.gk.publish_due) {
            out.extend(self.seat_keys_publish());
        }
        // An ask out this long goes again (its first reply still counts), and copies' replies
        // the relay dropped are waited for no longer
        if self.gk.reseal_out || self.gk.reseal_drain > 0 {
            self.gk.reseal_idle += 1;
            if self.gk.reseal_idle >= LOST_AFTER_TICKS {
                self.gk.reseal_out = false;
                self.gk.reseal_drain = 0;
            }
        }
        out.extend(self.reseal_next());
        // The old keys go once every group is re-seated and the kept rows re-sealed and
        // stored, and at most 7 days after the rotation (§5.11 step 4). Past the 7 days, at
        // the first sign-in after them, once that sign-in's re-seal has ended: the self-rows
        // are sealed under the old self key until then, and dropping it first loses every
        // kept post before the rotation (dive 3 F4). A re-seal a relay never lets end waits
        // `OLD_WAIT_TICKS` at most
        if let Some(at) = self.gk.rotated_at {
            let stored = self.gk.rows.is_empty() && !self.gk.rows_out && !self.gk.rows_failed;
            let done = self.gk.reseated && self.gk.resealed && stored;
            let past = now >= at.saturating_add(OLD_KEYS_SECS);
            if past {
                self.gk.old_wait += 1;
            }
            let ended = self.gk.resealed && (stored || self.gk.rows_failed);
            // Kept reads this sign-in still has under way (the log's catch-up, past epochs
            // asked) may need the old seat's keys: an account seated while away holds its
            // member secret of an older seed only in a seed welcome to the old seat, which a
            // sign-in that rotated first opens only as it reads that history, and writes
            // its self-row then (dive 3 P3, review P3-R1). The old keys stay until those
            // reads are done, within `OLD_WAIT_TICKS` (about 5 min)
            let reads = !self.fetching.is_empty() || self.gk_reads.busy();
            if done && reads && !past {
                self.gk.old_wait += 1;
            }
            let ready = (done || (past && ended)) && !reads;
            if ready || self.gk.old_wait >= OLD_WAIT_TICKS {
                self.gk.rotated_at = None;
                self.gk.old_wait = 0;
                self.gk.rows_failed = false;
                if let Some(k) = self.gk.keys.as_mut() {
                    k.drop_old();
                }
                out.extend(self.save(ITEM_SEAT_KEM));
                self.gk.handover = true;
            }
        }
        let lo = self.seat_clocks(now).0;
        let due = self.gk.keys.as_ref().is_some_and(|k| seat_keys::due(k, lo));
        if (self.gk.rotate_due || due) && self.gk.rotated_at.is_none() && !self.gk.unsettled {
            out.extend(self.seat_keys_rotate());
        }
        if !self.gk.rows_out {
            out.extend(self.self_rows_next());
        }
        out
    }

    /// The account's seat keys rotate (§5.11): new `SK`, `SX` and self key under counter
    /// `n + 1`, saved, then published. A rotation while the old keys are still kept waits
    /// for them to go.
    pub fn seat_keys_rotate(&mut self) -> Vec<ClientMessage> {
        let now = crate::time::now_millis() / 1000;
        if self.gk.rotated_at.is_some() || self.gk.unsettled {
            self.gk.rotate_due = true;
            return Vec::new();
        }
        let Some(keys) = self.gk.keys.take() else {
            return Vec::new();
        };
        let Some(mut new) = SeatKeys::rotate(seat_keys::copy(&keys), now) else {
            self.gk.keys = Some(keys);
            return Vec::new();
        };
        // Above keys the relay holds that the vault does not (`seat_keys_above`)
        if let Some(b) = self.gk.behind.filter(|b| *b >= new.n) {
            match b.checked_add(1) {
                Some(n) => new.n = n,
                None => {
                    self.gk.keys = Some(keys);
                    return Vec::new();
                }
            }
        }
        self.gk.keys = Some(new);
        self.gk.rotate_due = false;
        self.gk.unsettled = true;
        self.gk.rotated_at = Some(now);
        self.gk.rows_failed = false;
        self.gk.reseated = false;
        self.save(ITEM_SEAT_KEM)
    }

    /// Another device's `item.seat_kem` won the vault. Theirs at the same counter or above is
    /// the account's now; an older one is rotated again, if ours was a rotation. Whether ours
    /// settled as theirs.
    pub(super) fn seat_keys_theirs(&mut self, theirs: SeatKeys) -> bool {
        let ours = self.gk.keys.as_ref().map_or(0, |k| k.n);
        // The keys the relay holds above ours may be these
        if self.gk.behind.is_some_and(|b| theirs.n >= b) {
            self.gk.behind = None;
        }
        if theirs.n < ours && self.gk.rotated_at.is_some() {
            self.gk.rotate_due = true;
            self.gk.rotated_at = None;
        }
        // A re-seal under keys that are not the account's any more seals nothing more
        if theirs.n != ours {
            self.gk.reseal = None;
            self.gk.reseal_out = false;
            self.gk.reseal_drain += std::mem::take(&mut self.gk.reseal_copies);
            self.gk.resealed = true;
        }
        self.gk.keys = Some(theirs);
        self.dirty.remove(ITEM_SEAT_KEM);
        true
    }

    /// The vault keeps the seat keys: published now, the account's own counter noted, and the
    /// host hands them to `GroupKeying`.
    pub(super) fn seat_keys_settled(&mut self) -> Vec<ClientMessage> {
        self.gk.unsettled = false;
        self.gk.handover = true;
        let mut rotated = false;
        let now = crate::time::now_millis() / 1000;
        let hi = self.seat_clocks(now).1;
        if let Some(k) = self.gk.keys.as_ref() {
            // Keys dated ahead count from when they were met (RV q8-q11), as a keyholder's do
            let seen = Seen {
                n: k.n,
                made: k.made.min(hi),
            };
            self.gk.floors.raise(self.me, seen);
            // Old keys kept (this rotation, or one before a restart): the kept rows are
            // sealed again under the new self key before they go, at most 7 days after
            if k.old.is_some() && self.gk.on {
                self.gk.rotated_at.get_or_insert(k.made.min(now));
                rotated = true;
            }
        }
        if rotated && self.gk.reseal.is_none() {
            self.gk.reseal = Some(Reseal::default());
            self.gk.resealed = false;
        }
        let foreign = match self.gk.keys.as_ref() {
            Some(k) => self.gk.behind.filter(|b| *b >= k.n),
            None => None,
        };
        let mut out = match foreign {
            Some(top) => self.seat_keys_above(top),
            None => self.seat_keys_publish(),
        };
        out.extend(self.reseal_next());
        out
    }

    /// `SeatKeysBehind`: the relay holds other seat keys of this account, `held`, at or
    /// above our counter. Only keys the account's identity endorsed count: an unchecked
    /// counter would let a relay move ours to the top, where no rotation goes on. Whose they
    /// are the vault says: writing ours again brings another device's newer `item.seat_kem`
    /// back as the conflict, and if ours are held instead they are not the account's
    /// (`seat_keys_settled`). A write already out says it too.
    pub(super) fn seat_keys_behind(
        &mut self,
        held: &voipc_protocol::gk::EndorsedPair,
    ) -> Vec<ClientMessage> {
        let n = held.n;
        // A late answer to keys ours went above since, or ours
        if self
            .gk
            .keys
            .as_ref()
            .is_none_or(|k| n < k.n || seat_keys::held_is(held, k))
        {
            return Vec::new();
        }
        if !seat_keys::held_endorsed(held, &self.identity, self.me) {
            tracing::warn!(n, "the relay named seat keys this account did not endorse");
            return Vec::new();
        }
        self.gk.behind = Some(self.gk.behind.map_or(n, |b| b.max(n)));
        if self.gk.unsettled || self.saving.contains(ITEM_SEAT_KEM) {
            return Vec::new();
        }
        self.save(ITEM_SEAT_KEM)
    }

    /// The relay holds seat keys of this account at counter `top`, at or above ours, and the
    /// vault keeps ours: a device that holds the account's identity key (a lost device, a
    /// thief of the vault) published keys the account's own devices do not have, and every
    /// group seats those (RV q8-q11). The person is told, once a counter, to change the
    /// password (that ends the other sessions and rotates). Ours go above them, published
    /// once the vault keeps them: a rotation, or while one still keeps the old keys (their
    /// rows are sealed again first), the same keys under counter `top + 1` at once and a
    /// rotation once the old keys go. A group whose re-seat to theirs was under way when ours
    /// came may seat theirs still; that rotation re-seats it.
    pub(super) fn seat_keys_above(&mut self, top: u32) -> Vec<ClientMessage> {
        if self.gk.told.is_none_or(|t| top > t) {
            self.gk.told = Some(top);
            self.later.push(Event::VaultProblem {
                item: ITEM_SEAT_KEM,
                problem: "replaced",
            });
        }
        let Some(next) = top.checked_add(1) else {
            return Vec::new();
        };
        let keeps_old = self.gk.keys.as_ref().is_some_and(|k| k.old.is_some());
        if self.gk.rotated_at.is_none() && !keeps_old {
            return self.seat_keys_rotate();
        }
        if let Some(k) = self.gk.keys.as_mut() {
            k.n = next;
        }
        self.gk.rotate_due = true;
        self.gk.unsettled = true;
        self.save(ITEM_SEAT_KEM)
    }

    /// The re-seal's next ask, one at a time; once it is done the old keys may go.
    pub(super) fn reseal_next(&mut self) -> Vec<ClientMessage> {
        if self.gk.reseal_out {
            return Vec::new();
        }
        let next = match (self.gk.reseal.as_ref(), self.gk.keys.as_ref()) {
            (Some(r), Some(k)) => r.next(k, self.me),
            _ => None,
        };
        match next {
            // After the replies to the last ask's copies
            Some(_) if self.gk.reseal_drain > 0 => Vec::new(),
            Some(request) => {
                self.gk.reseal_out = true;
                self.gk.reseal_idle = 0;
                self.gk.reseal_copies += 1;
                vec![ask(request)]
            }
            None => {
                if self.gk.reseal.take().is_some() {
                    self.gk.resealed = true;
                }
                // Replies still owed to an ask given up come before a later ask's
                self.gk.reseal_drain += std::mem::take(&mut self.gk.reseal_copies);
                Vec::new()
            }
        }
    }

    /// Whether a reply to a re-seal ask (`listing`: of `SelfRowsList`) answers the ask out.
    /// Neither reply names its ask, but they come in order: an ask sent again is answered by
    /// its first reply, and its copies' replies, next, are dropped.
    pub(super) fn reseal_answers(&mut self, listing: bool) -> bool {
        if self.gk.reseal_drain > 0 {
            self.gk.reseal_drain -= 1;
            return false;
        }
        let wants = self.gk.reseal.as_ref().map(Reseal::listing);
        if wants != Some(listing) || !std::mem::take(&mut self.gk.reseal_out) {
            return false;
        }
        self.gk.reseal_drain = std::mem::take(&mut self.gk.reseal_copies).saturating_sub(1);
        self.gk.reseal_idle = 0;
        true
    }

    /// An answer to the re-seal's ask: the rows it seals again go to be kept.
    pub(super) fn reseal_in(
        &mut self,
        listing: bool,
        f: impl FnOnce(&mut Reseal, &SeatKeys, [u8; 16]) -> Vec<voipc_protocol::gk::SelfRowIn>,
    ) -> Vec<ClientMessage> {
        if !self.reseal_answers(listing) {
            return self.reseal_next();
        }
        let rows = match (self.gk.reseal.as_mut(), self.gk.keys.as_ref()) {
            (Some(r), Some(k)) => f(r, k, self.me),
            _ => Vec::new(),
        };
        let mut out = self.queue_self_rows(rows);
        out.extend(self.reseal_next());
        out
    }

    pub(super) fn seat_keys_publish(&mut self) -> Vec<ClientMessage> {
        match self.gk.keys.as_ref().filter(|_| !self.gk.unsettled) {
            Some(k) => vec![ask(seat_keys::publish(k, &self.identity, self.me))],
            None => Vec::new(),
        }
    }

    /// The relay holds no seat keys of this account (`GkOut::seat_keys_wanted`).
    pub fn seat_keys_wanted(&mut self) -> Vec<ClientMessage> {
        self.seat_keys_publish()
    }

    /// The seat keys, once the vault keeps them.
    pub fn seat_keys(&self) -> Option<SeatKeys> {
        self.gk
            .keys
            .as_ref()
            .filter(|_| !self.gk.unsettled)
            .map(seat_keys::copy)
    }

    /// Settled seat keys `GroupKeying` has not had yet (`GroupKeying::seat_keys_changed`).
    pub fn take_seat_keys(&mut self) -> Option<SeatKeys> {
        if !std::mem::take(&mut self.gk.handover) {
            return None;
        }
        self.seat_keys()
    }

    /// `EpochReseated`: groups not yet re-seated at counter `n`. A counter above ours is
    /// another device's rotation (every session of the account hears it): the vault's
    /// newer `item.seat_kem` comes back as the conflict of writing ours again, as when two
    /// devices write at once, and goes to `GroupKeying` as settled keys do. If the vault
    /// keeps ours instead, they are published again, and the relay's `SeatKeysBehind` says
    /// which keys it holds.
    pub fn gk_reseated(&mut self, n: u32, left: u32) -> Vec<ClientMessage> {
        let ours = self.gk.keys.as_ref().map(|k| k.n);
        if ours == Some(n) {
            self.gk.reseated = left == 0;
        }
        // The counter is the relay's word alone: ours move only at a `SeatKeysBehind` whose
        // keys the account's identity endorsed, the answer to ours published again once the
        // vault keeps them (`seat_keys_behind`)
        let behind = ours.is_some_and(|o| n > o);
        if behind && !self.gk.unsettled && !self.saving.contains(ITEM_SEAT_KEM) {
            return self.save(ITEM_SEAT_KEM);
        }
        Vec::new()
    }

    /// A stored group's vault floor, for `GroupKeying::track`: it is in use now.
    pub fn gk_floor(&mut self, group: &str) -> VaultFloor {
        if !self.gk.on || !group.starts_with("c:") {
            return VaultFloor::None;
        }
        self.gk
            .floors
            .touch(group, crate::time::now_millis() / 1000);
        match self.gk.floors.floor(group) {
            Err(_) => VaultFloor::Pending,
            Ok(None) => VaultFloor::None,
            Ok(Some((f, n))) => VaultFloor::Some(Box::new(f), n),
        }
    }

    /// Whether the floors moved for the host (`gk_floors_moved`). Clears the flag.
    pub fn take_gk_news(&mut self) -> bool {
        std::mem::take(&mut self.gk.news)
    }

    /// For `GroupKeying::floors_in`: once the pages are in, every tracked stored group's floor;
    /// after that, those another device raised. A group the host does not track is left out.
    pub fn gk_floors_moved(&mut self, tracked: &[String]) -> Vec<(String, Option<FloorPair>)> {
        if !self.gk.floors.pages_in() {
            return Vec::new();
        }
        let raised = self.gk.floors.take_raised();
        if !std::mem::replace(&mut self.gk.handed, true) {
            return tracked
                .iter()
                .filter(|g| g.starts_with("c:"))
                .map(|g| (g.clone(), self.gk.floors.floor(g).ok().flatten()))
                .collect();
        }
        raised
            .into_iter()
            .filter(|(g, _)| tracked.contains(g))
            .map(|(g, f)| (g, Some(f)))
            .collect()
    }

    /// `GkOut::vault_floors`: kept, a new generation at once, the rest within the minute.
    pub fn gk_put_floors(
        &mut self,
        floors: Vec<(String, Floor, Option<NamesFloor>)>,
    ) -> Vec<ClientMessage> {
        let now = crate::time::now_millis() / 1000;
        for (group, floor, names) in floors {
            self.gk.floors.put_floor(&group, floor, names, now);
        }
        if !self.gk.floors.save_now() {
            return Vec::new();
        }
        let io = gk_floors::Io {
            vault: &self.vault,
            gens: &mut self.gens,
        };
        self.gk.floors.flush(io, now)
    }

    /// `GkOut::self_rows`: kept by `SelfRowPut`, one batch out at a time. The old seat's, of
    /// a welcome to it opened while a rotation keeps its keys, get history rows too (`Reseal`).
    pub fn gk_self_rows(&mut self, rows: Vec<voipc_protocol::gk::SelfRowIn>) -> Vec<ClientMessage> {
        let mut out = self.reseal_own(&rows);
        let groups: std::collections::BTreeSet<String> =
            rows.iter().map(|r| r.group.clone()).collect();
        out.extend(self.queue_self_rows(rows));
        for g in groups {
            out.extend(self.gk_secret_in(&g));
        }
        out
    }

    pub(super) fn queue_self_rows(
        &mut self,
        rows: Vec<voipc_protocol::gk::SelfRowIn>,
    ) -> Vec<ClientMessage> {
        self.gk.rows.extend(rows);
        if self.gk.rows_out {
            return Vec::new();
        }
        self.self_rows_next()
    }

    /// Self-rows of the old seat this device wrote: a re-seal runs (again) for their seeds.
    pub(super) fn reseal_own(
        &mut self,
        rows: &[voipc_protocol::gk::SelfRowIn],
    ) -> Vec<ClientMessage> {
        let Some(k) = self.gk.keys.as_ref() else {
            return Vec::new();
        };
        let running = self.gk.reseal.is_some();
        let mut r = self.gk.reseal.take().unwrap_or_else(Reseal::listed);
        if r.own_rows(k, self.me, rows) || running {
            self.gk.reseal = Some(r);
            self.gk.resealed = false;
        }
        self.reseal_next()
    }

    pub(super) fn self_rows_next(&mut self) -> Vec<ClientMessage> {
        if self.gk.rows.is_empty() {
            return Vec::new();
        }
        let n = self.gk.rows.len().min(voipc_protocol::gk::SELF_ROWS_MAX);
        let rows: Vec<_> = self.gk.rows.drain(..n).collect();
        self.gk.rows_out = true;
        self.gk.rows_sent = rows.clone();
        vec![ask(AccountRequest::SelfRowPut { rows })]
    }

    /// Every floor with news out now: the person is leaving.
    pub fn gk_flush(&mut self) -> Vec<ClientMessage> {
        let io = gk_floors::Io {
            vault: &self.vault,
            gens: &mut self.gens,
        };
        self.gk.floors.flush(io, crate::time::now_millis() / 1000)
    }

    /// Whether the floors are stored: a sign-out waits a moment for it.
    pub fn gk_saved(&self) -> bool {
        self.gk.floors.saved()
    }

    /// What this connection hands the next of the floors (`adopt_gk`).
    pub fn keep_gk(&self) -> Option<KeptGkFloors> {
        self.gk.floors.keep()
    }

    /// Takes over what an earlier connection kept, before `gk_on`.
    pub fn adopt_gk(&mut self, kept: KeptGkFloors) {
        self.gk.floors.adopt(kept);
    }

    /// The pin the book holds for `account`, 32 raw bytes.
    pub(super) fn stored_pin(&self, account: &[u8; 16]) -> Option<[u8; 32]> {
        crate::group_state::raw_ik(self.pins.get(account)?)
    }
}

impl AccountSync {
    /// `AccountReply::SelfRowsStored`.
    pub(super) fn on_self_rows_stored(&mut self, count: &u32, out: &mut Vec<ClientMessage>) {
        self.gk.rows_out = false;
        let sent = std::mem::take(&mut self.gk.rows_sent);
        if (*count as usize) < sent.len() {
            tracing::warn!(count, sent = sent.len(), "the relay kept fewer self-rows");
            self.gk.rows_failed = true;
        }
        out.extend(self.self_rows_next());
    }

    /// `AccountReply::Error` to a `SelfRowPut`.
    pub(super) fn on_self_row_put_refused(&mut self, reason: &str) {
        // For now: the batch goes again whole at the next tick
        self.gk.rows_out = false;
        let sent = std::mem::take(&mut self.gk.rows_sent);
        if reason.contains(SLOW_DOWN) {
            for r in sent.into_iter().rev() {
                self.gk.rows.push_front(r);
            }
        } else {
            tracing::warn!(%reason, "the relay refused to keep self-rows");
            self.gk.rows_failed = true;
        }
    }

    /// `AccountReply::Error` to a `SelfRowsList` or `RowMakers`.
    pub(super) fn on_self_rows_list_refused(
        &mut self,
        request: &str,
        reason: &str,
        out: &mut Vec<ClientMessage>,
    ) {
        // For now: again at the next tick. Otherwise this relay keeps no rows to seal.
        // A copy's: the next ask may go now
        if !self.reseal_answers(request == "SelfRowsList") {
            out.extend(self.reseal_next());
        } else if !reason.contains(SLOW_DOWN) && self.gk.reseal.take().is_some() {
            tracing::warn!(%reason, "the relay refused the kept rows of a rotation");
            self.gk.resealed = true;
        }
    }
}
