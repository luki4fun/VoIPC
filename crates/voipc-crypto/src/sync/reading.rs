//! The reader's side of the stored-message log: keeping a conversation (entering, leaving,
//! someone gone) and reading what it kept, page by page, as its keys come in.

use super::*;
use voipc_protocol::messages::WrapOut;

impl AccountSync {
    /// We are in a channel with a log: keep it (once a run), and read what it
    /// kept since last time.
    pub fn enter(&mut self, conv: &str) -> Vec<ClientMessage> {
        if !self.prefs.cloud || !is_channel(conv) {
            return Vec::new();
        }
        if self.joined.insert(conv.to_string()) {
            // The fetch follows `LogJoined`.
            return vec![self.ask_join(conv)];
        }
        self.fetch(conv)
    }

    /// A key for us, or a message: what waited for it, and what came after. A burst of them
    /// while it is being read is one more read.
    pub(super) fn read_news(&mut self, conv: &str) -> Vec<ClientMessage> {
        self.wraps_known.remove(conv);
        self.chain_news(conv);
        if self.fetching.contains_key(conv) {
            self.target.insert(conv.to_string());
            self.again.insert(conv.to_string());
            return Vec::new();
        }
        self.fetch(conv)
    }

    /// A channel that slept (quiet mode) came on screen. Nothing told us of what was written
    /// meanwhile: `LogNews` comes for a new key or seat, not for a post on a chain we hold.
    /// With no seat there is nothing to read, and opening a channel takes none.
    pub fn read_now(&mut self, conv: &str) -> Vec<ClientMessage> {
        if !self.joined.contains(conv) {
            return Vec::new();
        }
        self.read_news(conv)
    }

    pub(super) fn ask_join(&mut self, conv: &str) -> ClientMessage {
        if self.chains {
            self.join_asks.push_back(conv.to_string());
        }
        ask(AccountRequest::LogJoin {
            conv: conv.to_string(),
        })
    }

    /// `enter` for channels newly followed, all in one frame where the relay takes that:
    /// joining tells nobody, and a silent follow takes a log only up to half its seats.
    pub fn enter_many(&mut self, convs: &[String]) -> Vec<ClientMessage> {
        if !self.prefs.cloud {
            return Vec::new();
        }
        if !self.chains {
            return convs.iter().flat_map(|c| self.enter(c)).collect();
        }
        self.enter_many_on_chains(convs)
    }

    /// `account` was put out of this channel's log, or left it (`MemberGone`; `None`: nobody
    /// with an account we can tell, so no seat we know of). If we could have reached them, our
    /// chain there ends at our next post, whatever the relay says, and they are named again
    /// if they come back.
    pub fn member_gone(&mut self, conv: &str, account: Option<[u8; 16]>) {
        if let (true, Some(a)) = (self.on_chains(conv), account) {
            self.someone_left(conv, &a);
        }
    }

    /// Out of a channel's log: the relay took us out (we left the text
    /// channel, or were kicked) or, with `tell`, is asked to ("Stop keeping
    /// this channel", for a voice channel's log, where moving between rooms
    /// keeps it). What this run knew of it goes, so a rejoin keeps it again
    /// and names its readers again; every remaining writer starts a new key
    /// on their next post. The keys already held stay: what was written
    /// while we were in is still ours to read.
    pub fn leave(&mut self, conv: &str, tell: bool) -> Vec<ClientMessage> {
        if !is_channel(conv) {
            return Vec::new();
        }
        self.joined.remove(conv);
        self.members.remove(conv);
        self.asked_members.remove(conv);
        self.own_epochs.remove(conv);
        self.target.remove(conv);
        self.again.remove(conv);
        self.owed.remove(conv);
        self.joiners.remove(conv);
        self.readers.remove(conv);
        self.rekeys.remove(conv);
        self.named.remove(conv);
        self.memory_changed = true;
        self.named_changed = true;
        self.writers.remove(conv);
        if self.on_chains(conv) {
            self.end_chain(conv, None);
        }
        if tell {
            vec![ask(AccountRequest::LogLeave {
                conv: conv.to_string(),
            })]
        } else {
            Vec::new()
        }
    }

    /// Reads `conv` from our cursor, in its turn: its wraps first, then entries.
    pub(super) fn fetch(&mut self, conv: &str) -> Vec<ClientMessage> {
        self.target.insert(conv.to_string());
        if self.fetching.contains_key(conv) || self.queue.iter().any(|c| c == conv) {
            return Vec::new();
        }
        self.queue.push_back(conv.to_string());
        self.next_read()
    }

    /// The next read waiting, unless one runs or the relay asked us to wait.
    pub(super) fn next_read(&mut self) -> Vec<ClientMessage> {
        if self.held || self.reading.is_some() {
            return Vec::new();
        }
        while let Some(conv) = self.queue.pop_front() {
            // Left since, or a send started on it meanwhile
            if !self.target.contains(&conv) || self.fetching.contains_key(&conv) {
                continue;
            }
            self.reading = Some(conv.clone());
            if self.on_chains(&conv) {
                // The rows follow from which chains its entries are on
                self.fetching.insert(conv.clone(), Fetch::Entries);
                return vec![self.first_page(&conv)];
            }
            self.fetching.insert(conv.clone(), Fetch::Wraps);
            return vec![self.ask_wraps(&conv)];
        }
        Vec::new()
    }

    /// A read of `conv` is over, however it went: the news that came during
    /// it, then the next one waiting.
    pub(super) fn fetch_done(&mut self, conv: &str) -> Vec<ClientMessage> {
        self.fetching.remove(conv);
        if self.reading.as_deref() == Some(conv) {
            self.reading = None;
        }
        let mut out = Vec::new();
        if self.again.remove(conv) {
            out.extend(self.fetch(conv));
        }
        out.extend(self.next_read());
        out
    }

    /// An answer that will not come (refused for now, or lost): `conv` gets
    /// its turn again.
    pub(super) fn ask_again(&mut self, conv: &str) {
        self.fetching.remove(conv);
        if self.reading.as_deref() == Some(conv) {
            self.reading = None;
        }
        if self.target.contains(conv) && !self.queue.iter().any(|c| c == conv) {
            self.queue.push_front(conv.to_string());
        }
    }

    pub(super) fn ask_wraps(&mut self, conv: &str) -> ClientMessage {
        self.fetch_asks.push_back(conv.to_string());
        ask(AccountRequest::WrapsFetch {
            conv: conv.to_string(),
        })
    }

    pub(super) fn ask_page(&mut self, conv: &str, after: i64) -> ClientMessage {
        self.fetch_asks.push_back(conv.to_string());
        let conv_name = conv.to_string();
        ask(if self.on_chains(conv) {
            self.page_after.insert(conv.to_string(), after);
            AccountRequest::ChainFetch {
                conv: conv_name,
                after,
            }
        } else {
            AccountRequest::LogFetch {
                conv: conv_name,
                after,
            }
        })
    }

    /// The `LogFetch` that starts a read of `conv`: past our cursor, or with
    /// none the newest entries.
    pub(super) fn first_page(&mut self, conv: &str) -> ClientMessage {
        let after = match self.cursors.get(conv) {
            Some(c) if *c > 0 => *c,
            _ => -READ_BACK,
        };
        self.ask_page(conv, after)
    }

    /// `conv`'s read got its answer. Answers come in order, so an ask ahead of
    /// it never will.
    pub(super) fn answered(&mut self, conv: &str) {
        self.idle = 0;
        let Some(at) = self.fetch_asks.iter().position(|c| c == conv) else {
            return;
        };
        let lost: Vec<String> = self.fetch_asks.drain(..=at).take(at).collect();
        for c in lost {
            self.ask_again(&c);
        }
    }

    /// What waited for log keys goes on to its entries.
    pub(super) fn keys_in(&mut self) -> Vec<ClientMessage> {
        let ready: Vec<String> = self
            .fetching
            .iter()
            .filter(|(_, f)| **f == Fetch::Keys)
            .map(|(c, _)| c.clone())
            .collect();
        let mut out = Vec::new();
        for conv in ready {
            if self.target.contains(&conv) {
                if self.on_chains(&conv) {
                    out.extend(self.chain_read(&conv));
                    continue;
                }
                self.fetching.insert(conv.clone(), Fetch::Entries);
                out.push(self.first_page(&conv));
            } else {
                out.extend(self.fetch_done(&conv));
            }
        }
        out
    }
}

impl AccountSync {
    /// `AccountReply::LogConvs`.
    pub(super) fn on_log_convs(&mut self, convs: &[(String, i64)], out: &mut Vec<ClientMessage>) {
        self.index_asked = false;
        let unread: Vec<&String> = convs
            .iter()
            .filter(|(conv, last)| {
                *last > self.cursors.get(conv).copied().unwrap_or(0)
                    && (dm_parties(conv).is_some() || is_channel(conv))
            })
            .map(|(conv, _)| conv)
            .collect();
        // The other parties' keys in one ask, not one per conversation
        let peers: Vec<[u8; 16]> = unread
            .iter()
            .filter_map(|conv| self.other_party(conv))
            .collect();
        for peer in &peers {
            self.reserve_pin(*peer);
        }
        out.extend(self.ask_keys(peers));
        for conv in unread {
            out.extend(self.fetch(conv));
        }
    }

    /// `AccountReply::Wraps`.
    pub(super) fn on_wraps(
        &mut self,
        conv: &str,
        wraps: &[WrapOut],
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        self.answered(conv);
        self.wraps_known.insert(conv.to_string());
        // Newest first: the first of ours is the epoch to go on with.
        // Ours open only as self-wraps, which only our own devices can
        // make: an epoch the relay made up is never one we write under.
        for w in wraps {
            let opened = if w.owner == self.me {
                self_unwrap(&self.logkey, &w.wrapped, conv, &self.me, w.epoch)
            } else {
                unwrap(&self.logkey, &w.wrapped, conv, &w.owner, w.epoch, &self.me)
            };
            if let Ok(k) = opened {
                self.keys
                    .insert((conv.to_string(), w.owner, w.epoch), Zeroizing::new(k));
                if w.owner == self.me && !self.own_epochs.contains_key(conv) {
                    self.own_epochs
                        .insert(conv.to_string(), (w.epoch, Zeroizing::new(k)));
                }
            }
        }
        // The other party's log key, for their signatures and for wrapping
        // to them; a channel's writers are asked for as their entries come.
        let want = self.ask_keys(self.other_party(conv));
        let target = self.target.contains(conv);
        if self.on_chains(conv) {
            // Keys of a version before chains, for what chains did not open
            out.extend(self.chain_read(conv));
        } else if !want.is_empty() {
            out.extend(want);
            self.fetching.insert(conv.to_string(), Fetch::Keys);
        } else if target {
            self.fetching.insert(conv.to_string(), Fetch::Entries);
            out.push(self.first_page(conv));
        } else {
            out.extend(self.fetch_done(conv));
        }
        self.drain(out, events);
        out.extend(self.flush());
        out.extend(self.answer());
    }

    /// `AccountReply::LogPage`.
    pub(super) fn on_log_page(
        &mut self,
        conv: &str,
        entries: &[LogEntry],
        more: &bool,
        owed: &[[u8; 16]],
        out: &mut Vec<ClientMessage>,
        events: &mut Vec<Event>,
    ) {
        self.answered(conv);
        self.owed
            .insert(conv.to_string(), owed.iter().copied().collect());
        for e in entries {
            if !self.opened.contains(&(conv.to_string(), e.seq))
                && !self
                    .waiting
                    .iter()
                    .any(|(c, w)| c == conv && w.seq == e.seq)
            {
                self.waiting.push((conv.to_string(), e.clone()));
            }
        }
        if let Some(last) = entries.last() {
            let f = self.fetched.entry(conv.to_string()).or_insert(0);
            *f = (*f).max(last.seq);
        }
        self.drain(out, events);
        // Not a page more of a channel we left since: it would be refused
        if *more && self.target.contains(conv) {
            let after = self.fetched.get(conv).copied().unwrap_or(0);
            out.push(self.ask_page(conv, after));
        } else {
            self.target.remove(conv);
            out.extend(self.fetch_done(conv));
        }
    }
}
