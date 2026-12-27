//! The vault items an account writes back (pinned identities, preferences, the log key, who it
//! blocked): what goes in each, saving it, and what the relay answers.

use super::*;

impl AccountSync {
    // ── vault items ──

    pub(super) fn item_bytes(&self, k: &str) -> Vec<u8> {
        match k {
            ITEM_PINS if self.book.paged => self.book.index_bytes(),
            ITEM_PINS => self.pins.to_bytes(),
            ITEM_PREFS => postcard::to_allocvec(&self.prefs).expect("prefs encode"),
            ITEM_BLOCKS => self.blocks.to_padded(),
            ITEM_SEAT_KEM | ITEM_KEPT => unreachable!("sealed from its secret bytes in `save`"),
            _ => self.logkey.to_bytes().to_vec(),
        }
    }

    pub(super) fn version_of(&mut self, k: &str) -> &mut i64 {
        match k {
            ITEM_PINS => &mut self.pins_version,
            ITEM_PREFS => &mut self.prefs_version,
            ITEM_BLOCKS => &mut self.blocks_version,
            ITEM_SEAT_KEM => &mut self.gk.version,
            ITEM_KEPT => &mut self.kept_version,
            _ => &mut self.logkey_version,
        }
    }

    pub(super) fn save(&mut self, k: &'static str) -> Vec<ClientMessage> {
        if self.read_only.contains(k) {
            return Vec::new();
        }
        if !self.saving.insert(k) {
            self.dirty.insert(k);
            return Vec::new();
        }
        self.dirty.remove(k);
        let gen = self.gens.get(k).copied().unwrap_or(0) + 1;
        self.writing_gen.insert(k, gen);
        let blob = if k == ITEM_SEAT_KEM {
            let Some(keys) = self.gk.keys.as_ref() else {
                self.saving.remove(k);
                return Vec::new();
            };
            self.vault.seal_item(k, gen, &keys.to_bytes())
        } else if k == ITEM_KEPT {
            let Some(kept) = self.kept.as_ref() else {
                self.saving.remove(k);
                return Vec::new();
            };
            self.vault.seal_item(k, gen, &kept.to_bytes())
        } else if k == ITEM_PINS && self.book.paged {
            self.vault
                .seal_item_as(k, gen, pins::PIN_INDEX_FORMAT, &self.item_bytes(k))
        } else {
            self.vault.seal_item(k, gen, &self.item_bytes(k))
        };
        let expect = *self.version_of(k);
        vec![ask(AccountRequest::VaultPut {
            k: blob.k,
            v: blob.v,
            expect,
        })]
    }

    /// What a "slow down" refused, or could not go for another reason: again now, one write
    /// an item. Not the index of the pins, which goes behind its pages (`pins_tick`).
    pub(super) fn vault_again(&mut self) -> Vec<ClientMessage> {
        let due: Vec<&'static str> = self
            .dirty
            .iter()
            .copied()
            .filter(|k| !self.saving.contains(k) && (*k != ITEM_PINS || !self.book.paged))
            .collect();
        due.into_iter().flat_map(|k| self.save(k)).collect()
    }

    pub(super) fn which(k: &str) -> Option<&'static str> {
        [
            ITEM_PINS,
            ITEM_PREFS,
            ITEM_BLOCKS,
            ITEM_LOGKEY,
            ITEM_SEAT_KEM,
            ITEM_KEPT,
        ]
        .into_iter()
        .find(|i| *i == k)
    }

    /// A vault answer for one of our items.
    pub(super) fn on_vault(
        &mut self,
        k: &'static str,
        stored: Option<i64>,
        theirs: Option<&VaultBlob>,
    ) -> Vec<ClientMessage> {
        let mut settled = stored.is_some();
        let written = self.writing_gen.remove(k);
        // Only a write of ours can meet another's: one that comes unasked is the relay's own
        if stored.is_none() && written.is_none() {
            return Vec::new();
        }
        match (stored, theirs) {
            (Some(v), _) => {
                *self.version_of(k) = v;
                if let Some(gen) = written {
                    self.gens.insert(k.to_string(), gen);
                    self.memory_changed = true;
                }
            }
            (None, Some(b)) => {
                // Another device wrote first: pins and blocks join, a log key or
                // prefs of theirs win (the log key: two would leave wraps to the wrong one).
                // One we cannot use is left alone, as at start.
                let last = self.gens.get(k).copied().unwrap_or(0);
                match self.vault.open_item(std::slice::from_ref(b), k) {
                    // Put back by the relay, as at start: told, and nothing of it is taken
                    Ok(item) if item.gen < last => {
                        if k == ITEM_SEAT_KEM {
                            // Ours go over them, or this device had no seat for good
                            self.dirty.insert(k);
                        } else {
                            self.read_only.insert(k);
                            self.dirty.remove(k);
                        }
                        let again = matches!(k, ITEM_BLOCKS | ITEM_PREFS | ITEM_SEAT_KEM)
                            && !self.older.insert(k);
                        if !again {
                            self.later.push(Event::VaultProblem {
                                item: k,
                                problem: "older",
                            });
                        }
                    }
                    Ok(item) => {
                        let seen = self.gens.entry(k.to_string()).or_insert(0);
                        *seen = (*seen).max(item.gen);
                        self.memory_changed = true;
                        let plain = item.payload;
                        match k {
                            ITEM_PINS => self.on_pins_conflict(Item {
                                format: item.format,
                                gen: item.gen,
                                payload: plain,
                            }),
                            ITEM_PREFS => {
                                if let Ok(p) = postcard::from_bytes(&plain) {
                                    self.prefs = p;
                                }
                            }
                            ITEM_SEAT_KEM => {
                                if let Some(theirs) = SeatKeys::from_bytes(&Zeroizing::new(plain)) {
                                    settled = self.seat_keys_theirs(theirs);
                                }
                            }
                            // Theirs wins, as a log key of theirs does: nothing was wrapped
                            // under ours, which waited for the vault
                            ITEM_KEPT => {
                                if let Some(theirs) = KeptKeys::from_bytes(&Zeroizing::new(plain)) {
                                    self.kept = Some(theirs);
                                    settled = true;
                                }
                            }
                            ITEM_BLOCKS => {
                                if let Some(theirs) = Blocks::from_bytes(&plain) {
                                    self.blocks.join(theirs);
                                    self.dirty.insert(k);
                                    self.later.push(Event::Blocks {
                                        entries: self.blocks.entries(),
                                    });
                                }
                            }
                            _ => {
                                if let Some(lk) = LogKey::from_bytes(&plain) {
                                    self.logkey = lk;
                                    settled = true;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let problem = if e == VaultError::Newer {
                            "newer"
                        } else {
                            "unreadable"
                        };
                        self.read_only.insert(k);
                        self.dirty.remove(k);
                        self.later.push(Event::VaultProblem { item: k, problem });
                    }
                }
                *self.version_of(k) = b.version;
            }
            (None, None) => {
                *self.version_of(k) = 0;
                self.dirty.insert(k);
            }
        }
        self.saving.remove(k);
        let mut out = if self.dirty.contains(k) {
            self.save(k)
        } else {
            Vec::new()
        };
        if k == ITEM_PINS {
            out.extend(self.pins_read_more());
        }
        // Settled only with no newer write of it out: a rotation made meanwhile is not
        // published before the vault keeps it
        if k == ITEM_SEAT_KEM && settled && !self.saving.contains(k) {
            out.extend(self.seat_keys_settled());
        }
        if k == ITEM_LOGKEY && settled && self.logkey_unsettled {
            // The vault keeps this key now: the relay may hand it out, and
            // what waited for it can go.
            self.logkey_unsettled = false;
            out.push(self.publish());
            out.extend(self.flush());
            out.extend(self.answer());
        }
        if k == ITEM_KEPT && settled && self.kept_unsettled && !self.saving.contains(k) {
            self.kept_unsettled = false;
            self.kem_due = true;
            out.extend(self.publish_kem());
            out.extend(self.flush());
            out.extend(self.answer());
        }
        out
    }
}

impl AccountSync {
    /// `AccountReply::Error` to a `VaultPut`.
    pub(super) fn on_vault_put_refused(&mut self, reason: &str, events: &mut Vec<Event>) {
        // It names no item: every one out counts as refused, and one that was kept after all is
        // written once more, or found to be the same. For now: again at the next tick
        let out = std::mem::take(&mut self.saving);
        if reason.contains(SLOW_DOWN) {
            self.dirty.extend(out);
        }
        self.pin_write_refused(reason);
        self.gk.floors.write_refused(reason);
        // For now is not news when it goes again by itself
        if !self.book.paged || !reason.contains(SLOW_DOWN) {
            events.push(Event::NotKept {
                reason: reason.to_string(),
            });
        }
    }
}
