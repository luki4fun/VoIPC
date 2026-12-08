//! Seating: channels newly followed, in one frame (a seat in each of their logs when there is
//! room for a silent follow), and what the relay answered.

use super::*;

impl AccountSync {
    // ── Seating ───────────────────────────────────────────────────────────

    /// Channels newly followed, in one frame: a seat in each of their logs, if there is room
    /// for a silent follow. What it could not seat comes back in `refused`.
    pub(in super::super) fn enter_many_on_chains(
        &mut self,
        convs: &[String],
    ) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        let mut new = Vec::new();
        for conv in convs.iter().filter(|c| c.starts_with("c:")) {
            if self.joined.insert(conv.clone()) {
                new.push(conv.clone());
            } else {
                out.extend(self.fetch(conv));
            }
        }
        for chunk in new.chunks(MAX_JOIN_MANY) {
            self.join_many_asks.push_back(chunk.to_vec());
            out.push(ask(AccountRequest::LogJoinMany {
                convs: chunk.to_vec(),
            }));
        }
        out
    }

    pub(super) fn join_many_due(&mut self) -> Vec<ClientMessage> {
        let due = std::mem::take(&mut self.join_many_due);
        let mut out = Vec::new();
        for chunk in due.chunks(MAX_JOIN_MANY) {
            self.join_many_asks.push_back(chunk.to_vec());
            out.push(ask(AccountRequest::LogJoinMany {
                convs: chunk.to_vec(),
            }));
        }
        out
    }

    pub(in super::super) fn on_joined_many(
        &mut self,
        joined: &[String],
        refused: &[String],
    ) -> Vec<ClientMessage> {
        let answered: BTreeSet<&String> = joined.iter().chain(refused).collect();
        if let Some(at) = self
            .join_many_asks
            .iter()
            .position(|a| a.iter().any(|c| answered.contains(c)))
        {
            self.join_many_asks.remove(at);
        }
        let mut out = Vec::new();
        for conv in refused {
            self.joined.remove(conv);
            // Following stops at half a log's seats, and a post is the other way to one
            if self.outbox.iter().any(|o| o.conv == *conv) {
                self.joined.insert(conv.clone());
                out.push(self.ask_join(conv));
            }
        }
        for conv in joined {
            if self.joined.contains(conv) {
                out.extend(self.fetch(conv));
            }
        }
        out
    }

    /// `LogJoinMany` was refused. Slowed down, it goes again at the next tick; otherwise this
    /// relay keeps nothing, and nobody asked for it.
    pub(in super::super) fn join_many_refused(&mut self, for_now: bool, reason: &str) {
        let convs = self.join_many_asks.pop_front().unwrap_or_default();
        if for_now {
            self.held = true;
            self.join_many_due.extend(convs);
        } else {
            for conv in convs {
                self.joined.remove(&conv);
                if self.outbox.iter().any(|o| o.conv == conv) {
                    self.outbox.retain(|o| o.conv != conv);
                    self.copy_refused = true;
                    self.later.push(Event::NotKept {
                        reason: reason.to_string(),
                    });
                }
            }
        }
    }
}
