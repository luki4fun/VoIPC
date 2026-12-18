//! A writer on chains: its next step, one ask at a time, sealing each post, and what holds,
//! refuses, ends or ticks it. Its parts make a chain (`build`), answer joiners (`joiners`), take
//! a rekey (`rekey`), and read what the relay holds (`answers`).

use super::*;

mod answers;
mod build;
mod joiners;
mod rekey;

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
