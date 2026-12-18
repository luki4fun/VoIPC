//! Answering who joined: a row to each, and the gk chain starts that answer waits for.

use super::*;

impl AccountSync {
    /// Whether an answer to `joiners` waits, as a sharer whose answer holds a gk chain's start
    /// (one no link reaches): for our kept key, made this run, to be in the vault; or for a
    /// joiner's kept key, asked for once more with its log key, as it may have been published
    /// a moment after it joined. A joiner without one past that gets a blank there.
    pub(in super::super) fn gk_tops_wait(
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
    pub(in super::super) fn answer_joiners(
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
}
