//! What the relay answered a writer about what it holds: a chain stored, our own chains, buckets
//! and rows, the lists, the member ids.

use super::*;

impl AccountSync {
    /// `ChainStored`: the next frame, or what they all came to.
    pub(in super::super::super) fn on_chain_stored(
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

    pub(in super::super::super) fn on_own_chains(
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
    pub(in super::super::super) fn on_own_buckets(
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
    pub(in super::super::super) fn on_bucket_lists(
        &mut self,
        conv: &str,
        lists: &[(u64, u32, Vec<u8>)],
    ) {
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

    pub(in super::super::super) fn on_member_ids(&mut self, conv: &str, ids: &[Id], more: bool) {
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
    pub(in super::super::super) fn on_own_rows(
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
}
