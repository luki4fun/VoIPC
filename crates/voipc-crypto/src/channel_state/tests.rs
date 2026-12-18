use super::*;

fn keying() -> ChannelKeying {
    let mut k = ChannelKeying::default();
    k.join_text(7);
    k.set_members(7, [1, 2]);
    k.set_members(5, [1, 3]); // the voice channel we stand in
    k
}

#[test]
fn a_stranger_in_a_channel_we_are_in_is_not_one_of_its_members() {
    let k = keying();
    assert!(
        k.shares_channel_with(5, 7, 2),
        "a member of a text channel we are in"
    );
    assert!(
        k.shares_channel_with(5, 5, 3),
        "a member of the room we stand in"
    );
    assert!(
        !k.shares_channel_with(5, 7, 9),
        "a stranger the relay names"
    );
    assert!(
        !k.shares_channel_with(5, 8, 1),
        "a channel we are not in at all"
    );
}

#[test]
fn leaving_a_channel_does_not_cancel_a_pending_rotation() {
    let mut k = keying();
    k.record_distributed(7, 2);
    k.note_stale(7);
    // Somebody leaves, then we leave before writing anything.
    k.forget_channel(None, 1, 7);
    // Re-subscribing must not find the old chain waiting to be reused.
    assert!(k.join_text(7), "re-joining is a fresh subscription");
    assert!(!k.has_distributed(7, 2));
    assert!(k.take_rotation_targets(None, 1, 7).is_empty());
}

#[test]
fn a_rotation_with_nobody_left_to_tell_still_happens() {
    let mut k = keying();
    k.record_distributed(7, 2);
    k.note_stale(7);
    k.drop_member(7, 2); // the only holder of our key was the one who left
    assert!(k.take_rotation_targets(None, 1, 7).is_empty());
    // The flag is consumed either way; what matters is that it was consumed
    // by a rotation and not by an early return.
    assert!(k.take_rotation_targets(None, 1, 7).is_empty());
}

#[test]
fn the_lowest_remaining_member_mints_the_next_media_key() {
    let mut k = keying();
    assert_eq!(k.media_key_minter(5), Some(1));
    k.drop_member(5, 1);
    assert_eq!(k.media_key_minter(5), Some(3));
    k.drop_member(5, 3);
    assert_eq!(k.media_key_minter(5), None);
}

#[test]
fn history_is_asked_of_at_most_three_sharers() {
    let roster = [(1, true), (2, false), (3, true), (4, true), (5, true)];
    let who = history_sources(&roster, 1);
    assert_eq!(who.len(), HISTORY_SOURCES);
    assert!(!who.contains(&1), "never ourselves");
    assert!(!who.contains(&2), "never somebody who does not share");
    // Fewer sharers than the cap is the whole list, not an error
    assert_eq!(
        history_sources(&[(1, true), (9, true)], 1),
        HashSet::from([9])
    );
    assert!(history_sources(&roster, 9).len() == HISTORY_SOURCES);
}

/// Every client holds the roster in the same order, so taking the first
/// few would aim a reconnecting server's every request at the same people.
#[test]
fn the_members_asked_are_not_always_the_first_ones() {
    let sharers: Vec<u32> = (1..=20).collect();
    let mut seen = HashSet::new();
    for _ in 0..50 {
        seen.extend(pick_history_sources(&sharers));
    }
    assert!(seen.len() > HISTORY_SOURCES, "always the same {seen:?}");
}

#[test]
fn each_member_is_asked_for_history_once() {
    let mut k = keying();
    k.want_history_from(7, HashSet::from([2]));
    assert!(k.take_history_wanted(7, 2));
    assert!(!k.take_history_wanted(7, 2));
}

/// The live path, between real devices with real libsignal: `Net` stands in for the
/// relay, which `voipc-server`'s `live_path` tests hold to the same frames.
mod live {
    use super::*;
    use libsignal_protocol::IdentityKeyPair;
    use std::collections::BTreeMap;
    use voipc_protocol::types::OneTimePreKey;

    const CH: u32 = 7;

    struct Device {
        identity: IdentityKeyPair,
        stores: SignalStores,
        k: ChannelKeying,
        account: Option<[u8; 16]>,
        inbox: VecDeque<ServerMessage>,
        emitted: Vec<(&'static str, Value)>,
        sent: Vec<ClientMessage>,
        made: Vec<u32>,
        gone: Vec<u32>,
        checked: Vec<u32>,
    }

    impl Device {
        fn new(id: u32, account: Option<[u8; 16]>, identity: IdentityKeyPair) -> Device {
            let mut stores = SignalStores::new(&identity, 1000 + id);
            prekey::generate_prekeys(&mut stores, &identity).unwrap();
            stores.own_user_id = id;
            let mut k = ChannelKeying::default();
            k.live_start(0);
            k.join_text(CH);
            Device {
                identity,
                stores,
                k,
                account,
                inbox: VecDeque::new(),
                emitted: Vec::new(),
                sent: Vec::new(),
                made: Vec::new(),
                gone: Vec::new(),
                checked: Vec::new(),
            }
        }

        /// The messages shown here, in order.
        fn shown(&self) -> Vec<String> {
            self.emitted
                .iter()
                .filter(|(name, _)| *name == "channel-chat-message")
                .map(|(_, v)| v["content"].as_str().unwrap().to_string())
                .collect()
        }

        fn events(&self, name: &str) -> usize {
            self.emitted.iter().filter(|(n, _)| *n == name).count()
        }

        fn wrote(&self, what: fn(&ClientMessage) -> bool) -> usize {
            self.sent.iter().filter(|m| what(m)).count()
        }
    }

    fn is_check(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::KeyCheck { .. })
    }
    fn is_post(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::SendEncryptedChannelMessage { .. })
    }
    fn is_wraps(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::DistributeSenderKeys { .. })
    }
    fn is_open(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::OpenSessions { .. })
    }
    fn is_hello(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::SessionHello { .. })
    }
    fn is_wanted(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::KeyWanted { .. })
    }
    fn is_renewal(m: &ClientMessage) -> bool {
        matches!(m, ClientMessage::RenewSessionKeys { .. })
    }

    /// A relay, as much of it as these tests need: followers of `CH`, how far each writer
    /// has named them, and every frame passed on as it should be.
    #[derive(Default)]
    struct Net {
        devices: BTreeMap<u32, Device>,
        now: u64,
        /// Writer -> who a post of theirs reaches.
        keyed: HashMap<u32, HashSet<u32>>,
        /// Whom `KeyCheck` names on top of everyone, and who it leaves out: the relay's word.
        also_names: Vec<u32>,
        leaves_out: Vec<u32>,
        refuses_checks: bool,
        /// Frames held back from reaching anyone, to send later or never.
        hold_wraps: bool,
        held_wraps: Vec<(u32, ClientMessage)>,
        hold_hellos: bool,
        drop_opens: bool,
        /// One-time keys handed out, by whose and which.
        handed: HashSet<(u32, u32)>,
    }

    impl Net {
        fn with(ids: &[u32]) -> Net {
            let mut net = Net::default();
            for id in ids {
                net.add(*id, Some([*id as u8; 16]));
            }
            net.list_everyone();
            net
        }

        fn add(&mut self, id: u32, account: Option<[u8; 16]>) {
            let identity = crate::generate_identity_key_pair();
            self.devices.insert(id, Device::new(id, account, identity));
        }

        /// What General's list tells everyone.
        fn list_everyone(&mut self) {
            let people: Vec<(u32, Option<[u8; 16]>)> = self
                .devices
                .iter()
                .map(|(id, d)| (*id, d.account))
                .collect();
            for d in self.devices.values_mut() {
                for (id, account) in &people {
                    d.k.live_note_person(*id, *account);
                }
            }
        }

        fn post(&mut self, from: u32, text: &str) {
            let now = self.now;
            let d = self.devices.get_mut(&from).unwrap();
            let payload = crate::envelope::envelope("id", text, None);
            let out = d.k.live_post(&mut d.stores, CH, payload, now).unwrap();
            self.apply(from, out);
        }

        fn apply(&mut self, id: u32, out: LiveOut) {
            let d = self.devices.get_mut(&id).unwrap();
            d.emitted.extend(out.emit);
            d.made.extend(out.made);
            d.gone.extend(out.gone);
            d.checked.extend(out.check.iter().map(|(who, _)| *who));
            d.sent.extend(out.send.iter().cloned());
            for msg in out.send {
                self.deliver(id, msg);
            }
        }

        fn tell(&mut self, to: u32, msg: ServerMessage) {
            if let Some(d) = self.devices.get_mut(&to) {
                d.inbox.push_back(msg);
            }
        }

        fn deliver(&mut self, from: u32, msg: ClientMessage) {
            match msg {
                ClientMessage::KeyCheck {
                    channel_id,
                    restart,
                } => {
                    if self.refuses_checks {
                        self.tell(
                            from,
                            ServerMessage::KeysOwed {
                                channel_id,
                                ids: vec![],
                                rows: vec![],
                                more: false,
                                refused: true,
                            },
                        );
                        return;
                    }
                    let keyed = self.keyed.entry(from).or_default();
                    if restart {
                        keyed.clear();
                    }
                    let mut ids: Vec<u32> = self
                        .devices
                        .keys()
                        .copied()
                        .chain(self.also_names.iter().copied())
                        .filter(|id| {
                            *id != from && !keyed.contains(id) && !self.leaves_out.contains(id)
                        })
                        .collect();
                    ids.sort_unstable();
                    ids.dedup();
                    keyed.extend(ids.iter().copied());
                    self.tell(
                        from,
                        ServerMessage::KeysOwed {
                            channel_id,
                            ids,
                            rows: vec![],
                            more: false,
                            refused: false,
                        },
                    );
                }
                ClientMessage::SendEncryptedChannelMessage {
                    channel_id,
                    ciphertext,
                } => {
                    let readers: Vec<u32> = self
                        .keyed
                        .get(&from)
                        .map(|k| k.iter().copied().collect())
                        .unwrap_or_default();
                    let (username, account) = {
                        let d = &self.devices[&from];
                        (format!("user{from}"), d.account)
                    };
                    let timestamp = self.now;
                    for reader in readers {
                        self.tell(
                            reader,
                            ServerMessage::TextPost {
                                channel_id,
                                user_id: from,
                                username: username.clone(),
                                account,
                                is_admin: false,
                                is_moderator: false,
                                ciphertext: ciphertext.clone(),
                                timestamp,
                            },
                        );
                    }
                }
                ClientMessage::OpenSessions {
                    channel_id,
                    targets,
                } => {
                    if self.drop_opens {
                        return;
                    }
                    for target in targets {
                        let (mut bundle, account) = {
                            let d = &self.devices[&from];
                            (prekey::bundle(&d.stores).unwrap(), d.account)
                        };
                        // One one-time key at most, each once, as the relay hands out
                        let handed = &mut self.handed;
                        let one: Vec<OneTimePreKey> = bundle
                            .prekeys
                            .drain(..)
                            .filter(|k| handed.insert((from, k.id)))
                            .take(1)
                            .collect();
                        bundle.prekeys = one;
                        self.tell(
                            target,
                            ServerMessage::SessionAsked {
                                channel_id,
                                from,
                                account,
                                name: format!("user{from}"),
                                bundle,
                            },
                        );
                    }
                }
                ClientMessage::SessionHello {
                    to,
                    message_type,
                    ciphertext,
                } => {
                    if self.hold_hellos {
                        return;
                    }
                    self.tell(
                        to,
                        ServerMessage::SessionHello {
                            from,
                            message_type,
                            ciphertext,
                        },
                    );
                }
                ClientMessage::DistributeSenderKeys { channel_id, keys } => {
                    if self.hold_wraps {
                        self.held_wraps.push((
                            from,
                            ClientMessage::DistributeSenderKeys { channel_id, keys },
                        ));
                        return;
                    }
                    let account = self.devices[&from].account;
                    for (target, message_type, ciphertext) in keys {
                        self.tell(
                            target,
                            ServerMessage::TextKeyReceived {
                                channel_id,
                                from,
                                account,
                                message_type,
                                ciphertext,
                            },
                        );
                    }
                }
                ClientMessage::KeyWanted {
                    channel_id,
                    from: writer,
                    reset,
                } => self.tell(
                    writer,
                    ServerMessage::KeyWanted {
                        channel_id,
                        from,
                        reset,
                    },
                ),
                _ => {}
            }
        }

        /// Lets go of the wraps held back.
        fn release_wraps(&mut self) {
            self.hold_wraps = false;
            for (from, msg) in std::mem::take(&mut self.held_wraps) {
                self.deliver(from, msg);
            }
        }

        fn pump(&mut self) {
            loop {
                let mut moved = false;
                let ids: Vec<u32> = self.devices.keys().copied().collect();
                for id in ids {
                    let now = self.now;
                    while let Some(msg) = self.devices.get_mut(&id).unwrap().inbox.pop_front() {
                        moved = true;
                        let d = self.devices.get_mut(&id).unwrap();
                        let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
                        self.apply(id, out);
                    }
                    loop {
                        let d = self.devices.get_mut(&id).unwrap();
                        let Some(frame) =
                            d.k.live_next_frame(&mut d.stores, now, false, WRAPS_A_FRAME)
                        else {
                            break;
                        };
                        moved = true;
                        d.sent.push(frame.clone());
                        self.deliver(id, frame);
                    }
                }
                if !moved {
                    return;
                }
            }
        }

        fn tick(&mut self) {
            let now = self.now;
            let ids: Vec<u32> = self.devices.keys().copied().collect();
            for id in ids {
                let d = self.devices.get_mut(&id).unwrap();
                let out = d.k.live_tick(&mut d.stores, now);
                self.apply(id, out);
            }
            self.pump();
        }

        /// `id`'s app comes back under `new`, as a reconnect does: a new id, new stores,
        /// everyone's chains gone, and what it kept handed over.
        fn reconnect(&mut self, id: u32, new: u32, keep: bool) {
            let now = self.now;
            let mut old = self.devices.remove(&id).unwrap();
            let kept = old.k.live_keep_sessions(&old.stores, now);
            let mut d = Device::new(new, old.account, old.identity);
            if keep {
                d.k.live_adopt_kept(&mut d.stores, kept);
            }
            d.k.live_start(now);
            self.devices.insert(new, d);
            self.keyed.remove(&id);
            for keyed in self.keyed.values_mut() {
                keyed.remove(&id);
            }
            self.list_everyone();
        }
    }

    // ── Sessions, against the real thing ────────────────────────────────

    /// The reason a reader opens the session, in libsignal's own behaviour: whoever
    /// starts one sends the whole Kyber ciphertext until the peer's first answer, and a
    /// reader never writes. So a writer-opened session never stops costing 1.9 KB.
    #[test]
    fn a_reader_who_never_answers_keeps_the_writer_on_pre_key_messages() {
        let mut net = Net::with(&[1, 2]);
        let bundle = prekey::bundle(&net.devices[&2].stores).unwrap();
        let w = net.devices.get_mut(&1).unwrap();
        ready(session::establish_session(&mut w.stores, 2, &bundle)).unwrap();
        for _ in 0..3 {
            let (ct, kind) = ready(session::encrypt_message(&mut w.stores, 2, b"a key")).unwrap();
            assert_eq!(kind, 1);
            assert!(ct.len() > 1500, "{}", ct.len());
        }
    }

    #[test]
    fn a_reader_opened_session_wraps_short_from_the_first() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        let wraps: Vec<&ClientMessage> = net.devices[&1]
            .sent
            .iter()
            .filter(|m| is_wraps(m))
            .collect();
        assert_eq!(wraps.len(), 1);
        let ClientMessage::DistributeSenderKeys { keys, .. } = wraps[0] else {
            unreachable!()
        };
        let (_, kind, ct) = &keys[0];
        assert_eq!(*kind, 2, "no Kyber ciphertext on the writer's side");
        assert!(ct.len() < 400, "{} bytes", ct.len());
        assert_eq!(net.devices[&2].shown(), vec!["hi"]);
        assert_eq!(net.devices[&2].made, vec![1], "a session a DM may use");
        assert_eq!(net.devices[&1].made, vec![2]);
    }

    /// A session moved to a peer's new id: libsignal binds no address for `user_N`.
    #[test]
    fn a_session_moved_to_a_new_id_still_opens() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        // Both apps stayed up, and the relay restarted: both ids change
        net.reconnect(1, 11, true);
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.post(11, "second");
        net.pump();
        let w = &net.devices[&11];
        assert_eq!(w.wrote(is_open), 0, "no bundle: found by account");
        let ClientMessage::DistributeSenderKeys { keys, .. } =
            w.sent.iter().find(|m| is_wraps(m)).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(keys[0].1, 2);
        assert!(keys[0].2.len() < 400);
        assert_eq!(net.devices[&12].shown(), vec!["second"]);
        // And neither is a session a direct message may read
        assert!(net.devices[&12].made.is_empty());
        assert!(net.devices[&11].made.is_empty());
    }

    /// Only the reader's app went away and came back: the writer stayed, and its session
    /// is under the id they had. Found by account all the same.
    #[test]
    fn a_reader_back_under_a_new_id_is_found_by_account() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.now += chain_age_limit(1);
        net.post(1, "second");
        net.pump();
        let w = &net.devices[&1];
        assert_eq!(w.wrote(is_open), 1, "only the first time");
        assert!(w.k.live.moved.contains_key(&12), "a key's alone");
        assert_eq!(net.devices[&12].shown(), vec!["second"]);
        assert_eq!(net.devices[&12].wrote(is_hello), 0);
    }

    /// A reader back, or new, just after a writer's check reads the writer's next post,
    /// however soon it comes: a post reaches only whom its writer has been told of, and a
    /// later key cannot open an earlier post. CI run 42696335107: fay, back from a reload
    /// 0.1 s after annika's and bobby's last checks, never saw their posts 1.1 s later.
    #[test]
    fn a_reader_back_just_after_a_check_reads_the_next_post() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.reconnect(2, 12, false);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.now += 1_000;
        net.post(1, "second");
        net.pump();
        assert_eq!(net.devices[&12].shown(), vec!["second"]);
    }

    /// A guest has no account to be found by: a new id is someone new.
    #[test]
    fn a_guest_back_under_a_new_id_is_someone_new() {
        let mut net = Net::with(&[1]);
        net.add(2, None);
        net.list_everyone();
        net.post(1, "first");
        net.pump();
        net.reconnect(2, 12, false);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.now += chain_age_limit(1);
        net.post(1, "second");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_open), 2);
        assert_eq!(net.devices[&12].wrote(is_hello), 1);
        assert_eq!(net.devices[&12].shown(), vec!["second"]);
    }

    #[test]
    fn a_late_wrap_opens_a_post_sent_before_it() {
        let mut net = Net::with(&[1, 2]);
        net.hold_wraps = true;
        net.post(1, "written before the key arrived");
        net.pump();
        assert!(
            net.devices[&2].shown().is_empty(),
            "held, and nothing on screen"
        );
        assert_eq!(net.devices[&2].events("channel-ring"), 0, "and no mark");
        net.release_wraps();
        net.pump();
        assert_eq!(
            net.devices[&2].shown(),
            vec!["written before the key arrived"]
        );
        let post = net.devices[&2]
            .emitted
            .iter()
            .find(|(name, _)| *name == "channel-chat-message")
            .map(|(_, v)| v.clone())
            .unwrap();
        assert_eq!(post["held"], true, "so it goes in at its own time");
    }

    /// A post that needed no wait says nothing of the kind.
    #[test]
    fn a_post_with_its_key_here_did_not_wait() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.now += 3000;
        net.post(1, "second");
        net.pump();
        let posts: Vec<&Value> = net.devices[&2]
            .emitted
            .iter()
            .filter(|(name, _)| *name == "channel-chat-message")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(posts.len(), 2);
        assert!(posts[1].get("held").is_none(), "{:?}", posts[1]);
    }

    /// Only the writer's device hands out a key, so it says to whom.
    #[test]
    fn a_writer_names_whom_it_hands_a_key_to() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "hi");
        net.pump();
        let readers: Vec<&Value> = net.devices[&1]
            .emitted
            .iter()
            .filter(|(name, _)| *name == "key-readers")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(readers.len(), 1);
        assert_eq!(readers[0]["channel_id"], CH);
        let named = readers[0]["readers"].as_array().unwrap();
        assert_eq!(named.len(), 2);
        assert!(
            named
                .iter()
                .all(|r| r["account"].is_array() && r["user_id"].is_u64()),
            "{named:?}"
        );
        assert_eq!(
            net.devices[&2].events("key-readers"),
            0,
            "a reader names nobody"
        );
    }

    /// Post first: the person's message is not what waits for the wraps.
    #[test]
    fn the_post_goes_before_the_keys() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "hi");
        net.pump();
        let sent = &net.devices[&1].sent;
        let post = sent.iter().position(is_post).unwrap();
        let open = sent.iter().position(is_open).unwrap();
        let wraps = sent.iter().position(is_wraps).unwrap();
        assert!(post < open && post < wraps, "{sent:?}");
    }

    #[test]
    fn a_later_round_cannot_read_an_earlier_post() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "before you came");
        net.pump();
        // Recorded by the relay, and offered to someone named later
        let earlier = net.devices[&1]
            .sent
            .iter()
            .find_map(|m| match m {
                ClientMessage::SendEncryptedChannelMessage { ciphertext, .. } => {
                    Some(ciphertext.clone())
                }
                _ => None,
            })
            .unwrap();
        net.add(3, Some([3; 16]));
        net.list_everyone();
        net.now += 2_000;
        net.post(1, "after");
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["after"]);
        let timestamp = net.now;
        net.tell(
            3,
            ServerMessage::TextPost {
                channel_id: CH,
                user_id: 1,
                username: "user1".into(),
                account: Some([1; 16]),
                is_admin: false,
                is_moderator: false,
                ciphertext: earlier,
                timestamp,
            },
        );
        net.pump();
        assert_eq!(
            net.devices[&3].shown(),
            vec!["after"],
            "nothing further back"
        );
        assert_eq!(net.devices[&3].events("channel-ring"), 1);
    }

    #[test]
    fn two_people_opening_each_other_at_once_both_read() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "from one");
        net.post(2, "from two");
        net.pump();
        assert_eq!(net.devices[&1].shown(), vec!["from two"]);
        assert_eq!(net.devices[&2].shown(), vec!["from one"]);
        // And what follows on either side still opens
        net.now += 2_000;
        net.post(1, "again from one");
        net.post(2, "again from two");
        net.pump();
        assert_eq!(net.devices[&1].shown(), vec!["from two", "again from two"]);
        assert_eq!(net.devices[&2].shown(), vec!["from one", "again from one"]);
    }

    // ── Rounds ──────────────────────────────────────────────────────────

    #[test]
    fn a_round_ends_at_sixty_seconds_and_with_its_chain() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        let w = net.devices.get_mut(&1).unwrap();
        assert_eq!(w.k.live.writing[&CH].rounds.len(), 0, "not till the answer");
        net.pump();
        let w = net.devices.get_mut(&1).unwrap();
        assert_eq!(w.k.live.writing[&CH].rounds.len(), 1);
        net.now = ROUND_LIFE_MS - 1;
        net.tick();
        assert_eq!(net.devices[&1].k.live.writing[&CH].rounds.len(), 1);
        net.now = ROUND_LIFE_MS;
        net.tick();
        assert_eq!(net.devices[&1].k.live.writing[&CH].rounds.len(), 0);

        // With its chain: a new round, then the chain ends, and the round with it
        net.post(1, "again");
        net.pump();
        let w = net.devices.get_mut(&1).unwrap();
        let chain_key_gone_at = w.k.live.writing[&CH].started.unwrap() + chain_age_limit(1);
        net.now = chain_key_gone_at;
        net.post(1, "on a new chain");
        let w = &net.devices[&1];
        assert!(w.k.live.writing[&CH].rounds.is_empty(), "forgotten at once");
        assert!(!w.k.live.writing[&CH].named.contains(&2));
    }

    /// The attack's rule for a key past its round: at the current position, so the post
    /// they missed stays missed, and it is a ring.
    #[test]
    fn past_a_round_a_late_person_gets_the_current_position() {
        let mut net = Net::with(&[1, 2]);
        net.hold_wraps = true;
        net.post(1, "held too long");
        net.pump();
        // A chain with enough readers to outlive its round
        let w = net.devices.get_mut(&1).unwrap().k.live.writing.get_mut(&CH);
        w.unwrap().named.extend(100..200);
        net.now = ROUND_LIFE_MS + 1;
        net.tick();
        assert_eq!(net.devices[&2].events("channel-ring"), 1);
        // The chain's key, at its current position: past the post it never read
        net.post(1, "still on this chain");
        net.pump();
        net.held_wraps.clear();
        net.hold_wraps = false;
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: false,
            },
        );
        net.pump();
        let d = &net.devices[&2];
        assert_eq!(
            d.shown(),
            Vec::<String>::new(),
            "it too went before the key"
        );
        assert_eq!(d.events("channel-ring"), 2);
        net.now += 2_000;
        net.post(1, "after the key");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["after the key"]);
    }

    /// A restarted reader: the wrap fails, it asks for a reset, the writer asks it to
    /// open, and the round it was named in brings the post back.
    #[test]
    fn a_failed_wrap_still_brings_back_the_post() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.now += 4_000;
        // The reader restarted: same id here, nothing kept
        net.reconnect(2, 2, false);
        net.devices
            .get_mut(&1)
            .unwrap()
            .k
            .live
            .writing
            .get_mut(&CH)
            .unwrap()
            .exited = true;
        net.keyed.remove(&1);
        net.now += chain_age_limit(1);
        net.post(1, "second");
        net.pump();
        let reader = &net.devices[&2];
        assert_eq!(reader.shown(), vec!["second"]);
        assert_eq!(reader.wrote(is_wanted), 1, "one reset");
        assert!(reader
            .sent
            .iter()
            .any(|m| matches!(m, ClientMessage::KeyWanted { reset: true, .. })));
        assert_eq!(net.devices[&1].gone, vec![2], "its record dropped");
    }

    /// The replacement for a device tag: nobody is told of a restart until it shows, and
    /// the control: a reader who did not restart sends nothing.
    #[test]
    fn a_restarted_reader_heals_by_one_reset() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "first");
        net.pump();
        net.reconnect(3, 3, false);
        net.now += 2 * chain_age_limit(2);
        net.keyed.remove(&1);
        net.post(1, "second");
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["second"]);
        assert_eq!(net.devices[&3].wrote(is_wanted), 1);
        assert_eq!(net.devices[&2].shown(), vec!["first", "second"]);
        assert_eq!(net.devices[&2].wrote(is_wanted), 0);
    }

    /// Past an exit a live round still answers whom it named (the tests after
    /// `member_gone_ends_the_chain_and_takes_them_off_it`); past that round, nobody.
    #[test]
    fn a_stale_chain_answers_no_hello_and_no_key_wanted() {
        let mut net = Net::with(&[1, 2, 3]);
        net.hold_hellos = true;
        net.post(1, "hi");
        net.pump();
        net.hold_hellos = false;
        // A chain with enough readers to outlive the round that named 2
        let w = net.devices.get_mut(&1).unwrap().k.live.writing.get_mut(&CH);
        w.unwrap().named.extend(100..200);
        // Someone left, and the gap and the round have passed: the old key goes to
        // nobody now
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.now += ROUND_LIFE_MS;
        net.pump();
        let before = net.devices[&1].wrote(is_wraps);
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: false,
            },
        );
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_wraps), before, "KeyWanted");
        assert_eq!(net.devices[&1].wrote(is_open), 1, "no second ask either");

        // A hello that gets there now: a session, and no key
        let bundle = prekey::bundle(&net.devices[&1].stores).unwrap();
        let r = net.devices.get_mut(&2).unwrap();
        ready(session::establish_session(&mut r.stores, 1, &bundle)).unwrap();
        let (ciphertext, message_type) =
            ready(session::encrypt_message(&mut r.stores, 1, HELLO)).unwrap();
        net.tell(
            1,
            ServerMessage::SessionHello {
                from: 2,
                message_type,
                ciphertext,
            },
        );
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_wraps), before, "hello");
        assert_eq!(net.devices[&1].made, vec![2]);
    }

    /// A hello names nobody: a chain that never named them hands them nothing.
    #[test]
    fn a_hello_alone_gets_no_wrap() {
        let mut net = Net::with(&[1, 2, 3]);
        net.leaves_out = vec![3];
        net.post(1, "hi");
        net.pump();
        assert!(net.devices[&3].shown().is_empty());
        let bundle = prekey::bundle(&net.devices[&1].stores).unwrap();
        let r = net.devices.get_mut(&3).unwrap();
        ready(session::establish_session(&mut r.stores, 1, &bundle)).unwrap();
        let (ciphertext, message_type) =
            ready(session::encrypt_message(&mut r.stores, 1, HELLO)).unwrap();
        let wraps = net.devices[&1].wrote(is_wraps);
        net.tell(
            1,
            ServerMessage::SessionHello {
                from: 3,
                message_type,
                ciphertext,
            },
        );
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_wraps), wraps);
        // And a modified reader asking outright gets no further
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 3,
                reset: false,
            },
        );
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_wraps), wraps);
    }

    // ── Age and exits ───────────────────────────────────────────────────

    #[test]
    fn a_chain_older_than_its_age_rotates_with_no_word_from_the_relay() {
        assert_eq!(chain_age_limit(0), 60_000);
        assert_eq!(chain_age_limit(30), 60_000);
        assert_eq!(chain_age_limit(500), 1_000_000);
        assert_eq!(chain_age_limit(1800), 3_600_000);
        // Our own count, so a relay naming millions still gets the hour
        assert_eq!(chain_age_limit(4_000_000), 3_600_000);

        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_check), 1);
        net.now += chain_age_limit(1) - 1;
        net.post(1, "same chain");
        net.pump();
        net.now += 1;
        net.post(1, "new chain");
        net.pump();
        let checks: Vec<bool> = net.devices[&1]
            .sent
            .iter()
            .filter_map(|m| match m {
                ClientMessage::KeyCheck { restart, .. } => Some(*restart),
                _ => None,
            })
            .collect();
        assert_eq!(checks, vec![true, false, true]);
    }

    #[test]
    fn exits_rotate_at_most_once_per_online_times_twenty_ms() {
        assert_eq!(exit_gap(5), 100);
        assert_eq!(exit_gap(2000), 36_000);
        assert_eq!(exit_gap(4_000_000), 36_000);

        let mut w = Writing {
            started: Some(1_000),
            ..Writing::default()
        };
        w.named.extend(0..1000);
        let gap = exit_gap(1000);
        assert!(!w.over(1_000 + gap), "no exit yet");
        w.exited = true;
        assert!(!w.over(1_000 + gap - 1), "within the gap");
        assert!(w.over(1_000 + gap));
    }

    /// Exits do not end a round in the middle of its job, within the gap.
    #[test]
    fn an_exit_inside_the_gap_leaves_the_job_running() {
        let mut net = Net::with(&[1, 2, 3]);
        net.hold_hellos = true;
        net.post(1, "hi");
        net.pump();
        net.hold_hellos = false;
        let d = net.devices.get_mut(&1).unwrap();
        for id in 100..1100u32 {
            d.k.live.writing.get_mut(&CH).unwrap().named.insert(id);
        }
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.pump();
        net.reconnect(3, 3, false);
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: false,
            },
        );
        net.pump();
        assert!(net.devices[&1].wrote(is_open) >= 1, "it still answers");
    }

    #[test]
    fn member_gone_ends_the_chain_and_takes_them_off_it() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "hi");
        net.pump();
        net.tell(
            1,
            ServerMessage::MemberGone {
                channel_id: CH,
                user_id: 2,
            },
        );
        net.pump();
        assert_eq!(net.devices[&1].events("member-gone"), 1);
        let w = &net.devices[&1].k.live.writing[&CH];
        assert!(w.exited);
        assert!(!w.named.contains(&2));
        assert!(w.rounds.iter().all(|r| !r.named.contains(&2)));
        // So a re-seating with no word gets named as anyone is: by a new chain
        net.now += exit_gap(1);
        net.post(1, "next");
        let w = &net.devices[&1].k.live.writing[&CH];
        assert!(w.started.is_none(), "a new chain");
    }

    /// Hand-offs `from` sent `to`: wraps for them, and asks to open.
    fn handed(net: &Net, from: u32, to: u32) -> usize {
        net.devices[&from]
            .sent
            .iter()
            .map(|m| match m {
                ClientMessage::DistributeSenderKeys { keys, .. } => {
                    keys.iter().filter(|(id, ..)| *id == to).count()
                }
                ClientMessage::OpenSessions { targets, .. } => {
                    targets.iter().filter(|id| **id == to).count()
                }
                _ => 0,
            })
            .sum()
    }

    /// The relay sends exits on a one-second timer, so one can land after a post went on
    /// the old chain and before the heal of its round is done. CI soak 45269825608,
    /// copy 2: the wrap went over a record moved from the reader's old id, their reset
    /// came after the exit, and the post never opened.
    #[test]
    fn a_reset_that_comes_after_an_exit_still_heals_the_post_before_it() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        // Back under a new id, nothing kept: the writer's record moves to it, stale
        net.reconnect(3, 13, false);
        net.hold_wraps = true;
        net.post(1, "b");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["a", "b"]);
        // The exit lands after the wrap went and before the reset is back
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.release_wraps();
        net.pump();
        let reader = &net.devices[&13];
        assert!(
            reader
                .sent
                .iter()
                .any(|m| matches!(m, ClientMessage::KeyWanted { reset: true, .. })),
            "the stale wrap did not open: a reset"
        );
        assert_eq!(reader.shown(), vec!["b"]);
    }

    /// CI soak 45269825608, copy 4: the exit came after the answer named a new reader
    /// and before the open for them was pulled.
    #[test]
    fn an_exit_before_the_hand_off_still_opens_for_whom_the_round_named() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        net.post(1, "b");
        // The answer, alone: the round names 4, and nothing is pulled yet
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let owed = d.inbox.pop_front().unwrap();
        assert!(matches!(owed, ServerMessage::KeysOwed { .. }), "{owed:?}");
        let out = d.k.live_frame(&mut d.stores, 0, &owed, now);
        net.apply(1, out);
        let w = &net.devices[&1].k.live.writing[&CH];
        assert!(w.rounds.last().unwrap().named.contains(&4));
        assert_eq!(handed(&net, 1, 4), 0);
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.pump();
        assert!(handed(&net, 1, 4) >= 1, "an open or a wrap for 4");
        assert_eq!(net.devices[&4].shown(), vec!["b"]);
        assert_eq!(net.devices[&2].shown(), vec!["a", "b"]);
    }

    /// The control: an exit before the post. It goes on a new chain, which heals as any.
    #[test]
    fn an_exit_before_the_post_starts_a_new_chain_its_readers_read() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.reconnect(3, 13, false);
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.pump();
        net.post(1, "b");
        assert!(matches!(
            net.devices[&1].sent.last(),
            Some(ClientMessage::KeyCheck { restart: true, .. })
        ));
        net.pump();
        assert_eq!(net.devices[&13].shown(), vec!["b"]);
        assert_eq!(net.devices[&2].shown(), vec!["a", "b"]);
        assert_eq!(net.devices[&1].k.live.writing[&CH].started, Some(net.now));
    }

    /// After an exit a chain answers nobody its live rounds did not name, at no position,
    /// and the one who left is named by nothing that comes after.
    #[test]
    fn after_an_exit_whom_no_live_round_named_gets_nothing() {
        let mut net = Net::with(&[1, 2, 3, 4]);
        net.post(1, "a");
        net.pump();
        // A chain with enough readers to outlive the round that named 2, 3 and 4
        let w = net.devices.get_mut(&1).unwrap().k.live.writing.get_mut(&CH);
        w.unwrap().named.extend(100..200);
        net.now += ROUND_LIFE_MS;
        net.add(5, Some([5; 16]));
        net.list_everyone();
        net.post(1, "b");
        net.pump();
        assert_eq!(net.devices[&5].shown(), vec!["b"]);
        let rounds = &net.devices[&1].k.live.writing[&CH].rounds;
        assert!(!rounds.last().unwrap().named.contains(&2));
        // Before the exit, 2 would get the key at the current position
        let want = |from| ServerMessage::KeyWanted {
            channel_id: CH,
            from,
            reset: false,
        };
        let before = handed(&net, 1, 2);
        net.tell(1, want(2));
        net.pump();
        assert_eq!(handed(&net, 1, 2), before + 1, "the control");

        // 4 leaves: the relay names them no more
        net.leaves_out = vec![4];
        net.tell(1, ServerMessage::ChannelExits { channels: vec![CH] });
        net.pump();
        let (to_2, to_4) = (handed(&net, 1, 2), handed(&net, 1, 4));
        net.tell(1, want(2));
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: true,
            },
        );
        net.tell(1, want(4));
        net.pump();
        assert_eq!(handed(&net, 1, 2), to_2, "no current position past an exit");
        assert_eq!(handed(&net, 1, 4), to_4);

        net.post(1, "c");
        net.pump();
        for id in [2, 3, 5] {
            assert_eq!(net.devices[&id].shown().last().unwrap(), "c", "{id}");
        }
        assert!(!net.devices[&1].k.live.writing[&CH].named.contains(&4));
        net.tell(1, want(4));
        net.pump();
        assert_eq!(handed(&net, 1, 4), to_4, "the leaver");
        assert!(!net.devices[&4].shown().contains(&"c".to_string()));
    }

    /// An exit while a check is out, before its answer: what waits behind it, written
    /// before the exit came or after, goes on a new chain, so the one who left, who holds
    /// the old one, reads none of it. The old chain's round that named them still answers
    /// them, with what they hold.
    #[test]
    fn an_exit_while_a_check_is_out_puts_what_waits_on_a_new_chain() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        let (old, to_3, wraps_3) = (
            net.devices[&1].k.live.writing[&CH].started,
            handed(&net, 1, 3),
            wraps_to(&net, 1, 3),
        );
        // The check for "b" is out; then 3 leaves, and the exit comes before the answer
        net.post(1, "b");
        net.leaves_out = vec![3];
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let exits = ServerMessage::ChannelExits { channels: vec![CH] };
        let out = d.k.live_frame(&mut d.stores, 0, &exits, now);
        net.apply(1, out);
        net.post(1, "c");
        net.pump();
        let restarts = net.devices[&1]
            .sent
            .iter()
            .filter(|m| matches!(m, ClientMessage::KeyCheck { restart: true, .. }))
            .count();
        assert_eq!(restarts, 2, "a check for everyone again");
        let w = &net.devices[&1].k.live.writing[&CH];
        assert_ne!(w.started, old, "a new chain");
        assert!(!w.named.contains(&3));
        assert_eq!(net.devices[&4].shown(), vec!["b", "c"]);
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);

        // "b" and "c" forced on the one who left do not open, nor when they ask
        let posts: Vec<Vec<u8>> = net.devices[&1]
            .sent
            .iter()
            .filter_map(|m| match m {
                ClientMessage::SendEncryptedChannelMessage { ciphertext, .. } => {
                    Some(ciphertext.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(posts.len(), 3);
        raw_post(&mut net, 3, 1, posts[1].clone());
        raw_post(&mut net, 3, 1, posts[2].clone());
        net.pump();
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&3].shown(), vec!["a"]);
        assert_eq!(net.devices[&3].wrote(is_wanted), 1, "it asked");
        // The chain that ended still answers whom its first round named, with that round's
        // own message, which they hold from there already; the new chain, nothing
        assert_eq!(handed(&net, 1, 3), to_3 + 1, "the first post's round again");
        assert_eq!(
            wraps_to(&net, 1, 3),
            wraps_3 + 1,
            "a wrap, in the session they have"
        );
    }

    /// A chain past its age answers nobody, even whom a round still live named: the age
    /// is what bounds someone gone offline, and a stolen chain key.
    #[test]
    fn a_chain_past_its_age_answers_nobody_from_a_live_round() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "a");
        net.pump();
        net.now = 50_000;
        net.add(3, Some([3; 16]));
        net.list_everyone();
        net.post(1, "b");
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["b"]);
        let want = ServerMessage::KeyWanted {
            channel_id: CH,
            from: 3,
            reset: false,
        };
        // The control: under its age, the round answers
        net.now = 59_999;
        let before = handed(&net, 1, 3);
        net.tell(1, want.clone());
        net.pump();
        assert_eq!(handed(&net, 1, 3), before + 1, "the control");

        // Past its age, with no exit, while the round that named 3 is 11 s old
        net.now = 61_000;
        let w = &net.devices[&1].k.live.writing[&CH];
        assert!(!w.exited && w.over(net.now));
        assert!(w.round_for(3, net.now).is_some());
        let before = handed(&net, 1, 3);
        net.tell(1, want);
        net.pump();
        assert_eq!(handed(&net, 1, 3), before, "past its age");
    }

    /// 2a's other half: a chain that passes its age while a check is out, with no exit.
    /// What waits goes on a new chain, which the one its answer named reads.
    #[test]
    fn a_chain_past_its_age_while_a_check_is_out_puts_what_waits_on_a_new_chain() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "a");
        net.pump();
        net.now = chain_age_limit(1) - 1;
        net.add(3, Some([3; 16]));
        net.list_everyone();
        // The check goes out under the age, and its answer comes past it
        net.post(1, "b");
        net.now = chain_age_limit(1) + 10;
        net.pump();
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(restarts(&net, 1), 2, "a check for everyone again");
        assert_eq!(net.devices[&3].shown(), vec!["b"]);
        assert_eq!(net.devices[&2].shown(), vec!["a", "b"]);
    }

    // ── A chain that ended ──────────────────────────────────────────────

    /// The exit, as the relay's timer sends it: to the writer at once, ahead of whatever
    /// waits in its inbox.
    fn exit_lands(net: &mut Net, at: u32) {
        let now = net.now;
        let d = net.devices.get_mut(&at).unwrap();
        let exits = ServerMessage::ChannelExits { channels: vec![CH] };
        let out = d.k.live_frame(&mut d.stores, 0, &exits, now);
        net.apply(at, out);
    }

    /// The answer to the check out, alone: what it starts is queued, and nothing pulled.
    fn answer_alone(net: &mut Net, at: u32) {
        let now = net.now;
        let d = net.devices.get_mut(&at).unwrap();
        let owed = d.inbox.pop_front().unwrap();
        assert!(matches!(owed, ServerMessage::KeysOwed { .. }), "{owed:?}");
        let out = d.k.live_frame(&mut d.stores, 0, &owed, now);
        net.apply(at, out);
    }

    fn restarts(net: &Net, id: u32) -> usize {
        net.devices[&id]
            .sent
            .iter()
            .filter(|m| matches!(m, ClientMessage::KeyCheck { restart: true, .. }))
            .count()
    }

    /// Wraps `from` sent `to`.
    fn wraps_to(net: &Net, from: u32, to: u32) -> usize {
        net.devices[&from]
            .sent
            .iter()
            .map(|m| match m {
                ClientMessage::DistributeSenderKeys { keys, .. } => {
                    keys.iter().filter(|(id, ..)| *id == to).count()
                }
                _ => 0,
            })
            .sum()
    }

    /// What `from` posted, sealed, in order.
    fn sealed_posts(net: &Net, from: u32) -> Vec<Vec<u8>> {
        net.devices[&from]
            .sent
            .iter()
            .filter_map(|m| match m {
                ClientMessage::SendEncryptedChannelMessage { ciphertext, .. } => {
                    Some(ciphertext.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Copy 2's shape, and a second post written before the exit came, whose answer finds
    /// the chain over and starts a new one (`keys_owed`). The first post's heal is still in
    /// flight, and it still comes, from the round that named them, with the new chain's
    /// key (review 2 of CI soak 45269825608).
    #[test]
    fn a_heal_in_flight_when_an_answer_restarts_the_chain_still_brings_the_post_before() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.reconnect(3, 13, false);
        net.hold_wraps = true;
        net.post(1, "b");
        net.pump();
        // "c" was written before the exit came: its answer waits in 1's inbox
        net.post(1, "c");
        exit_lands(&mut net, 1);
        net.release_wraps();
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);
        assert_eq!(net.devices[&13].shown(), vec!["b", "c"]);
    }

    /// Copy 4's shape with the ask to open already out, and the second post's answer
    /// restarting the chain before the hello is back.
    #[test]
    fn an_open_out_when_an_answer_restarts_the_chain_still_brings_the_post_before() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        net.post(1, "b");
        answer_alone(&mut net, 1);
        // The ask to open 4 goes; the hello is still to come
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let open =
            d.k.live_next_frame(&mut d.stores, now, false, WRAPS_A_FRAME);
        let open = open.unwrap();
        assert!(
            matches!(open, ClientMessage::OpenSessions { .. }),
            "{open:?}"
        );
        d.sent.push(open.clone());
        net.deliver(1, open);
        net.post(1, "c");
        net.leaves_out = vec![3];
        exit_lands(&mut net, 1);
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);
        assert_eq!(net.devices[&4].shown(), vec!["b", "c"]);
    }

    /// The same with the ask to open still queued when the answer restarts the chain. Who
    /// had their key already gets the new chain's alone, though a round of the old one
    /// still answers them.
    #[test]
    fn an_open_queued_when_an_answer_restarts_the_chain_still_brings_the_post_before() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        net.post(1, "b");
        answer_alone(&mut net, 1);
        net.post(1, "c");
        exit_lands(&mut net, 1);
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);
        assert_eq!(net.devices[&4].shown(), vec!["b", "c"]);
        for id in [2, 3] {
            assert_eq!(wraps_to(&net, 1, id), 2, "{id}: a wrap a chain");
        }
    }

    /// A post after the exit restarts the chain itself (`live_post`), with no check out,
    /// while the heal of the post before is in flight: the heal still brings it.
    #[test]
    fn a_heal_in_flight_when_a_post_restarts_the_chain_still_brings_the_post_before() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.reconnect(3, 13, false);
        net.hold_wraps = true;
        net.post(1, "b");
        net.pump();
        exit_lands(&mut net, 1);
        net.post(1, "c");
        assert!(matches!(
            net.devices[&1].sent.last(),
            Some(ClientMessage::KeyCheck { restart: true, .. })
        ));
        net.release_wraps();
        net.pump();
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);
        assert_eq!(net.devices[&13].shown(), vec!["b", "c"]);
    }

    /// An ask to open queued for a round before a restart, and one for the new chain's,
    /// go as one: nobody twice in a frame, so one of our one-time keys, and the one hello
    /// brings both posts.
    #[test]
    fn an_open_queued_across_a_restart_goes_once_and_brings_both_posts() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now += 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        net.post(1, "b");
        answer_alone(&mut net, 1);
        exit_lands(&mut net, 1);
        net.post(1, "c");
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        for m in &net.devices[&1].sent {
            if let ClientMessage::OpenSessions { targets, .. } = m {
                let once: HashSet<&u32> = targets.iter().collect();
                assert_eq!(once.len(), targets.len(), "{targets:?}");
            }
        }
        assert_eq!(net.devices[&4].wrote(is_hello), 1);
        assert_eq!(net.devices[&4].shown(), vec!["b", "c"]);
    }

    /// After a restart the chain that ended answers only whom a round of it still live
    /// named: not whom only the new chain named, not whom a round gone by then named, not
    /// the one who left. Nothing after the restart is on it.
    #[test]
    fn after_a_restart_the_ended_chain_answers_only_whom_its_live_rounds_named() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        // A chain that outlives the round that named 2 and 3
        let w = net.devices.get_mut(&1).unwrap().k.live.writing.get_mut(&CH);
        w.unwrap().named.extend(100..200);
        net.now = ROUND_LIFE_MS + 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        // "b" names 4, whose ask to open is lost
        net.drop_opens = true;
        net.post(1, "b");
        net.pump();
        net.drop_opens = false;
        // The next ask to open waits a second for the lost one
        net.now += OPEN_WAIT_MS;
        // 3 leaves, 5 comes, and "c" goes on a new chain
        net.leaves_out = vec![3];
        exit_lands(&mut net, 1);
        net.add(5, Some([5; 16]));
        net.list_everyone();
        let to_3 = handed(&net, 1, 3);
        net.post(1, "c");
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        assert_eq!(net.devices[&5].shown(), vec!["c"]);
        assert_eq!(net.devices[&3].shown(), vec!["a", "b"]);

        let posts = sealed_posts(&net, 1);
        assert_eq!(posts.len(), 3);
        let (wraps_2, wraps_5) = (wraps_to(&net, 1, 2), wraps_to(&net, 1, 5));
        // 5 holds "b", forced on them, and asks at ten seconds
        raw_post(&mut net, 5, 1, posts[1].clone());
        // 2, whom only a round gone by named, asks outright
        net.tell(
            1,
            ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: false,
            },
        );
        // The one who left, every way: "c" forced on them, both asks, and a hello
        raw_post(&mut net, 3, 1, posts[2].clone());
        for reset in [false, true] {
            net.tell(
                1,
                ServerMessage::KeyWanted {
                    channel_id: CH,
                    from: 3,
                    reset,
                },
            );
        }
        let r = net.devices.get_mut(&3).unwrap();
        let (ciphertext, message_type) =
            ready(session::encrypt_message(&mut r.stores, 1, HELLO)).unwrap();
        net.tell(
            1,
            ServerMessage::SessionHello {
                from: 3,
                message_type,
                ciphertext,
            },
        );
        net.pump();
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&5].wrote(is_wanted), 1, "5 asked");
        assert_eq!(
            wraps_to(&net, 1, 5),
            wraps_5 + 1,
            "the new chain's key alone"
        );
        assert_eq!(net.devices[&5].shown(), vec!["c"]);
        assert_eq!(
            wraps_to(&net, 1, 2),
            wraps_2 + 1,
            "the new chain's key alone"
        );
        assert_eq!(handed(&net, 1, 3), to_3, "the one who left");
        assert_eq!(net.devices[&3].shown(), vec!["a", "b"]);
    }

    /// "b" names 4 at one second and reaches them at two, and every ask to open 4 is lost
    /// until `ask_at`, when 4 asks for the key; "c" restarts the chain at 31 s. `long`: a
    /// chain whose age outlasts the round. Back: the wraps 4 got once it asked, and what 4
    /// shows. 4 holds "b" to 62 s, past its round's life (61 s) and the short chain's age
    /// (60 s), so whether "b" shows says whether its round still answered.
    fn ask_after_a_restart(long: bool, ask_at: u64) -> (usize, Vec<String>) {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        if long {
            let w = net.devices.get_mut(&1).unwrap().k.live.writing.get_mut(&CH);
            w.unwrap().named.extend(100..200);
        }
        net.now = 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        net.drop_opens = true;
        net.post(1, "b");
        answer_alone(&mut net, 1);
        let late: Vec<ServerMessage> = net.devices.get_mut(&4).unwrap().inbox.drain(..).collect();
        assert_eq!(late.len(), 1, "{late:?}");
        net.pump();
        net.now = 2_000;
        net.devices.get_mut(&4).unwrap().inbox.extend(late);
        net.pump();
        net.now = 31_000;
        exit_lands(&mut net, 1);
        net.post(1, "c");
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        assert!(net.devices[&4].shown().is_empty());
        net.now = ask_at;
        net.drop_opens = false;
        let before = wraps_to(&net, 1, 4);
        // Only 4's tick: the writer's own tick, a second apart, is not what ends a round
        let d = net.devices.get_mut(&4).unwrap();
        let out = d.k.live_tick(&mut d.stores, ask_at);
        net.apply(4, out);
        net.pump();
        assert_eq!(net.devices[&4].wrote(is_wanted), 1, "it asked");
        (wraps_to(&net, 1, 4) - before, net.devices[&4].shown())
    }

    /// Past its round's life, or past its chain's age as it stood at the end, whichever
    /// comes first, a round of a chain that ended hands nothing more to whom it named:
    /// they get the new chain's key alone, and "b", still held, does not open.
    #[test]
    fn past_its_life_or_its_chains_age_an_ended_round_answers_nothing() {
        let c = vec!["c".to_string()];
        // Its life, at 61 s: the chain would have lasted to 206 s, and 4 holds "b" to 62 s
        assert_eq!(ask_after_a_restart(true, 61_000), (1, c.clone()));
        // Its chain's age, at 60 s: the round would have lasted to 61 s
        assert_eq!(ask_after_a_restart(false, 60_000), (1, c));
    }

    /// The control: up to its last millisecond it hands them its own message with the new
    /// chain's key, and the post before the restart opens.
    #[test]
    fn an_ended_round_answers_up_to_its_life_or_its_chains_age() {
        let both = (2, vec!["b".to_string(), "c".to_string()]);
        assert_eq!(ask_after_a_restart(true, 60_999), both);
        assert_eq!(ask_after_a_restart(false, 59_999), both);
    }

    /// Someone told of as gone is off the rounds of a chain that ended too: nothing of it,
    /// nor of the new one, answers them any more.
    #[test]
    fn member_gone_takes_them_off_an_ended_chains_rounds_too() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now = 1_000;
        net.add(4, Some([4; 16]));
        net.list_everyone();
        // "b" names 4, and "c" restarts the chain while every ask to open 4 is lost
        net.drop_opens = true;
        net.post(1, "b");
        net.pump();
        net.now = 31_000;
        exit_lands(&mut net, 1);
        net.post(1, "c");
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        net.drop_opens = false;
        net.tell(
            1,
            ServerMessage::MemberGone {
                channel_id: CH,
                user_id: 4,
            },
        );
        net.pump();
        // Past the second the next ask to open waits for the lost one
        net.now += OPEN_WAIT_MS;
        let before = handed(&net, 1, 4);
        for reset in [false, true] {
            net.tell(
                1,
                ServerMessage::KeyWanted {
                    channel_id: CH,
                    from: 4,
                    reset,
                },
            );
        }
        net.pump();
        assert_eq!(handed(&net, 1, 4), before);
        assert!(net.devices[&4].shown().is_empty());
    }

    // ── A reader's keys: the newest five, in one frame ──────────────────

    /// `chains` chains a second apart, the exit landing before each post past the first,
    /// each post read by 2 and 3.
    fn chains_a_second_apart(chains: usize) -> Net {
        let mut net = Net::with(&[1, 2, 3]);
        for i in 0..chains {
            if i > 0 {
                exit_lands(&mut net, 1);
            }
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        let all: Vec<String> = (0..chains).map(|i| format!("p{i}")).collect();
        assert_eq!(net.devices[&2].shown(), all);
        assert_eq!(restarts(&net, 1), chains, "a chain a post");
        net
    }

    fn wanted_by(from: u32) -> ServerMessage {
        ServerMessage::KeyWanted {
            channel_id: CH,
            from,
            reset: false,
        }
    }

    /// A relay replays post `which`, which 2 has read, before and after one ask from 2
    /// (or one it made up). Back: how often 2 shows it before the ask and after, and the
    /// wraps the ask brought.
    fn replay_around_an_ask(chains: usize, which: usize) -> (usize, usize, usize) {
        let mut net = chains_a_second_apart(chains);
        let posts = sealed_posts(&net, 1);
        let text = format!("p{which}");
        let shown = |net: &Net| {
            let shown = net.devices[&2].shown();
            shown.iter().filter(|s| **s == text).count()
        };
        raw_post(&mut net, 2, 1, posts[which].clone());
        net.pump();
        let before = (shown(&net), wraps_to(&net, 1, 2));
        net.tell(1, wanted_by(2));
        net.pump();
        let wraps = wraps_to(&net, 1, 2) - before.1;
        raw_post(&mut net, 2, 1, posts[which].clone());
        net.pump();
        (before.0, shown(&net), wraps)
    }

    /// Six chains owe 2 their key, and libsignal keeps five a writer. Handed all six at
    /// once, the oldest would drop the next oldest at 2, that one the one after, and so
    /// on, each coming back afresh at its round's position: a post 2 had read would open
    /// again to a relay replaying it, an old edit with it (review 3 of CI soak
    /// 45269825608). The newest five go, and what was read stays read.
    #[test]
    fn an_ask_hands_the_newest_five_chains_and_nothing_read_opens_again() {
        for which in [3, 5] {
            let five = (1, 1, MAX_SENDER_KEY_STATES);
            assert_eq!(replay_around_an_ask(6, which), five, "p{which}");
        }
        // The control: five chains, all five go
        assert_eq!(replay_around_an_ask(5, 3), (1, 1, 5));
    }

    /// 2's keys of the chains in `withheld` are held back by a relay, everyone else's let
    /// through, and let go in order once the last chain's key reached 2. Then the relay
    /// replays post `which`, which 2 has read, before and after an ask it made up from 2.
    /// Back: how often 2 shows it before the ask and after, and the wraps the ask brought.
    fn replay_after_late_keys(
        chains: usize,
        withheld: std::ops::Range<usize>,
        which: usize,
    ) -> (usize, usize, usize) {
        let mut net = Net::with(&[1, 2, 3]);
        let mut kept = Vec::new();
        for i in 0..chains {
            if i > 0 {
                exit_lands(&mut net, 1);
            }
            net.now += 1_000;
            net.hold_wraps = withheld.contains(&i);
            net.post(1, &format!("p{i}"));
            net.pump();
            net.hold_wraps = false;
            for (from, m) in std::mem::take(&mut net.held_wraps) {
                let ClientMessage::DistributeSenderKeys { channel_id, keys } = m else {
                    continue;
                };
                let (to_2, rest): (Vec<_>, Vec<_>) =
                    keys.into_iter().partition(|(id, ..)| *id == 2);
                kept.push((from, channel_id, to_2));
                let keys = rest;
                net.deliver(
                    from,
                    ClientMessage::DistributeSenderKeys { channel_id, keys },
                );
            }
            net.pump();
        }
        for (from, channel_id, keys) in kept {
            net.deliver(
                from,
                ClientMessage::DistributeSenderKeys { channel_id, keys },
            );
        }
        net.pump();
        let mut all: Vec<String> = (0..chains).map(|i| format!("p{i}")).collect();
        let mut shown = net.devices[&2].shown();
        all.sort();
        shown.sort();
        assert_eq!(shown, all, "2 read every post once");
        let posts = sealed_posts(&net, 1);
        let text = format!("p{which}");
        let shown = |net: &Net| {
            let shown = net.devices[&2].shown();
            shown.iter().filter(|s| **s == text).count()
        };
        raw_post(&mut net, 2, 1, posts[which].clone());
        net.pump();
        let before = (shown(&net), wraps_to(&net, 1, 2));
        net.tell(1, wanted_by(2));
        net.pump();
        let wraps = wraps_to(&net, 1, 2) - before.1;
        raw_post(&mut net, 2, 1, posts[which].clone());
        net.pump();
        (before.0, shown(&net), wraps)
    }

    /// A relay holds back 2's key of the first chain past five newer ones, lets it go, so
    /// that libsignal drops the second chain's state at 2 for it, then makes up an ask: the
    /// newest five go, each, missing at 2, dropping the next as it comes back afresh at its
    /// round's position. A post 2 read must not open again for it (review 4 of CI soak
    /// 45269825608): what 2 read stays read at 2 (`group::decrypt_group_message`).
    #[test]
    fn an_old_key_let_go_late_and_an_ask_open_nothing_read_again() {
        for which in [1, 3, 5] {
            let once = (1, 1, MAX_SENDER_KEY_STATES);
            assert_eq!(replay_after_late_keys(6, 0..1, which), once, "p{which}");
        }
    }

    /// The same with 2's keys of the first five chains held back, which reached the
    /// current chain before this round too: libsignal holds the five let go late, the
    /// current one dropped for them, and the ask brings it back afresh.
    #[test]
    fn five_keys_let_go_late_and_an_ask_open_nothing_read_again() {
        for which in [0, 3, 5] {
            let once = (1, 1, MAX_SENDER_KEY_STATES);
            assert_eq!(replay_after_late_keys(6, 0..5, which), once, "p{which}");
        }
        // The control: nothing held back
        assert_eq!(replay_after_late_keys(6, 0..0, 5), (1, 1, 5));
    }

    // ── What was read, under another id and across a reconnect (review 5) ──

    fn shown_at(net: &Net, at: u32, text: &str) -> usize {
        net.devices[&at]
            .shown()
            .iter()
            .filter(|s| *s == text)
            .count()
    }

    /// 1's post, as a relay that names 1's account under `id` sends it.
    fn post_as(net: &Net, id: u32, ciphertext: Vec<u8>) -> ServerMessage {
        ServerMessage::TextPost {
            channel_id: CH,
            user_id: id,
            username: "user1".into(),
            account: Some([1u8; 16]),
            is_admin: false,
            is_moderator: false,
            ciphertext,
            timestamp: net.now,
        }
    }

    /// One wrap of a `DistributeSenderKeys`: its reader, kind and ciphertext.
    type Wrap = (u32, u8, Vec<u8>);

    /// 1's wrap to a reader, as a relay that names 1's account under `id` hands it.
    fn key_as(id: u32, (_, message_type, ciphertext): Wrap) -> ServerMessage {
        ServerMessage::TextKeyReceived {
            channel_id: CH,
            from: id,
            account: Some([1u8; 16]),
            message_type,
            ciphertext,
        }
    }

    /// 1 posts p0 and 3 reads it. A relay makes up an ask from 3 and keeps the wrap it
    /// brings: p0's round message, at its first position. Back: 1's posts, and that wrap.
    fn a_wrap_of_what_3_read() -> (Net, Vec<Vec<u8>>, Vec<Wrap>) {
        let mut net = Net::with(&[1, 2, 3]);
        net.now += 1_000;
        net.post(1, "p0");
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["p0"]);
        net.hold_wraps = true;
        net.tell(1, wanted_by(3));
        net.pump();
        net.hold_wraps = false;
        let mut to_3 = Vec::new();
        for (_, m) in std::mem::take(&mut net.held_wraps) {
            if let ClientMessage::DistributeSenderKeys { keys, .. } = m {
                to_3.extend(keys.into_iter().filter(|(id, ..)| *id == 3));
            }
        }
        assert_eq!(to_3.len(), 1, "p0's round message");
        let posts = sealed_posts(&net, 1);
        (net, posts, to_3)
    }

    /// A relay names 1's account under 11, nobody's id: p0 first, so 3 notes 11 as 1's
    /// next id, then the wrap it kept as from 11, which moves 3's session with 1 there
    /// (`find_session`) and installs p0's chain afresh in the record of user 11 (review 5).
    /// What 3 read is known by the key that chain signs with, which no relay can rename:
    /// p0 opens no second time, and is refused as a duplicate is.
    #[test]
    fn a_writer_named_under_another_id_opens_nothing_read_again() {
        let (mut net, posts, kept) = a_wrap_of_what_3_read();
        raw_post(&mut net, 3, 1, posts[0].clone());
        net.pump();
        assert_eq!(shown_at(&net, 3, "p0"), 1, "under its own id: refused");
        let rings = net.devices[&3].events("channel-ring");
        let post = post_as(&net, 11, posts[0].clone());
        net.tell(3, post);
        net.pump();
        for key in kept {
            net.tell(3, key_as(11, key));
        }
        net.pump();
        assert_eq!(
            shown_at(&net, 3, "p0"),
            1,
            "a post read once opened again under another id"
        );
        assert_eq!(
            net.devices[&3].events("channel-ring"),
            rings + 1,
            "the key opened, and the post it held was refused"
        );
    }

    /// The same with nothing made up: the relay hands 3 the round's only wrap, and p0, as
    /// from 11, then p0 as from 1, which waits for a key under 1. 3's own ask at ten
    /// seconds brings p0's round message again, under 1: p0 still shows once.
    #[test]
    fn a_writer_named_under_two_ids_shows_a_post_once() {
        let mut net = Net::with(&[1, 2, 3]);
        net.now += 1_000;
        net.hold_wraps = true;
        net.post(1, "p0");
        net.pump();
        net.hold_wraps = false;
        let mut to_3 = Vec::new();
        for (from, m) in std::mem::take(&mut net.held_wraps) {
            if let ClientMessage::DistributeSenderKeys { channel_id, keys } = m {
                let (mine, rest): (Vec<_>, Vec<_>) =
                    keys.into_iter().partition(|(id, ..)| *id == 3);
                to_3.extend(mine);
                let keys = rest;
                net.deliver(
                    from,
                    ClientMessage::DistributeSenderKeys { channel_id, keys },
                );
            }
        }
        // p0 as the relay sent it to 3 under 1 goes: it comes again below
        net.devices
            .get_mut(&3)
            .unwrap()
            .inbox
            .retain(|m| !matches!(m, ServerMessage::TextPost { .. }));
        net.pump();
        let posts = sealed_posts(&net, 1);
        let post = post_as(&net, 11, posts[0].clone());
        net.tell(3, post);
        net.pump();
        for key in to_3 {
            net.tell(3, key_as(11, key));
        }
        net.pump();
        assert_eq!(shown_at(&net, 3, "p0"), 1, "as from 11");
        raw_post(&mut net, 3, 1, posts[0].clone());
        net.pump();
        let asked = net.devices[&3].wrote(is_wanted);
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        assert!(
            net.devices[&3].wrote(is_wanted) > asked,
            "3 asked 1 for the key"
        );
        assert_eq!(
            shown_at(&net, 3, "p0"),
            1,
            "a post read once opened again under the writer's first id"
        );
    }

    /// 3's app comes back as 13, and the relay hands 13 the wrap it kept from before,
    /// then replays p0 (review 5). With the sessions kept, what 3 read came along with
    /// them, so p0 opens no second time; without, the wrap opens nothing. Either way 13
    /// reads on.
    #[test]
    fn a_reconnect_keeps_what_was_read_with_the_sessions() {
        for keep in [true, false] {
            let (mut net, posts, kept) = a_wrap_of_what_3_read();
            net.now += 1_000;
            net.reconnect(3, 13, keep);
            net.devices.get_mut(&13).unwrap().k.join_text(CH);
            for key in kept {
                net.tell(13, key_as(1, key));
            }
            net.pump();
            raw_post(&mut net, 13, 1, posts[0].clone());
            net.pump();
            assert_eq!(
                shown_at(&net, 13, "p0"),
                0,
                "kept {keep}: a post read before the reconnect opened again"
            );
            net.post(1, "p1");
            net.pump();
            assert_eq!(net.devices[&13].shown(), vec!["p1"], "kept {keep}");
        }
    }

    /// What came along is no reason to refuse what an honest relay brings: a reader back
    /// with its sessions kept reads the chain it read before on, a new one after an exit,
    /// and its writer's chain once the writer is back too, and nothing rings.
    #[test]
    fn a_reader_back_with_what_it_read_reads_on_and_nothing_rings() {
        let mut net = Net::with(&[1, 2, 3]);
        net.now += 1_000;
        net.post(1, "p0");
        net.post(1, "p1");
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["p0", "p1"]);
        net.now += 1_000;
        net.reconnect(3, 13, true);
        net.devices.get_mut(&13).unwrap().k.join_text(CH);
        net.post(1, "p2");
        net.pump();
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p3");
        net.pump();
        net.now += 1_000;
        net.reconnect(1, 11, true);
        net.devices.get_mut(&11).unwrap().k.join_text(CH);
        net.post(11, "p4");
        net.pump();
        assert_eq!(net.devices[&13].shown(), vec!["p2", "p3", "p4"]);
        assert_eq!(net.devices[&13].events("channel-ring"), 0);
        assert_eq!(net.devices[&2].shown(), vec!["p0", "p1", "p2", "p3", "p4"]);
    }

    /// Asks a relay made up, 64 of them from 2 and 3 in turn, in a browser call: each
    /// reader's go as one hand-off, five keys, however many asks there were.
    #[test]
    fn asks_in_turn_cost_five_keys_a_reader() {
        let mut net = chains_a_second_apart(6);
        let before = wraps_to(&net, 1, 2) + wraps_to(&net, 1, 3);
        for i in 0..64u32 {
            net.tell(1, wanted_by(2 + i % 2));
        }
        let now = net.now;
        let asks: Vec<ServerMessage> = net.devices.get_mut(&1).unwrap().inbox.drain(..).collect();
        for msg in asks {
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
            net.apply(1, out);
        }
        let mut frames = 0;
        loop {
            let d = net.devices.get_mut(&1).unwrap();
            let Some(frame) =
                d.k.live_next_frame(&mut d.stores, now, true, WRAPS_A_FRAME_BROWSER_CALL)
            else {
                break;
            };
            frames += usize::from(is_wraps(&frame));
            d.sent.push(frame);
        }
        let wraps = wraps_to(&net, 1, 2) + wraps_to(&net, 1, 3) - before;
        assert_eq!((wraps, frames), (2 * MAX_SENDER_KEY_STATES, 2));
    }

    /// Every key frame `from` sent: one the host can send, under the bytes a frame counts
    /// to, with no reader given more than five keys. Back: the keys each gave `to`.
    fn frames_fit(net: &Net, from: u32, to: u32) -> Vec<usize> {
        let mut given = Vec::new();
        for m in &net.devices[&from].sent {
            let ClientMessage::DistributeSenderKeys { keys, .. } = m else {
                continue;
            };
            if let Err(e) = voipc_protocol::codec::client_payload(m) {
                panic!("a frame of {} keys the host cannot send: {e}", keys.len());
            }
            let counted: usize = keys.iter().map(|(_, _, ct)| ct.len() + 8).sum();
            assert!(
                counted <= WRAP_FRAME_BYTES,
                "a frame of {} keys counts {counted} bytes",
                keys.len()
            );
            let mut each: HashMap<u32, usize> = HashMap::new();
            for (id, ..) in keys {
                *each.entry(*id).or_default() += 1;
            }
            assert!(
                each.values().all(|n| *n <= MAX_SENDER_KEY_STATES),
                "{each:?}"
            );
            given.push(each.get(&to).copied().unwrap_or(0));
        }
        given
    }

    /// A session this device opened, so every wrap is a 1.9 KB pre-key message, and forty
    /// chains in four seconds, each owing 2: one ask hands 2 the newest five, in a frame
    /// the host can send. All forty would be 74 KB, past what one message may be, which
    /// ends a native live task and a browser's connection (review 3).
    #[test]
    fn a_readers_keys_from_forty_chains_fit_one_frame() {
        let mut net = Net::with(&[1, 2]);
        let bundle = prekey::bundle(&net.devices[&2].stores).unwrap();
        let w = net.devices.get_mut(&1).unwrap();
        ready(session::establish_session(&mut w.stores, 2, &bundle)).unwrap();
        for i in 0..40 {
            exit_lands(&mut net, 1);
            net.now += 100;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        assert_eq!(net.devices[&2].shown().len(), 40);
        net.now += 100;
        net.tell(1, wanted_by(2));
        net.pump();
        let given = frames_fit(&net, 1, 2);
        assert_eq!(given.last(), Some(&MAX_SENDER_KEY_STATES));
    }

    /// Thirty readers on pre-key messages, whose key of the new chain fills most of a
    /// frame, and the last of them, owed eight chains, asking right behind the restart's
    /// answer: their five go whole in the next frame, not on top of a nearly full one.
    #[test]
    fn a_nearly_full_frame_leaves_a_readers_keys_to_the_next() {
        let ids: Vec<u32> = (1..=31).collect();
        let mut net = Net::with(&ids);
        for r in 2..=31u32 {
            let bundle = prekey::bundle(&net.devices[&r].stores).unwrap();
            let w = net.devices.get_mut(&1).unwrap();
            ready(session::establish_session(&mut w.stores, r, &bundle)).unwrap();
        }
        for i in 0..7 {
            exit_lands(&mut net, 1);
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p7");
        net.tell(1, wanted_by(31));
        net.pump();
        let given = frames_fit(&net, 1, 31);
        let last: Vec<usize> = given[given.len() - 2..].to_vec();
        assert_eq!(last, vec![0, MAX_SENDER_KEY_STATES], "{given:?}");
        assert_eq!(net.devices[&31].shown().len(), 8);
    }

    /// A round's wrap of the chain it started, and the same reader's ask right behind it,
    /// in one frame (review 3): the post after opens at once.
    #[test]
    fn a_round_and_an_ask_in_one_frame_leave_the_next_post_readable() {
        let mut net = Net::with(&[1, 2]);
        for i in 0..7 {
            exit_lands(&mut net, 1);
            net.now += 100;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 100;
        net.post(1, "p7");
        net.tell(1, wanted_by(2));
        net.pump();
        assert_eq!(net.devices[&2].shown().len(), 8);
        // The next post, on the same chain
        net.now += 100;
        net.post(1, "p8");
        net.pump();
        assert_eq!(
            net.devices[&2].shown().last().map(String::as_str),
            Some("p8"),
            "p8 opened at once"
        );
    }

    /// The keys each frame `from` sent and the relay held gave `to`, read there, as
    /// `from`'s chain numbers.
    fn chains_handed(net: &mut Net, from: u32, to: u32) -> Vec<Vec<u64>> {
        let chain_id = |message: &[u8]| {
            let message = libsignal_protocol::SenderKeyDistributionMessage::try_from(message);
            message.unwrap().chain_id().unwrap()
        };
        let w = &net.devices[&from].k.live.writing[&CH];
        let mut number: HashMap<u32, u64> = w
            .retired
            .iter()
            .map(|r| (chain_id(&r.round.message), r.chain))
            .collect();
        for round in &w.rounds {
            number.insert(chain_id(&round.message), w.chain);
        }
        let r = net.devices.get_mut(&to).unwrap();
        let mut frames = Vec::new();
        for (by, m) in std::mem::take(&mut net.held_wraps) {
            let ClientMessage::DistributeSenderKeys { keys, .. } = m else {
                continue;
            };
            if by != from {
                continue;
            }
            let mut chains = Vec::new();
            for (id, kind, ct) in keys.iter().filter(|(id, ..)| *id == to) {
                let plain = ready(session::decrypt_message(&mut r.stores, from, ct, *kind));
                let plain = plain.unwrap_or_else(|e| panic!("{id}: {e}"));
                chains.push(number[&chain_id(&plain)]);
            }
            frames.push(chains);
        }
        frames
    }

    /// The same frame, read at the reader: the newest five chains that owe them, each once,
    /// the oldest first and the current one last. libsignal drops the state taken least
    /// lately, so the current chain, taken last, is the one a later key drops last.
    #[test]
    fn a_frame_hands_a_reader_the_newest_five_chains_the_current_last() {
        let mut net = Net::with(&[1, 2]);
        for i in 0..7 {
            exit_lands(&mut net, 1);
            net.now += 100;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 100;
        net.hold_wraps = true;
        net.post(1, "p7");
        net.tell(1, wanted_by(2));
        net.pump();
        let now = net.devices[&1].k.live.writing[&CH].chain;
        let newest: Vec<u64> = (now - 4..=now).collect();
        assert_eq!(chains_handed(&mut net, 1, 2), vec![newest]);
    }

    /// In a browser call, eight keys a frame: seven readers' key of the new chain, then one
    /// owed six chains, whose five keys wait whole for the next frame. A second apart, past
    /// the exit's gap with nine online.
    #[test]
    fn a_readers_keys_wait_whole_for_the_next_frame() {
        let ids: Vec<u32> = (1..=9).collect();
        let mut net = Net::with(&ids);
        for i in 0..5 {
            exit_lands(&mut net, 1);
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p5");
        net.tell(1, wanted_by(9));
        let now = net.now;
        let answer: Vec<ServerMessage> = net.devices.get_mut(&1).unwrap().inbox.drain(..).collect();
        for msg in answer {
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
            net.apply(1, out);
        }
        let mut frames: Vec<Vec<u32>> = Vec::new();
        loop {
            let d = net.devices.get_mut(&1).unwrap();
            let Some(frame) =
                d.k.live_next_frame(&mut d.stores, now, true, WRAPS_A_FRAME_BROWSER_CALL)
            else {
                break;
            };
            d.sent.push(frame.clone());
            if let ClientMessage::DistributeSenderKeys { keys, .. } = &frame {
                frames.push(keys.iter().map(|(id, ..)| *id).collect());
            }
            net.deliver(1, frame);
        }
        let others: Vec<u32> = (2..=8).collect();
        assert_eq!(frames, vec![others, vec![9; MAX_SENDER_KEY_STATES]]);
        net.pump();
        assert_eq!(net.devices[&9].shown().len(), 6);
    }

    /// 28 readers on pre-key messages, and the last of them, owed five chains, asking right
    /// behind the restart's answer: 27 single keys take 50 KB, so the last reader's five
    /// (9.3 KB) wait for the next frame. Counted as one wrap, they would go in, past the
    /// bytes a frame counts to (review 4).
    #[test]
    fn a_readers_keys_count_whole_against_the_frames_bytes() {
        let ids: Vec<u32> = (1..=29).collect();
        let mut net = Net::with(&ids);
        for r in 2..=29u32 {
            let bundle = prekey::bundle(&net.devices[&r].stores).unwrap();
            let w = net.devices.get_mut(&1).unwrap();
            ready(session::establish_session(&mut w.stores, r, &bundle)).unwrap();
        }
        for i in 0..7 {
            exit_lands(&mut net, 1);
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p7");
        net.tell(1, wanted_by(29));
        net.pump();
        let given = frames_fit(&net, 1, 29);
        let last: Vec<usize> = given[given.len() - 2..].to_vec();
        assert_eq!(last, vec![0, MAX_SENDER_KEY_STATES], "{given:?}");
        assert_eq!(net.devices[&29].shown().len(), 8);
    }

    /// One reader owed a key in two channels: taking them in the first channel's frame
    /// leaves what the second owes them to the second's (review 4).
    #[test]
    fn a_reader_owed_in_two_channels_gets_both_keys() {
        let mut net = Net::with(&[1, 2]);
        let bundle = prekey::bundle(&net.devices[&2].stores).unwrap();
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        ready(session::establish_session(&mut d.stores, 2, &bundle)).unwrap();
        for ch in [CH, CH + 1] {
            let w = d.k.live.writing.entry(ch).or_default();
            w.started = Some(now);
            w.named.insert(2);
            d.k.live.wraps.push(ch, 2, For::Chain(0));
        }
        let mut got = Vec::new();
        while let Some(f) =
            d.k.live_next_frame(&mut d.stores, now, false, WRAPS_A_FRAME)
        {
            if let ClientMessage::DistributeSenderKeys { channel_id, keys } = &f {
                got.push((*channel_id, keys.len()));
            }
        }
        assert_eq!(got, vec![(CH, 1), (CH + 1, 1)]);
    }

    /// A writer who leaves a channel with keys still queued there, and comes back: what
    /// was queued goes with the channel, all of it, so the new chain's key reaches the
    /// same readers again (review 5).
    #[test]
    fn a_writer_back_in_a_channel_hands_its_new_key() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["a"]);
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "b");
        // The restart's check answered, the wraps queued, no frame pulled yet
        let now = net.now;
        let msgs: Vec<ServerMessage> = net.devices.get_mut(&1).unwrap().inbox.drain(..).collect();
        for msg in msgs {
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
            net.apply(1, out);
        }
        let d = net.devices.get_mut(&1).unwrap();
        assert_eq!(d.k.live.wraps.len(), 2, "2 and 3 queued");
        d.k.forget_channel(Some(&mut d.stores), 1, CH);
        assert!(d.k.live.wraps.is_empty() && d.k.live.wraps.whats.is_empty());
        d.k.join_text(CH);
        net.now += 1_000;
        net.post(1, "c");
        net.pump();
        net.now += KEY_WANTED_AFTER_MS;
        net.tick();
        net.pump();
        for id in [2, 3] {
            assert!(
                net.devices[&id].shown().contains(&"c".to_string()),
                "{id} reads c"
            );
        }
    }

    /// A wrap that cannot be made, for a reader owed both the new chain's key and what an
    /// ask brought: the record goes, and they are asked to open a new one at once, whose
    /// hello brings back all four chains. Not only the reader's own ask ten seconds on.
    #[test]
    fn a_wrap_that_cannot_be_made_asks_them_to_open_at_once() {
        let mut net = Net::with(&[1, 2, 3]);
        // A session the writer opened: 2 never took an ask to open from 1, so takes one now
        let bundle = prekey::bundle(&net.devices[&2].stores).unwrap();
        let w = net.devices.get_mut(&1).unwrap();
        ready(session::establish_session(&mut w.stores, 2, &bundle)).unwrap();
        for i in 0..3 {
            if i > 0 {
                exit_lands(&mut net, 1);
            }
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p3");
        net.tell(1, wanted_by(2));
        // The restart's answer and 2's ask, taken; then 2's record will not do
        let now = net.now;
        let msgs: Vec<ServerMessage> = net.devices.get_mut(&1).unwrap().inbox.drain(..).collect();
        for msg in msgs {
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
            net.apply(1, out);
        }
        let opens = |net: &Net| {
            net.devices[&1]
                .sent
                .iter()
                .filter(|m| matches!(m, ClientMessage::OpenSessions { targets, .. } if targets.contains(&2)))
                .count()
        };
        let before = opens(&net);
        net.devices.get_mut(&1).unwrap().stores.session.take(2);
        net.pump();
        assert_eq!(opens(&net) - before, 1, "asked to open at once");
        assert_eq!(net.devices[&2].shown(), vec!["p0", "p1", "p2", "p3"]);
    }

    /// A reader's ask behind the new chain's key joins them where they were first owed: in
    /// a browser call, eight keys a frame, 2's five go first, then 3's and 4's one.
    #[test]
    fn an_ask_joins_the_reader_where_they_were_first_owed() {
        let mut net = Net::with(&[1, 2, 3, 4]);
        for i in 0..5 {
            if i > 0 {
                exit_lands(&mut net, 1);
            }
            net.now += 1_000;
            net.post(1, &format!("p{i}"));
            net.pump();
        }
        exit_lands(&mut net, 1);
        net.now += 1_000;
        net.post(1, "p5");
        net.tell(1, wanted_by(2));
        let now = net.now;
        let answer: Vec<ServerMessage> = net.devices.get_mut(&1).unwrap().inbox.drain(..).collect();
        for msg in answer {
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, now);
            net.apply(1, out);
        }
        let mut frames: Vec<Vec<u32>> = Vec::new();
        loop {
            let d = net.devices.get_mut(&1).unwrap();
            let Some(frame) =
                d.k.live_next_frame(&mut d.stores, now, true, WRAPS_A_FRAME_BROWSER_CALL)
            else {
                break;
            };
            d.sent.push(frame.clone());
            if let ClientMessage::DistributeSenderKeys { keys, .. } = &frame {
                frames.push(keys.iter().map(|(id, ..)| *id).collect());
            }
            net.deliver(1, frame);
        }
        assert_eq!(frames, vec![vec![2, 2, 2, 2, 2, 3, 4]]);
        net.pump();
        for r in 2..=4 {
            assert_eq!(net.devices[&r].shown().len(), 6, "{r}");
        }
    }

    /// A relay names 2 again on the same chain: once it ends, 2 is owed one key of it, the
    /// newer round's, and the new chain's, not a key a round.
    #[test]
    fn a_reader_named_twice_on_a_chain_is_owed_one_key_of_it() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "a");
        net.pump();
        net.now = 1_000;
        net.keyed.get_mut(&1).unwrap().remove(&2);
        net.post(1, "b");
        net.pump();
        let w = &net.devices[&1].k.live.writing[&CH];
        assert_eq!(w.rounds.len(), 2);
        assert!(w.rounds.iter().all(|round| round.named.contains(&2)));
        net.now = 2_000;
        exit_lands(&mut net, 1);
        net.post(1, "c");
        net.pump();
        assert_eq!(restarts(&net, 1), 2, "c on a new chain");
        assert_eq!(net.devices[&2].shown(), vec!["a", "b", "c"]);
        let before = wraps_to(&net, 1, 2);
        net.tell(1, wanted_by(2));
        net.pump();
        assert_eq!(wraps_to(&net, 1, 2) - before, 2, "one key a chain");
    }

    /// The most a frame counts a wrap at holds for the largest, a pre-key message, and a
    /// reader's most, alone in a frame, is a message the host can send.
    #[test]
    fn no_wrap_takes_more_of_a_frame_than_counted() {
        let mut net = Net::with(&[1, 2]);
        let bundle = prekey::bundle(&net.devices[&2].stores).unwrap();
        let w = net.devices.get_mut(&1).unwrap();
        ready(session::establish_session(&mut w.stores, 2, &bundle)).unwrap();
        let message = ready(group::create_distribution_message(&mut w.stores, 1, CH)).unwrap();
        let (ct, kind) = ready(session::encrypt_message(&mut w.stores, 2, &message)).unwrap();
        assert_eq!(kind, 1, "a pre-key message");
        assert!(ct.len() + 8 <= WRAP_MOST_BYTES, "{}", ct.len());
        for n in [MAX_SENDER_KEY_STATES, WRAP_FRAME_BYTES / (ct.len() + 8)] {
            let keys = (0..n).map(|_| (u32::MAX, kind, ct.clone())).collect();
            let frame = ClientMessage::DistributeSenderKeys {
                channel_id: u32::MAX,
                keys,
            };
            let payload = voipc_protocol::codec::client_payload(&frame).unwrap();
            assert!(
                payload.len() <= n * (ct.len() + 8) + 16,
                "{n}: {}",
                payload.len()
            );
        }
    }

    // ── Who is owed ─────────────────────────────────────────────────────

    #[test]
    fn a_bare_id_nobody_listed_gets_no_key() {
        let mut net = Net::with(&[1, 2]);
        net.also_names = vec![9999];
        net.post(1, "hi");
        net.pump();
        let w = &net.devices[&1];
        assert!(!w.k.live.writing[&CH].named.contains(&9999));
        let opened: Vec<u32> = w
            .sent
            .iter()
            .filter_map(|m| match m {
                ClientMessage::OpenSessions { targets, .. } => Some(targets.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(opened, vec![2]);
        assert_eq!(w.events("key-warning"), 0, "the lists may be on their way");
        // Still nobody's after asking again: now it is said
        net.now += 2_000;
        net.post(1, "again");
        net.pump();
        assert_eq!(net.devices[&1].events("key-warning"), 1);
        // Once, not per post
        net.now += 2_000;
        net.post(1, "and again");
        net.pump();
        assert_eq!(net.devices[&1].events("key-warning"), 1);
        assert!(!net.devices[&1].k.live.writing[&CH].named.contains(&9999));
    }

    #[test]
    fn a_guest_named_for_a_gated_channel_gets_no_key_and_warns() {
        let mut net = Net::with(&[1, 2]);
        net.add(3, None);
        net.list_everyone();
        let joined = ServerMessage::TextJoined {
            joined: vec![(CH, false, true, 0)],
            refused: vec![],
        };
        net.tell(1, joined.clone());
        net.tell(3, joined);
        net.pump();
        net.post(1, "hi");
        net.pump();
        let w = &net.devices[&1];
        assert!(!w.k.live.writing[&CH].named.contains(&3));
        assert!(w.k.live.writing[&CH].named.contains(&2), "the control");
        assert_eq!(w.events("key-warning"), 1);
        assert!(net.devices[&2].shown() == vec!["hi"]);

        // And on the reader's side: a guest writer there is opened nothing for
        let bundle = prekey::bundle(&net.devices[&3].stores).unwrap();
        net.tell(
            1,
            ServerMessage::SessionAsked {
                channel_id: CH,
                from: 3,
                account: None,
                name: "guest".into(),
                bundle,
            },
        );
        let hellos = net.devices[&1].wrote(is_hello);
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_hello), hellos);
    }

    /// A relay cannot make an app upload by answering what it never asked: with no chain
    /// here yet, and with one, naming someone it has not been named to.
    #[test]
    fn a_keys_owed_nobody_asked_for_wraps_nothing() {
        let owed = ServerMessage::KeysOwed {
            channel_id: CH,
            ids: vec![2, 3],
            rows: vec![],
            more: false,
            refused: false,
        };
        let mut net = Net::with(&[1, 2, 3]);
        net.tell(1, owed.clone());
        net.pump();
        assert!(net.devices[&1].sent.is_empty());

        net.leaves_out = vec![3];
        net.post(1, "hi");
        net.pump();
        let sent = net.devices[&1].sent.len();
        net.tell(1, owed);
        net.pump();
        assert_eq!(net.devices[&1].sent.len(), sent);
        assert!(!net.devices[&1].k.live.writing[&CH].named.contains(&3));
    }

    /// `more` frames add up, and a row names someone a list never did.
    #[test]
    fn keys_owed_merges_its_frames_and_rows() {
        let mut net = Net::with(&[1, 2, 3]);
        let row = UserInfo {
            user_id: 77,
            username: "hidden".into(),
            channel_id: CH,
            is_muted: false,
            is_deafened: false,
            is_screen_sharing: false,
            is_admin: false,
            shares_history: false,
            account: Some([77; 16]),
            is_moderator: false,
            badges: vec![],
        };
        let d = net.devices.get_mut(&1).unwrap();
        let payload = crate::envelope::envelope("id", "hi", None);
        d.k.live_post(&mut d.stores, CH, payload, 0).unwrap();
        for (ids, rows, more) in [
            (vec![2u32], vec![], true),
            (vec![3], vec![row.clone()], false),
        ] {
            let msg = ServerMessage::KeysOwed {
                channel_id: CH,
                ids,
                rows,
                more,
                refused: false,
            };
            let d = net.devices.get_mut(&1).unwrap();
            let out = d.k.live_frame(&mut d.stores, 0, &msg, 0);
            if more_of(&msg) {
                assert!(out.send.is_empty(), "nothing till the last frame");
            } else {
                assert_eq!(out.seen.len(), 1, "the row, for the pins");
                assert_eq!(out.seen[0].user_id, 77);
                assert!(out.send.iter().any(is_post));
            }
        }
        let named: HashSet<u32> = net.devices[&1].k.live.writing[&CH].named.clone();
        assert_eq!(named, HashSet::from([2, 3, 77]));
    }

    fn more_of(m: &ServerMessage) -> bool {
        matches!(m, ServerMessage::KeysOwed { more: true, .. })
    }

    #[test]
    fn a_refused_check_drops_what_waits_and_says_so() {
        let mut net = Net::with(&[1, 2]);
        net.refuses_checks = true;
        net.post(1, "may not");
        net.post(1, "may not either");
        net.pump();
        let w = &net.devices[&1];
        assert_eq!(w.wrote(is_check), 1, "one check for both");
        assert_eq!(w.wrote(is_post), 0);
        assert_eq!(w.events("channel-undelivered"), 1);
        assert_eq!(w.emitted[0].1["expired"], 2);
        // And nothing stays stuck: a lifted hold posts again
        net.refuses_checks = false;
        net.post(1, "may now");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["may now"]);
    }

    #[test]
    fn an_unanswered_check_drops_the_queue_after_ten_seconds() {
        let mut net = Net::with(&[1, 2]);
        let d = net.devices.get_mut(&1).unwrap();
        let payload = crate::envelope::envelope("id", "stuck", None);
        let out = d.k.live_post(&mut d.stores, CH, payload, 0).unwrap();
        assert!(out.send.iter().any(is_check));
        // The answer never comes
        net.now = CHECK_WAIT_MS - 1;
        net.tick();
        assert_eq!(net.devices[&1].events("channel-undelivered"), 0);
        net.now = CHECK_WAIT_MS;
        net.tick();
        assert_eq!(net.devices[&1].events("channel-undelivered"), 1);
    }

    /// The relay counted them as told when it answered; the answer came too late for
    /// anyone to use it. Nothing else ever hands this reader the key.
    #[test]
    fn an_answer_that_came_too_late_is_asked_for_again_with_everyone() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["first"]);
        // Someone new, as a check on a stalling link is answered too late
        net.now += 2_000;
        net.add(3, Some([3; 16]));
        net.list_everyone();
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let payload = crate::envelope::envelope("id", "lost", None);
        let out = d.k.live_post(&mut d.stores, CH, payload, now).unwrap();
        assert!(matches!(
            out.send[0],
            ClientMessage::KeyCheck { restart: false, .. }
        ));
        net.now += CHECK_WAIT_MS;
        net.tick();
        assert_eq!(net.devices[&1].events("channel-undelivered"), 1);
        // The relay answers now: 3 is told, by its count
        net.keyed.get_mut(&1).unwrap().insert(3);
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let answer = ServerMessage::KeysOwed {
            channel_id: CH,
            ids: vec![3],
            rows: vec![],
            more: false,
            refused: false,
        };
        let out = d.k.live_frame(&mut d.stores, 0, &answer, now);
        assert!(out.send.is_empty(), "nobody asked any more");

        net.post(1, "second");
        let asked = net.devices[&1].sent.last().unwrap().clone();
        assert!(
            matches!(asked, ClientMessage::KeyCheck { restart: true, .. }),
            "{asked:?}"
        );
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["second"]);
        assert_eq!(net.devices[&2].shown(), vec!["first", "second"]);
        assert_eq!(
            net.devices[&2].events("channel-ring"),
            0,
            "a reader who had it is not disturbed"
        );
        // Back to the usual after one
        net.now += 2_000;
        net.post(1, "third");
        assert!(matches!(
            net.devices[&1].sent.last().unwrap(),
            ClientMessage::KeyCheck { restart: false, .. }
        ));
    }

    /// Asking for everyone is not a new job: who holds this chain gets nothing again.
    #[test]
    fn asking_again_hands_the_key_only_to_who_lacks_it() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        let wraps = |net: &Net| net.devices[&1].wrote(is_wraps) + net.devices[&1].wrote(is_open);
        let before = wraps(&net);
        net.refuses_checks = true;
        net.now += 2_000;
        net.post(1, "refused");
        net.pump();
        net.refuses_checks = false;
        net.now += 2_000;
        net.post(1, "again");
        assert!(matches!(
            net.devices[&1].sent.last().unwrap(),
            ClientMessage::KeyCheck { restart: true, .. }
        ));
        net.pump();
        assert_eq!(wraps(&net), before, "no key frame for someone who has it");
        assert_eq!(net.devices[&2].shown(), vec!["first", "again"]);
        assert_eq!(
            net.devices[&1].events("nobody-here"),
            0,
            "a chain with readers is not a first post with nobody here"
        );
    }

    /// No to the mobile data question: whoever it was about was counted as told.
    #[test]
    fn a_no_to_the_question_asks_for_everyone_next() {
        let mut net = Net::with(&[1, 2]);
        let ids: Vec<u32> = (1000..2200).collect();
        net.also_names = ids.clone();
        let d = net.devices.get_mut(&1).unwrap();
        for id in &ids {
            d.k.live_note_person(*id, None);
        }
        d.k.live_set_metered(true);
        net.drop_opens = true;
        net.post(1, "costly");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 1);
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_answer_job(&mut d.stores, CH, false, now);
        net.apply(1, out);
        net.also_names.clear();
        net.now += 2_000;
        net.post(1, "cheaper");
        assert!(matches!(
            net.devices[&1].sent.last().unwrap(),
            ClientMessage::KeyCheck { restart: true, .. }
        ));
    }

    /// R3 F9: each reconnect a long connection saw left the old id in every map.
    #[test]
    fn an_account_back_under_a_new_id_leaves_nothing_of_the_old_but_the_step() {
        let mut d = Device::new(1, Some([1; 16]), crate::generate_identity_key_pair());
        let a = Some([7u8; 16]);
        let row = |id: u32| UserInfo {
            user_id: id,
            username: "ann".into(),
            channel_id: CH,
            is_muted: false,
            is_deafened: false,
            is_screen_sharing: false,
            is_admin: false,
            shares_history: false,
            account: a,
            is_moderator: false,
            badges: vec![],
        };
        d.k.live_note_rows(&d.stores, &[row(10)]);
        d.k.live_note_rows(&d.stores, &[row(20)]);
        d.k.live_note_rows(&d.stores, &[row(30)]);
        let live = &d.k.live;
        assert!(!live.names.contains_key(&10) && !live.names.contains_key(&20));
        assert_eq!(live.prior_id.len(), 1, "{:?}", live.prior_id);
        assert_eq!(
            live.prior_id.get(&30),
            Some(&20),
            "the step back from the new id"
        );
        // With no session under them, a tick takes the old ids' accounts too
        let _ = d.k.live_tick(&mut d.stores, 0);
        let live = &d.k.live;
        assert!(live.people.contains_key(&30) && live.names.contains_key(&30));
        assert!(!live.people.contains_key(&10) && !live.people.contains_key(&20));
    }

    /// R3 F13: a yes after what the question was about changed, someone it named gone and
    /// the chain past its age, sealed on that chain and named the one who left.
    #[test]
    fn a_late_yes_goes_by_what_is_true_now() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        let ids: Vec<u32> = (1000..2200).collect();
        net.also_names = ids.clone();
        let d = net.devices.get_mut(&1).unwrap();
        for id in &ids {
            d.k.live_note_person(*id, None);
        }
        d.k.live_set_metered(true);
        net.drop_opens = true;
        net.post(1, "costly");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 1);
        net.tell(
            1,
            ServerMessage::MemberGone {
                channel_id: CH,
                user_id: 1000,
            },
        );
        net.pump();
        let asked = net.devices[&1].k.live.writing[&CH].asking.clone().unwrap();
        assert!(
            !asked.contains(&1000),
            "the one who left is not asked about"
        );
        assert!(asked.contains(&1001), "the control: the others are");
        net.now += chain_age_limit(2200) + 1;
        let checks = net.devices[&1].wrote(is_check);
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_answer_job(&mut d.stores, CH, true, now);
        assert_eq!(
            out.emit.iter().filter(|(e, _)| *e == "key-readers").count(),
            0
        );
        net.apply(1, out);
        assert_eq!(net.devices[&1].wrote(is_check), checks + 1);
        assert!(matches!(
            net.devices[&1].sent.last().unwrap(),
            ClientMessage::KeyCheck { restart: true, .. }
        ));
    }

    /// In the first moments of a connection the lists of public rooms are on their way, and
    /// a bare id says nothing yet. Asked again they are named; a stranger still is not, and
    /// only then is it said.
    #[test]
    fn a_reader_not_listed_yet_is_named_at_the_next_post() {
        let mut net = Net::with(&[1, 2]);
        net.add(3, Some([3; 16]));
        // 3 is in nobody's lists yet, on the writer's device
        net.post(1, "early");
        net.pump();
        assert_eq!(net.devices[&1].events("key-warning"), 0, "too early to say");
        assert!(net.devices[&3].shown().is_empty());
        net.list_everyone();
        net.now += 2_000;
        net.post(1, "later");
        assert!(matches!(
            net.devices[&1].sent.last().unwrap(),
            ClientMessage::KeyCheck { restart: true, .. }
        ));
        net.pump();
        assert_eq!(net.devices[&3].shown(), vec!["later"]);
        assert_eq!(net.devices[&1].events("key-warning"), 0);
    }

    /// What waited behind a check, a person's answer or the pins goes with the connection,
    /// and it showed as sent.
    #[test]
    fn what_waits_at_the_end_of_a_connection_is_counted_by_channel() {
        let mut net = Net::with(&[1, 2]);
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        d.k.join_text(8);
        for channel in [CH, CH, 8] {
            let payload = crate::envelope::envelope("id", "behind a check", None);
            d.k.live_post(&mut d.stores, channel, payload, now).unwrap();
        }
        assert_eq!(d.k.live_end(), vec![(CH, 2), (8, 1)]);
        assert!(d.k.live_end().is_empty(), "once");

        let d = net.devices.get_mut(&2).unwrap();
        d.k.live_wait_for_pins();
        let payload = crate::envelope::envelope("id", "behind the pins", None);
        d.k.live_post(&mut d.stores, CH, payload, now).unwrap();
        assert_eq!(d.k.live_end(), vec![(CH, 1)]);
    }

    /// A question still open when the link goes: the post behind it counts, and a late
    /// Send finds nothing to send.
    #[test]
    fn a_post_behind_the_mobile_data_question_is_counted_at_the_end() {
        let mut net = Net::with(&[1, 2]);
        let ids: Vec<u32> = (1000..2200).collect();
        net.also_names = ids.clone();
        let d = net.devices.get_mut(&1).unwrap();
        for id in &ids {
            d.k.live_note_person(*id, None);
        }
        d.k.live_set_metered(true);
        net.drop_opens = true;
        net.post(1, "costly");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 1);
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        assert_eq!(d.k.live_end(), vec![(CH, 1)]);
        let out = d.k.live_answer_job(&mut d.stores, CH, true, now);
        assert!(out.send.is_empty() && out.emit.is_empty());
    }

    /// While the pages of pins are out nothing that opens or starts a session runs, and a
    /// sealed answer cannot go by any path.
    #[test]
    fn a_sealed_answer_is_refused_while_the_pins_are_out() {
        let mut net = Net::with(&[1, 2]);
        let d = net.devices.get_mut(&1).unwrap();
        d.k.live_wait_for_pins();
        assert!(d.k.live_pins_out());
        let refused =
            d.k.live_seal_answer(&mut d.stores, CH, 2, &json!([]), 0)
                .unwrap_err();
        assert!(refused.to_string().contains("pins"), "{refused}");
        let dm = ServerMessage::EncryptedDirectChatMessage {
            from_user_id: 2,
            from_username: "bob".into(),
            to_user_id: 1,
            ciphertext: vec![],
            message_type: 1,
            timestamp: 0,
            account: None,
        };
        assert!(
            d.k.live_holds_frame(&dm),
            "a sealed ask comes as one of these"
        );
        let bundle = ServerMessage::PreKeyBundle {
            user_id: 2,
            bundle: prekey::bundle(&d.stores).unwrap(),
        };
        assert!(
            d.k.live_holds_frame(&bundle),
            "no session on a key not checked"
        );
        assert!(
            !d.k.live_holds_frame(&ServerMessage::Pong { timestamp: 0 }),
            "the rest of the connection goes on"
        );
        let mut stores = std::mem::replace(&mut d.stores, SignalStores::new(&d.identity, 1));
        d.k.live_pins_in(&mut stores, 0, 0);
        assert!(!d.k.live_holds_frame(&dm));
        assert!(
            d.k.live_seal_answer(&mut stores, CH, 2, &json!([]), 0)
                .is_err(),
            "no session yet, which is the only reason left"
        );
    }

    /// A bundle with nothing to send over it opens nothing: what Verify asks for, and an
    /// ask that ran out. The keys such a session was made on retire within the hour, and
    /// no message starts on those.
    #[test]
    fn a_bundle_with_nothing_to_send_over_it_is_not_wanted() {
        let mut k = ChannelKeying::default();
        k.live_start(0);
        assert!(!k.live_bundle_wanted(5, 0, 0), "nothing asked of them");
        k.set_members(9, [1, 5]);
        assert!(
            k.live_bundle_wanted(5, 9, 0),
            "a room we stand in has a key dance"
        );
        assert!(!k.live_bundle_wanted(6, 9, 0), "and they are not in it");
        assert!(!k.live_bundle_wanted(5, 0, 0), "General has none");
        k.live.asks.push_back((5, CH, 1000));
        assert!(k.live_bundle_wanted(5, 0, 1000), "an ask waits for it");
        assert!(
            !k.live_bundle_wanted(5, 0, 1000 + ASK_LIFE_MS),
            "an ask past its life goes unsent"
        );
    }

    #[test]
    fn a_large_key_job_on_mobile_data_asks_first() {
        let mut net = Net::with(&[1, 2]);
        // A session each would take 2 MB: named by the thousand, with none
        let ids: Vec<u32> = (1000..2200).collect();
        net.also_names = ids.clone();
        let d = net.devices.get_mut(&1).unwrap();
        for id in &ids {
            d.k.live_note_person(*id, None);
        }
        d.k.live_set_metered(true);
        net.drop_opens = true;
        net.post(1, "costly");
        net.pump();
        let w = &net.devices[&1];
        assert_eq!(w.events("key-job-ask"), 1);
        assert_eq!(w.wrote(is_post), 0, "the queue held");
        net.post(1, "and this behind it");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_check), 1);
        // No: what waits goes, and it is said to
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_answer_job(&mut d.stores, CH, false, 0);
        net.apply(1, out);
        assert_eq!(net.devices[&1].events("channel-undelivered"), 1);
        assert_eq!(net.devices[&1].wrote(is_post), 0);

        // Yes: as usual. And under the bytes nothing is asked (the control)
        net.keyed.remove(&1);
        net.now = chain_age_limit(0);
        net.post(1, "worth it");
        net.pump();
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_answer_job(&mut d.stores, CH, true, 0);
        net.apply(1, out);
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_post), 1);

        let mut small = Net::with(&[1, 2]);
        small.devices.get_mut(&1).unwrap().k.live_set_metered(true);
        small.post(1, "cheap");
        small.pump();
        assert_eq!(small.devices[&1].events("key-job-ask"), 0);
        assert_eq!(small.devices[&2].shown(), vec!["cheap"]);
    }

    /// Each job too small to ask about, and a raid of leavers makes a phone pay all of them.
    #[test]
    fn small_key_jobs_on_mobile_data_add_up_within_the_hour() {
        let mut net = Net::with(&[1, 2]);
        let ids: Vec<u32> = (1000..1600).collect();
        net.also_names = ids.clone();
        net.drop_opens = true;
        let d = net.devices.get_mut(&1).unwrap();
        for id in &ids {
            d.k.live_note_person(*id, None);
        }
        d.k.live_set_metered(true);
        // 600 people at about 2 KB each: 1.2 MB, under the line alone
        net.post(1, "first");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 0);
        net.keyed.remove(&1);
        net.now = chain_age_limit(601);
        net.post(1, "second");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 1, "not the second");
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_answer_job(&mut d.stores, CH, false, net.now);
        net.apply(1, out);
        // The hour passes
        net.keyed.remove(&1);
        net.now = METERED_HOUR_MS + chain_age_limit(601);
        net.post(1, "third");
        net.pump();
        assert_eq!(net.devices[&1].events("key-job-ask"), 1);
    }

    // ── A reader's limits ───────────────────────────────────────────────

    fn raw_post(net: &mut Net, to: u32, from: u32, ciphertext: Vec<u8>) {
        net.tell(
            to,
            ServerMessage::TextPost {
                channel_id: CH,
                user_id: from,
                username: "user".into(),
                account: Some([from as u8; 16]),
                is_admin: false,
                is_moderator: false,
                ciphertext,
                timestamp: net.now,
            },
        );
    }

    /// What a post with no key looks like: a real one, from a chain nobody here holds.
    fn sealed_elsewhere(from: u32) -> Vec<u8> {
        let identity = crate::generate_identity_key_pair();
        let mut stores = SignalStores::new(&identity, 1);
        stores.own_user_id = from;
        ready(group::create_distribution_message(&mut stores, from, CH)).unwrap();
        ready(group::encrypt_group_message(&mut stores, from, CH, b"x")).unwrap()
    }

    #[test]
    fn a_post_with_no_key_is_held_asks_at_ten_seconds_and_rings_at_sixty() {
        let mut net = Net::with(&[1, 2]);
        raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        net.pump();
        let r = &net.devices[&2];
        assert_eq!(r.events("channel-chat-message"), 0);
        assert_eq!(r.wrote(is_wanted), 0);
        net.now = KEY_WANTED_AFTER_MS - 1;
        net.tick();
        assert_eq!(net.devices[&2].wrote(is_wanted), 0);
        net.now = KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].wrote(is_wanted), 1);
        net.now = KEY_WANTED_AFTER_MS + 10_000;
        net.tick();
        assert_eq!(net.devices[&2].wrote(is_wanted), 1, "once");
        assert_eq!(net.devices[&2].events("channel-ring"), 0);
        net.now = HOLD_MS;
        net.tick();
        assert_eq!(net.devices[&2].events("channel-ring"), 1);
        assert!(net.devices[&2].k.live.held.is_empty());
        assert_eq!(net.devices[&2].k.live.held_bytes, 0);
    }

    #[test]
    fn a_writer_holds_twenty_and_the_largest_holder_pays_past_two_megabytes() {
        let mut net = Net::with(&[1, 2]);
        for _ in 0..HOLD_PER_WRITER + 3 {
            raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        }
        net.pump();
        let r = &net.devices[&2];
        assert_eq!(r.k.live.held[&(CH, 1)].posts.len(), HOLD_PER_WRITER);
        assert_eq!(
            r.events("channel-ring"),
            3,
            "what fell out is at least a mark"
        );

        // A large holder against a small one
        let mut net = Net::with(&[1, 2, 3]);
        raw_post(&mut net, 2, 3, sealed_elsewhere(3));
        for _ in 0..HOLD_PER_WRITER {
            let mut huge = sealed_elsewhere(1);
            huge.resize(150_000, 0);
            raw_post(&mut net, 2, 1, huge);
        }
        net.pump();
        let r = &net.devices[&2];
        assert!(r.k.live.held_bytes <= HOLD_BYTES);
        assert!(r.k.live.held.contains_key(&(CH, 3)), "the small one stays");
    }

    /// What is held waits for its own key: a later post whose key is here does not wait
    /// behind it, and go the way of a post nobody can open.
    #[test]
    fn a_readable_post_is_not_held_behind_one_that_is_not() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["first"]);
        raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        net.pump();
        assert_eq!(net.devices[&2].k.live.held.len(), 1);
        net.now += 2_000;
        net.post(1, "second");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["first", "second"]);
        assert_eq!(net.devices[&2].k.live.held[&(CH, 1)].posts.len(), 1);
    }

    #[test]
    fn key_wanted_goes_under_one_bucket_for_the_whole_reader() {
        let mut net = Net::with(&[1, 2]);
        for writer in 100..120u32 {
            raw_post(&mut net, 2, writer, sealed_elsewhere(writer));
        }
        net.pump();
        net.now = KEY_WANTED_AFTER_MS;
        net.tick();
        assert_eq!(net.devices[&2].wrote(is_wanted), 8, "the burst");
        net.now += 1000;
        net.tick();
        assert_eq!(net.devices[&2].wrote(is_wanted), 9, "and one a second");
    }

    #[test]
    fn a_writer_is_opened_for_once_in_ten_minutes_unless_a_key_was_asked() {
        let mut net = Net::with(&[1, 2]);
        let ask = |net: &mut Net| {
            let bundle = prekey::bundle(&net.devices[&1].stores).unwrap();
            net.tell(
                2,
                ServerMessage::SessionAsked {
                    channel_id: CH,
                    from: 1,
                    account: Some([1; 16]),
                    name: "user1".into(),
                    bundle,
                },
            );
            net.pump();
        };
        ask(&mut net);
        assert_eq!(net.devices[&2].wrote(is_hello), 1);
        assert_eq!(net.devices[&2].checked, vec![1], "through the pin check");
        ask(&mut net);
        assert_eq!(net.devices[&2].wrote(is_hello), 1);
        // We asked for a key: the answer is taken
        let d = net.devices.get_mut(&2).unwrap();
        let mut out = LiveOut::default();
        d.k.ask_key(CH, 1, false, 0, &mut out);
        ask(&mut net);
        assert_eq!(net.devices[&2].wrote(is_hello), 2);
        net.now = REOPEN_MS;
        ask(&mut net);
        assert_eq!(net.devices[&2].wrote(is_hello), 3);
    }

    #[test]
    fn hellos_stop_at_the_readers_bucket_smaller_on_mobile_data() {
        for (metered, burst) in [(false, 128), (true, 32)] {
            let mut net_ = Net::with(&[2]);
            net_.devices
                .get_mut(&2)
                .unwrap()
                .k
                .live_set_metered(metered);
            for writer in 1000..1000 + 2 * burst {
                net_.add(writer as u32, Some([9; 16]));
            }
            for writer in 1000..1000 + 2 * burst {
                let bundle = prekey::bundle(&net_.devices[&(writer as u32)].stores).unwrap();
                net_.tell(
                    2,
                    ServerMessage::SessionAsked {
                        channel_id: CH,
                        from: writer as u32,
                        account: Some([9; 16]),
                        name: "w".into(),
                        bundle,
                    },
                );
            }
            net_.pump();
            assert_eq!(net_.devices[&2].wrote(is_hello), burst as usize);
        }
    }

    #[test]
    fn a_quiet_channel_opens_no_session_and_reads_no_post() {
        let mut net = Net::with(&[1, 2]);
        net.devices
            .get_mut(&2)
            .unwrap()
            .k
            .live_set_quiet(&[CH], true);
        net.post(1, "hi");
        net.pump();
        let r = &net.devices[&2];
        assert_eq!(r.wrote(is_hello), 0);
        assert_eq!(r.wrote(is_wanted), 0);
        assert!(r.k.live.held.is_empty());
        // Whole again, and it reads like anyone
        net.devices
            .get_mut(&2)
            .unwrap()
            .k
            .live_set_quiet(&[CH], false);
        net.now = chain_age_limit(1);
        net.keyed.remove(&1);
        net.post(1, "now");
        net.pump();
        assert_eq!(net.devices[&2].shown(), vec!["now"]);
    }

    // ── A writer's limits ───────────────────────────────────────────────

    #[test]
    fn resets_go_once_in_ten_minutes_per_reader_and_under_a_writers_bucket() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        let wanted = |net: &mut Net, from: u32| {
            net.tell(
                1,
                ServerMessage::KeyWanted {
                    channel_id: CH,
                    from,
                    reset: true,
                },
            );
            net.pump();
        };
        let opens = net.devices[&1].wrote(is_open);
        net.now += OPEN_WAIT_MS;
        wanted(&mut net, 2);
        assert_eq!(net.devices[&1].wrote(is_open), opens + 1);
        net.now += OPEN_WAIT_MS;
        wanted(&mut net, 2);
        assert_eq!(net.devices[&1].wrote(is_open), opens + 1, "one per reader");

        let d = net.devices.get_mut(&1).unwrap();
        let w = d.k.live.writing.get_mut(&CH).unwrap();
        w.named.extend(1000..1200);
        let now = net.now;
        let mut asks = 0;
        for reader in 1000..1200u32 {
            let msg = ServerMessage::KeyWanted {
                channel_id: CH,
                from: reader,
                reset: true,
            };
            let d = net.devices.get_mut(&1).unwrap();
            let before = d.k.live.opens.len();
            let _ = d.k.live_frame(&mut d.stores, 0, &msg, now);
            asks += d.k.live.opens.len() - before;
        }
        assert_eq!(asks, 63, "64 in all, one spent just above");
    }

    #[test]
    fn open_sessions_go_in_frames_and_the_next_waits_for_half_or_a_second() {
        let mut k = ChannelKeying::default();
        k.live_start(0);
        let identity = crate::generate_identity_key_pair();
        let mut stores = SignalStores::new(&identity, 1);
        stores.own_user_id = 1;
        let w = k.live.writing.entry(CH).or_default();
        w.started = Some(0);
        w.named.extend(10..710);
        k.live.opens.extend((10..710).map(|id| (CH, id, For::Owed)));

        let frame = |k: &mut ChannelKeying, s: &mut SignalStores, now, call| match k
            .live_next_frame(s, now, call, WRAPS_A_FRAME)
        {
            Some(ClientMessage::OpenSessions { targets, .. }) => targets,
            None => vec![],
            Some(other) => panic!("{other:?}"),
        };
        let first = frame(&mut k, &mut stores, 0, false);
        assert_eq!(first.len(), 256);
        assert!(frame(&mut k, &mut stores, 1, false).is_empty(), "waiting");
        // Half answered
        for id in &first[..128] {
            k.live.awaiting.remove(id);
        }
        let second = frame(&mut k, &mut stores, 2, false);
        assert_eq!(second.len(), 256);
        // A second passes with nobody answering
        assert!(frame(&mut k, &mut stores, 3, false).is_empty());
        let third = frame(&mut k, &mut stores, 2 + OPEN_WAIT_MS, true);
        assert_eq!(third.len(), 33, "fewer in a call");
    }

    #[test]
    fn wraps_go_in_frames_of_256_and_stop_short_of_the_frames_bytes() {
        let mut net = Net::with(&[1]);
        let ids: Vec<u32> = (100..460).collect();
        for id in &ids {
            net.add(*id, None);
        }
        net.list_everyone();
        let d = net.devices.get_mut(&1).unwrap();
        let w = d.k.live.writing.entry(CH).or_default();
        w.started = Some(0);
        w.named.extend(ids.iter().copied());
        // Writer-opened sessions: each wrap 1.9 KB, so bytes end the frame
        for id in &ids[..60] {
            let bundle = prekey::bundle(&net.devices[id].stores).unwrap();
            let d = net.devices.get_mut(&1).unwrap();
            ready(session::establish_session(&mut d.stores, *id, &bundle)).unwrap();
            d.k.live.wraps.push(CH, *id, For::Owed);
        }
        let d = net.devices.get_mut(&1).unwrap();
        let Some(ClientMessage::DistributeSenderKeys { keys, .. }) =
            d.k.live_next_frame(&mut d.stores, 0, false, WRAPS_A_FRAME)
        else {
            panic!("no frame");
        };
        assert!(keys.len() < 60 && keys.len() > 20, "{}", keys.len());
        let bytes: usize = keys.iter().map(|(_, _, c)| c.len() + 8).sum();
        assert!(bytes < voipc_protocol::codec::MAX_RELAY_CIPHERTEXT);
    }

    #[test]
    fn a_browser_in_a_call_wraps_eight_a_frame_and_the_rest_wait() {
        let mut net = Net::with(&[1]);
        let ids: Vec<u32> = (100..120).collect();
        for id in &ids {
            net.add(*id, None);
        }
        net.list_everyone();
        let d = net.devices.get_mut(&1).unwrap();
        let w = d.k.live.writing.entry(CH).or_default();
        w.started = Some(0);
        w.named.extend(ids.iter().copied());
        for id in &ids {
            let bundle = prekey::bundle(&net.devices[id].stores).unwrap();
            let d = net.devices.get_mut(&1).unwrap();
            ready(session::establish_session(&mut d.stores, *id, &bundle)).unwrap();
            d.k.live.wraps.push(CH, *id, For::Owed);
        }
        let d = net.devices.get_mut(&1).unwrap();
        for (made, left) in [(8, 12), (8, 4), (4, 0)] {
            let Some(ClientMessage::DistributeSenderKeys { keys, .. }) =
                d.k.live_next_frame(&mut d.stores, 0, true, WRAPS_A_FRAME_BROWSER_CALL)
            else {
                panic!("no frame");
            };
            assert_eq!(keys.len(), made);
            assert_eq!(d.k.live.wraps.len(), left);
        }
    }

    // ── New keys, and when ──────────────────────────────────────────────

    #[test]
    fn prekeys_refill_after_the_key_job_not_during_it() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "hi");
        let d = net.devices.get_mut(&1).unwrap();
        let msg = ServerMessage::KeysOwed {
            channel_id: CH,
            ids: vec![2, 3],
            rows: vec![],
            more: false,
            refused: false,
        };
        let out = d.k.live_frame(&mut d.stores, 0, &msg, 5_000);
        assert!(out.send.iter().any(is_post));
        let out = d.k.live_frame(
            &mut d.stores,
            0,
            &ServerMessage::PreKeysLow { remaining: 3 },
            5_000,
        );
        assert!(out.send.is_empty(), "remembered, not sent");
        assert!(out.work);
        let frames: Vec<ClientMessage> = std::iter::from_fn(|| {
            d.k.live_next_frame(&mut d.stores, 5_000, false, WRAPS_A_FRAME)
        })
        .collect();
        let opens = frames.iter().position(is_open).unwrap();
        assert!(
            !frames[..=opens]
                .iter()
                .any(|f| matches!(f, ClientMessage::UploadPreKeys { .. })),
            "not during it: {frames:?}"
        );
        // Hellos waited for, or the job's settle time gone
        let frames: Vec<ClientMessage> = std::iter::from_fn(|| {
            d.k.live_next_frame(&mut d.stores, 5_000 + JOB_SETTLE_MS, false, WRAPS_A_FRAME)
        })
        .collect();
        assert!(frames
            .iter()
            .any(|f| matches!(f, ClientMessage::UploadPreKeys { .. })));
        assert!(frames.iter().any(is_renewal), "and new session keys");
    }

    #[test]
    fn new_session_keys_go_once_a_job_and_hourly_otherwise() {
        let mut net = Net::with(&[1, 2]);
        net.now = RENEW_GAP_MS;
        net.post(1, "hi");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_renewal), 1, "after the job");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_renewal), 1, "once");
        let old = net.devices[&1].stores.signed_prekey.current - 1;
        assert!(net.devices[&1]
            .stores
            .signed_prekey
            .signed_prekeys
            .contains_key(&old));

        net.now += prekey::OLD_KEYS_KEPT_MS;
        net.tick();
        assert!(
            !net.devices[&1]
                .stores
                .signed_prekey
                .signed_prekeys
                .contains_key(&old),
            "gone a minute later"
        );

        // Someone with no job: only the hour
        assert_eq!(
            net.devices[&2].wrote(is_renewal),
            0,
            "a hello it sent is no job"
        );
        let reader = net.devices[&2].stores.signed_prekey.current;
        net.now = RENEW_EVERY_MS + RENEW_GAP_MS;
        net.tick();
        assert!(net.devices[&2].stores.signed_prekey.current > reader);
    }

    // ── Kept sessions ───────────────────────────────────────────────────

    #[test]
    fn a_kept_session_older_than_a_week_opens_afresh() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.now = KEPT_MS - 1;
        net.reconnect(1, 11, true);
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.post(11, "just inside");
        net.pump();
        assert_eq!(net.devices[&11].wrote(is_open), 0);

        // Its age goes on from when the session was made, across connections
        net.now = KEPT_MS;
        net.reconnect(11, 21, true);
        net.reconnect(12, 22, true);
        net.devices.get_mut(&22).unwrap().k.join_text(CH);
        net.post(21, "a week on");
        net.pump();
        assert_eq!(net.devices[&21].wrote(is_open), 1, "afresh");
        assert_eq!(net.devices[&22].shown(), vec!["a week on"]);
    }

    #[test]
    fn a_record_past_its_week_is_not_taken_and_not_held_to_be() {
        let account = [7u8; 16];
        let mut kept = KeptSessions::default();
        kept.put(account, b"record", 1_000, 1_000);
        assert!(kept.holds(&account, 1_000 + KEPT_MS - 1));
        assert!(!kept.holds(&account, 1_000 + KEPT_MS));
        assert!(kept.take(&account, 1_000 + KEPT_MS).is_none());
        assert!(
            kept.is_empty(),
            "and it is gone, not left to be asked again"
        );
        kept.put(account, b"record", 1_000, 1_000);
        let (record, born) = kept.take(&account, 1_000 + KEPT_MS - 1).unwrap();
        assert_eq!((record.as_slice(), born), (b"record".as_slice(), 1_000));
    }

    /// The same bound on a session still here, under the id a peer had: a connection
    /// that runs for a week does not stretch it.
    #[test]
    fn a_session_under_an_old_id_is_found_for_a_week_only() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.now = KEPT_MS;
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.post(1, "a week on");
        net.pump();
        assert_eq!(net.devices[&1].wrote(is_open), 2, "afresh");
        assert_eq!(
            net.devices[&12].wrote(is_wanted),
            0,
            "with no wrap to fail first"
        );
        assert_eq!(net.devices[&12].wrote(is_hello), 1);
        assert_eq!(net.devices[&12].shown(), vec!["a week on"]);
    }

    #[test]
    fn a_guest_keeps_nothing_across_a_reconnect() {
        let mut net = Net::with(&[1]);
        net.add(2, None);
        net.list_everyone();
        net.post(1, "hi");
        net.pump();
        let d = net.devices.get_mut(&1).unwrap();
        let kept = d.k.live_keep_sessions(&d.stores, 0);
        assert!(
            kept.is_empty(),
            "a session with a guest has no account to go by"
        );

        // The control: the same with an account
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        let d = net.devices.get_mut(&1).unwrap();
        assert_eq!(d.k.live_keep_sessions(&d.stores, 0).len(), 1);
    }

    #[test]
    fn at_most_five_thousand_are_kept_the_least_used_going() {
        let mut kept = KeptSessions::default();
        let account = |n: u32| {
            let mut a = [0u8; 16];
            a[..4].copy_from_slice(&n.to_le_bytes());
            a
        };
        for n in 0..KEPT_MAX as u32 + 10 {
            kept.put(account(n), b"record", 1_000, 1_000 + n as u64);
        }
        kept.trim(2_000);
        assert_eq!(kept.len(), KEPT_MAX);
        assert!(!kept.holds(&account(0), 2_000));
        assert!(!kept.holds(&account(9), 2_000));
        assert!(kept.holds(&account(10), 2_000));
        let mut same = KeptSessions::default();
        for n in 0..KEPT_MAX as u32 + 10 {
            same.put(account(n), b"record", 1_000, 1_000);
        }
        same.trim(2_000);
        assert_eq!(same.len(), KEPT_MAX, "however many were used at once");
    }

    /// A relay naming the wrong account gets a failed MAC, and the same heal as a restart.
    #[test]
    fn a_kept_record_under_the_wrong_account_only_fails_and_heals() {
        let mut net = Net::with(&[1, 2, 3]);
        net.post(1, "from one");
        net.post(3, "from three");
        net.pump();
        net.reconnect(1, 11, true);
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        // The relay says 11 is account 3, whose record the reader kept too
        net.devices.get_mut(&11).unwrap().account = Some([3; 16]);
        net.post(11, "from who they say");
        net.pump();
        let r = &net.devices[&12];
        assert_eq!(r.wrote(is_wanted), 1, "the MAC failed");
        assert!(r.sent.iter().any(is_hello), "and it opened afresh");
        assert_eq!(
            r.shown(),
            vec!["from one", "from three", "from who they say"][2..]
        );
    }

    #[test]
    fn a_key_that_disagrees_with_the_pin_drops_a_kept_record() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.reconnect(1, 11, true);
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.post(11, "second");
        net.pump();
        let r = net.devices.get_mut(&12).unwrap();
        assert!(r.stores.session.has(11));
        assert!(r.k.live_drop_kept_session(&mut r.stores, 11));
        assert!(!r.stores.session.has(11));
        // A session of this connection's own is not this function's to drop
        let w = net.devices.get_mut(&1);
        assert!(w.is_none());
        let mut fresh = Net::with(&[1, 2]);
        fresh.post(1, "hi");
        fresh.pump();
        let d = fresh.devices.get_mut(&2).unwrap();
        assert!(!d.k.live_drop_kept_session(&mut d.stores, 1));
        assert!(d.stores.session.has(1));
    }

    // ── Hand-offs ───────────────────────────────────────────────────────

    fn drain(net: &mut Net, id: u32) -> Vec<ClientMessage> {
        let now = net.now;
        let d = net.devices.get_mut(&id).unwrap();
        std::iter::from_fn(|| {
            d.k.live_next_frame(&mut d.stores, now, false, WRAPS_A_FRAME)
        })
        .collect()
    }

    #[test]
    fn a_hand_off_never_reads_a_kept_record() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "first");
        net.pump();
        net.reconnect(1, 11, true);
        net.reconnect(2, 12, true);
        net.devices.get_mut(&12).unwrap().k.join_text(CH);
        net.post(11, "second");
        net.pump();
        // 12 holds a record of 11 now, moved. It asks over a real session or not at all.
        net.now += ASK_EVERY_MS;
        let now = net.now;
        let d = net.devices.get_mut(&12).unwrap();
        d.k.live_ask_history(CH, &[11], now);
        let frames = drain(&mut net, 12);
        assert_eq!(frames.len(), 1, "{frames:?}");
        assert!(matches!(
            frames[0],
            ClientMessage::RequestPreKeyBundle { target_user_id: 11 }
        ));
        // A bundle came, and its session is one both ends hold
        let d = net.devices.get_mut(&12).unwrap();
        d.k.live_session_up(11);
        let frames = drain(&mut net, 12);
        assert!(matches!(
            frames[0],
            ClientMessage::SendEncryptedDirectMessage {
                target_user_id: 11,
                ..
            }
        ));
    }

    #[test]
    fn asks_go_one_a_second_and_an_old_one_goes_away() {
        let mut net = Net::with(&[1, 2, 3, 4]);
        for writer in [2, 3, 4] {
            let bundle = prekey::bundle(&net.devices[&writer].stores).unwrap();
            let d = net.devices.get_mut(&1).unwrap();
            ready(session::establish_session(&mut d.stores, writer, &bundle)).unwrap();
        }
        net.now = ASK_EVERY_MS;
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        let asked = d.k.live_ask_history(CH, &[2, 3, 4], now);
        assert_eq!(asked.len(), 3);
        assert_eq!(drain(&mut net, 1).len(), 1);
        assert_eq!(drain(&mut net, 1).len(), 0, "the rest wait");
        net.now += ASK_EVERY_MS;
        assert_eq!(drain(&mut net, 1).len(), 1);
        net.now += ASK_LIFE_MS;
        assert_eq!(drain(&mut net, 1).len(), 0, "too late to be any use");
        assert!(net.devices[&1].k.live.asks.is_empty());
    }

    #[test]
    fn more_than_three_named_only_three_are_asked() {
        let mut net = Net::with(&[1]);
        let d = net.devices.get_mut(&1).unwrap();
        assert_eq!(d.k.live_ask_history(CH, &[2, 3, 4, 5, 6, 7], 0).len(), 3);
    }

    /// A member cannot inject second-hand rows by answering unasked. `members` on a
    /// live path never forgets, so this is what stands where a roster stood.
    #[test]
    fn an_answer_nobody_asked_for_is_not_taken() {
        let mut k = ChannelKeying::default();
        assert!(!k.live_answer_wanted(CH, 2, 0));
        k.live_note_asked(CH, 2, 0);
        assert!(!k.live_answer_wanted(CH, 3, 0), "someone else's");
        assert!(!k.live_answer_wanted(8, 2, 0), "another channel");
        assert!(k.live_answer_wanted(CH, 2, ASK_LIFE_MS - 1));
        assert!(!k.live_answer_wanted(CH, 2, ASK_LIFE_MS - 1), "used up");
        k.live_note_asked(CH, 2, 0);
        assert!(!k.live_answer_wanted(CH, 2, ASK_LIFE_MS), "too late");
    }

    /// "Not delivered" about a hand-off shows nowhere. The control: one about a person's
    /// own message still does, and so does one past the window.
    #[test]
    fn undelivered_about_a_hand_off_is_swallowed_once_per_send() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        let now = net.now;
        let d = net.devices.get_mut(&1).unwrap();
        d.k.live_seal_answer(&mut d.stores, CH, 2, &json!([]), now)
            .unwrap();
        assert!(d.k.live_undelivered_was_sealed(2, now));
        assert!(!d.k.live_undelivered_was_sealed(2, now), "one per send");
        assert!(!d.k.live_undelivered_was_sealed(3, now), "someone else");
        d.k.live_seal_answer(&mut d.stores, CH, 2, &json!([]), now)
            .unwrap();
        assert!(!d
            .k
            .live_undelivered_was_sealed(2, now + SEALED_UNDELIVERED_MS));
    }

    #[test]
    fn a_sealed_ask_and_answer_cross_a_real_session() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        net.now += ASK_EVERY_MS;
        let now = net.now;
        let d = net.devices.get_mut(&2).unwrap();
        d.k.live_ask_history(CH, &[1], now);
        let frames = drain(&mut net, 2);
        let ClientMessage::SendEncryptedDirectMessage {
            ciphertext,
            message_type,
            ..
        } = &frames[0]
        else {
            panic!("{frames:?}");
        };
        let w = net.devices.get_mut(&1).unwrap();
        let plain = ready(session::decrypt_message(
            &mut w.stores,
            2,
            ciphertext,
            *message_type,
        ))
        .unwrap();
        assert_eq!(
            crate::open_sealed(&plain),
            Some(crate::Sealed::Ask { channel_id: CH })
        );
        let messages = json!([{ "id": "a", "text": "hi" }]);
        let answer =
            w.k.live_seal_answer(&mut w.stores, CH, 2, &messages, now)
                .unwrap();
        let ClientMessage::SendEncryptedDirectMessage {
            ciphertext,
            message_type,
            ..
        } = answer
        else {
            panic!("not a direct message");
        };
        let r = net.devices.get_mut(&2).unwrap();
        let plain = ready(session::decrypt_message(
            &mut r.stores,
            1,
            &ciphertext,
            message_type,
        ))
        .unwrap();
        assert!(matches!(
            crate::open_sealed(&plain),
            Some(crate::Sealed::Answer { channel_id: CH, .. })
        ));
        assert!(r.k.live_answer_wanted(CH, 1, now), "the ask stands");
    }

    // ── The pieces around it ────────────────────────────────────────────

    #[test]
    fn a_bundle_keys_no_text_channel() {
        let mut k = ChannelKeying::default();
        k.join_text(CH);
        assert_eq!(k.keyed_by_a_bundle(5, true), vec![5]);
        let older = k.keyed_by_a_bundle(5, false);
        assert!(older.contains(&5) && older.contains(&CH), "an older relay");
    }

    /// A key from someone no roster names is dropped by the older path's check, so an
    /// old frame on a live connection reciprocates nothing. The control: an older
    /// relay's roster lets it in.
    #[test]
    fn no_reciprocation_on_a_lazy_relay() {
        let mut k = ChannelKeying::default();
        k.join_text(CH);
        assert!(!k.shares_channel_with(0, CH, 2));
        k.set_members(CH, [1, 2]);
        assert!(k.shares_channel_with(0, CH, 2));
    }

    #[test]
    fn text_joined_starts_a_channel_once_and_says_when_a_gate_goes() {
        let mut net = Net::with(&[1]);
        net.devices
            .get_mut(&1)
            .unwrap()
            .k
            .forget_channel(None, 1, CH);
        let frame = |gated| ServerMessage::TextJoined {
            joined: vec![(CH, false, gated, 9)],
            refused: vec![8],
        };
        let d = net.devices.get_mut(&1).unwrap();
        let out = d.k.live_frame(&mut d.stores, 0, &frame(true), 0);
        assert_eq!(out.entered, vec![CH]);
        assert_eq!(out.emit[0].0, "text-joined");
        assert_eq!(out.emit[0].1["joined"][0]["last_post_ms"], 9);
        assert_eq!(out.emit[0].1["refused"][0], 8);
        let out = d.k.live_frame(&mut d.stores, 0, &frame(true), 0);
        assert!(out.entered.is_empty(), "a repeat does not start it over");
        let out = d.k.live_frame(&mut d.stores, 0, &frame(false), 0);
        assert_eq!(out.emit[0].0, "key-warning");
        assert_eq!(out.emit[0].1["kind"], "gate-gone");
        let out = d.k.live_frame(&mut d.stores, 0, &frame(false), 0);
        assert_eq!(out.emit.len(), 1, "said once");
    }

    #[test]
    fn a_post_reads_the_writers_facts_for_the_front_end() {
        let mut net = Net::with(&[1, 2]);
        net.post(1, "hi");
        net.pump();
        let event = net.devices[&2]
            .emitted
            .iter()
            .find(|(n, _)| *n == "channel-chat-message")
            .unwrap();
        assert_eq!(event.1["username"], "user1");
        assert_eq!(event.1["is_admin"], false);
        assert_eq!(event.1["account"][0], 1);
        assert_eq!(event.1["encrypted"], true);
    }

    #[test]
    fn a_writer_nobody_listed_is_noted_at_their_first_post_for_the_pins() {
        let mut net = Net::with(&[1]);
        let identity = crate::generate_identity_key_pair();
        net.devices
            .insert(2, Device::new(2, Some([2; 16]), identity));
        // 2 knows nobody, but a post of 1's comes
        raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        let d = net.devices.get_mut(&2).unwrap();
        let msg = d.inbox.pop_front().unwrap();
        let out = d.k.live_frame(&mut d.stores, 0, &msg, 0);
        assert_eq!(out.seen.len(), 1);
        assert_eq!(out.seen[0].user_id, 1);
        assert_eq!(out.seen[0].account, Some([1; 16]));
        raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        let d = net.devices.get_mut(&2).unwrap();
        let msg = d.inbox.pop_front().unwrap();
        let out = d.k.live_frame(&mut d.stores, 0, &msg, 0);
        assert!(out.seen.is_empty(), "once");
    }

    #[test]
    fn a_row_with_no_account_does_not_take_one_away() {
        let mut k = ChannelKeying::default();
        assert!(k.live_note_person(5, Some([1; 16])));
        assert!(!k.live_note_person(5, None), "an anonymous room's list");
        assert_eq!(k.live.people[&5], Some([1; 16]));
        assert!(
            k.live_note_person(5, Some([2; 16])),
            "another account: news"
        );
        assert!(
            !k.live_note_person(0, None),
            "nobody: a count, not a person"
        );
    }

    #[test]
    fn forgetting_a_channel_takes_what_was_held_for_it() {
        let mut net = Net::with(&[1, 2]);
        raw_post(&mut net, 2, 1, sealed_elsewhere(1));
        net.pump();
        assert!(net.devices[&2].k.live.held_bytes > 0);
        let d = net.devices.get_mut(&2).unwrap();
        d.k.forget_channel(Some(&mut d.stores), 2, CH);
        assert!(d.k.live.held.is_empty());
        assert_eq!(d.k.live.held_bytes, 0);
    }
}
