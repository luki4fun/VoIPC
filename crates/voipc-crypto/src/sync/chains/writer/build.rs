//! Making a chain, one ask at a time: the lists read before it, who is to go, its buckets, and the
//! chain itself.

use super::*;

impl AccountSync {
    /// Everything a new chain takes, one ask at a time; whether it went out.
    pub(in super::super) fn make_chain(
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
    pub(in super::super) fn leaving(
        &self,
        w: &Writer,
        want: &Want,
        id: u64,
        seat: &ListedSeat,
    ) -> bool {
        w.leaving_said(want, id, seat)
            || self
                .logkey_of(&seat.account)
                .is_none_or(|k| ListedSeat::new(&seat.account, &k).key_tag != seat.key_tag)
    }

    /// The lists to read before the next chain: of a bucket someone left, of one this device
    /// has not named, and of one to merge. All of them when nobody can say who has no seat.
    pub(in super::super) fn lists_wanted(
        &self,
        conv: &str,
        w: &Writer,
        want: &Want,
    ) -> Vec<(u64, u32)> {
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
    pub(in super::super) fn make_bucket(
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
    pub(in super::super) fn new_buckets(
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
    pub(in super::super) fn build_chain(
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
}
