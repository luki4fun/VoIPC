//! The writer's side of the stored-message log: sealing and keeping what we send, minting our
//! epochs and wrapping them to the members, and answering who joined.

use super::*;

impl AccountSync {
    // ── sending ──

    /// A direct message to `peer` to keep for them too, when cloud copies
    /// are on. Nothing goes out while what it needs is still being fetched.
    pub fn send_dm(
        &mut self,
        peer: [u8; 16],
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
    ) -> Vec<ClientMessage> {
        if !self.prefs.cloud {
            return Vec::new();
        }
        self.keep_dm(peer, envelope, sent_at, ttl_secs)
    }

    /// One direct message to keep for `peer` whatever cloud copies say: a report
    /// to someone away, which its writer chose to keep sealed for that one
    /// message (`AccountSession::kept_dm`).
    pub fn keep_dm(
        &mut self,
        peer: [u8; 16],
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
    ) -> Vec<ClientMessage> {
        if peer == self.me {
            return Vec::new();
        }
        self.reserve_pin(peer);
        self.outbox.push(Outgoing {
            conv: dm_conv(&self.me, &peer),
            peer: Some(peer),
            envelope,
            sent_at,
            ttl_secs,
            gk: None,
        });
        self.flush()
    }

    /// A message written in a channel with a log (`ChannelInfo::log`), kept
    /// for its members when cloud copies are on.
    pub fn send_channel(
        &mut self,
        conv: &str,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
    ) -> Vec<ClientMessage> {
        if !self.prefs.cloud || !is_channel(conv) {
            return Vec::new();
        }
        let mut out = Vec::new();
        if self.joined.insert(conv.to_string()) {
            out.push(self.ask_join(conv));
        }
        self.outbox.push(Outgoing {
            conv: conv.to_string(),
            peer: None,
            envelope,
            sent_at,
            ttl_secs,
            gk: None,
        });
        out.extend(self.flush());
        out
    }

    /// A channel post the group key let out (`GkOut::released`), kept under the epoch it
    /// went under: on a gk chain of that epoch (part 4), made at its first post in every
    /// epoch and after an hour. The group is the channel log's own (`conv`).
    pub fn send_channel_gk(
        &mut self,
        conv: &str,
        envelope: Vec<u8>,
        sent_at: u64,
        ttl_secs: Option<u32>,
        ep: GkEpoch,
    ) -> Vec<ClientMessage> {
        let stored = crate::group_key::Group::new(crate::group_key::GroupKind::Text, conv, ep.gen);
        if !self.prefs.cloud || !self.on_chains(conv) || ep.group != conv || stored.is_err() {
            return Vec::new();
        }
        // Each post once (plan 3b): under the epoch its post went out under, or, when the
        // relay refused that epoch's chain start as gone, under the head it is offered at
        // again (`group_state::Copies`). One filed is never filed twice
        let filed: [u8; 32] = sha2::Sha256::digest(&envelope).into();
        if self.gk_filed.contains(&filed) {
            return Vec::new();
        }
        if let Some(at) = self.gk_gone.iter().position(|g| g.0 == filed) {
            self.gk_gone.remove(at);
            if self.gk_again.len() >= GK_FILED_MOST {
                self.gk_again.pop_front();
            }
            self.gk_again.push_back(filed);
        }
        if self.gk_filed.len() >= GK_FILED_MOST {
            self.gk_filed.pop_front();
        }
        self.gk_filed.push_back(filed);
        let mut out = Vec::new();
        if self.joined.insert(conv.to_string()) {
            out.push(self.ask_join(conv));
        }
        self.outbox.push(Outgoing {
            conv: conv.to_string(),
            peer: None,
            envelope,
            sent_at,
            ttl_secs,
            gk: Some(ep),
        });
        out.extend(self.flush());
        out
    }

    /// The relay refused the gk chain start of `conv` under `at` (generation, epoch) as gone:
    /// the posts waiting for that chain wait to be filed again under a newer head, each once
    /// (`send_channel_gk`); one filed again so before is lost now. Out of the outbox, with the
    /// posts of `conv` under other epochs: whether any is lost, and those.
    pub(super) fn gk_gone_out(
        &mut self,
        conv: &str,
        at: ([u8; 16], u32),
        reason: &str,
    ) -> (bool, Vec<Outgoing>) {
        let until = crate::time::now_millis().saturating_add(GK_GONE_WAIT_MS);
        let mut lost = false;
        let mut rest = Vec::new();
        let mut keep = Vec::new();
        for o in std::mem::take(&mut self.outbox) {
            let Some(ep) = o.gk.as_ref().filter(|_| o.conv == conv) else {
                keep.push(o);
                continue;
            };
            if (ep.gen, ep.epoch) != at {
                rest.push(o);
                continue;
            }
            let filed: [u8; 32] = sha2::Sha256::digest(&o.envelope).into();
            if self.gk_again.contains(&filed) {
                lost = true;
                continue;
            }
            self.gk_filed.retain(|f| *f != filed);
            self.gk_gone.push_back((filed, until, reason.to_string()));
        }
        self.outbox = keep;
        (lost, rest)
    }

    /// Posts refused as gone that were not filed again in time are told lost, once.
    pub(super) fn gk_gone_tick(&mut self, now: u64) {
        let mut told = None;
        while self.gk_gone.front().is_some_and(|g| now >= g.1) {
            let (filed, _, reason) = self.gk_gone.pop_front().expect("one");
            // Offered again after this it is not filed
            if self.gk_filed.len() >= GK_FILED_MOST {
                self.gk_filed.pop_front();
            }
            self.gk_filed.push_back(filed);
            told.get_or_insert(reason);
        }
        if let Some(reason) = told {
            self.copy_refused = true;
            self.later.push(Event::NotKept { reason });
        }
    }

    /// The relay drops an answer on a full queue, and what follows waits behind it: a
    /// refusal for all that went under its key never settles with one that will not come.
    pub(super) fn tick_appends(&mut self) {
        if self.in_flight.is_empty() {
            self.append_idle = 0;
            return;
        }
        self.append_idle += 1;
        if self.append_idle >= APPEND_LOST_AFTER_TICKS {
            self.append_idle = 0;
            self.in_flight.clear();
            self.copy_refused = true;
            self.later.push(Event::NotKept {
                reason: "it did not answer in time, so a message may be missing there".into(),
            });
        }
    }

    pub(super) fn flush(&mut self) -> Vec<ClientMessage> {
        if self.logkey_unsettled || !self.pins_in() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut keep = Vec::new();
        let mut blocked = BTreeSet::new();
        for o in std::mem::take(&mut self.outbox) {
            let conv = o.conv.clone();
            if let Some(ep) = &o.gk {
                // In order: one that waits holds those after it
                let sealed = (!blocked.contains(&conv))
                    .then(|| self.seal_on_gk(&o, ep))
                    .flatten();
                let Some((epoch, ct)) = sealed else {
                    blocked.insert(conv);
                    keep.push(o);
                    continue;
                };
                out.push(ask(AccountRequest::LogAppend {
                    conv: conv.clone(),
                    epoch,
                    ct,
                    ttl_secs: o.ttl_secs,
                }));
                self.in_flight.push_back((conv, epoch, Some(o)));
                continue;
            }
            if o.peer.is_none() && self.on_chains(&conv) {
                let Some((epoch, ct)) = self.seal_on_chain(&o) else {
                    blocked.insert(conv);
                    keep.push(o);
                    continue;
                };
                out.push(ask(AccountRequest::LogAppend {
                    conv: conv.clone(),
                    epoch,
                    ct,
                    ttl_secs: o.ttl_secs,
                }));
                self.in_flight.push_back((conv, epoch, Some(o)));
                continue;
            }
            match o.peer {
                Some(peer) if !self.peers.contains_key(&peer) => {
                    if !self.distrusted.contains(&peer) {
                        out.extend(self.ask_keys([peer]));
                        keep.push(o);
                    }
                    continue;
                }
                None if !self.members.contains_key(&conv) => {
                    if self.asked_members.insert(conv.clone()) {
                        out.push(ask(AccountRequest::LogMembers { conv: conv.clone() }));
                    }
                    keep.push(o);
                    continue;
                }
                _ => {}
            }
            if !self.own_epochs.contains_key(&conv) {
                // First our own wraps, in case another device already holds an epoch here.
                if !self.wraps_known.contains(&conv) {
                    if !self.fetching.contains_key(&conv) {
                        out.push(self.ask_wraps(&conv));
                        self.fetching.insert(conv.clone(), Fetch::Wraps);
                    }
                    keep.push(o);
                    continue;
                }
                out.extend(self.mint(&conv));
            }
            let Some((epoch, key)) = self.own_epochs.get(&conv) else {
                keep.push(o);
                continue;
            };
            let epoch = *epoch;
            let ct = seal_entry(
                key,
                &conv,
                &self.me,
                epoch,
                &self.logkey,
                &o.envelope,
                o.sent_at,
            );
            out.push(ask(AccountRequest::LogAppend {
                conv: conv.clone(),
                epoch,
                ct,
                ttl_secs: o.ttl_secs,
            }));
            self.in_flight.push_back((conv, epoch, Some(o)));
        }
        self.outbox = keep;
        for conv in blocked {
            out.extend(self.advance(&conv));
        }
        out
    }

    /// Who `conv` is for: us and the other party, or a channel log's members.
    pub(super) fn recipients(&self, conv: &str) -> Vec<[u8; 16]> {
        match self.other_party(conv) {
            Some(p) => vec![self.me, p],
            None => {
                let mut m = self.members.get(conv).cloned().unwrap_or_default();
                if !m.contains(&self.me) {
                    m.push(self.me);
                }
                m
            }
        }
    }

    pub(super) fn logkey_of(&self, account: &[u8; 16]) -> Option<Vec<u8>> {
        if *account == self.me {
            Some(self.logkey.public())
        } else {
            self.peers.get(account).map(|p| p.logkey.clone())
        }
    }

    /// Our epoch `key` wrapped to each of `recipients` whose log key we hold:
    /// ECIES to the others, a self-wrap to us.
    pub(super) fn wraps_for(
        &self,
        recipients: &[[u8; 16]],
        key: &[u8; 32],
        conv: &str,
        epoch: u32,
    ) -> Vec<WrapIn> {
        recipients
            .iter()
            .filter_map(|r| {
                let wrapped = if *r == self.me {
                    self_wrap(&self.logkey, key, conv, &self.me, epoch)
                } else {
                    wrap(&self.logkey_of(r)?, key, conv, &self.me, epoch, r)?
                };
                Some(WrapIn {
                    recipient: *r,
                    wrapped,
                })
            })
            .collect()
    }

    /// A new epoch of ours for `conv`, wrapped to everyone it is for (us
    /// included, for our other devices). Random, so two devices of one
    /// account starting at once make two epochs rather than overwriting each other.
    pub(super) fn mint(&mut self, conv: &str) -> Vec<ClientMessage> {
        let recipients = self.recipients(conv);
        let epoch: u32 = rand::random::<u32>() | 1;
        let k = epoch_key();
        let wraps = self.wraps_for(&recipients, &k, conv, epoch);
        self.keys
            .insert((conv.to_string(), self.me, epoch), Zeroizing::new(*k));
        self.own_epochs.insert(conv.to_string(), (epoch, k));
        self.announce(conv, &recipients, false);
        vec![ask(AccountRequest::EpochPut {
            conv: conv.to_string(),
            epoch,
            wraps,
        })]
    }

    /// Tells the user about readers of a channel log this device has not
    /// named to them before.
    pub(super) fn announce(&mut self, conv: &str, accounts: &[[u8; 16]], history: bool) {
        if !is_channel(conv) {
            return;
        }
        let seen = self.readers.entry(conv.to_string()).or_default();
        let new: Vec<[u8; 16]> = accounts
            .iter()
            .filter(|a| **a != self.me && !seen.contains(*a))
            .copied()
            .collect();
        if new.is_empty() {
            return;
        }
        seen.extend(new.iter().copied());
        self.named_changed = true;
        let accounts = new
            .iter()
            .map(|a| {
                (
                    *a,
                    self.peers
                        .get(a)
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                )
            })
            .collect();
        self.later.push(Event::Readers {
            conv: conv.to_string(),
            accounts,
            history,
        });
    }

    /// Answers whoever joined a channel log since we last wrapped there:
    /// our older keys when we share with joiners, else a new epoch for all.
    pub(super) fn answer(&mut self) -> Vec<ClientMessage> {
        if self.logkey_unsettled || !self.pins_in() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let convs: Vec<String> = self.joiners.keys().cloned().collect();
        for conv in convs {
            if self.on_chains(&conv) {
                out.extend(self.advance(&conv));
                continue;
            }
            let joiners: Vec<[u8; 16]> = self.joiners[&conv].iter().copied().collect();
            out.extend(self.ask_keys(joiners.iter().copied()));
            if joiners
                .iter()
                .any(|j| !self.peers.contains_key(j) && !self.distrusted.contains(j))
            {
                continue; // their keys are on the way
            }
            if !self.wraps_known.contains(&conv) {
                if !self.fetching.contains_key(&conv) {
                    self.fetching.insert(conv.clone(), Fetch::Wraps);
                    out.push(self.ask_wraps(&conv));
                }
                continue;
            }
            let trusted: Vec<[u8; 16]> = joiners
                .into_iter()
                .filter(|j| self.peers.contains_key(j))
                .collect();
            let mine: Vec<(u32, Zeroizing<[u8; 32]>)> = self
                .keys
                .iter()
                .filter(|((c, o, _), _)| *c == conv && *o == self.me)
                .map(|((_, _, e), k)| (*e, k.clone()))
                .collect();
            if self.share && !mine.is_empty() {
                for (epoch, k) in mine {
                    let wraps = self.wraps_for(&trusted, &k, &conv, epoch);
                    for chunk in wraps.chunks(chains::WRAPS_PER_FRAME) {
                        out.push(ask(AccountRequest::EpochPut {
                            conv: conv.clone(),
                            epoch,
                            wraps: chunk.to_vec(),
                        }));
                    }
                }
                self.announce(&conv, &trusted, true);
            } else {
                if !self.members.contains_key(&conv) {
                    if self.asked_members.insert(conv.clone()) {
                        out.push(ask(AccountRequest::LogMembers { conv: conv.clone() }));
                    }
                    continue;
                }
                // Nothing before their joining is theirs: a key they never had.
                self.own_epochs.remove(&conv);
                out.extend(self.mint(&conv));
            }
            self.joiners.remove(&conv);
        }
        out
    }
}

impl AccountSync {
    /// `AccountReply::LogAppended`.
    pub(super) fn on_log_appended(
        &mut self,
        conv: &str,
        seq: &i64,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        self.copy_refused = false;
        self.in_flight.pop_front();
        self.append_idle = 0;
        self.rekeys.remove(conv);
        if self.settle_rekey(conv, events) {
            out.extend(self.advance(conv));
            out.extend(self.flush());
        }
        // The cursor stays where it is. It reaches disk ahead of this post, whose save
        // waits in the front end, and a crash between the two would lose the post on
        // this device for good. Read back once at the next read, it is one we hold.
        events.push(Event::Kept {
            conv: conv.to_string(),
            seq: *seq,
        });
    }

    /// `AccountReply::LogRekey`.
    pub(super) fn on_log_rekey(
        &mut self,
        conv: &str,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        // Somebody joined or left since our key, or the other person in a DM has a new
        // log key: ask who is there now, start a new key for them, and send it again.
        let (_, epoch, again) = self.in_flight.pop_front().unwrap_or_default();
        self.append_idle = 0;
        // Counted once per refused key: the messages sent under it
        // come back one by one, and only the first starts a new one.
        if self.own_epochs.get(conv).is_some_and(|(e, _)| *e == epoch) {
            self.own_epochs.remove(conv);
            self.members.remove(conv);
            self.asked_members.remove(conv);
            // The key we know of theirs may be the one from before they were reclaimed
            if let Some(other) = self.other_party(conv) {
                self.forget_keys(&BTreeSet::from([other]));
            }
            *self.rekeys.entry(conv.to_string()).or_insert(0) += 1;
        }
        if self.rekeys.get(conv).is_some_and(|n| *n > MAX_REKEYS) {
            self.rekeys.remove(conv);
            self.outbox.retain(|o| o.conv != *conv);
            events.push(Event::NotKept {
                reason: "the people this channel keeps messages for could not all be reached"
                    .into(),
            });
        } else if let Some(o) = again {
            // In the order they were written.
            let at = self
                .outbox
                .iter()
                .position(|x| x.sent_at > o.sent_at)
                .unwrap_or(self.outbox.len());
            self.outbox.insert(at, o);
        }
        out.extend(self.flush());
    }

    /// `AccountReply::LogPending`.
    pub(super) fn on_log_pending(
        &mut self,
        conv: &str,
        joiners: &[[u8; 16]],
        out: &mut Vec<ClientMessage>,
    ) {
        // So many at most, across every log: a relay's pushes grew both lists without
        // end (R1 F8). They come with the index too, before any log is joined, so
        // what bounds them is their number. An answer takes its joiners off
        if self.pending_seen.len() >= MOST_PENDING {
            self.pending_seen.clear();
        }
        for j in joiners {
            self.pending_new |= self.pending_seen.insert((conv.to_string(), *j));
        }
        let mut room = MOST_PENDING.saturating_sub(self.joiners.values().map(HashSet::len).sum());
        let waiting = self.joiners.entry(conv.to_string()).or_default();
        for j in joiners.iter().copied().filter(|j| *j != self.me) {
            if room == 0 {
                break;
            }
            if waiting.insert(j) {
                room -= 1;
            }
        }
        // The members we knew are from before they joined.
        self.members.remove(conv);
        self.asked_members.remove(conv);
        out.extend(self.answer());
    }
}
