//! A writer on chains: making chains and buckets, sealing each post to them, answering who joined
//! or left, and the relay's word on what it holds (stored, rekey, our own chains and rows).

use super::*;

impl AccountSync {
    // ── A writer ──────────────────────────────────────────────────────────

    /// What `conv`'s writer needs next, one ask at a time: all it knows is what the relay
    /// answered, so a lost or refused answer only means running this again.
    pub(in super::super) fn advance(&mut self, conv: &str) -> Vec<ClientMessage> {
        if self.logkey_unsettled || self.held || !self.pins_in() {
            return Vec::new();
        }
        let mut w = self.writers.remove(conv).unwrap_or_default();
        let out = self.advance_writer(conv, &mut w);
        self.writers.insert(conv.to_string(), w);
        out
    }

    pub(super) fn advance_writer(&mut self, conv: &str, w: &mut Writer) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        if w.out.is_some() {
            return out;
        }
        if let Some(frame) = w.frames.front().cloned() {
            out.push(self.own_ask(conv, w, frame_name(&frame), frame));
            return out;
        }
        if !w.chains_read {
            let before = w.chains.keys().next().copied();
            let request = AccountRequest::OwnChains {
                conv: conv.to_string(),
                before,
            };
            out.push(self.own_ask(conv, w, "OwnChains", request));
            return out;
        }
        if let Some(ep) = self.gk_wanted(conv, w) {
            // A kept key made this run waits for the vault: another device's may win it
            if !self.kept_unsettled {
                self.make_gk_chain(conv, w, &ep, &mut out);
            }
            return out;
        }
        if !w.standing_read && self.read_standing(conv, w, &mut out) {
            return out;
        }
        let posts = self.outbox.iter().any(|o| o.conv == conv && o.gk.is_none());
        if w.want.is_none() && posts {
            if w.now.is_none() {
                w.want = Some(Want {
                    new_chain: true,
                    ..Want::default()
                });
            } else if w.ended {
                // Nobody to add: who has no seat gets a step at the next post
                w.want = Some(Want {
                    new_chain: true,
                    arrivals: Some(BTreeSet::new()),
                    ..Want::default()
                });
            }
        }
        if w.want.is_some() {
            self.work_on_want(conv, w, &mut out);
        } else if self.joiners.contains_key(conv) {
            self.answer_joiners(conv, w, &mut out);
        }
        out
    }

    /// Goes on from the newest chain: whether an ask went out. A self-wrap that does not open
    /// is one we will not write under, whatever is claimed: the next post starts a new chain.
    pub(super) fn read_standing(
        &mut self,
        conv: &str,
        w: &mut Writer,
        out: &mut Vec<ClientMessage>,
    ) -> bool {
        let me = self.me;
        let Some(n) = w.newest else {
            w.standing_read = true;
            return false;
        };
        let opened = w.chains.get(&n).and_then(|c| {
            let start =
                self_open_state(&self.logkey, &c.self_wrap, conv, &me, chain_epoch(n, 0)?).ok()?;
            Some((c.top, start))
        });
        let Some((top, start)) = opened else {
            w.standing_read = true;
            return false;
        };
        let steps = self
            .holds
            .get(conv)
            .and_then(|h| h.chains.get(&(me, n)))
            .map(|h| &h.steps);
        let at = Chain {
            conv,
            owner: &me,
            chain: n,
        };
        let mut state = start.clone();
        let mut walked = true;
        for i in 0..top {
            let next = steps
                .and_then(|s| s.get(&i))
                .and_then(|row| at.follow(i, &state, row).ok());
            match next {
                Some(s) => state = s,
                None => {
                    walked = false;
                    break;
                }
            }
        }
        if !walked && !w.steps_asked {
            w.steps_asked = true;
            let chain_ask = ChainAsk {
                owner: me,
                chain: n,
                from: None,
            };
            self.wraps_asked.push_back(WrapsAsked {
                conv: conv.to_string(),
                asks: vec![(chain_ask.clone(), n, top)],
                writer: true,
            });
            let request = AccountRequest::WrapsPage {
                conv: conv.to_string(),
                asks: vec![chain_ask],
            };
            out.push(self.own_ask(conv, w, "WrapsPage", request));
            return true;
        }
        w.standing_read = true;
        if walked {
            // Our own entries on it open from here too
            let held = self
                .holds
                .entry(conv.to_string())
                .or_default()
                .chains
                .entry((me, n))
                .or_default();
            held.states.insert(0, start.clone());
            held.states.insert(top, state.clone());
            w.now = Some(Standing {
                chain: n,
                index: top,
                state,
                start,
            });
        }
        false
    }

    pub(super) fn work_on_want(
        &mut self,
        conv: &str,
        w: &mut Writer,
        out: &mut Vec<ClientMessage>,
    ) {
        let Some(mut want) = w.want.take() else {
            return;
        };
        if !want.new_chain {
            let many = want
                .arrivals
                .as_ref()
                .is_none_or(|a| a.len() >= MAX_MISSING);
            if many || w.now.as_ref().is_none_or(|n| n.index >= MAX_TOP) {
                want.new_chain = true;
            }
        }
        let finished = if want.new_chain {
            self.make_chain(conv, w, &mut want, out)
        } else {
            self.make_step(conv, w, &want, out)
        };
        if !finished {
            w.want = Some(want);
        }
    }

    /// Whether every one of `accounts` is in, or known not to be. Asks for those that are not.
    pub(super) fn keys_in_hand(
        &mut self,
        conv: &str,
        accounts: &BTreeSet<Id>,
        out: &mut Vec<ClientMessage>,
    ) -> bool {
        if self.gated_logs.contains(conv) {
            for a in accounts {
                self.reserve_pin(*a);
            }
        }
        out.extend(self.ask_keys(accounts.iter().copied()));
        accounts
            .iter()
            .all(|a| *a == self.me || self.peers.contains_key(a) || self.distrusted.contains(a))
    }

    /// A fresh step, and a row to each person new here: they read from there on.
    pub(super) fn make_step(
        &mut self,
        conv: &str,
        w: &mut Writer,
        want: &Want,
        out: &mut Vec<ClientMessage>,
    ) -> bool {
        let me = self.me;
        let arrivals = want.arrivals.clone().unwrap_or_default();
        if !self.keys_in_hand(conv, &arrivals, out) {
            return false;
        }
        let mut reached: Vec<(Id, Arc<StaticKey>)> = Vec::new();
        let mut blanks: Vec<Id> = Vec::new();
        for a in arrivals.iter().filter(|a| **a != me) {
            match self.static_key(a) {
                Some(key) => reached.push((*a, key)),
                None => blanks.push(*a),
            }
        }
        // The next post is refused again, which is what gives up in the end
        let Some(now) = w
            .now
            .as_ref()
            .filter(|_| !reached.is_empty() || !blanks.is_empty())
        else {
            return true;
        };
        let index = now.index + 1;
        let Some(epoch) = chain_epoch(now.chain, index) else {
            return true;
        };
        let names: Vec<Id> = reached.iter().map(|(a, _)| *a).collect();
        self.announce(conv, &names, false);
        let at = Chain {
            conv,
            owner: &me,
            chain: now.chain,
        };
        let (state, step) = at.step(now.index, &now.state);
        let wraps = reached
            .iter()
            .map(|(a, key)| ChainRow {
                recipient: *a,
                index,
                wrapped: key.wrap_state(&state, conv, &me, epoch, a),
            })
            .chain(blanks.iter().map(|a| ChainRow {
                recipient: *a,
                index,
                wrapped: blank_row(),
            }))
            .collect();
        w.done = Some(Done::Step { index, state });
        w.frames.push_back(AccountRequest::ChainPut {
            conv: conv.to_string(),
            epoch,
            self_wrap: None,
            step: Some(step),
            link: None,
            wraps,
            buckets: Vec::new(),
            seals: Vec::new(),
            // With the switch off this is all a joiner gets, so it is the whole answer
            last: !self.share,
        });
        self.send_next_frame(conv, w, out);
        true
    }

    pub(super) fn send_next_frame(
        &mut self,
        conv: &str,
        w: &mut Writer,
        out: &mut Vec<ClientMessage>,
    ) {
        if let Some(frame) = w.frames.front().cloned() {
            out.push(self.own_ask(conv, w, frame_name(&frame), frame));
        }
    }

    /// Everything a new chain takes, one ask at a time; whether it went out.
    pub(super) fn make_chain(
        &mut self,
        conv: &str,
        w: &mut Writer,
        want: &mut Want,
        out: &mut Vec<ClientMessage>,
    ) -> bool {
        let me = self.me;
        if !w.buckets_read {
            let request = AccountRequest::OwnBuckets {
                conv: conv.to_string(),
                after: w.buckets_after,
            };
            out.push(self.own_ask(conv, w, "OwnBuckets", request));
            return false;
        }
        if w.lost && !want.ids_done {
            want.arrivals = None;
        }
        if want.arrivals.is_none() && !want.ids_done {
            let request = AccountRequest::LogMemberIds {
                conv: conv.to_string(),
                after: want.ids_after,
            };
            out.push(self.own_ask(conv, w, "LogMemberIds", request));
            return false;
        }
        let wanted = self.lists_wanted(conv, w, want);
        if !wanted.is_empty() {
            self.lists_asked.insert(
                conv.to_string(),
                wanted.iter().take(MAX_LISTS).copied().collect(),
            );
            let request = AccountRequest::BucketLists {
                conv: conv.to_string(),
                wanted: wanted.into_iter().take(MAX_LISTS).collect(),
            };
            out.push(self.own_ask(conv, w, "BucketLists", request));
            return false;
        }
        if want.arrivals.is_none() {
            let seated: BTreeSet<Id> = w
                .live
                .values()
                .flat_map(|b| b.list.iter().flatten().map(|s| s.account))
                .collect();
            want.arrivals = Some(
                want.ids
                    .iter()
                    .filter(|a| **a != me && !seated.contains(*a))
                    .copied()
                    .collect(),
            );
            w.lost = false;
            // Whoever this device named and the ids leave out has gone: back, they are new
            if let Some(seen) = self.readers.get_mut(conv) {
                let before = seen.len();
                seen.retain(|a| want.ids.contains(a));
                self.named_changed |= seen.len() != before;
            }
        }
        let arrivals = want.arrivals.clone().unwrap_or_default();
        let mut wanted_keys = arrivals.clone();
        wanted_keys.extend(
            w.live
                .values()
                .flat_map(|b| b.list.iter().flatten().map(|s| s.account)),
        );
        if !self.keys_in_hand(conv, &wanted_keys, out) {
            return false;
        }
        // Named before any seal goes to them, who this device has not named yet
        let mut lists: Vec<(u64, [u8; 32], Vec<Id>)> = Vec::new();
        for (id, b) in &w.live {
            let Some(list) = &b.list else { continue };
            let staying = list
                .iter()
                .filter(|s| !self.leaving(w, want, *id, s))
                .map(|s| s.account)
                .collect();
            lists.push((*id, b.digest, staying));
        }
        for (_, digest, staying) in lists {
            let named = self.named.entry(conv.to_string()).or_default();
            if named.insert(digest) {
                self.memory_changed = true;
                self.named_changed = true;
                self.announce(conv, &staying, false);
            }
        }
        if self.share && !want.proof_done {
            if let Some(chain) = w.now.as_ref().map(|n| n.chain) {
                let request = AccountRequest::OwnChainRows {
                    conv: conv.to_string(),
                    chain,
                    after: want.proof_after,
                };
                out.push(self.own_ask(conv, w, "OwnChainRows", request));
                return false;
            }
        }
        self.build_chain(conv, w, want, &arrivals, out);
        true
    }

    /// Who of a list is to go: as the relay said, as this device was told, or on a log key
    /// other than the one they were seated under. Whoever holds that one keeps the bucket's
    /// key, until someone else in it leaves.
    pub(super) fn leaving(&self, w: &Writer, want: &Want, id: u64, seat: &ListedSeat) -> bool {
        w.leaving_said(want, id, seat)
            || self
                .logkey_of(&seat.account)
                .is_none_or(|k| ListedSeat::new(&seat.account, &k).key_tag != seat.key_tag)
    }

    /// The lists to read before the next chain: of a bucket someone left, of one this device
    /// has not named, and of one to merge. All of them when nobody can say who has no seat.
    pub(super) fn lists_wanted(&self, conv: &str, w: &Writer, want: &Want) -> Vec<(u64, u32)> {
        let named = self.named.get(conv);
        let everyone = want.arrivals.is_none() || !w.gone_seen.is_empty();
        let (small, repack) = w.merges(want);
        w.live
            .iter()
            .filter(|(id, b)| {
                b.list.is_none()
                    && (everyone
                        || !named.is_some_and(|n| n.contains(&b.digest))
                        || want.gone.iter().any(|(_, g)| g == *id)
                        || small.contains(id)
                        || repack.contains(id))
            })
            .map(|(id, b)| (*id, b.version))
            .collect()
    }

    /// A new version or bucket with these seats, each of whom we hold a key for.
    pub(super) fn make_bucket(
        &mut self,
        conv: &str,
        id: u64,
        version: u32,
        seats: &[ListedSeat],
        down: Option<(u32, &[u8; 32])>,
    ) -> (BucketIn, Key, [u8; 32]) {
        let me = self.me;
        let at = Bucket {
            conv,
            owner: &me,
            id,
            version,
        };
        let key = epoch_key();
        let (list, digest) = at.seal_list(&self.logkey, seats);
        let mut rows = vec![WrapIn {
            recipient: me,
            wrapped: at.own_row(&self.logkey, &key, &digest),
        }];
        for s in seats {
            if let Some(sk) = self.static_key(&s.account) {
                rows.push(WrapIn {
                    recipient: s.account,
                    wrapped: sk.wrap_seat(&key, at, &s.account),
                });
            }
        }
        let bucket = BucketIn {
            bucket: id,
            version,
            list,
            seats: rows,
            down: down.map(|(old, old_key)| (old, at.link_down(&key, old, old_key))),
        };
        (bucket, key, digest)
    }

    /// New buckets for `seats`, a bucket's size each, as a merge or an arrival makes them.
    pub(super) fn new_buckets(
        &mut self,
        conv: &str,
        seats: Vec<ListedSeat>,
        deep: bool,
        made: &mut Vec<(BucketIn, bool)>,
        live: &mut BTreeMap<u64, LiveBucket>,
    ) {
        let mut seats = seats;
        seats.sort_unstable();
        seats.dedup_by_key(|s| s.account);
        for chunk in seats.chunks(BUCKET_SEATS) {
            let id = bucket_id();
            let (bucket, key, digest) = self.make_bucket(conv, id, 0, chunk, None);
            made.push((bucket, deep));
            live.insert(
                id,
                LiveBucket {
                    version: 0,
                    key,
                    digest,
                    seats: chunk.len(),
                    list: Some(chunk.to_vec()),
                },
            );
        }
    }

    /// The chain itself. Who it names and whom it reaches is settled by now.
    pub(super) fn build_chain(
        &mut self,
        conv: &str,
        w: &mut Writer,
        want: &Want,
        arrivals: &BTreeSet<Id>,
        out: &mut Vec<ClientMessage>,
    ) {
        let me = self.me;
        // Its epochs above every gk chain of ours too, so none reads as one (`gk_parts`)
        let gk = w.highest(true).filter(|h| is_gk(*h)).map(|h| h >> 11);
        let chain = w.highest(false).max(gk).map_or(1, |h| h.saturating_add(1));
        let Some(epoch0) = chain_epoch(chain, 0) else {
            self.outbox.retain(|o| o.conv != conv);
            self.later.push(Event::NotKept {
                reason: "This channel has used up its keys here.".into(),
            });
            return;
        };
        // At the moment it goes: a switch turned off a moment ago writes no link
        let older: Option<(u32, Key)> = w
            .now
            .as_ref()
            .filter(|_| self.share)
            .map(|o| (o.chain, o.start.clone()));
        let holds = |id: &u64| older.is_none() || want.proof.buckets.contains(id);
        let reachable = |s: &mut Self, seats: Vec<ListedSeat>| -> Vec<ListedSeat> {
            seats
                .into_iter()
                .filter(|seat| s.static_key(&seat.account).is_some())
                .collect()
        };
        let (small, repack) = w.merges(want);
        let mut next: BTreeMap<u64, LiveBucket> = BTreeMap::new();
        // What is new in this chain: rows to send, with whether its people held the start
        let mut made: Vec<(BucketIn, bool)> = Vec::new();
        let mut kept: Vec<(u64, bool)> = Vec::new();
        let (mut merge_small, mut small_deep) = (Vec::new(), true);
        let (mut merge_pack, mut pack_deep) = (Vec::new(), true);
        let ids: Vec<u64> = w.live.keys().copied().collect();
        for id in ids {
            let deep = holds(&id);
            let Some(b) = w.live.get(&id) else { continue };
            let (version, key, digest, seats) = (b.version, b.key.clone(), b.digest, b.seats);
            let Some(list) = b.list.clone() else {
                kept.push((id, deep));
                next.insert(
                    id,
                    LiveBucket {
                        version,
                        key,
                        digest,
                        seats,
                        list: None,
                    },
                );
                continue;
            };
            let staying: Vec<ListedSeat> = list
                .iter()
                .filter(|s| !self.leaving(w, want, id, s))
                .copied()
                .collect();
            let staying = reachable(self, staying);
            self.forget_named(
                conv,
                list.iter()
                    .map(|s| s.account)
                    .filter(|a| !staying.iter().any(|s| s.account == *a)),
            );
            if small.contains(&id) {
                merge_small.extend(staying);
                small_deep &= deep;
            } else if repack.contains(&id) {
                merge_pack.extend(staying);
                pack_deep &= deep;
            } else if staying.is_empty() {
                // Nobody left to seal to
            } else if staying.len() == list.len() {
                kept.push((id, deep));
                next.insert(
                    id,
                    LiveBucket {
                        version,
                        key,
                        digest,
                        seats: list.len(),
                        list: Some(list),
                    },
                );
            } else {
                let new_version = version + 1;
                let (bucket, new_key, new_digest) =
                    self.make_bucket(conv, id, new_version, &staying, Some((version, &key)));
                made.push((bucket, deep));
                next.insert(
                    id,
                    LiveBucket {
                        version: new_version,
                        key: new_key,
                        digest: new_digest,
                        seats: staying.len(),
                        list: Some(staying),
                    },
                );
            }
        }
        // Arrivals. Whoever holds the start of the chain linked to may share a bucket with
        // others who do; a bucket with anyone else in it counts as not holding it.
        let seat_of = |s: &mut Self, a: &Id| -> Option<ListedSeat> {
            s.static_key(a)?;
            let k = s.logkey_of(a)?;
            Some(ListedSeat::new(a, &k))
        };
        let mut deep_arrivals = Vec::new();
        let mut shallow_arrivals = Vec::new();
        let mut blanks: Vec<Id> = Vec::new();
        for a in arrivals {
            let Some(seat) = seat_of(self, a) else {
                if *a != me {
                    blanks.push(*a);
                }
                continue;
            };
            if older.is_none() || want.proof.people.contains(a) {
                deep_arrivals.push(seat);
            } else {
                shallow_arrivals.push(seat);
            }
        }
        let names: Vec<Id> = deep_arrivals
            .iter()
            .chain(&shallow_arrivals)
            .map(|s| s.account)
            .collect();
        self.announce(conv, &names, false);
        if small.is_empty() {
            self.new_buckets(conv, deep_arrivals, true, &mut made, &mut next);
            self.new_buckets(conv, shallow_arrivals, false, &mut made, &mut next);
        } else {
            small_deep &= shallow_arrivals.is_empty();
            merge_small.extend(deep_arrivals);
            merge_small.extend(shallow_arrivals);
        }
        self.new_buckets(conv, merge_small, small_deep, &mut made, &mut next);
        self.new_buckets(conv, merge_pack, pack_deep, &mut made, &mut next);

        let start = epoch_key();
        let at = Chain {
            conv,
            owner: &me,
            chain,
        };
        let self_wrap = self_wrap_state(&self.logkey, &start, conv, &me, epoch0);
        // A link only if someone can use it. Without one index 0 opens that chain alone, so
        // it goes to everyone.
        let any_deep = kept.iter().any(|(_, deep)| *deep) || made.iter().any(|(_, deep)| *deep);
        let link = older
            .as_ref()
            .filter(|_| any_deep)
            .map(|(chain, older_start)| (*chain, at.link(&start, *chain, older_start)));
        let any_shallow = link.is_some()
            && (kept.iter().any(|(_, deep)| !*deep) || made.iter().any(|(_, deep)| !*deep));
        // Whoever does not hold the start of the chain it names gets index 1, in the same put:
        // nothing is ever written at index 0 of such a chain, and the link stays out of reach.
        let (index, state, step) = if any_shallow {
            let (s1, row) = at.step(0, &start);
            (1, s1, Some(row))
        } else {
            (0, start.clone(), None)
        };
        let Some(epoch) = chain_epoch(chain, index) else {
            return;
        };
        let seal_to = |id: u64, version: u32, key: &[u8; 32], deep: bool| -> ChainSeal {
            let (seal_index, sealed_state) = if index == 1 && !deep {
                (1, &*state)
            } else {
                (0, &*start)
            };
            ChainSeal {
                bucket: id,
                version,
                index: seal_index,
                sealed: Bucket {
                    conv,
                    owner: &me,
                    id,
                    version,
                }
                .seal_state(key, chain, seal_index, sealed_state),
            }
        };
        let mut seals: VecDeque<ChainSeal> = VecDeque::new();
        for (id, deep) in &kept {
            if let Some(b) = next.get(id) {
                seals.push_back(seal_to(*id, b.version, &b.key, *deep));
            }
        }
        let mut frames: Vec<(Vec<BucketIn>, Vec<ChainSeal>)> = vec![(Vec::new(), Vec::new())];
        let frame_room = |f: &(Vec<BucketIn>, Vec<ChainSeal>), adding: usize| {
            let used: usize =
                f.0.iter()
                    .map(|b| 200 + b.list.len() + b.seats.len() * 112)
                    .sum::<usize>()
                    + f.1.len() * 96;
            used + adding <= FRAME_BYTES
        };
        // While a writer has a live bucket, a frame takes a few new ones only
        let new_cap = if w.newest.is_some() {
            MAX_NEW_BUCKETS
        } else {
            usize::MAX
        };
        for (bucket, deep) in made {
            let size = 200 + bucket.list.len() + bucket.seats.len() * 112 + 96;
            let is_new = bucket.down.is_none();
            let fits = frames.last().is_some_and(|f| {
                frame_room(f, size)
                    && (!is_new || f.0.iter().filter(|b| b.down.is_none()).count() < new_cap)
            });
            if !fits {
                frames.push((Vec::new(), Vec::new()));
            }
            let Some(b) = next.get(&bucket.bucket) else {
                continue;
            };
            let seal = seal_to(bucket.bucket, b.version, &b.key, deep);
            if let Some(f) = frames.last_mut() {
                f.0.push(bucket);
                f.1.push(seal);
            }
        }
        while let Some(seal) = seals.pop_front() {
            if !frames.last().is_some_and(|f| frame_room(f, 96)) {
                frames.push((Vec::new(), Vec::new()));
            }
            if let Some(f) = frames.last_mut() {
                f.1.push(seal);
            }
        }
        let blank_rows: Vec<ChainRow> = blanks
            .iter()
            .map(|a| ChainRow {
                recipient: *a,
                index,
                wrapped: blank_row(),
            })
            .collect();
        let count = frames.len() + blank_rows.chunks(ROWS_PER_FRAME).len();
        let whole = frames
            .into_iter()
            .map(|(buckets, seals)| (buckets, seals, Vec::new()))
            .chain(
                blank_rows
                    .chunks(ROWS_PER_FRAME)
                    .map(|rows| (Vec::new(), Vec::new(), rows.to_vec())),
            );
        let mut link = link;
        let mut step = step;
        let mut first_wrap = Some(self_wrap.clone());
        for (i, (buckets, seals, wraps)) in whole.enumerate() {
            w.frames.push_back(AccountRequest::ChainPut {
                conv: conv.to_string(),
                epoch,
                self_wrap: first_wrap.take(),
                step: step.take(),
                link: link.take().filter(|_| i == 0),
                wraps,
                buckets,
                seals,
                last: i + 1 == count,
            });
        }
        let older_chain = older.map(|(chain, _)| chain).filter(|_| any_deep);
        w.done = Some(Done::Chain {
            standing: Standing {
                chain,
                index,
                state,
                start,
            },
            live: next,
            info: OwnChain {
                chain,
                top: index,
                done: true,
                self_wrap,
                older: older_chain,
            },
        });
        self.send_next_frame(conv, w, out);
    }

    /// Whether an answer to `joiners` waits, as a sharer whose answer holds a gk chain's start
    /// (one no link reaches): for our kept key, made this run, to be in the vault; or for a
    /// joiner's kept key, asked for once more with its log key, as it may have been published
    /// a moment after it joined. A joiner without one past that gets a blank there.
    pub(super) fn gk_tops_wait(
        &mut self,
        w: &Writer,
        joiners: &BTreeSet<Id>,
        out: &mut Vec<ClientMessage>,
    ) -> bool {
        let linked: BTreeSet<u32> = w.chains.values().filter_map(|c| c.older).collect();
        let gk_top = w
            .chains
            .values()
            .any(|c| c.done && is_gk(c.chain) && !linked.contains(&c.chain));
        if !gk_top {
            return false;
        }
        if self.kept_unsettled {
            return true;
        }
        let missing: Vec<Id> = joiners
            .iter()
            .filter(|j| self.peers.get(*j).is_some_and(|p| p.kem.is_none()))
            .filter(|j| !self.kem_misses.contains(*j))
            .copied()
            .collect();
        if missing.is_empty() {
            return false;
        }
        for j in &missing {
            self.kem_misses.insert(*j);
            self.peers.remove(j);
            self.asked_keys.remove(j);
        }
        out.extend(self.ask_keys(missing));
        true
    }

    /// Who joined and waits for our answer. With the switch and the right on: the start of
    /// each chain no link reaches, so one row and the links open all we kept. Otherwise a
    /// fresh step: they read from there.
    pub(super) fn answer_joiners(
        &mut self,
        conv: &str,
        w: &mut Writer,
        out: &mut Vec<ClientMessage>,
    ) {
        let me = self.me;
        let Some(joiners) = self.joiners.get(conv) else {
            return;
        };
        let joiners: BTreeSet<Id> = joiners.iter().copied().collect();
        if !self.keys_in_hand(conv, &joiners, out) {
            return;
        }
        if self.share && !w.all_chains {
            let before = w.chains.keys().next().copied();
            let request = AccountRequest::OwnChains {
                conv: conv.to_string(),
                before,
            };
            out.push(self.own_ask(conv, w, "OwnChains", request));
            return;
        }
        // And what a version before chains kept under our epochs, once they are in: a read
        // marks them known as it asks for them
        let wraps_due =
            !self.wraps_known.contains(conv) || self.fetching.get(conv) == Some(&Fetch::Wraps);
        if self.share && wraps_due {
            if !self.fetching.contains_key(conv) {
                self.fetching.insert(conv.to_string(), Fetch::Wraps);
                out.push(self.ask_wraps(conv));
            }
            return;
        }
        if self.share && self.gk_tops_wait(w, &joiners, out) {
            return;
        }
        self.joiners.remove(conv);
        if !self.share {
            if w.now.is_some() && !joiners.is_empty() {
                w.want = Some(Want {
                    arrivals: Some(joiners),
                    ..Want::default()
                });
                self.work_on_want(conv, w, out);
            }
            return;
        }
        let people: Vec<(Id, Option<Arc<StaticKey>>)> =
            joiners.iter().map(|j| (*j, self.static_key(j))).collect();
        let names: Vec<Id> = people
            .iter()
            .filter(|(_, key)| key.is_some())
            .map(|(j, _)| *j)
            .collect();
        self.announce(conv, &names, true);
        let old: Vec<(u32, Key)> = self
            .keys
            .iter()
            .filter(|((c, o, _), _)| c == conv && *o == me)
            .map(|((_, _, e), k)| (*e, k.clone()))
            .collect();
        for (epoch, key) in old {
            let wraps = self.wraps_for(&names, &key, conv, epoch);
            for chunk in wraps.chunks(WRAPS_PER_FRAME) {
                w.frames.push_back(AccountRequest::EpochPut {
                    conv: conv.to_string(),
                    epoch,
                    wraps: chunk.to_vec(),
                });
            }
        }
        // Every top, however many: a gk chain links back only while its device shares, so
        // each epoch a device posted in without sharing leaves one, and nothing else reaches
        // what it holds. The relay keeps a row at each: it counts our tops (RV g4 review2).
        let linked: BTreeSet<u32> = w.chains.values().filter_map(|c| c.older).collect();
        let tops: Vec<(u32, u32, Key)> = w
            .chains
            .values()
            .filter(|c| c.done && !linked.contains(&c.chain))
            .filter_map(|c| {
                let start = self.own_start(conv, c.chain, &c.self_wrap)?;
                Some((c.chain, c.top, start))
            })
            .collect();
        // The blanks go once, in a frame that ends the answer: all they are for is to end
        // the wait of someone who can read none of this. Keys of nothing still end it.
        let fallback: Option<(u32, u32)> = w
            .chains
            .values()
            .rfind(|c| c.done)
            .map(|c| (c.chain, c.top))
            .filter(|_| tops.is_empty());
        // A gk chain's start goes to a newcomer only by a hybrid row, to its kept key as well
        // as its log key: whoever breaks X25519 opens a row of the static shape alone from
        // the relay's database, and every older chain by the links with it. Without a kept
        // key a newcomer gets a blank there, as one without a log key does. Every row of one
        // person comes before the frame that ends their wait, the last top's.
        let row_to = |s: &Self, j: &Id, key: &StaticKey, chain: u32, start: &Key| {
            let at_start = chain_at(chain, 0)?;
            if !is_gk(chain) {
                return Some(key.wrap_state(start, conv, &me, at_start, j));
            }
            let kem = s.peers.get(j)?.kem.as_ref()?;
            Some(key.wrap_state_pq(kem, start, conv, &me, at_start, j))
        };
        for (i, (chain, top, start)) in tops.iter().enumerate() {
            let Some(at_top) = chain_at(*chain, *top) else {
                continue;
            };
            let last = i + 1 == tops.len();
            let per_frame = if is_gk(*chain) {
                PQ_ROWS_PER_FRAME
            } else {
                ROWS_PER_FRAME
            };
            for chunk in people.chunks(per_frame) {
                let wraps: Vec<ChainRow> = chunk
                    .iter()
                    .filter_map(|(j, key)| {
                        let row = key.as_ref().and_then(|k| row_to(self, j, k, *chain, start));
                        match row {
                            Some(wrapped) => Some(ChainRow {
                                recipient: *j,
                                index: 0,
                                wrapped,
                            }),
                            None => last.then(|| ChainRow {
                                recipient: *j,
                                index: blank_at(*chain, *top),
                                wrapped: blank_for(*chain),
                            }),
                        }
                    })
                    .collect();
                if !wraps.is_empty() {
                    w.frames.push_back(rows_frame(conv, at_top, wraps, last));
                }
            }
        }
        if let Some((chain, top)) = fallback {
            if let Some(at_top) = chain_at(chain, top) {
                let per_frame = if is_gk(chain) {
                    PQ_ROWS_PER_FRAME
                } else {
                    ROWS_PER_FRAME
                };
                for chunk in people.chunks(per_frame) {
                    let wraps = chunk
                        .iter()
                        .map(|(j, _)| ChainRow {
                            recipient: *j,
                            index: blank_at(chain, top),
                            wrapped: blank_for(chain),
                        })
                        .collect();
                    w.frames.push_back(rows_frame(conv, at_top, wraps, true));
                }
            }
        }
        for (j, _) in &people {
            self.kem_misses.remove(j);
        }
        if !w.frames.is_empty() {
            w.done = Some(Done::Rows {
                joiners: joiners.into_iter().collect(),
            });
            self.send_next_frame(conv, w, out);
        }
    }

    /// A post, sealed under the chain's state, if it can go now.
    pub(in super::super) fn seal_on_chain(&mut self, o: &Outgoing) -> Option<(u32, Vec<u8>)> {
        let w = self.writers.get(&o.conv)?;
        if !w.ready() {
            return None;
        }
        let now = w.now.as_ref()?;
        let epoch = chain_epoch(now.chain, now.index)?;
        let ct = seal_chain_entry(
            &now.state,
            &o.conv,
            &self.me,
            epoch,
            &self.logkey,
            &o.envelope,
            o.sent_at,
        );
        Some((epoch, ct))
    }

    /// Counts a round that got nothing through; past `MAX_REKEYS`, what waits is given up on.
    pub(in super::super) fn round(&mut self, conv: &str, events: &mut Vec<Event>) {
        let n = self.rekeys.entry(conv.to_string()).or_insert(0);
        *n += 1;
        if *n > MAX_REKEYS {
            self.give_up(conv, events);
        }
    }

    pub(super) fn give_up(&mut self, conv: &str, events: &mut Vec<Event>) {
        self.rekeys.remove(conv);
        self.joiners.remove(conv);
        if let Some(w) = self.writers.get_mut(conv) {
            w.want = None;
        }
        if self.outbox.iter().any(|o| o.conv == conv) {
            self.outbox.retain(|o| o.conv != conv);
            events.push(Event::NotKept {
                reason: "the people this channel keeps messages for could not all be reached"
                    .into(),
            });
        }
    }

    /// Someone may have a new log key: asked afresh, so the row goes to that one, not the old.
    pub(super) fn forget_keys(&mut self, accounts: &BTreeSet<Id>) {
        for a in accounts {
            self.peers.remove(a);
            self.asked_keys.remove(a);
            self.distrusted.remove(a);
        }
    }

    /// `ChainRekey`, in answer to a post or a frame.
    pub(in super::super) fn on_chain_rekey(
        &mut self,
        conv: &str,
        new_chain: bool,
        missing: &[Id],
        gone: &[(Id, u64)],
        events: &mut Vec<Event>,
    ) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        let posted = self.in_flight.iter().position(|(c, ..)| c == conv);
        // Answering nothing of ours: a relay does not get to start a chain unasked
        if posted.is_none() && w.out != Some("ChainPut") {
            self.own_answered(conv, "ChainPut", &mut w);
            self.writers.insert(conv.to_string(), w);
            return;
        }
        if let Some(at) = posted {
            self.append_idle = 0;
            if let Some((_, _, Some(o))) = self.in_flight.remove(at) {
                // In the order they were written.
                let at = self
                    .outbox
                    .iter()
                    .position(|x| x.sent_at > o.sent_at)
                    .unwrap_or(self.outbox.len());
                self.outbox.insert(at, o);
            }
        } else {
            self.own_answered(conv, "ChainPut", &mut w);
        }
        let rekey = w.rekey.get_or_insert_with(Rekey::default);
        rekey.new_chain |= new_chain;
        rekey.missing.extend(missing.iter().copied());
        rekey.gone.extend(gone.iter().copied());
        // The rest of what went under this key come back one by one; a chain being made
        // answers it anyway
        let settled = !self.in_flight.iter().any(|(c, ..)| c == conv);
        if posted.is_none() || (settled && w.frames.is_empty()) {
            if posted.is_none() {
                // What was stored of the frames before this one is not what we took it for
                if let Some(Done::Rows { joiners }) = w.done.take() {
                    self.joiners
                        .entry(conv.to_string())
                        .or_default()
                        .extend(joiners);
                }
                w.read_again();
            }
            if let Some(r) = w.rekey.take() {
                self.writers.insert(conv.to_string(), w);
                self.apply_rekey(conv, r, events);
                return;
            }
        }
        self.writers.insert(conv.to_string(), w);
    }

    /// Out of what this device has named: if they come back, they are named again.
    pub(super) fn forget_named(&mut self, conv: &str, gone: impl IntoIterator<Item = Id>) {
        if let Some(seen) = self.readers.get_mut(conv) {
            for a in gone {
                self.named_changed |= seen.remove(&a);
            }
        }
    }

    /// A refusal waited for the rest of what went under its key: that has come now, however
    /// it came. Whether it went on.
    pub(in super::super) fn settle_rekey(&mut self, conv: &str, events: &mut Vec<Event>) -> bool {
        if self.in_flight.iter().any(|(c, ..)| c == conv) {
            return false;
        }
        let Some(w) = self.writers.get_mut(conv).filter(|w| w.frames.is_empty()) else {
            return false;
        };
        let Some(r) = w.rekey.take() else {
            return false;
        };
        self.apply_rekey(conv, r, events);
        true
    }

    pub(super) fn apply_rekey(&mut self, conv: &str, r: Rekey, events: &mut Vec<Event>) {
        self.forget_keys(&r.missing);
        self.forget_named(conv, r.gone.iter().map(|(a, _)| *a));
        let new_chain = r.new_chain;
        let stuck = {
            let Some(w) = self.writers.get_mut(conv) else {
                return;
            };
            if new_chain {
                let whole = r.missing.len() < MAX_ARRIVALS && r.gone.len() < MAX_GONE;
                let arrivals = whole.then_some(r.missing.clone());
                w.want = Some(Want {
                    new_chain: true,
                    arrivals,
                    gone: r.gone,
                    ..Want::default()
                });
                true
            } else if !r.missing.is_empty() {
                // Only the same people again is no progress: a stream of new ones is
                let same = w.last_missing == r.missing;
                w.last_missing = r.missing.clone();
                w.want = Some(Want {
                    arrivals: Some(r.missing),
                    ..Want::default()
                });
                same
            } else {
                w.read_again();
                true
            }
        };
        if stuck {
            self.round(conv, events);
        }
    }

    /// `ChainStored`: the next frame, or what they all came to.
    pub(in super::super) fn on_chain_stored(
        &mut self,
        conv: &str,
        behind: bool,
        what: &str,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        let ours = w.out == Some(what);
        self.own_answered(conv, what, &mut w);
        if !ours {
            self.writers.insert(conv.to_string(), w);
            return;
        }
        if behind {
            if let Some(Done::Rows { joiners }) = w.done.take() {
                self.joiners
                    .entry(conv.to_string())
                    .or_default()
                    .extend(joiners);
            }
            // What was wanted came of what we no longer take for true: the next refusal
            // says afresh. A relay that says this for ever gets nothing more than rounds.
            w.want = None;
            w.read_again();
            w.behinds += 1;
            let many = w.behinds > MAX_BEHINDS;
            if many {
                w.behinds = 0;
            }
            self.writers.insert(conv.to_string(), w);
            if many {
                self.give_up(conv, events);
            }
            return;
        }
        w.frames.pop_front();
        w.behinds = 0;
        if !w.frames.is_empty() {
            self.send_next_frame(conv, &mut w, out);
            self.writers.insert(conv.to_string(), w);
            return;
        }
        match w.done.take() {
            Some(Done::Chain {
                standing,
                live,
                info,
            }) => {
                let held = self
                    .holds
                    .entry(conv.to_string())
                    .or_default()
                    .chains
                    .entry((self.me, standing.chain))
                    .or_default();
                held.states.insert(0, standing.start.clone());
                held.states.insert(standing.index, standing.state.clone());
                let named = self.named.entry(conv.to_string()).or_default();
                named.clear();
                named.extend(live.values().map(|b| b.digest));
                self.memory_changed = true;
                self.named_changed = true;
                w.newest = Some(standing.chain);
                w.chains.insert(standing.chain, info);
                w.now = Some(standing);
                w.live = live;
                w.ended = false;
                w.gone_seen.clear();
            }
            Some(Done::Step { index, state }) => {
                if let Some(now) = w.now.as_mut() {
                    now.index = index;
                    now.state = state;
                    let (chain, state) = (now.chain, now.state.clone());
                    if let Some(c) = w.chains.get_mut(&chain) {
                        c.top = index;
                    }
                    self.holds
                        .entry(conv.to_string())
                        .or_default()
                        .chains
                        .entry((self.me, chain))
                        .or_default()
                        .states
                        .insert(index, state);
                }
            }
            Some(Done::Rows { .. }) => {
                self.rekeys.remove(conv);
            }
            Some(Done::Gk {
                standing,
                start,
                info,
            }) => {
                let held = self
                    .holds
                    .entry(conv.to_string())
                    .or_default()
                    .chains
                    .entry((self.me, standing.chain))
                    .or_default();
                held.states.insert(0, start);
                held.states.insert(standing.index, standing.state.clone());
                w.newest = Some(standing.chain);
                w.chains.insert(standing.chain, info);
                w.gk = Some(standing);
            }
            None => {}
        }
        // A refusal from before what just went through says nothing about it
        w.rekey = None;
        self.writers.insert(conv.to_string(), w);
    }

    pub(in super::super) fn on_own_chains(
        &mut self,
        conv: &str,
        newest: Option<u32>,
        chains: &[OwnChain],
        more: bool,
    ) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, "OwnChains", &mut w);
        w.newest = newest;
        let lowest = w.chains.keys().next().copied();
        w.chains.extend(chains.iter().map(|c| (c.chain, c.clone())));
        w.chains_read = true;
        // Each of these pages goes on only past the last: a page that does not is the end
        w.all_chains = !more || w.chains.keys().next().copied() == lowest;
        self.writers.insert(conv.to_string(), w);
    }

    /// Our buckets as they stand. Only one the newest chain is sealed to is one to go on
    /// with: the rest were merged away, or came of a chain never finished. A row that does
    /// not open, a dead one or one the relay moved here from another channel, is a bucket
    /// lost: nobody is sealed to on its strength.
    pub(in super::super) fn on_own_buckets(
        &mut self,
        conv: &str,
        buckets: &[OwnBucket],
        more: bool,
    ) {
        let me = self.me;
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, "OwnBuckets", &mut w);
        for b in buckets.iter().filter(|b| b.sealed) {
            let at = Bucket {
                conv,
                owner: &me,
                id: b.bucket,
                version: b.version,
            };
            match at.open_own_row(&self.logkey, &b.own_row) {
                Ok((key, digest)) => {
                    w.live.insert(
                        b.bucket,
                        LiveBucket {
                            version: b.version,
                            key,
                            digest,
                            seats: b.seats as usize,
                            list: None,
                        },
                    );
                }
                Err(_) => w.lost = true,
            }
        }
        let last = buckets.last().map(|b| b.bucket);
        w.buckets_read = !more || last <= w.buckets_after;
        w.buckets_after = last;
        self.writers.insert(conv.to_string(), w);
    }

    /// The lists asked for. One absent, or not the one our own row names, is a bucket lost.
    pub(in super::super) fn on_bucket_lists(&mut self, conv: &str, lists: &[(u64, u32, Vec<u8>)]) {
        let me = self.me;
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, "BucketLists", &mut w);
        for (id, version) in self.lists_asked.remove(conv).unwrap_or_default() {
            let sealed = lists
                .iter()
                .find(|(b, v, _)| *b == id && *v == version)
                .map(|(_, _, s)| s);
            let opened = w.live.get(&id).and_then(|b| {
                let at = Bucket {
                    conv,
                    owner: &me,
                    id,
                    version,
                };
                at.open_list(&self.logkey, sealed?, &b.digest).ok()
            });
            match opened {
                Some(list) => {
                    if let Some(b) = w.live.get_mut(&id) {
                        b.seats = list.len();
                        b.list = Some(list);
                    }
                }
                None => {
                    w.live.remove(&id);
                    w.lost = true;
                    if let Some(want) = w.want.as_mut() {
                        want.arrivals = None;
                    }
                }
            }
        }
        self.writers.insert(conv.to_string(), w);
    }

    pub(in super::super) fn on_member_ids(&mut self, conv: &str, ids: &[Id], more: bool) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, "LogMemberIds", &mut w);
        let mut too_many = false;
        if let Some(want) = w.want.as_mut() {
            want.ids.extend(ids.iter().copied());
            let last = ids.last().copied();
            want.ids_done = !more || last <= want.ids_after;
            want.ids_after = last;
            too_many = want.ids.len() > MOST_READERS;
        }
        self.writers.insert(conv.to_string(), w);
        if too_many {
            self.writer_refused(conv, "LogMemberIds");
            self.later.push(Event::NotKept {
                reason: "This channel has more readers than an app can keep track of.".into(),
            });
        }
    }

    /// Who held the start of the chain a new one will link to, on the writer's own proof: a
    /// bucket whose seal there opens at index 0, down its links, to the start this device
    /// holds. So never the relay's index, and what it leaves out fails to not index 0.
    pub(in super::super) fn on_own_rows(
        &mut self,
        conv: &str,
        chain: u32,
        seals: &[ChainSeal],
        direct: &[ChainRow],
        links: &[(u64, u32, u32, Vec<u8>)],
        more: bool,
    ) {
        let me = self.me;
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, "OwnChainRows", &mut w);
        let start = w
            .now
            .as_ref()
            .filter(|n| n.chain == chain)
            .map(|n| n.start.clone());
        let mut buckets = Vec::new();
        let mut people = Vec::new();
        if let Some(start) = &start {
            for s in seals.iter().filter(|s| s.index == 0) {
                let Some(b) = w.live.get(&s.bucket) else {
                    continue;
                };
                let (mut key, mut version) = (b.key.clone(), b.version);
                while version > s.version {
                    let Some((_, _, old, link)) = links
                        .iter()
                        .find(|(id, new, ..)| *id == s.bucket && *new == version)
                    else {
                        break;
                    };
                    let at = Bucket {
                        conv,
                        owner: &me,
                        id: s.bucket,
                        version,
                    };
                    let Ok(k) = at.open_link_down(&key, *old, link) else {
                        break;
                    };
                    key = k;
                    version = *old;
                }
                let at = Bucket {
                    conv,
                    owner: &me,
                    id: s.bucket,
                    version,
                };
                if version == s.version && at.seal_holds_start(&key, chain, &s.sealed, start) {
                    buckets.push(s.bucket);
                }
            }
            for r in direct.iter().filter(|r| r.index == 0) {
                let Some(sk) = self.static_key(&r.recipient) else {
                    continue;
                };
                if sk.row_holds_start(&r.wrapped, conv, &me, chain, &r.recipient, start) {
                    people.push(r.recipient);
                }
            }
        }
        if let Some(want) = w.want.as_mut() {
            want.proof.buckets.extend(buckets);
            want.proof.people.extend(people);
            let last = direct.last().map(|r| r.recipient);
            want.proof_done = !more || last <= want.proof_after;
            want.proof_after = last;
        }
        self.writers.insert(conv.to_string(), w);
    }

    /// A writer's ask was refused for now: it goes again at the next tick.
    pub(in super::super) fn writer_held(&mut self, conv: &str, what: &str) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, what, &mut w);
        self.writers.insert(conv.to_string(), w);
    }

    /// What is waiting on log keys, now some came.
    pub(in super::super) fn advance_waiting(&mut self) -> Vec<ClientMessage> {
        let due: Vec<String> = self
            .writers
            .iter()
            .filter(|(_, w)| w.out.is_none() && w.want.is_some())
            .map(|(conv, _)| conv.clone())
            .collect();
        due.iter().flat_map(|conv| self.advance(conv)).collect()
    }

    /// The group epoch (generation, epoch) of `conv`'s gk chain start now out, if one is.
    pub(in super::super) fn gk_start_out(&self, conv: &str) -> Option<(Id, u32)> {
        match self.writers.get(conv)?.frames.front()? {
            AccountRequest::EpochChainStart { gen, gk_epoch, .. } => Some((*gen, *gk_epoch)),
            _ => None,
        }
    }

    /// `conv`'s writer was refused, not for now: it starts over at the next post.
    pub(in super::super) fn writer_refused(&mut self, conv: &str, what: &str) {
        let mut w = self.writers.remove(conv).unwrap_or_default();
        self.own_answered(conv, what, &mut w);
        w.want = None;
        w.rekey = None;
        w.read_again();
        self.writers.insert(conv.to_string(), w);
        self.outbox.retain(|o| o.conv != conv);
        self.joiners.remove(conv);
        self.rekeys.remove(conv);
    }

    /// Told someone is gone from this channel, or out of it ourselves. Whatever the relay
    /// says, this chain ends at the next post, and a list is named again before anything is
    /// sealed to it: a person the relay later seats again without a word is named that way.
    pub(in super::super) fn end_chain(&mut self, conv: &str, account: Option<Id>) {
        if let Some(a) = account {
            if let Some(seen) = self.readers.get_mut(conv) {
                seen.remove(&a);
            }
        }
        self.named.remove(conv);
        self.memory_changed = true;
        self.named_changed = true;
        let w = self.writers.entry(conv.to_string()).or_default();
        w.ended = true;
        w.gone_seen.extend(account);
        // A chain being put together right now goes through with that person in it
        if w.out == Some("ChainPut") || !w.frames.is_empty() {
            // And the rest of an answer goes round again, or they wait for good
            if let Some(Done::Rows { joiners }) = w.done.take() {
                self.joiners
                    .entry(conv.to_string())
                    .or_default()
                    .extend(joiners);
            }
            w.frames.clear();
            w.read_again();
        }
    }

    /// Someone who was in a channel's list is gone from it (`MemberGone`). Out of any answer
    /// to joiners; and a chain ends here only if this device could have reached them, since
    /// a new chain costs from a budget of 60 an hour. Someone only another device of ours
    /// reached ends it by the relay's `ChainRekey`, which this device cannot tell from a
    /// relay hiding the leave anyway.
    pub(in super::super) fn someone_left(&mut self, conv: &str, account: &Id) {
        if let Some(waiting) = self.joiners.get_mut(conv) {
            waiting.remove(account);
        }
        let w = self.writers.get_mut(conv);
        let listed = w.as_ref().is_some_and(|w| {
            w.live
                .values()
                .any(|b| b.list.iter().flatten().any(|s| s.account == *account))
        });
        if let Some(Done::Rows { joiners }) = w.and_then(|w| w.done.as_mut()) {
            joiners.retain(|j| j != account);
        }
        if listed || self.readers.get(conv).is_some_and(|r| r.contains(account)) {
            self.end_chain(conv, Some(*account));
        }
    }

    /// Our chains and buckets here are gone: the next post starts afresh, with no link.
    pub(in super::super) fn purged(&mut self, conv: Option<&str>) {
        match conv {
            Some(c) => {
                self.writers.remove(c);
                self.named.remove(c);
            }
            None => {
                self.writers.clear();
                self.named.clear();
            }
        }
        self.memory_changed = true;
        self.named_changed = true;
    }

    /// Every couple of seconds: an answer that never came means reading back again, and what
    /// was refused for now goes on.
    pub(in super::super) fn tick_writers(&mut self) -> Vec<ClientMessage> {
        let mut lost = Vec::new();
        for (conv, w) in &mut self.writers {
            if w.out.is_some() {
                w.idle += 1;
                if w.idle >= LOST_AFTER_TICKS {
                    if let Some(Done::Rows { joiners }) = w.done.take() {
                        self.joiners
                            .entry(conv.clone())
                            .or_default()
                            .extend(joiners);
                    }
                    w.read_again();
                    lost.push(conv.clone());
                }
            }
        }
        for conv in lost {
            self.writer_asks.retain(|(_, c)| *c != conv);
            self.wraps_asked.retain(|a| !(a.writer && a.conv == conv));
        }
        let waiting: Vec<String> = self
            .writers
            .iter()
            .filter(|(_, w)| w.rekey.is_some())
            .map(|(conv, _)| conv.clone())
            .collect();
        let mut events = Vec::new();
        for conv in waiting {
            self.settle_rekey(&conv, &mut events);
        }
        self.later.extend(events);
        let due: Vec<String> = self
            .writers
            .iter()
            .filter(|(conv, w)| {
                w.want.is_some()
                    || !w.frames.is_empty()
                    || self.outbox.iter().any(|o| o.conv == **conv)
                    || self.joiners.contains_key(*conv)
            })
            .map(|(conv, _)| conv.clone())
            .collect();
        let mut out = Vec::new();
        for conv in due {
            out.extend(self.advance(&conv));
        }
        out.extend(self.join_many_due());
        out
    }
}
