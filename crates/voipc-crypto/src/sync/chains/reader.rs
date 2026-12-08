//! A reader on chains: the rows and seals held, reading a chain's pages and wraps, and opening
//! what came to the keys.

use super::*;

impl AccountSync {
    // ── A reader ──────────────────────────────────────────────────────────

    pub(super) fn held_mut(&mut self, conv: &str, owner: Id, chain: u32) -> &mut Held {
        self.holds
            .entry(conv.to_string())
            .or_default()
            .chains
            .entry((owner, chain))
            .or_default()
    }

    /// Opens what came for this chain, now an entry needs it. Only the static shape opens:
    /// a relay can make an ECIES wrap to our key, and must not get to choose a state we adopt.
    pub(super) fn open_rows(&mut self, conv: &str, owner: Id, chain: u32) {
        let me = self.me;
        let held = self.held_mut(conv, owner, chain);
        let rows = std::mem::take(&mut held.rows);
        for k in rows {
            let mut opened: Vec<(u32, Key)> = Vec::new();
            if owner == me {
                if let Some(s) = k
                    .self_wrap
                    .as_ref()
                    .and_then(|r| self.own_start(conv, chain, r))
                {
                    opened.push((0, s));
                }
            } else {
                // On a gk chain only a sharer's hybrid row opens (`wrap_state_pq`)
                if let (Some((i, row)), Some(sk)) = (&k.direct, self.static_key(&owner)) {
                    if let Some(epoch) = chain_at(chain, *i) {
                        let state = if !is_gk(chain) {
                            sk.open_state(row, conv, &owner, epoch, &me)
                        } else if let Some(own) = self.kept_keys() {
                            sk.open_state_pq(own, row, conv, &owner, epoch, &me)
                        } else {
                            Err(LogError::Sealed)
                        };
                        if let Ok(s) = state {
                            opened.push((*i, s));
                        }
                    }
                }
                if let Some(seal) = &k.seal {
                    if let Some(key) = self.seat_key(conv, owner, &k) {
                        let at = Bucket {
                            conv,
                            owner: &owner,
                            id: seal.bucket,
                            version: seal.version,
                        };
                        if let Ok(s) = at.open_seal(&key, chain, seal.index, &seal.sealed) {
                            opened.push((seal.index, s));
                        }
                    }
                }
            }
            self.held_mut(conv, owner, chain).states.extend(opened);
        }
    }

    /// The bucket key a seal is under, from our seat and down the version links.
    pub(super) fn seat_key(&mut self, conv: &str, owner: Id, k: &ChainKeys) -> Option<Key> {
        let me = self.me;
        let seal = k.seal.as_ref()?;
        let id = seal.bucket;
        let cached = |s: &mut Self, version: u32| {
            s.holds
                .entry(conv.to_string())
                .or_default()
                .bucket_keys
                .get(&(owner, id, version))
                .cloned()
        };
        if let Some(key) = cached(self, seal.version) {
            return Some(key);
        }
        let (seat_version, row) = k.seat.as_ref()?;
        let at = |version: u32| Bucket {
            conv,
            owner: &owner,
            id,
            version,
        };
        let mut key = match cached(self, *seat_version) {
            Some(key) => key,
            None => self
                .static_key(&owner)?
                .open_seat(row, at(*seat_version), &me)
                .ok()?,
        };
        let mut version = *seat_version;
        let holds = self.holds.entry(conv.to_string()).or_default();
        holds.bucket_keys.insert((owner, id, version), key.clone());
        for (new, old, link) in &k.down {
            if version == seal.version {
                break;
            }
            if *new != version || *old >= *new {
                continue;
            }
            key = at(*new).open_link_down(&key, *old, link).ok()?;
            version = *old;
            holds.bucket_keys.insert((owner, id, version), key.clone());
        }
        (version == seal.version).then_some(key)
    }

    /// Down a run of links to `chain`, from the nearest chain above whose start we hold.
    pub(super) fn down_links(&mut self, conv: &str, owner: Id, chain: u32) {
        let mut path = vec![chain];
        let mut at = chain;
        loop {
            let up = self
                .holds
                .get(conv)
                .and_then(|h| h.above.get(&(owner, at)))
                .copied();
            let Some(up) = up else {
                return;
            };
            self.open_rows(conv, owner, up);
            path.push(up);
            if self.held_mut(conv, owner, up).states.contains_key(&0) {
                break;
            }
            at = up;
        }
        for i in (0..path.len() - 1).rev() {
            let (lower, upper) = (path[i], path[i + 1]);
            let held = self.held_mut(conv, owner, upper);
            let (Some(state), Some((older, row))) =
                (held.states.get(&0).cloned(), held.link.clone())
            else {
                return;
            };
            if older != lower {
                return;
            }
            let walker = Chain {
                conv,
                owner: &owner,
                chain: upper,
            };
            let Ok(start) = walker.open_link(&state, lower, &row) else {
                return;
            };
            self.held_mut(conv, owner, lower).states.insert(0, start);
        }
    }

    /// The state of `owner`'s `chain` at `index`, walking up from the nearest one held.
    pub(super) fn state_at(
        &mut self,
        conv: &str,
        owner: Id,
        chain: u32,
        index: u32,
    ) -> Option<Key> {
        self.open_rows(conv, owner, chain);
        if self
            .held_mut(conv, owner, chain)
            .states
            .range(..=index)
            .next()
            .is_none()
        {
            self.down_links(conv, owner, chain);
        }
        let held = self.held_mut(conv, owner, chain);
        if is_gk(chain) && index == 1 && !held.states.contains_key(&1) {
            if let Some(start) = held.states.get(&0).cloned() {
                held.states
                    .insert(1, gk_index1(conv, &owner, chain, &start));
            }
        }
        let (from, state) = held.states.range(..=index).next_back()?;
        let (mut at, mut state) = (*from, state.clone());
        let walker = Chain {
            conv,
            owner: &owner,
            chain,
        };
        while at < index {
            let row = held.steps.get(&at)?;
            state = walker.follow(at, &state, row).ok()?;
            at += 1;
            held.states.insert(at, state.clone());
        }
        Some(state)
    }

    pub(super) fn need(&mut self, conv: &str, owner: Id, chain: u32, index: u32) -> Need {
        if self.state_at(conv, owner, chain, index).is_some() {
            return Need::Have;
        }
        let holds = self.holds.entry(conv.to_string()).or_default();
        if let Some((next, hops)) = holds.walks.get(&(owner, chain)).copied() {
            return if hops < MAX_WALK {
                Need::Ask(ChainAsk {
                    owner,
                    chain: next,
                    from: Some(0),
                })
            } else {
                Need::No
            };
        }
        let held = holds.chains.entry((owner, chain)).or_default();
        if let Some((at, _)) = held.states.range(..=index).next_back() {
            return if held.asked == 0 || index > held.asked_to {
                Need::Ask(ChainAsk {
                    owner,
                    chain,
                    from: Some(*at),
                })
            } else {
                Need::No
            };
        }
        if held.asked < 2 {
            Need::Ask(ChainAsk {
                owner,
                chain,
                from: None,
            })
        } else {
            Need::No
        }
    }

    /// A `ChainPage` is in: the writers' log keys first, then what opens its chains, then
    /// the entries, then the next page. Each ask's answer comes back here.
    pub(in super::super) fn chain_read(&mut self, conv: &str) -> Vec<ClientMessage> {
        let me = self.me;
        let mut out = Vec::new();
        let entries: Vec<(Id, u32)> = self
            .waiting
            .iter()
            .filter(|(c, _)| c == conv)
            .map(|(_, e)| (e.sender, e.epoch))
            .collect();
        let writers: BTreeSet<Id> = entries
            .iter()
            .map(|(s, _)| *s)
            .filter(|s| *s != me)
            .collect();
        if !self.keys_in_hand(conv, &writers, &mut out) {
            self.fetching.insert(conv.to_string(), Fetch::Keys);
            return out;
        }
        let mut asks: BTreeMap<(Id, u32), (ChainAsk, u32, u32)> = BTreeMap::new();
        let mut gk_asks: BTreeSet<(Id, u32)> = BTreeSet::new();
        let mut nothing = false;
        for (owner, epoch) in entries {
            if self.distrusted.contains(&owner)
                || self.keys.contains_key(&(conv.to_string(), owner, epoch))
            {
                continue;
            }
            let (chain, index) = match self.gk_place(conv, owner, epoch) {
                Some(GkPlace::Ask(chain)) => {
                    gk_asks.insert((owner, chain));
                    continue;
                }
                Some(GkPlace::Wait) => continue,
                Some(GkPlace::At(chain, index)) => (chain, index),
                None => epoch_parts(epoch),
            };
            match self.need(conv, owner, chain, index) {
                Need::Ask(a) => {
                    if asks.len() < MAX_CHAIN_ASKS || asks.contains_key(&(owner, a.chain)) {
                        let e = asks.entry((owner, a.chain)).or_insert((a, chain, index));
                        e.2 = e.2.max(index);
                    }
                }
                Need::No => nothing = true,
                Need::Have => {}
            }
        }
        // Which chains are gk chains first: what is not is read as a 0010 one after
        if !gk_asks.is_empty() {
            let chains: Vec<(Id, u32)> = gk_asks.into_iter().take(CHAIN_KEYS_MAX).collect();
            self.fetching.insert(conv.to_string(), Fetch::Wraps);
            self.fetch_asks.push_back(conv.to_string());
            self.gk_reads
                .asked
                .push_back((conv.to_string(), chains.clone()));
            out.push(ask(AccountRequest::EpochChainKeys {
                conv: conv.to_string(),
                chains,
            }));
            return out;
        }
        if !asks.is_empty() {
            self.fetching.insert(conv.to_string(), Fetch::Wraps);
            let asks: Vec<(ChainAsk, u32, u32)> = asks.into_values().collect();
            self.fetch_asks.push_back(conv.to_string());
            let request = AccountRequest::WrapsPage {
                conv: conv.to_string(),
                asks: asks.iter().map(|(a, ..)| a.clone()).collect(),
            };
            self.wraps_asked.push_back(WrapsAsked {
                conv: conv.to_string(),
                asks,
                writer: false,
            });
            out.push(ask(request));
            return out;
        }
        // Nothing on chains opens it: a key of a version before chains may, once a read
        if nothing && self.wraps_known.insert(conv.to_string()) {
            self.fetching.insert(conv.to_string(), Fetch::Wraps);
            out.push(self.ask_wraps(conv));
            return out;
        }
        self.fetching.insert(conv.to_string(), Fetch::Entries);
        let mut events = Vec::new();
        self.drain(&mut out, &mut events);
        self.later.extend(events);
        let after = self.fetched.get(conv).copied().unwrap_or(0);
        let more = self.page_more.remove(conv).unwrap_or(false);
        if more && self.target.contains(conv) {
            self.fetching.insert(conv.to_string(), Fetch::Entries);
            out.push(self.ask_page(conv, after));
        } else {
            self.target.remove(conv);
            if self.unopened.remove(conv).is_some() {
                self.later.push(Event::Unopened {
                    conv: conv.to_string(),
                });
            }
            out.extend(self.fetch_done(conv));
        }
        out
    }

    /// One `ChainPage`.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn on_chain_page(
        &mut self,
        conv: &str,
        entries: &[LogEntry],
        more: bool,
        owed: &[Id],
        skipped: u32,
        upto: i64,
        floor: i64,
        window: u32,
    ) -> Vec<ClientMessage> {
        self.answered(conv);
        self.owed
            .insert(conv.to_string(), owed.iter().copied().collect());
        for e in entries {
            let key = (conv.to_string(), e.seq);
            if !self.opened.contains(&key)
                && !self
                    .waiting
                    .iter()
                    .any(|(c, w)| c == conv && w.seq == e.seq)
            {
                self.waiting.push((conv.to_string(), e.clone()));
            }
        }
        add_unopened(&mut self.unopened, conv, skipped);
        // Cut down to the window: said once, if it passed over this device's own place
        if self
            .cursors
            .get(conv)
            .is_some_and(|c| *c > 0 && floor > c.saturating_add(1))
        {
            self.later.push(Event::Clamped {
                conv: conv.to_string(),
                window,
            });
        }
        let f = self.fetched.entry(conv.to_string()).or_insert(0);
        *f = (*f).max(upto);
        // A page that moves on nothing is a relay going round in circles
        let after = self.page_after.get(conv).copied().unwrap_or(i64::MIN);
        self.page_more
            .insert(conv.to_string(), more && upto > after);
        self.chain_read(conv)
    }

    /// One `WrapsPage`: the rows and steps go where they will be wanted, unopened. A writer
    /// we do not trust has its rows dropped here rather than retried at every entry.
    pub(in super::super) fn on_wraps_page(
        &mut self,
        conv: &str,
        keys: &[ChainKeys],
        served: u32,
    ) -> Vec<ClientMessage> {
        let asked = self
            .wraps_asked
            .iter()
            .position(|a| a.conv == conv)
            .and_then(|at| self.wraps_asked.remove(at));
        let Some(asked) = asked else {
            return Vec::new();
        };
        let holds = self.holds.entry(conv.to_string()).or_default();
        for k in keys.iter().filter(|k| !self.distrusted.contains(&k.owner)) {
            let held = holds.chains.entry((k.owner, k.chain)).or_default();
            if let Some((older, row)) = &k.link {
                if *older < k.chain {
                    held.link = Some((*older, row.clone()));
                    holds.above.insert((k.owner, *older), k.chain);
                }
            }
            let held = holds.chains.entry((k.owner, k.chain)).or_default();
            held.steps
                .extend(k.steps.iter().map(|(i, s)| (*i, s.clone())));
            held.rows.push(ChainKeys {
                link: None,
                steps: Vec::new(),
                ..k.clone()
            });
        }
        // At least the first, or a relay answering nothing has us asking for ever
        for (ask, on, index) in asked.asks.iter().take((served as usize).max(1)) {
            let held = holds.chains.entry((ask.owner, ask.chain)).or_default();
            held.asked = held.asked.saturating_add(1);
            held.asked_to = held.asked_to.max(*index);
            let came = keys
                .iter()
                .any(|k| k.owner == ask.owner && k.chain == ask.chain);
            if ask.chain == *on && came {
                holds.walks.remove(&(ask.owner, *on));
                continue;
            }
            // A run too long for one answer stopped short of this chain: it goes on from
            // the last link it brought, past any links already held
            let from = if came {
                holds
                    .chains
                    .get(&(ask.owner, ask.chain))
                    .and_then(|h| h.link.as_ref())
                    .map(|(older, _)| *older)
            } else {
                keys.iter()
                    .rev()
                    .find(|k| k.owner == ask.owner)
                    .and_then(|k| k.link.as_ref())
                    .map(|(older, _)| *older)
            };
            let next = from.map(|mut n| {
                while n > *on {
                    let link = holds
                        .chains
                        .get(&(ask.owner, n))
                        .and_then(|h| h.link.as_ref());
                    match link {
                        Some((older, _)) => n = *older,
                        None => break,
                    }
                }
                n
            });
            let hops = holds.walks.get(&(ask.owner, *on)).map_or(0, |(_, h)| *h);
            match next.filter(|n| *n >= *on) {
                Some(n) => {
                    holds.walks.insert((ask.owner, *on), (n, hops + 1));
                }
                None => {
                    holds.walks.remove(&(ask.owner, *on));
                }
            }
        }
        if asked.writer {
            let mut w = self.writers.remove(conv).unwrap_or_default();
            self.own_answered(conv, "WrapsPage", &mut w);
            self.writers.insert(conv.to_string(), w);
            return Vec::new();
        }
        self.answered(conv);
        self.chain_read(conv)
    }

    /// An entry on a chain, opened if it can be. `None` in `Ok`: not yet.
    pub(in super::super) fn open_on_chain(
        &mut self,
        conv: &str,
        e: &LogEntry,
        signer: &[u8],
    ) -> Result<Option<(Vec<u8>, u64)>, ()> {
        let (chain, index) = match self.gk_place(conv, e.sender, e.epoch) {
            Some(GkPlace::Ask(_) | GkPlace::Wait) => return Ok(None),
            Some(GkPlace::At(chain, index)) => (chain, index),
            None => epoch_parts(e.epoch),
        };
        match self.need(conv, e.sender, chain, index) {
            Need::Have => {}
            Need::Ask(_) => return Ok(None),
            Need::No => return Err(()),
        }
        let state = self.state_at(conv, e.sender, chain, index).ok_or(())?;
        open_chain_entry(&state, conv, &e.sender, e.epoch, signer, &e.ct)
            .map(Some)
            .map_err(|_| ())
    }

    pub(in super::super) fn count_unopened(&mut self, conv: &str) {
        add_unopened(&mut self.unopened, conv, 1);
    }

    /// News of a key for us: what we found nothing for may have something now.
    pub(in super::super) fn chain_news(&mut self, conv: &str) {
        if let Some(holds) = self.holds.get_mut(conv) {
            for held in holds.chains.values_mut() {
                held.asked = 0;
                held.asked_to = 0;
            }
        }
    }
}
