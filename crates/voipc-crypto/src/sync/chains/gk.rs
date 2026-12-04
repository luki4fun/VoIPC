//! gk chains (part 4): a chain started under the group key, sealing on it, and the past it
//! opens to.

use super::*;

impl AccountSync {
    // ── gk chains (part 4) ────────────────────────────────────────────────

    /// The epoch of the first post under the group key our gk chain does not take: none
    /// stands, it is another epoch's, or it is an hour old.
    pub(super) fn gk_wanted(&self, conv: &str, w: &Writer) -> Option<GkEpoch> {
        let now = crate::time::now_millis() / 1000;
        self.outbox
            .iter()
            .filter(|o| o.conv == conv)
            .filter_map(|o| o.gk.as_ref())
            .find(|ep| !gk_takes(w, ep, now))
            .cloned()
    }

    /// A gk chain for posts under `ep`: one `EpochChainStart` with its start wrapped for our
    /// other devices, sealed once under the epoch's key (§3.9). With the right to share it
    /// links back to the chain before (0010 or gk), and the seal holds index 1: index 0,
    /// which opens the link, goes only to whom a sharer gives it. Whatever chain came before
    /// ends here.
    pub(super) fn make_gk_chain(
        &mut self,
        conv: &str,
        w: &mut Writer,
        ep: &GkEpoch,
        out: &mut Vec<ClientMessage>,
    ) {
        let me = self.me;
        // Past every gk chain of ours, and its epochs above every epoch of our 0010 chains
        let after_gk = w
            .highest(true)
            .filter(|h| is_gk(*h))
            .map_or(0, |h| h.saturating_add(1));
        let after_0010 = w.highest(false).map_or(0, |h| (h + 1) << 11);
        let next = after_gk.max(after_0010).max(GK_CHAIN_MIN);
        let Some(chain) = Some(next).filter(|c| *c < 1 << 31) else {
            self.outbox.retain(|o| o.conv != conv);
            self.later.push(Event::NotKept {
                reason: "This channel has used up its keys here.".into(),
            });
            return;
        };
        let Ok(g) = Group::new(GroupKind::Text, &ep.group, ep.gen) else {
            return;
        };
        let start = epoch_key();
        let at = Chain {
            conv,
            owner: &me,
            chain,
        };
        // For our other devices under the kept key, never the log key (§5.10): its private
        // half is a function of its public one, which the relay holds
        let Some(kept) = self.kept_keys() else {
            self.outbox.retain(|o| o.conv != conv);
            self.later.push(Event::NotKept {
                reason: "Your kept key could not be read on this device.".into(),
            });
            return;
        };
        let self_wrap = kept.wrap_state(&start, conv, &me, chain << 1);
        let older = w.highest(true).filter(|_| self.share).and_then(|n| {
            let c = w.chains.get(&n)?;
            Some((n, self.own_start(conv, n, &c.self_wrap)?))
        });
        let link = older.as_ref().map(|(n, s)| (*n, at.link(&start, *n, s)));
        let (index, state) = match link {
            Some(_) => (1, gk_index1(conv, &me, chain, &start)),
            None => (0, start.clone()),
        };
        let epoch = Epoch {
            e: ep.epoch,
            d_e: ep.d_e,
        };
        let owner = MemberId::Account(me);
        let Ok(sealed) = chain_seal(&g, &epoch, &owner, chain, index, &ep.ck, &state) else {
            return;
        };
        w.frames.push_back(AccountRequest::EpochChainStart {
            conv: conv.to_string(),
            epoch: chain << 1 | index,
            self_wrap: self_wrap.clone(),
            link,
            group: ep.group.clone(),
            gen: ep.gen,
            gk_epoch: ep.epoch,
            sealed,
            last: true,
        });
        w.done = Some(Done::Gk {
            standing: GkStanding {
                chain,
                index,
                state,
                gen: ep.gen,
                epoch: ep.epoch,
                made: crate::time::now_millis() / 1000,
            },
            start,
            info: OwnChain {
                chain,
                top: index,
                done: true,
                self_wrap,
                older: older.map(|(n, _)| n),
            },
        });
        self.send_next_frame(conv, w, out);
    }

    /// A post under the group key, sealed on our gk chain of its epoch, if one stands.
    pub(in super::super) fn seal_on_gk(
        &self,
        o: &Outgoing,
        ep: &GkEpoch,
    ) -> Option<(u32, Vec<u8>)> {
        let w = self.writers.get(&o.conv)?;
        if !gk_takes(w, ep, crate::time::now_millis() / 1000) {
            return None;
        }
        let s = w.gk.as_ref()?;
        let epoch = chain_at(s.chain, s.index)?;
        let ct = seal_chain_entry(
            &s.state,
            &o.conv,
            &self.me,
            epoch,
            &self.logkey,
            &o.envelope,
            o.sent_at,
        );
        Some((epoch, ct))
    }

    /// Where an entry stands if it may be on a gk chain (`None`: on a 0010 one). Its seal is
    /// asked for once, the past epoch it is under goes to the host once, and a seal whose
    /// key is in opens here. What a seal does not open is read by a sharer's rows.
    pub(super) fn gk_place(&mut self, conv: &str, owner: Id, epoch: u32) -> Option<GkPlace> {
        if !self.gk_chains {
            return None;
        }
        let (chain, index) = gk_parts(epoch)?;
        let holds = self.holds.entry(conv.to_string()).or_default();
        if !holds.gk.contains_key(&(owner, chain))
            && holds.not_gk.contains(&(owner, gk_range(chain)))
        {
            return None;
        }
        let held = holds
            .chains
            .get(&(owner, chain))
            .is_some_and(|h| h.states.contains_key(&index) || h.states.contains_key(&0));
        if held {
            return Some(GkPlace::At(chain, index));
        }
        let Some(k) = holds.gk.get(&(owner, chain)) else {
            return Some(GkPlace::Ask(chain));
        };
        let past = (k.group.clone(), k.gen, k.epoch);
        // A seal at index 1 opens no entry at 0
        if u32::from(k.index) > index || self.gk_reads.none.contains(&past) {
            return Some(GkPlace::At(chain, index));
        }
        if let Some(ep) = self.gk_reads.have.get(&past) {
            let at = Epoch {
                e: ep.epoch,
                d_e: ep.d_e,
            };
            let opened = Group::new(GroupKind::Text, &k.group, k.gen)
                .ok()
                .and_then(|g| {
                    let owner = MemberId::Account(owner);
                    let index = k.index.into();
                    open_chain_seal(&g, &at, &owner, chain, index, &ep.ck, &k.sealed).ok()
                });
            let sealed_at = u32::from(k.index);
            if let Some(state) = opened {
                let held = holds.chains.entry((owner, chain)).or_default();
                held.states.insert(sealed_at, state);
            }
            return Some(GkPlace::At(chain, index));
        }
        if !self.gk_reads.waiting.contains_key(&past) && !self.gk_reads.new.contains(&past) {
            self.gk_reads.new.push(past);
        }
        Some(GkPlace::Wait)
    }

    /// `EpochChainKeys`: the seals of the chains asked for. A chain with none is a 0010 one.
    pub(in super::super) fn on_gk_chain_keys(
        &mut self,
        conv: &str,
        keys: &[GkChainKey],
    ) -> Vec<ClientMessage> {
        let at = self.gk_reads.asked.iter().position(|(c, _)| c == conv);
        let Some((_, asked)) = at.and_then(|at| self.gk_reads.asked.remove(at)) else {
            return Vec::new();
        };
        let holds = self.holds.entry(conv.to_string()).or_default();
        for (owner, chain) in asked {
            // Only the channel's own group: a seal named elsewhere would have the host ask
            // for epochs of a group the chain is not in
            let key = keys.iter().find(|k| {
                (k.owner, k.chain) == (owner, chain) && k.group == conv && k.check().is_ok()
            });
            match key {
                Some(k) => {
                    holds.gk.insert((owner, chain), k.clone());
                }
                // A range where this answer names a gk chain is not a 0010 chain's
                None if !keys
                    .iter()
                    .any(|k| k.owner == owner && gk_range(k.chain) == gk_range(chain)) =>
                {
                    holds.not_gk.insert((owner, gk_range(chain)));
                }
                None => {}
            }
        }
        self.answered(conv);
        self.chain_read(conv)
    }

    /// `EpochChainKeys` refused: for now, the read goes again; else what it named is read as
    /// 0010 chains (a relay without the group key keeps no gk chain).
    pub(in super::super) fn gk_keys_refused(&mut self, for_now: bool) -> Vec<ClientMessage> {
        let Some((conv, asked)) = self.gk_reads.asked.pop_front() else {
            return Vec::new();
        };
        if let Some(at) = self.fetch_asks.iter().position(|c| *c == conv) {
            self.fetch_asks.remove(at);
        }
        if for_now {
            self.held = true;
            self.ask_again(&conv);
            return Vec::new();
        }
        self.holds
            .entry(conv.clone())
            .or_default()
            .not_gk
            .extend(asked.into_iter().map(|(o, c)| (o, gk_range(c))));
        self.chain_read(&conv)
    }

    /// Past epochs for the host to ask `GroupKeying::past_epoch` for: each answered by
    /// `gk_past_in` or `gk_past_none` (`AccountSession` hands them over in `Actions`).
    pub fn take_gk_past(&mut self) -> Vec<(String, Id, u32)> {
        let new = std::mem::take(&mut self.gk_reads.new);
        for p in &new {
            let w = self.gk_reads.waiting.entry(p.clone()).or_default();
            *w = (0, w.1 + 1);
        }
        new
    }

    /// A past epoch's key from `GroupKeying`: the gk chains sealed under it open, and so do
    /// their entries.
    pub fn gk_past_in(&mut self, ep: &GkEpoch) -> (Vec<ClientMessage>, Vec<Event>) {
        let past = (ep.group.clone(), ep.gen, ep.epoch);
        self.gk_reads.waiting.remove(&past);
        self.gk_reads.new.retain(|p| *p != past);
        self.gk_reads.have.insert(past, ep.clone());
        let (mut out, mut events) = (Vec::new(), Vec::new());
        self.drain(&mut out, &mut events);
        events.extend(std::mem::take(&mut self.later));
        (out, events)
    }

    /// A past epoch `GroupKeying` cannot give: what is sealed under it is read by a sharer's
    /// rows where there are any, so a channel whose entries wait is read again.
    pub fn gk_past_none(&mut self, group: &str, gen: Id, epoch: u32) -> Vec<ClientMessage> {
        let past = (group.to_string(), gen, epoch);
        self.gk_reads.waiting.remove(&past);
        self.gk_reads.new.retain(|p| *p != past);
        self.gk_reads.none.insert(past);
        if self.waiting.iter().any(|(c, _)| c == group) {
            self.fetch(group)
        } else {
            Vec::new()
        }
    }

    /// A member secret of `group` is held now (this device wrote a self-row for it): the past
    /// epochs given up for want of it are asked again, the channel's read with them (dive 3
    /// F2: an account seated while away gets it in a new Join's welcome, which can come later
    /// than the tries above last; review B-P4).
    pub(in super::super) fn gk_secret_in(&mut self, group: &str) -> Vec<ClientMessage> {
        let before = self.gk_reads.none.len();
        self.gk_reads.none.retain(|(g, _, _)| g != group);
        if self.gk_reads.none.len() == before {
            return Vec::new();
        }
        if self.waiting.iter().any(|(c, _)| c == group) {
            self.fetch(group)
        } else {
            Vec::new()
        }
    }

    /// Every couple of seconds: a past epoch the host did not answer goes to it again, and
    /// after `GK_PAST_TRIES` is given up.
    pub(in super::super) fn gk_past_tick(&mut self) -> Vec<ClientMessage> {
        let mut gone = Vec::new();
        for (past, (ticks, tries)) in &mut self.gk_reads.waiting {
            *ticks += 1;
            if *ticks < GK_PAST_TICKS {
                continue;
            }
            if *tries >= GK_PAST_TRIES {
                gone.push(past.clone());
            } else if !self.gk_reads.new.contains(past) {
                self.gk_reads.new.push(past.clone());
            }
        }
        let mut out = Vec::new();
        for (group, gen, epoch) in gone {
            out.extend(self.gk_past_none(&group, gen, epoch));
        }
        out
    }
}
