//! Posts that got nothing through: the rounds counted and given up on, and the relay's rekey with
//! what it settles.

use super::*;

impl AccountSync {
    /// Counts a round that got nothing through; past `MAX_REKEYS`, what waits is given up on.
    pub(in super::super::super) fn round(&mut self, conv: &str, events: &mut Vec<Event>) {
        let n = self.rekeys.entry(conv.to_string()).or_insert(0);
        *n += 1;
        if *n > MAX_REKEYS {
            self.give_up(conv, events);
        }
    }

    pub(in super::super) fn give_up(&mut self, conv: &str, events: &mut Vec<Event>) {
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
    pub(in super::super::super) fn forget_keys(&mut self, accounts: &BTreeSet<Id>) {
        for a in accounts {
            self.peers.remove(a);
            self.asked_keys.remove(a);
            self.distrusted.remove(a);
        }
    }

    /// `ChainRekey`, in answer to a post or a frame.
    pub(in super::super::super) fn on_chain_rekey(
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
    pub(in super::super) fn forget_named(
        &mut self,
        conv: &str,
        gone: impl IntoIterator<Item = Id>,
    ) {
        if let Some(seen) = self.readers.get_mut(conv) {
            for a in gone {
                self.named_changed |= seen.remove(&a);
            }
        }
    }

    /// A refusal waited for the rest of what went under its key: that has come now, however
    /// it came. Whether it went on.
    pub(in super::super::super) fn settle_rekey(
        &mut self,
        conv: &str,
        events: &mut Vec<Event>,
    ) -> bool {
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

    pub(in super::super) fn apply_rekey(&mut self, conv: &str, r: Rekey, events: &mut Vec<Event>) {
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
}
