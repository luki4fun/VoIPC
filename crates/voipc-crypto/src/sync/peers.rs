//! The people an account has pinned: checking a peer's identity against its pin, learning one,
//! and asking for the keys a peer is reached by.

use super::*;

impl AccountSync {
    // ── pins ──

    /// `account`'s identity, and the name it goes by, against the pins (from
    /// a pre-key bundle, a session the peer opened, or the relay's key list).
    /// A change is reported once and drops what was learned under the old one.
    pub fn check_peer(
        &mut self,
        account: &[u8; 16],
        name: &str,
        identity: &[u8],
    ) -> (PinCheck, Vec<ClientMessage>) {
        let name_was = self
            .book
            .paged
            .then(|| self.pins.owner_of_name(name))
            .flatten();
        let check = self.pins.check(account, name, identity);
        if check != PinCheck::Same {
            if let Some(raw) = crate::group_state::raw_ik(identity) {
                let now = crate::time::now_millis() / 1000;
                self.gk.floors.pin_seen(*account, &raw, now);
            }
        }
        let out = if self.book.paged {
            self.pin_noted(account, name.len(), name_was, check)
        } else if check == PinCheck::Same {
            Vec::new()
        } else {
            self.save(ITEM_PINS)
        };
        if check.warns() {
            // Keys learned under the old identity are not good any more.
            self.peers.remove(account);
            self.asked_keys.remove(account);
            // Nor is our key for the DM, which went to the old one
            self.own_epochs.remove(&dm_conv(&self.me, account));
        }
        (check, out)
    }

    /// Takes in the relay's word for some accounts' keys: the log key is
    /// checked against the identity, then the identity and the name against
    /// the pins. Returns the accounts now trusted.
    pub(super) fn learn(
        &mut self,
        keys: &[LogKeyInfo],
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) -> Vec<[u8; 16]> {
        let mut trusted = Vec::new();
        for LogKeyInfo {
            account,
            name,
            identity,
            logkey,
            sig,
        } in keys
        {
            if *account == self.me {
                continue;
            }
            // Junk the identity never signed is not pinned over a good pin.
            if !endorsed(identity, logkey, sig) {
                self.distrusted.insert(*account);
                continue;
            }
            let (check, save) = self.check_peer(account, name, identity);
            out.extend(save);
            if check.warns() {
                events.push(Event::IdentityChanged {
                    account: *account,
                    name: name.clone(),
                    replaced: check == PinCheck::Replaced,
                });
            }
            // Its kept key, if one came right before this, under the identity its log key is;
            // or the one held already beside the same log key (`LogMembersFound` brings none)
            let kem = match self.kems_heard.remove(account) {
                Some((kem, sig)) => kem_endorsed(identity, account, &kem, &sig)
                    .then(|| KemKey::new(&kem))
                    .flatten(),
                None => self
                    .peers
                    .get(account)
                    .filter(|p| p.logkey == *logkey)
                    .and_then(|p| p.kem.clone()),
            };
            self.peers.insert(
                *account,
                Peer {
                    name: name.clone(),
                    logkey: logkey.clone(),
                    kem,
                },
            );
            self.distrusted.remove(account);
            trusted.push(*account);
        }
        trusted
    }

    /// Kept keys the relay sends right before a `LogKeysFound`, for accounts asked about (or
    /// known): held until that answer checks them against the identity it brings. Strangers'
    /// are not kept, as their log keys are not.
    pub(super) fn kems_in(&mut self, keys: &[KeptKemInfo]) {
        for k in keys {
            let asked = self.asked_keys.contains(&k.account) || self.peers.contains_key(&k.account);
            // Only what is sized as a Kyber1024 key and a signature: a relay that never sends
            // the `LogKeysFound` would otherwise hold frames of junk here for every peer
            let sized = k.kem.len() == KEM_PUBLIC_BYTES && k.sig.len() == 64;
            if k.account != self.me && asked && sized && self.kems_heard.len() < MOST_PENDING {
                self.kems_heard
                    .insert(k.account, (k.kem.clone(), k.sig.clone()));
            }
        }
    }

    pub(super) fn ask_keys(
        &mut self,
        accounts: impl IntoIterator<Item = [u8; 16]>,
    ) -> Vec<ClientMessage> {
        let want: Vec<[u8; 16]> = accounts
            .into_iter()
            .filter(|a| {
                *a != self.me
                    && !self.peers.contains_key(a)
                    && !self.distrusted.contains(a)
                    && self.asked_keys.insert(*a)
            })
            .collect();
        want.chunks(KEYS_PER_ASK)
            .map(|c| {
                self.key_asks.push_back(c.to_vec());
                ask(AccountRequest::LogKeys {
                    accounts: c.to_vec(),
                })
            })
            .collect()
    }
}

impl AccountSync {
    /// `AccountReply::LogKeysFound`.
    pub(super) fn on_log_keys_found(
        &mut self,
        keys: &[LogKeyInfo],
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        self.idle = 0;
        // What was asked, or someone known already: keys of strangers nobody asked
        // for filled peers and pins without end from a relay that sent them (R1 F8).
        // A known person's key, swapped, is still weighed against the pin
        let asked: Vec<LogKeyInfo> = keys
            .iter()
            .filter(|k| {
                self.asked_keys.contains(&k.account)
                    || self.peers.contains_key(&k.account)
                    || self.pinned(&k.account).is_some()
            })
            .cloned()
            .collect();
        self.learn(&asked, out, events);
        // Answers come in order, so an ask ahead of the one this answers
        // was lost, which says nothing about the accounts it named.
        let at = self
            .key_asks
            .iter()
            .position(|asked| keys.iter().any(|k| asked.contains(&k.account)));
        for a in self.key_asks.drain(..at.unwrap_or(0)).flatten() {
            self.asked_keys.remove(&a);
        }
        let answered = if at.is_some() || keys.is_empty() {
            self.key_asks.pop_front()
        } else {
            None
        };
        // Asked, and the relay had nothing for some: they cannot be written to. An empty
        // answer names no ask, and may be the next one's with this one's lost. Since
        // whoever is judged here gets rows that open nothing, it takes asking again.
        let mut again = Vec::new();
        for a in answered.unwrap_or_default() {
            if !self.peers.contains_key(&a) && !keys.iter().any(|k| k.account == a) {
                if keys.is_empty() && self.key_misses.insert(a) {
                    self.asked_keys.remove(&a);
                    again.push(a);
                } else {
                    self.key_misses.remove(&a);
                    self.distrusted.insert(a);
                }
            }
        }
        out.extend(self.ask_keys(again));
        out.extend(self.keys_in());
        self.drain(out, events);
        out.extend(self.advance_waiting());
        out.extend(self.flush());
        out.extend(self.answer());
    }
}
