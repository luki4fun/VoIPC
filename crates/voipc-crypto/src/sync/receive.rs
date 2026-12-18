//! Opening what the log kept for us: whose it is, and draining what waited for its key.

use super::*;

impl AccountSync {
    // ── receiving ──

    pub(super) fn other_party(&self, conv: &str) -> Option<[u8; 16]> {
        let (a, b) = dm_parties(conv)?;
        Some(if a == self.me { b } else { a })
    }

    /// Opens what it can of the waiting entries; asks for what is missing.
    pub(super) fn drain(&mut self, out: &mut Vec<ClientMessage>, events: &mut Vec<Event>) {
        let me = self.me;
        let mut still = Vec::new();
        let mut unknown = Vec::new();
        for (conv, e) in std::mem::take(&mut self.waiting) {
            // A direct conversation is its two parties' and nobody else's: an
            // entry a third account signed (the relay can make one) would
            // otherwise be filed as the other party's.
            if dm_parties(&conv)
                .is_some_and(|(a, b)| !(a == me || b == me) || !(e.sender == a || e.sender == b))
            {
                continue;
            }
            // Read before: a relay that hands it out again (ignoring `after`)
            // must not bring back what the person cleared (1.0 audit H2-06)
            if e.seq <= self.cursors.get(&conv).copied().unwrap_or(0) {
                continue;
            }
            let waits_for_writer = self.owed.get(&conv).is_some_and(|o| o.contains(&e.sender))
                || self.again.contains(&conv);
            let (envelope, sent_at) = if self.on_chains(&conv) {
                let Some(signer) = self.logkey_of(&e.sender) else {
                    if self.distrusted.contains(&e.sender) {
                        self.count_unopened(&conv);
                    } else {
                        unknown.push(e.sender);
                        still.push((conv, e));
                    }
                    continue;
                };
                // What a version before chains kept, under a writer's epoch: signed over
                // its own label, so it opens only as what it was written as.
                let old = self
                    .keys
                    .get(&(conv.clone(), e.sender, e.epoch))
                    .and_then(|key| {
                        open_entry(key, &conv, &e.sender, e.epoch, &signer, &e.ct).ok()
                    });
                match old.map_or_else(|| self.open_on_chain(&conv, &e, &signer), |o| Ok(Some(o))) {
                    Ok(Some(opened)) => opened,
                    Ok(None) => {
                        still.push((conv, e));
                        continue;
                    }
                    Err(()) => {
                        // While its read asks for keys, it may open yet
                        if waits_for_writer || self.fetching.get(&conv) == Some(&Fetch::Wraps) {
                            still.push((conv, e));
                        } else {
                            self.count_unopened(&conv);
                        }
                        continue;
                    }
                }
            } else {
                let Some(key) = self.keys.get(&(conv.clone(), e.sender, e.epoch)) else {
                    // Not ours to read, unless its writer still owes us an answer,
                    // or told us of a key after we asked for the wraps.
                    if waits_for_writer {
                        still.push((conv, e));
                    }
                    continue;
                };
                let Some(signer) = self.logkey_of(&e.sender) else {
                    if !self.distrusted.contains(&e.sender) {
                        unknown.push(e.sender);
                        still.push((conv, e));
                    }
                    continue;
                };
                // Sealed or forged entries are dropped: the relay moved or made them.
                let Ok(opened) = open_entry(key, &conv, &e.sender, e.epoch, &signer, &e.ct) else {
                    continue;
                };
                opened
            };
            if !self.opened.insert((conv.clone(), e.seq)) {
                continue;
            }
            if let Some(peer) = self.other_party(&conv) {
                self.reserve_pin(peer);
            }
            let from_me = e.sender == me;
            let name_of = |a: &[u8; 16]| {
                self.peers
                    .get(a)
                    .map(|p| p.name.clone())
                    .unwrap_or_default()
            };
            if let Some(peer) = self.other_party(&conv) {
                events.push(Event::Message {
                    conv,
                    peer,
                    peer_name: name_of(&peer),
                    from_me,
                    envelope,
                    sent_at,
                    server_at: e.server_at,
                    seq: e.seq,
                });
            } else {
                let sender_name = if from_me {
                    self.name.clone()
                } else {
                    name_of(&e.sender)
                };
                events.push(Event::ChannelMessage {
                    conv,
                    sender: e.sender,
                    sender_name,
                    from_me,
                    envelope,
                    sent_at,
                    server_at: e.server_at,
                    seq: e.seq,
                });
            }
        }
        self.waiting = still;
        out.extend(self.ask_keys(unknown));
        // Read up to the first entry still waiting: it may open next time.
        for (conv, last) in &self.fetched {
            let held = self
                .waiting
                .iter()
                .filter(|(c, _)| c == conv)
                .map(|(_, e)| e.seq)
                .min();
            let upto = held.map_or(*last, |h| h.saturating_sub(1).min(*last));
            let c = self.cursors.entry(conv.clone()).or_insert(0);
            *c = (*c).max(upto);
        }
    }
}
