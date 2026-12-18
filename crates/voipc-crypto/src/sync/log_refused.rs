//! What the relay refused of the stored-message log: a read's refusal goes on as its read
//! would, a writer's holds what it had or starts over, and a wait is a wait, not news.

use super::*;

impl AccountSync {
    /// `AccountReply::Error` to a log request (`Log*`, `Epoch*`, `Wraps*`, `Chain*`, `Own*`,
    /// `BucketLists`).
    pub(super) fn on_log_refused(
        &mut self,
        request: &str,
        reason: &str,
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        let for_now = reason.contains(SLOW_DOWN);
        // Whose `WrapsPage` it was: a read's goes on as a `LogFetch`'s does.
        let writers_page =
            request == "WrapsPage" && self.wraps_asked.front().is_some_and(|a| a.is_writer());
        let writers_epoch = self.writer_asks.iter().any(|(what, _)| *what == "EpochPut");
        if request == "WrapsPage" {
            self.wraps_asked.pop_front();
        }
        match request {
            "WrapsFetch" | "LogFetch" | "ChainFetch" | "WrapsPage" if !writers_page => {
                self.idle = 0;
                if let Some(conv) = self.fetch_asks.pop_front() {
                    if for_now {
                        self.held = true;
                        self.ask_again(&conv);
                    } else {
                        // Not ours, then: what waits for it would ask
                        // again at every tick.
                        self.target.remove(&conv);
                        self.joiners.remove(&conv);
                        self.outbox.retain(|o| o.conv != conv);
                        out.extend(self.fetch_done(&conv));
                        events.push(Event::NotRead {
                            reason: reason.to_string(),
                        });
                    }
                }
            }
            "EpochChainKeys" => out.extend(self.gk_keys_refused(for_now)),
            "WrapsPage" | "OwnChains" | "OwnBuckets" | "BucketLists" | "OwnChainRows"
            | "ChainPut" | "LogMemberIds" | "EpochPut" | "EpochChainStart"
                if request != "EpochPut" || writers_epoch =>
            {
                let conv = self
                    .writer_asks
                    .iter()
                    .find(|(what, _)| *what == request)
                    .map(|(_, conv)| conv.clone());
                if let Some(conv) = conv {
                    let gone = (request == "EpochChainStart" && reason.contains(GK_GONE))
                        .then(|| self.gk_start_out(&conv))
                        .flatten();
                    if for_now {
                        // What it holds stays, and the next tick goes on
                        self.held = true;
                        self.writer_held(&conv, request);
                    } else if let Some(at) = gone {
                        // Its epoch is gone here: its posts wait to be filed again
                        // under a newer head, those of other epochs go on, and the
                        // writer starts over
                        let (lost, rest) = self.gk_gone_out(&conv, at, reason);
                        let posts = self.outbox.iter().any(|o| o.conv == conv);
                        self.writer_refused(&conv, request);
                        self.outbox.extend(rest);
                        if posts || lost {
                            self.copy_refused = true;
                            events.push(Event::NotKept {
                                reason: reason.to_string(),
                            });
                        }
                        out.extend(self.flush());
                    } else if self.join_asks.contains(&conv) {
                        // Refused ahead of a seat on its way: goes on the same, for
                        // a round or two if that answer was lost
                        self.writer_held(&conv, request);
                        self.round(&conv, events);
                    } else {
                        // Nothing waiting is nothing to tell: a seat refused has
                        // said so, or said nothing on purpose. A post is always told.
                        let posts = self.outbox.iter().any(|o| o.conv == conv);
                        let waited = posts || self.joiners.contains_key(&conv);
                        self.writer_refused(&conv, request);
                        if request == "ChainPut" || posts {
                            self.copy_refused = true;
                        }
                        if posts || (waited && self.joined.contains(&conv)) {
                            events.push(Event::NotKept {
                                reason: reason.to_string(),
                            });
                        }
                    }
                }
            }
            "LogJoinMany" => self.join_many_refused(for_now, reason),
            "LogJoin" if self.chains => {
                if let Some(conv) = self.join_asks.pop_front() {
                    // Just left holding a key: a wait, not news, unless a post is
                    // lost to it. The next time it is entered asks again.
                    let waits = reason.contains("again later");
                    if for_now || waits {
                        self.joined.remove(&conv);
                    }
                    self.held |= for_now;
                    let posts = self.outbox.iter().any(|o| o.conv == conv);
                    self.outbox.retain(|o| o.conv != conv);
                    self.copy_refused |= posts;
                    if posts || (!for_now && !waits) {
                        events.push(Event::NotKept {
                            reason: reason.to_string(),
                        });
                    }
                }
            }
            "LogKeys" => {
                self.idle = 0;
                for a in self.key_asks.pop_front().unwrap_or_default() {
                    self.asked_keys.remove(&a);
                }
                if for_now {
                    self.held = true;
                } else {
                    out.extend(self.keys_in());
                }
            }
            "LogIndex" => {
                self.index_asked = false;
                if for_now {
                    self.held = true;
                    self.index_due = true;
                } else {
                    events.push(Event::NotRead {
                        reason: reason.to_string(),
                    });
                }
            }
            "LogMembers" if for_now => {
                self.held = true;
                self.asked_members.clear();
            }
            _ => {
                if request == "LogAppend" {
                    self.in_flight.pop_front();
                    self.append_idle = 0;
                    self.copy_refused = true;
                }
                events.push(Event::NotKept {
                    reason: reason.to_string(),
                });
            }
        }
    }
}
