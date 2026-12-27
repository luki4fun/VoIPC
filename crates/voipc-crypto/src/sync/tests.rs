use super::*;
use crate::account::{SignedIn, Vault};
use crate::envelope::envelope;
use crate::group_key::SeatKeys;
use crate::log::{dm_conv, open_entry};
use voipc_protocol::messages::WrapOut;

const RELAY: [u8; 16] = [9; 16];

/// A stored reply reaches the front end as one: the cloud log is the
/// third way in, next to the live message and the history hand-off.
#[test]
fn a_stored_message_keeps_what_it_answers_and_its_file() {
    let file = crate::envelope::FileRef {
        hash: "a".repeat(64),
        key: "b".repeat(64),
        size: 3,
        z: false,
        name: "a.txt".into(),
        mime: None,
        w: None,
        h: None,
        dur: None,
        px: None,
    };
    let extras = crate::envelope::Extras {
        reply: Some("r1".into()),
        thread: Some("t1".into()),
        file: Some(file),
        ..crate::envelope::Extras::default()
    };
    let stored = Event::ChannelMessage {
        conv: "c:1".into(),
        sender: [1; 16],
        sender_name: "ann".into(),
        from_me: false,
        envelope: crate::envelope::envelope_with("m1", "agreed", None, &extras),
        sent_at: 10,
        server_at: 20,
        seq: 1,
    };
    let (name, payload) = stored.to_wire().unwrap();
    assert_eq!(name, "stored-channel-message");
    assert_eq!(
        (payload["reply_to"].as_str(), payload["thread"].as_str()),
        (Some("r1"), Some("t1"))
    );
    assert_eq!(payload["file"]["name"], "a.txt");
    // Where it stands when read back (1.12): the relay's filing time, beside the shown one
    assert_eq!(
        (payload["timestamp"].as_u64(), payload["server_at"].as_u64()),
        (Some(10), Some(20))
    );
    let plain = Event::Message {
        conv: "d:1".into(),
        peer: [1; 16],
        peer_name: "ann".into(),
        from_me: true,
        envelope: envelope("m2", "hi", None),
        sent_at: 10,
        server_at: 20,
        seq: 2,
    };
    let (_, plain) = plain.to_wire().unwrap();
    assert!(plain["reply_to"].is_null() && plain["file"].is_null() && plain["fwd"].is_null());
    assert_eq!(plain["server_at"].as_u64(), Some(20));
}

/// An edit, delete, reaction or pin from the stored log reaches the front
/// end as `stored-event`, never as a message: who sent it (to check they
/// may), the conversation's timer, and the earlier of the two stamps.
#[test]
fn a_stored_event_is_its_own_event_beside_stored_messages() {
    use crate::envelope::{ChatEvent, Extras};
    let ev = |event: ChatEvent, text: &str| {
        let extras = Extras {
            event: Some(event),
            ..Extras::default()
        };
        crate::envelope::envelope_with("e1", text, Some(3600), &extras)
    };
    let stored = Event::ChannelMessage {
        conv: "c:1".into(),
        sender: [1; 16],
        sender_name: "ann".into(),
        from_me: false,
        envelope: ev(
            ChatEvent::React {
                target: "m1".into(),
                emoji: "🔥".into(),
                on: true,
            },
            "",
        ),
        sent_at: 30,
        server_at: 20,
        seq: 4,
    };
    let (name, p) = stored.to_wire().unwrap();
    assert_eq!(name, "stored-event");
    assert_eq!(
        (
            p["conv"].as_str(),
            p["name"].as_str(),
            p["from_me"].as_bool()
        ),
        (Some("c:1"), Some("ann"), Some(false))
    );
    assert_eq!(p["account"], voipc_protocol::conv::hex(&[1; 16]));
    assert_eq!(
        (p["timestamp"].as_u64(), p["ttl_secs"].as_u64()),
        (Some(20), Some(3600))
    );
    assert_eq!(
        p["event"],
        serde_json::json!({ "kind": "react", "target": "m1", "emoji": "🔥", "on": true })
    );
    // A moderator's hide likewise, never a message of the channel's
    let hide = Event::ChannelMessage {
        conv: "c:1".into(),
        sender: [1; 16],
        sender_name: "ann".into(),
        from_me: false,
        envelope: ev(
            ChatEvent::Hide {
                target: "m1".into(),
                on: true,
            },
            "",
        ),
        sent_at: 30,
        server_at: 20,
        seq: 6,
    };
    let (name, p) = hide.to_wire().unwrap();
    assert_eq!(name, "stored-event");
    assert_eq!(
        p["event"],
        serde_json::json!({ "kind": "hide", "target": "m1", "on": true })
    );
    let dm = Event::Message {
        conv: "d:1".into(),
        peer: [2; 16],
        peer_name: "bob".into(),
        from_me: true,
        envelope: ev(
            ChatEvent::Edit {
                target: "m2".into(),
            },
            "better words",
        ),
        sent_at: 10,
        server_at: 20,
        seq: 5,
    };
    let (name, p) = dm.to_wire().unwrap();
    assert_eq!(name, "stored-event");
    assert_eq!(
        (p["content"].as_str(), p["event"]["kind"].as_str()),
        (Some("better words"), Some("edit"))
    );
    assert_eq!(
        (
            p["name"].as_str(),
            p["from_me"].as_bool(),
            p["timestamp"].as_u64()
        ),
        (Some("bob"), Some(true), Some(10))
    );
    // And a forwarded message is a message, with its label
    let fwd = Event::ChannelMessage {
        conv: "c:1".into(),
        sender: [1; 16],
        sender_name: "ann".into(),
        from_me: false,
        envelope: crate::envelope::envelope_with(
            "m3",
            "look",
            None,
            &Extras {
                fwd: Some(crate::envelope::Forwarded {
                    name: "cy".into(),
                    at: 7,
                    report: None,
                }),
                ..Extras::default()
            },
        ),
        sent_at: 10,
        server_at: 20,
        seq: 6,
    };
    let (name, p) = fwd.to_wire().unwrap();
    assert_eq!(
        (name, p["fwd"]["name"].as_str()),
        ("stored-channel-message", Some("cy"))
    );
}

struct Account {
    id: [u8; 16],
    identity: IdentityKeyPair,
    logkey: LogKey,
    kept: KeptKeys,
}

fn account(n: u8) -> Account {
    Account {
        id: [n; 16],
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        logkey: LogKey::generate(),
        kept: KeptKeys::generate(),
    }
}

impl Account {
    /// The relay's word for this account's keys.
    fn info(&self, name: &str) -> LogKeyInfo {
        LogKeyInfo {
            account: self.id,
            name: name.into(),
            identity: self.identity.public_key().serialize().to_vec(),
            logkey: self.logkey.public(),
            sig: self.logkey.endorse(&self.identity),
        }
    }

    /// The relay's word for this account's kept key, as it goes before `info`.
    fn kem(&self) -> KeptKemInfo {
        KeptKemInfo {
            account: self.id,
            kem: self.kept.kem_public(),
            sig: self.kept.endorse(&self.identity, &self.id),
        }
    }
}

/// `me`'s sync with cloud copies on and its log key and kept keys already in the vault,
/// so nothing waits for a vault answer.
fn sync_for(me: &Account) -> AccountSync {
    let vault = Vault::create(RELAY, "me");
    let blobs = vec![
        VaultBlob {
            version: 1,
            ..vault.seal_item(ITEM_LOGKEY, 1, &me.logkey.to_bytes())
        },
        VaultBlob {
            version: 1,
            ..vault.seal_item(ITEM_KEPT, 1, &me.kept.to_bytes())
        },
    ];
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault,
        identity: me.identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs,
    };
    let (mut s, _) = AccountSync::start(&signed, me.id, LogMemory::default(), false);
    s.prefs.cloud = true;
    s
}

fn sent<'a>(out: &'a [ClientMessage], what: &str) -> Vec<&'a AccountRequest> {
    out.iter()
        .filter_map(|m| match m {
            ClientMessage::Account(r) if format!("{r:?}").starts_with(what) => Some(r),
            _ => None,
        })
        .collect()
}

#[test]
fn an_epoch_the_relay_makes_up_for_us_is_never_written_under() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    let out = s.send_dm(bob.id, envelope("m1", "for bob only", None), 1, None);
    assert_eq!(sent(&out, "LogKeys").len(), 1);
    let (out, _) = s
        .on_reply(&AccountReply::LogKeysFound {
            keys: vec![bob.info("bob")],
        })
        .unwrap();
    assert_eq!(
        sent(&out, "WrapsFetch").len(),
        1,
        "first our own wraps, in case another device has an epoch here"
    );
    // The relay answers with a key it made, wrapped to our public log key "from us".
    let evil = epoch_key();
    let forged = wrap(&me.logkey.public(), &evil, &conv, &me.id, 7, &me.id).unwrap();
    let (out, _) = s
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: vec![WrapOut {
                owner: me.id,
                epoch: 7,
                wrapped: forged,
            }],
        })
        .unwrap();
    let Some(AccountRequest::EpochPut { epoch, wraps, .. }) =
        sent(&out, "EpochPut").first().copied()
    else {
        panic!("a fresh epoch of our own is minted: {out:?}");
    };
    assert_ne!(*epoch, 7);
    let Some(AccountRequest::LogAppend {
        epoch: used, ct, ..
    }) = sent(&out, "LogAppend").first().copied()
    else {
        panic!("the message goes out: {out:?}");
    };
    assert_eq!(used, epoch);
    assert!(
        open_entry(&evil, &conv, &me.id, *used, &me.logkey.public(), ct).is_err(),
        "the relay's key does not open it"
    );
    // Bob's wrap of the new epoch opens the entry; ours is a self-wrap.
    let to_bob = wraps.iter().find(|w| w.recipient == bob.id).unwrap();
    let k = unwrap(&bob.logkey, &to_bob.wrapped, &conv, &me.id, *epoch, &bob.id).unwrap();
    let (env, _) = open_entry(&k, &conv, &me.id, *epoch, &me.logkey.public(), ct).unwrap();
    assert_eq!(crate::envelope::open_envelope(&env).text, "for bob only");
    let to_me = wraps.iter().find(|w| w.recipient == me.id).unwrap();
    assert_eq!(
        self_unwrap(&me.logkey, &to_me.wrapped, &conv, &me.id, *epoch).unwrap(),
        k
    );
}

/// Keys as the relay answers them, to what this session asked: it learns no others.
fn keys_answer(s: &mut AccountSync, keys: Vec<LogKeyInfo>) -> (Vec<ClientMessage>, Vec<Event>) {
    let _ = s.ask_keys(keys.iter().map(|k| k.account).collect::<Vec<_>>());
    s.on_reply(&AccountReply::LogKeysFound { keys }).unwrap()
}

/// R1 F8: frames nobody asked for grew what a session holds without end.
#[test]
fn keys_and_joiners_nobody_asked_for_are_not_kept() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    s.on_reply(&AccountReply::LogKeysFound {
        keys: vec![bob.info("bob")],
    })
    .unwrap();
    assert!(s.peers.is_empty(), "never asked for");
    keys_answer(&mut s, vec![bob.info("bob")]);
    assert!(s.peers.contains_key(&bob.id), "the control");

    let joiners = |from: u32, n: u32| -> Vec<[u8; 16]> {
        (from..from + n)
            .map(|i| {
                let mut id = [0u8; 16];
                id[..4].copy_from_slice(&i.to_be_bytes());
                id[15] = 0xee;
                id
            })
            .collect()
    };
    let half = MOST_PENDING as u32 / 2;
    for (conv, from) in [("c:one", 0), ("c:two", half), ("c:three", 2 * half)] {
        s.on_reply(&AccountReply::LogPending {
            conv: conv.into(),
            joiners: joiners(from, half + 10),
        })
        .unwrap();
    }
    let held: usize = s.joiners.values().map(HashSet::len).sum();
    assert_eq!(held, MOST_PENDING, "across every log");
    assert!(s.pending_seen.len() <= MOST_PENDING);
}

#[test]
fn a_direct_message_only_comes_from_its_two_parties() {
    let (me, bob, carol) = (account(1), account(2), account(3));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    keys_answer(&mut s, vec![bob.info("bob"), carol.info("carol")]);
    let page = |s: &mut AccountSync, owner: &Account, epoch: u32, seq: i64, text: &str| {
        let k = epoch_key();
        let wrapped = wrap(&me.logkey.public(), &k, &conv, &owner.id, epoch, &me.id).unwrap();
        s.on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: vec![WrapOut {
                owner: owner.id,
                epoch,
                wrapped,
            }],
        })
        .unwrap();
        let ct = seal_entry(
            &k,
            &conv,
            &owner.id,
            epoch,
            &owner.logkey,
            &envelope(text, text, None),
            1,
        );
        let entries = vec![LogEntry {
            seq,
            sender: owner.id,
            epoch,
            server_at: 1,
            ct,
        }];
        s.on_reply(&AccountReply::LogPage {
            conv: conv.clone(),
            entries,
            more: false,
            owed: Vec::new(),
        })
        .unwrap()
        .1
    };
    // Carol (an account the relay made) signs an entry and files it between bob and us.
    let events = page(&mut s, &carol, 5, 1, "carol posing as bob");
    assert!(
        !events.iter().any(|e| matches!(e, Event::Message { .. })),
        "{events:?}"
    );
    let events = page(&mut s, &bob, 6, 2, "really bob");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Message { peer, from_me: false, .. } if *peer == bob.id)),
        "{events:?}"
    );
}

/// `me`'s sync with cloud copies off: what most accounts have.
fn sync_without_copies(me: &Account) -> AccountSync {
    let mut s = sync_for(me);
    s.prefs.cloud = false;
    s
}

#[test]
fn a_plain_dm_is_still_not_kept_with_cloud_off() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_without_copies(&me);
    assert!(s
        .send_dm(bob.id, envelope("m", "hello", None), 1, None)
        .is_empty());
    assert!(s.outbox.is_empty(), "nothing waits to go out either");
}

#[test]
fn a_marked_report_is_kept_once_with_cloud_copies_off() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_without_copies(&me);
    let out = s.keep_dm(bob.id, envelope("r1", "report", None), 1, None);
    assert_eq!(sent(&out, "LogKeys").len(), 1);
    let (out, _) = s
        .on_reply(&AccountReply::LogKeysFound {
            keys: vec![bob.info("bob")],
        })
        .unwrap();
    assert_eq!(sent(&out, "WrapsFetch").len(), 1);
    let conv = dm_conv(&me.id, &bob.id);
    let (out, _) = s
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: Vec::new(),
        })
        .unwrap();
    assert_eq!(sent(&out, "LogAppend").len(), 1);
    assert_eq!(sent(&out, "EpochPut").len(), 1);
    // That one message: cloud copies are still off for the next
    assert!(!s.prefs.cloud);
    assert!(s
        .send_dm(bob.id, envelope("m", "hello", None), 2, None)
        .is_empty());
    // Nor to ourselves, as for any copy
    assert!(s
        .keep_dm(me.id, envelope("x", "me", None), 3, None)
        .is_empty());
}

#[test]
fn a_kept_report_reaches_a_moderator_with_cloud_off() {
    let (carla, bob) = (account(1), account(2));
    let conv = dm_conv(&carla.id, &bob.id);
    let mut reporter = sync_without_copies(&carla);
    reporter.keep_dm(bob.id, envelope("r1", "report", None), 1, None);
    reporter
        .on_reply(&AccountReply::LogKeysFound {
            keys: vec![bob.info("bob")],
        })
        .unwrap();
    let (out, _) = reporter
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: Vec::new(),
        })
        .unwrap();
    let Some(AccountRequest::EpochPut { epoch, wraps, .. }) =
        sent(&out, "EpochPut").first().copied()
    else {
        panic!("an epoch is minted: {out:?}");
    };
    let Some(AccountRequest::LogAppend { ct, .. }) = sent(&out, "LogAppend").first().copied()
    else {
        panic!("the report goes out: {out:?}");
    };
    let to_bob = wraps.iter().find(|w| w.recipient == bob.id).unwrap();

    // bob signs in with copies off: the index is read all the same
    let mut moderator = sync_without_copies(&bob);
    let (out, _) = moderator
        .on_reply(&AccountReply::LogConvs {
            convs: vec![(conv.clone(), 1)],
        })
        .unwrap();
    assert_eq!(sent(&out, "LogKeys").len(), 1, "{out:?}");
    assert_eq!(sent(&out, "WrapsFetch").len(), 1, "{out:?}");
    moderator
        .on_reply(&AccountReply::LogKeysFound {
            keys: vec![carla.info("carla")],
        })
        .unwrap();
    moderator
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: vec![WrapOut {
                owner: carla.id,
                epoch: *epoch,
                wrapped: to_bob.wrapped.clone(),
            }],
        })
        .unwrap();
    let (_, events) = moderator
        .on_reply(&AccountReply::LogPage {
            conv: conv.clone(),
            entries: vec![LogEntry {
                seq: 1,
                sender: carla.id,
                epoch: *epoch,
                server_at: 1,
                ct: ct.clone(),
            }],
            more: false,
            owed: Vec::new(),
        })
        .unwrap();
    assert!(
        events.iter().any(
            |e| matches!(e, Event::Message { peer, from_me: false, envelope, .. }
                if *peer == carla.id && crate::envelope::open_envelope(envelope).text == "report")
        ),
        "{events:?}"
    );
}

/// DEV-6: the relay asks for a new key in a DM as in a channel (its other person was reclaimed,
/// and never got ours), and the message it refused was lost. The key this connection knew of
/// theirs is the old one, so it is asked for afresh.
#[test]
fn a_dm_refused_for_its_key_goes_again_under_a_new_one() {
    let (me, mut bob) = (account(1), account(2));
    let conv = dm_conv(&me.id, &bob.id);
    let mut s = sync_for(&me);
    s.send_dm(bob.id, envelope("m1", "hello again", None), 1, None);
    keys_answer(&mut s, vec![bob.info("bob")]);
    let (first, _) = s
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: Vec::new(),
        })
        .unwrap();
    // The epoch it went under, and what bob makes of it
    let read = |bob: &Account, out: &[ClientMessage]| {
        let Some(AccountRequest::EpochPut { epoch, wraps, .. }) =
            sent(out, "EpochPut").first().copied()
        else {
            panic!("a new key: {out:?}");
        };
        let Some(AccountRequest::LogAppend {
            epoch: under, ct, ..
        }) = sent(out, "LogAppend").first().copied()
        else {
            panic!("the message under it: {out:?}");
        };
        assert_eq!(epoch, under);
        let to_bob = wraps.iter().find(|w| w.recipient == bob.id).unwrap();
        let key = crate::log::unwrap(&bob.logkey, &to_bob.wrapped, &conv, &me.id, *epoch, &bob.id);
        let mine = me.logkey.public();
        let (envelope, _) = open_entry(&key.unwrap(), &conv, &me.id, *epoch, &mine, ct).unwrap();
        (*epoch, crate::envelope::open_envelope(&envelope).text)
    };
    let (old, _) = read(&bob, &first);
    // Reclaimed, and opened anew
    bob.logkey = LogKey::generate();
    let rekey = AccountReply::LogRekey { conv: conv.clone() };
    let (asked, _) = s.on_reply(&rekey).unwrap();
    assert!(sent(&asked, "EpochPut").is_empty(), "to the old key");
    assert_eq!(sent(&asked, "LogKeys").len(), 1);
    let found = AccountReply::LogKeysFound {
        keys: vec![bob.info("bob")],
    };
    let (again, _) = s.on_reply(&found).unwrap();
    let (new, text) = read(&bob, &again);
    assert_ne!(old, new);
    assert_eq!(text, "hello again");
    // And it settles: what comes next goes under the new key
    s.on_reply(&AccountReply::LogAppended {
        conv: conv.clone(),
        seq: 1,
        server_at: 1,
    })
    .unwrap();
    let out = s.send_dm(bob.id, envelope("m2", "and more", None), 2, None);
    assert!(sent(&out, "EpochPut").is_empty(), "{out:?}");
    assert_eq!(sent(&out, "LogAppend").len(), 1);
}

/// Two messages under the refused key: their log key is asked for once, and both go.
#[test]
fn two_dms_refused_for_their_key_ask_for_it_once() {
    let (me, mut bob) = (account(1), account(2));
    let conv = dm_conv(&me.id, &bob.id);
    let mut s = sync_for(&me);
    s.send_dm(bob.id, envelope("m1", "one", None), 1, None);
    keys_answer(&mut s, vec![bob.info("bob")]);
    s.on_reply(&AccountReply::Wraps {
        conv: conv.clone(),
        wraps: Vec::new(),
    })
    .unwrap();
    s.send_dm(bob.id, envelope("m2", "two", None), 2, None);
    bob.logkey = LogKey::generate();
    let rekey = AccountReply::LogRekey { conv: conv.clone() };
    let mut out = s.on_reply(&rekey).unwrap().0;
    out.extend(s.on_reply(&rekey).unwrap().0);
    assert_eq!(sent(&out, "LogKeys").len(), 1, "{out:?}");
    assert!(sent(&out, "LogAppend").is_empty());
    let found = AccountReply::LogKeysFound {
        keys: vec![bob.info("bob")],
    };
    let (out, _) = s.on_reply(&found).unwrap();
    assert_eq!(sent(&out, "EpochPut").len(), 1);
    assert_eq!(sent(&out, "LogAppend").len(), 2);
}

/// Whoever has the account now holds none of what the old one was given, so the next message
/// goes under a new key, not only to a new one.
#[test]
fn a_dm_to_a_changed_identity_starts_a_new_key() {
    let (me, bob) = (account(1), account(2));
    let conv = dm_conv(&me.id, &bob.id);
    let mut s = sync_for(&me);
    s.send_dm(bob.id, envelope("m1", "before", None), 1, None);
    keys_answer(&mut s, vec![bob.info("bob")]);
    let wraps = AccountReply::Wraps {
        conv: conv.clone(),
        wraps: Vec::new(),
    };
    let (first, _) = s.on_reply(&wraps).unwrap();
    assert_eq!(sent(&first, "EpochPut").len(), 1);
    let anew = Account {
        id: bob.id,
        ..account(3)
    };
    let (check, _) = s.check_peer(&bob.id, "bob", &anew.identity.public_key().serialize());
    assert!(check.warns());
    let out = s.send_dm(bob.id, envelope("m2", "after", None), 2, None);
    assert!(sent(&out, "LogAppend").is_empty(), "{out:?}");
    let (out, _) = keys_answer(&mut s, vec![anew.info("bob")]);
    assert_eq!(sent(&out, "EpochPut").len(), 1, "{out:?}");
    assert_eq!(sent(&out, "LogAppend").len(), 1);
}

#[test]
fn a_new_log_key_is_published_only_once_the_vault_keeps_it() {
    let me = account(1);
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault: Vault::create(RELAY, "me"),
        identity: me.identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    let (mut s, first) = AccountSync::start(&signed, me.id, LogMemory::default(), false);
    assert!(
        sent(&first, "LogKeyPublish").is_empty(),
        "not before the vault answers"
    );
    // The log key, and the kept keys made beside it (RV r-attackers:2721)
    let puts: Vec<&str> = sent(&first, "VaultPut")
        .into_iter()
        .filter_map(|r| match r {
            AccountRequest::VaultPut { k, .. } => Some(k.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(puts, [ITEM_LOGKEY, ITEM_KEPT]);
    s.prefs.cloud = true;
    // Nothing is sealed with a key the vault may not keep.
    let out = s.send_dm([2; 16], envelope("m", "waits", None), 1, None);
    assert!(out.is_empty(), "{out:?}");
    // Another device's key won the vault meanwhile: that one is published.
    let other = LogKey::generate();
    let theirs = VaultBlob {
        version: 3,
        ..signed.vault.seal_item(ITEM_LOGKEY, 1, &other.to_bytes())
    };
    let (out, _) = s
        .on_reply(&AccountReply::VaultConflict {
            k: ITEM_LOGKEY.into(),
            blob: Some(theirs),
        })
        .unwrap();
    let Some(AccountRequest::LogKeyPublish { logkey, .. }) =
        sent(&out, "LogKeyPublish").first().copied()
    else {
        panic!("published: {out:?}");
    };
    assert_eq!(*logkey, other.public());
    assert_eq!(
        sent(&out, "LogKeys").len(),
        1,
        "and the waiting message goes on"
    );
}

/// Whichever conversations `out` asks the wraps of.
fn wraps_asked(out: &[ClientMessage]) -> Vec<String> {
    sent(out, "WrapsFetch")
        .iter()
        .filter_map(|r| match r {
            AccountRequest::WrapsFetch { conv } => Some(conv.clone()),
            _ => None,
        })
        .collect()
}

fn slow_down(request: &str) -> AccountReply {
    AccountReply::Error {
        request: request.into(),
        reason: "Too many requests at once; slow down.".into(),
    }
}

/// A sign-in with `n` conversations to read, the keys of their other
/// parties in: returns the conversations in the order the relay listed them.
fn with_convs(s: &mut AccountSync, me: &Account, n: u8) -> (Vec<String>, Vec<ClientMessage>) {
    let peers: Vec<Account> = (0..n).map(|i| account(10 + i)).collect();
    let convs: Vec<String> = peers.iter().map(|p| dm_conv(&me.id, &p.id)).collect();
    let (out, _) = s
        .on_reply(&AccountReply::LogConvs {
            convs: convs.iter().map(|c| (c.clone(), 9)).collect(),
        })
        .unwrap();
    assert_eq!(
        sent(&out, "LogKeys").len(),
        1,
        "one ask for every peer: {out:?}"
    );
    s.on_reply(&AccountReply::LogKeysFound {
        keys: peers.iter().map(|p| p.info("peer")).collect(),
    })
    .unwrap();
    (convs, out)
}

fn empty_wraps(conv: &str) -> AccountReply {
    AccountReply::Wraps {
        conv: conv.into(),
        wraps: Vec::new(),
    }
}

fn empty_page(conv: &str) -> AccountReply {
    AccountReply::LogPage {
        conv: conv.into(),
        entries: Vec::new(),
        more: false,
        owed: Vec::new(),
    }
}

/// A reload forgets the cursors in the browser: the conversation comes back
/// from the newest entries, not from a year ago and not from nowhere.
#[test]
fn a_first_read_starts_at_the_newest_entries_and_a_cursor_past_itself() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    keys_answer(&mut s, vec![bob.info("bob")]);
    let (out, _) = s
        .on_reply(&AccountReply::LogConvs {
            convs: vec![(conv.clone(), 9)],
        })
        .unwrap();
    assert_eq!(wraps_asked(&out), vec![conv.clone()]);
    let (out, _) = s.on_reply(&empty_wraps(&conv)).unwrap();
    assert!(
        matches!(
            sent(&out, "LogFetch")[..],
            [AccountRequest::LogFetch { after: -500, .. }]
        ),
        "{out:?}"
    );
    s.on_reply(&empty_page(&conv)).unwrap();
    s.cursors.insert(conv.clone(), 7);
    s.wraps_known.remove(&conv);
    let (out, _) = s
        .on_reply(&AccountReply::LogNews { conv: conv.clone() })
        .unwrap();
    assert_eq!(wraps_asked(&out), vec![conv.clone()]);
    let (out, _) = s.on_reply(&empty_wraps(&conv)).unwrap();
    assert!(
        matches!(
            sent(&out, "LogFetch")[..],
            [AccountRequest::LogFetch { after: 7, .. }]
        ),
        "{out:?}"
    );
}

#[test]
fn conversations_are_read_one_at_a_time() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (convs, out) = with_convs(&mut s, &me, 3);
    assert_eq!(wraps_asked(&out), vec![convs[0].clone()]);
    s.on_reply(&empty_wraps(&convs[0])).unwrap();
    let (out, _) = s.on_reply(&empty_page(&convs[0])).unwrap();
    assert_eq!(
        wraps_asked(&out),
        vec![convs[1].clone()],
        "the next one, once"
    );
}

/// Over the relay's budget: no "not kept" toast, and the read goes on.
#[test]
fn a_read_refused_for_now_goes_on_at_the_next_tick() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (convs, _) = with_convs(&mut s, &me, 2);
    let (out, events) = s.on_reply(&slow_down("WrapsFetch")).unwrap();
    assert!(out.is_empty(), "the queue waits: {out:?}");
    assert!(events.is_empty(), "nothing to tell anybody: {events:?}");
    let (out, _) = s.tick();
    assert_eq!(
        wraps_asked(&out),
        vec![convs[0].clone()],
        "from the same one"
    );
}

#[test]
fn a_refused_index_is_asked_again() {
    let me = account(1);
    let mut s = sync_for(&me);
    s.on_reply(&slow_down("LogIndex")).unwrap();
    assert_eq!(sent(&s.tick().0, "LogIndex").len(), 1);
}

#[test]
fn refused_keys_are_asked_again() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    let (out, _) = s
        .on_reply(&AccountReply::LogConvs {
            convs: vec![(conv.clone(), 9)],
        })
        .unwrap();
    assert_eq!(sent(&out, "LogKeys").len(), 1);
    s.on_reply(&slow_down("LogKeys")).unwrap();
    // The read reaches its wraps, asks once more, and now waits on the keys
    let (out, _) = s.on_reply(&empty_wraps(&conv)).unwrap();
    assert_eq!(sent(&out, "LogKeys").len(), 1);
    s.on_reply(&slow_down("LogKeys")).unwrap();
    let (out, _) = s.tick();
    assert_eq!(sent(&out, "LogKeys").len(), 1, "{out:?}");
}

/// The relay drops a reply on a full queue, and logs a database error:
/// neither may stop every read after it for the rest of the session.
#[test]
fn a_reply_that_never_comes_does_not_stop_the_reads() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (convs, _) = with_convs(&mut s, &me, 2);
    s.on_reply(&AccountReply::LogConvs { convs: Vec::new() })
        .unwrap();
    assert!(wraps_asked(&s.tick().0).is_empty());
    assert!(wraps_asked(&s.tick().0).is_empty());
    assert_eq!(wraps_asked(&s.tick().0), vec![convs[0].clone()]);
}

#[test]
fn a_read_refused_for_good_moves_on_and_says_so() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (convs, _) = with_convs(&mut s, &me, 2);
    let (out, events) = s
        .on_reply(&AccountReply::Error {
            request: "WrapsFetch".into(),
            reason: "not a conversation of yours".into(),
        })
        .unwrap();
    assert_eq!(wraps_asked(&out), vec![convs[1].clone()]);
    assert!(
        events.iter().any(|e| matches!(e, Event::NotRead { .. })),
        "{events:?}"
    );
}

/// A pseudonym's refusal of a kept copy has nothing to do with a read.
#[test]
fn a_refused_append_ends_no_read() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (convs, _) = with_convs(&mut s, &me, 2);
    let (out, events) = s
        .on_reply(&AccountReply::Error {
            request: "LogAppend".into(),
            reason: "nothing is kept while you write under a pseudonym.".into(),
        })
        .unwrap();
    assert!(wraps_asked(&out).is_empty(), "{out:?}");
    assert!(
        events.iter().any(|e| matches!(e, Event::NotKept { .. })),
        "{events:?}"
    );
    let (out, _) = s.on_reply(&empty_wraps(&convs[0])).unwrap();
    assert_eq!(
        sent(&out, "LogFetch").len(),
        1,
        "the read still runs: {out:?}"
    );
}

/// A message is news now, and a burst of them is one more read.
#[test]
fn news_during_a_read_reads_again_once() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    keys_answer(&mut s, vec![bob.info("bob")]);
    let news = AccountReply::LogNews { conv: conv.clone() };
    assert_eq!(
        wraps_asked(&s.on_reply(&news).unwrap().0),
        vec![conv.clone()]
    );
    assert!(wraps_asked(&s.on_reply(&news).unwrap().0).is_empty());
    assert!(wraps_asked(&s.on_reply(&news).unwrap().0).is_empty());
    s.on_reply(&empty_wraps(&conv)).unwrap();
    let (out, _) = s.on_reply(&empty_page(&conv)).unwrap();
    assert_eq!(wraps_asked(&out), vec![conv.clone()]);
    s.on_reply(&empty_wraps(&conv)).unwrap();
    let (out, _) = s.on_reply(&empty_page(&conv)).unwrap();
    assert!(
        wraps_asked(&out).is_empty(),
        "and that is the end of it: {out:?}"
    );
}

/// Reading a long history back must not hold up what is written meanwhile.
#[test]
fn a_message_sent_during_a_read_is_kept() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let (convs, _) = with_convs(&mut s, &me, 2);
    let mine = dm_conv(&me.id, &bob.id);
    let out = s.send_dm(bob.id, envelope("m1", "hello", None), 1, None);
    assert_eq!(sent(&out, "LogKeys").len(), 1);
    let (out, _) = s
        .on_reply(&AccountReply::LogKeysFound {
            keys: vec![bob.info("bob")],
        })
        .unwrap();
    assert_eq!(
        wraps_asked(&out),
        vec![mine.clone()],
        "its own, past the queue"
    );
    // Answers come in order: the running read's first
    s.on_reply(&empty_wraps(&convs[0])).unwrap();
    let (out, _) = s.on_reply(&empty_wraps(&mine)).unwrap();
    assert_eq!(sent(&out, "LogAppend").len(), 1, "{out:?}");
}

/// A key they told us of while the read was on its way: its entry waits
/// for the second read instead of being passed over for good.
#[test]
fn an_entry_under_a_key_that_is_on_its_way_waits_for_it() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    keys_answer(&mut s, vec![bob.info("bob")]);
    let news = AccountReply::LogNews { conv: conv.clone() };
    s.on_reply(&news).unwrap();
    s.on_reply(&empty_wraps(&conv)).unwrap();
    s.on_reply(&news).unwrap();
    let k = epoch_key();
    let ct = seal_entry(
        &k,
        &conv,
        &bob.id,
        5,
        &bob.logkey,
        &envelope("m", "first words", None),
        1,
    );
    let (_, events) = s
        .on_reply(&AccountReply::LogPage {
            conv: conv.clone(),
            entries: vec![LogEntry {
                seq: 8,
                sender: bob.id,
                epoch: 5,
                server_at: 1,
                ct,
            }],
            more: false,
            owed: Vec::new(),
        })
        .unwrap();
    assert!(events.is_empty(), "{events:?}");
    let wrapped = wrap(&me.logkey.public(), &k, &conv, &bob.id, 5, &me.id).unwrap();
    let (_, events) = s
        .on_reply(&AccountReply::Wraps {
            conv: conv.clone(),
            wraps: vec![WrapOut {
                owner: bob.id,
                epoch: 5,
                wrapped,
            }],
        })
        .unwrap();
    assert!(
        events.iter().any(|e| matches!(e, Event::Message { .. })),
        "{events:?}"
    );
}

/// The keys a read waits for arrive some other way while their own ask
/// was refused: no answer is coming, and the queue must not wait for one.
#[test]
fn keys_learned_another_way_do_not_stop_the_reads() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = dm_conv(&me.id, &bob.id);
    s.on_reply(&AccountReply::LogConvs {
        convs: vec![(conv.clone(), 9)],
    })
    .unwrap();
    s.on_reply(&slow_down("LogKeys")).unwrap();
    s.on_reply(&empty_wraps(&conv)).unwrap();
    s.on_reply(&slow_down("LogKeys")).unwrap();
    s.on_reply(&AccountReply::LogMembersFound {
        conv: "c:1".into(),
        members: vec![bob.info("bob")],
    })
    .unwrap();
    let (out, _) = s.tick();
    assert_eq!(sent(&out, "LogFetch").len(), 1, "{out:?}");
}

/// A reply the relay dropped says nothing about the accounts it named.
#[test]
fn a_lost_answer_about_keys_distrusts_nobody() {
    let me = account(1);
    let mut s = sync_for(&me);
    let peers: Vec<Account> = (0..70).map(|i| account(10 + i)).collect();
    let (first, second) = peers.split_at(64);
    s.ask_keys(peers.iter().map(|p| p.id));
    // The first ask's answer never comes
    s.on_reply(&AccountReply::LogKeysFound {
        keys: second.iter().map(|p| p.info("peer")).collect(),
    })
    .unwrap();
    assert!(first.iter().all(|p| !s.distrusted.contains(&p.id)));
    assert_eq!(
        sent(&s.ask_keys(first.iter().map(|p| p.id)), "LogKeys").len(),
        1,
        "and they can be asked again"
    );
    // Whereas an answer that lacks one means the relay has none for it
    s.on_reply(&AccountReply::LogKeysFound {
        keys: first[1..].iter().map(|p| p.info("peer")).collect(),
    })
    .unwrap();
    assert!(s.distrusted.contains(&first[0].id));
}

/// An empty answer names no ask, so the one in front may just have lost its own. Whoever is
/// judged here gets rows that open nothing, and hears nothing of it.
#[test]
fn an_empty_answer_judges_nobody_until_it_comes_twice() {
    let me = account(1);
    let mut s = sync_for(&me);
    let (bob, cat, dee) = (account(2), account(3), account(4));
    s.ask_keys([bob.id]);
    s.ask_keys([cat.id]);
    // Bob's answer never comes, and cat's is empty
    let (out, _) = s
        .on_reply(&AccountReply::LogKeysFound { keys: Vec::new() })
        .unwrap();
    assert!(!s.distrusted.contains(&bob.id), "bob was only unlucky");
    assert_eq!(sent(&out, "LogKeys").len(), 1, "and is asked for again");
    s.on_reply(&AccountReply::LogKeysFound {
        keys: vec![bob.info("bob")],
    })
    .unwrap();
    assert!(s.peers.contains_key(&bob.id));
    assert!(!s.distrusted.contains(&bob.id));

    // Whereas someone with truly no key is found out at the second
    s.ask_keys([dee.id]);
    for _ in 0..2 {
        s.on_reply(&AccountReply::LogKeysFound { keys: Vec::new() })
            .unwrap();
    }
    assert!(s.distrusted.contains(&dee.id));
}

/// Refused for good: what waits for that conversation is let go, so it is
/// not asked for and told about again every couple of seconds.
#[test]
fn what_waits_for_a_refused_conversation_does_not_ask_again() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let conv = "c:gone".to_string();
    s.joined.insert(conv.clone());
    s.on_reply(&AccountReply::LogPending {
        conv: conv.clone(),
        joiners: vec![bob.id],
    })
    .unwrap();
    keys_answer(&mut s, vec![bob.info("bob")]);
    assert_eq!(s.fetch_asks.len(), 1, "the wraps its answer needs");
    s.on_reply(&AccountReply::Error {
        request: "WrapsFetch".into(),
        reason: "not a conversation of yours".into(),
    })
    .unwrap();
    s.on_reply(&AccountReply::LogConvs { convs: Vec::new() })
        .unwrap();
    for _ in 0..4 {
        let (out, events) = s.tick();
        assert!(out.is_empty() && events.is_empty(), "{out:?} {events:?}");
    }
}

#[test]
fn a_channel_left_during_a_read_is_asked_for_no_more() {
    let me = account(1);
    let mut s = sync_for(&me);
    let conv = "c:1".to_string();
    s.on_reply(&AccountReply::LogJoined { conv: conv.clone() })
        .unwrap();
    s.on_reply(&empty_wraps(&conv)).unwrap();
    s.leave(&conv, false);
    let (out, _) = s
        .on_reply(&AccountReply::LogPage {
            conv: conv.clone(),
            entries: Vec::new(),
            more: true,
            owed: Vec::new(),
        })
        .unwrap();
    assert!(sent(&out, "LogFetch").is_empty(), "{out:?}");
}

/// A refused copy must not be reported as kept (`AccountSession::kept_for`).
#[test]
fn a_refused_copy_is_remembered_until_one_is_kept() {
    let me = account(1);
    let mut s = sync_for(&me);
    assert!(!s.copy_refused());
    s.on_reply(&AccountReply::Error {
        request: "LogAppend".into(),
        reason: "nothing is kept while you write under a pseudonym.".into(),
    })
    .unwrap();
    assert!(s.copy_refused());
    s.on_reply(&AccountReply::LogAppended {
        conv: "d:1".into(),
        seq: 3,
        server_at: 1,
    })
    .unwrap();
    assert!(!s.copy_refused());
}

#[test]
fn refused_members_are_asked_again() {
    let me = account(1);
    let mut s = sync_for(&me);
    s.prefs.cloud = true;
    s.joined.insert("c:1".into());
    let out = s.send_channel("c:1", envelope("m", "hello", None), 1, None);
    assert_eq!(sent(&out, "LogMembers").len(), 1);
    let (_, events) = s.on_reply(&slow_down("LogMembers")).unwrap();
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(sent(&s.tick().0, "LogMembers").len(), 1);
}

/// `me` signed in with `pins` as the vault holds them, and this device's memory.
fn start_with(
    me: &Account,
    dek: [u8; 32],
    pins: Option<VaultBlob>,
    memory: LogMemory,
) -> (AccountSync, SignedIn) {
    let vault = Vault::from_dek(RELAY, "me", dek);
    let mut blobs = vec![VaultBlob {
        version: 1,
        ..vault.seal_item(ITEM_LOGKEY, 1, &me.logkey.to_bytes())
    }];
    blobs.extend(pins);
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault,
        identity: me.identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs,
    };
    let (s, _) = AccountSync::start(&signed, me.id, memory, false);
    (s, signed)
}

/// The problems the first reply hands over.
fn problems(s: &mut AccountSync) -> Vec<(&'static str, &'static str)> {
    let (_, events) = s
        .on_reply(&AccountReply::LogConvs { convs: Vec::new() })
        .unwrap();
    events
        .into_iter()
        .filter_map(|e| {
            if let Event::VaultProblem { item, problem } = e {
                Some((item, problem))
            } else {
                None
            }
        })
        .collect()
}

/// H2-01: pins this device cannot read, or an older copy than it saw, or
/// none where it saw some, are never saved over (that would turn off every
/// pin, for every device), and the person is told.
#[test]
fn vault_pins_it_cannot_trust_are_reported_and_never_saved_over() {
    let me = account(1);
    let peer = account(2);
    let key = peer.identity.public_key().serialize();
    let vault = Vault::create(RELAY, "me");

    // Damaged: the relay flipped a byte
    let mut damaged = VaultBlob {
        version: 4,
        ..vault.seal_item(ITEM_PINS, 3, &Pins::default().to_bytes())
    };
    let last = damaged.v.len() - 1;
    damaged.v[last] ^= 1;
    let (mut s, _) = start_with(&me, vault.dek(), Some(damaged), LogMemory::default());
    assert_eq!(problems(&mut s), vec![(ITEM_PINS, "unreadable")]);
    let (_, out) = s.check_peer(&peer.id, "bob", &key);
    assert!(
        sent(&out, "VaultPut").is_empty(),
        "saved over pins it could not read: {out:?}"
    );

    // Older than this device saw (the relay handed back an old copy)
    let old = VaultBlob {
        version: 2,
        ..vault.seal_item(ITEM_PINS, 1, &Pins::default().to_bytes())
    };
    let seen = LogMemory {
        vault_gens: [(ITEM_PINS.to_string(), 5)].into(),
        ..Default::default()
    };
    let (mut s, _) = start_with(&me, vault.dek(), Some(old), seen.clone());
    assert_eq!(problems(&mut s), vec![(ITEM_PINS, "older")]);
    assert!(sent(&s.check_peer(&peer.id, "bob", &key).1, "VaultPut").is_empty());

    // None at all, where this device saw some
    let (mut s, _) = start_with(&me, vault.dek(), None, seen);
    assert_eq!(problems(&mut s), vec![(ITEM_PINS, "missing")]);
    assert!(sent(&s.check_peer(&peer.id, "bob", &key).1, "VaultPut").is_empty());

    // A first device with no pins yet saves them, and remembers the
    // generation once the vault confirms it
    let (mut s, _) = start_with(&me, vault.dek(), None, LogMemory::default());
    assert!(problems(&mut s).is_empty());
    let (_, out) = s.check_peer(&peer.id, "bob", &key);
    assert_eq!(sent(&out, "VaultPut").len(), 1);
    s.on_reply(&AccountReply::VaultStored {
        k: ITEM_PINS.into(),
        version: 1,
    })
    .unwrap();
    assert_eq!(s.memory().vault_gens.get(ITEM_PINS), Some(&1));
    assert!(s.take_memory_changed());
}

/// H2-08: a conflict copy that pins someone to another key is not adopted
/// silently.
#[test]
fn a_merged_pin_that_disagrees_is_reported() {
    let me = account(1);
    let peer = account(2);
    let (mut s, signed) = start_with(&me, [7; 32], None, LogMemory::default());
    problems(&mut s);
    s.check_peer(&peer.id, "bob", &peer.identity.public_key().serialize());
    let mut theirs = Pins::default();
    theirs.check(
        &peer.id,
        "bob",
        &account(3).identity.public_key().serialize(),
    );
    let blob = VaultBlob {
        version: 2,
        ..Vault::from_dek(RELAY, "me", signed.vault.dek()).seal_item(
            ITEM_PINS,
            1,
            &theirs.to_bytes(),
        )
    };
    let (_, events) = s
        .on_reply(&AccountReply::VaultConflict {
            k: ITEM_PINS.into(),
            blob: Some(blob),
        })
        .unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::IdentityChanged { account, .. } if *account == peer.id)),
        "{events:?}"
    );
}

impl Blocks {
    fn from_entries(entries: &[(String, String)]) -> Blocks {
        let mut b = Blocks::default();
        for (key, label) in entries {
            b.set(key, label, true).unwrap();
        }
        b
    }
}

/// `me` signed in with these vault items, sealed as an earlier save left them.
fn start_with_items(
    me: &Account,
    items: &[(&str, u64, Vec<u8>)],
    memory: LogMemory,
) -> (AccountSync, Vault) {
    let vault = Vault::create(RELAY, "me");
    let mut blobs = vec![VaultBlob {
        version: 1,
        ..vault.seal_item(ITEM_LOGKEY, 1, &me.logkey.to_bytes())
    }];
    for (k, gen, payload) in items {
        blobs.push(VaultBlob {
            version: 1,
            ..vault.seal_item(k, *gen, payload)
        });
    }
    let dek = vault.dek();
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault,
        identity: me.identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs,
    };
    let (s, _) = AccountSync::start(&signed, me.id, memory, false);
    (s, Vault::from_dek(RELAY, "me", dek))
}

/// The one `VaultPut` of `out`.
fn put_of(out: &[ClientMessage]) -> (&str, &[u8]) {
    match &sent(out, "VaultPut")[..] {
        [AccountRequest::VaultPut { k, v, .. }] => (k.as_str(), v.as_slice()),
        other => panic!("not one VaultPut: {other:?}"),
    }
}

const BOB: [u8; 16] = [0xb0; 16];

fn bob_key() -> String {
    format!("a:{}", voipc_protocol::conv::hex(&BOB))
}

fn blocks_of(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(k, l)| (k.to_string(), l.to_string()))
        .collect()
}

#[test]
fn a_blocked_list_survives_saving_and_signing_in_again() {
    let me = account(1);
    let (mut s, vault) = start_with_items(&me, &[], LogMemory::default());
    let out = s.set_block(&bob_key(), "bob", true).unwrap();
    assert_eq!(put_of(&out).0, ITEM_BLOCKS);
    assert!(
        s.set_block("g:eve#0001", "Eve#0001", true)
            .unwrap()
            .is_empty(),
        "one write at a time"
    );
    let (out, _) = s
        .on_reply(&AccountReply::VaultStored {
            k: ITEM_BLOCKS.into(),
            version: 2,
        })
        .unwrap();
    let (k, v) = put_of(&out);
    let saved = VaultBlob {
        k: k.to_string(),
        v: v.to_vec(),
        version: 3,
    };
    let item = vault.open_item(&[saved], ITEM_BLOCKS).unwrap();
    assert_eq!(item.gen, 2, "each save counts");

    // The next sign-in, on any device of the account
    let want = blocks_of(&[(&bob_key(), "bob"), ("g:eve#0001", "Eve#0001")]);
    let (mut s, _) = start_with_items(
        &me,
        &[(ITEM_BLOCKS, item.gen, item.payload)],
        LogMemory::default(),
    );
    assert_eq!(s.blocks(), want, "a guest as written, keyed in lower case");

    // An unblock is a save too, and no change is no write
    let out = s.set_block(&bob_key(), "bob", false).unwrap();
    assert_eq!(put_of(&out).0, ITEM_BLOCKS);
    assert_eq!(s.blocks(), blocks_of(&[("g:eve#0001", "Eve#0001")]));
    assert!(s.set_block(&bob_key(), "bob", false).unwrap().is_empty());
}

/// Why this is an item of its own: `Prefs` is positional, and a field added
/// to it would turn every account's two saved bytes "unreadable" and read-only.
#[test]
fn saved_prefs_still_open_beside_a_blocked_list() {
    let me = account(1);
    let list = Blocks::from_entries(&blocks_of(&[(&bob_key(), "bob")])).to_padded();
    let (mut s, _) = start_with_items(
        &me,
        &[(ITEM_PREFS, 1, vec![1, 1]), (ITEM_BLOCKS, 1, list)],
        LogMemory::default(),
    );
    assert_eq!(
        s.prefs(),
        Prefs {
            cloud: true,
            asked: true
        }
    );
    assert_eq!(s.blocks().len(), 1);
    assert!(problems(&mut s).is_empty(), "nothing is reported");
    assert!(
        !s.read_only.contains(ITEM_PREFS),
        "and the cloud setting can still be saved"
    );
}

/// Two devices at once: theirs joins ours, is written back, and the front
/// end hears. A lost unblock stays blocked.
#[test]
fn a_conflict_over_the_blocked_list_joins_both_and_saves_again() {
    let me = account(1);
    let (mut s, vault) = start_with_items(&me, &[], LogMemory::default());
    let out = s.set_block(&bob_key(), "bob", true).unwrap();
    assert_eq!(put_of(&out).0, ITEM_BLOCKS);
    let theirs = VaultBlob {
        version: 5,
        ..vault.seal_item(
            ITEM_BLOCKS,
            4,
            &Blocks::from_entries(&blocks_of(&[("g:eve#0001", "eve#0001")])).to_padded(),
        )
    };
    let (out, events) = s
        .on_reply(&AccountReply::VaultConflict {
            k: ITEM_BLOCKS.into(),
            blob: Some(theirs),
        })
        .unwrap();
    let want = blocks_of(&[(&bob_key(), "bob"), ("g:eve#0001", "eve#0001")]);
    assert_eq!(s.blocks(), want);
    assert!(
        matches!(
            &sent(&out, "VaultPut")[..],
            [AccountRequest::VaultPut { expect: 5, .. }]
        ),
        "saved over what the relay holds now: {out:?}"
    );
    let told = events
        .iter()
        .find_map(|e| match e {
            Event::Blocks { .. } => e.to_wire(),
            _ => None,
        })
        .expect("the front end is told");
    assert_eq!(told.0, "account-blocks");
    assert_eq!(told.1["blocks"], serde_json::json!(want));
}

/// One this device cannot use is left alone, and a change to it is refused
/// out loud: a list that only looks changed comes back at the next sign-in.
#[test]
fn a_blocked_list_it_cannot_read_is_never_saved_over() {
    let me = account(1);
    let vault = Vault::create(RELAY, "me");
    let mut damaged = VaultBlob {
        version: 4,
        ..vault.seal_item(ITEM_BLOCKS, 3, &Blocks::default().to_padded())
    };
    let last = damaged.v.len() - 1;
    damaged.v[last] ^= 1;
    let (mut s, _) = start_with(&me, vault.dek(), Some(damaged), LogMemory::default());
    assert_eq!(problems(&mut s), vec![(ITEM_BLOCKS, "unreadable")]);
    assert!(s.set_block(&bob_key(), "bob", true).is_err());
    assert!(s.blocks().is_empty());
    // Withheld, where this device saw one
    let seen = LogMemory {
        vault_gens: [(ITEM_BLOCKS.to_string(), 5)].into(),
        ..Default::default()
    };
    let (mut s, _) = start_with(&me, vault.dek(), None, seen);
    assert_eq!(problems(&mut s), vec![(ITEM_BLOCKS, "missing")]);
    assert!(s.set_block(&bob_key(), "bob", true).is_err());
    // The control: a first device saves
    let (mut s, _) = start_with(&me, vault.dek(), None, LogMemory::default());
    assert_eq!(
        sent(&s.set_block(&bob_key(), "bob", true).unwrap(), "VaultPut").len(),
        1
    );
}

#[test]
fn the_blocked_list_stops_at_its_cap() {
    let me = account(1);
    let (mut s, _) = start_with_items(&me, &[], LogMemory::default());
    for i in 0..BLOCKS_MAX {
        let name = format!("guest#{i:04}");
        s.set_block(&format!("g:{name}"), &name, true).unwrap();
    }
    assert_eq!(s.blocks().len(), BLOCKS_MAX);
    assert!(s.set_block(&bob_key(), "bob", true).is_err(), "one more");
    assert!(
        s.set_block("g:guest#0000", "guest#0000", true)
            .unwrap()
            .is_empty(),
        "one already on it is no more"
    );
    assert_eq!(s.blocks().len(), BLOCKS_MAX);
    // Unblocking makes room
    s.set_block("g:guest#0000", "guest#0000", false).unwrap();
    assert!(s.set_block(&bob_key(), "bob", true).is_ok());
    // Nor does a list another device saved get past it, the accounts staying
    let mut over = Blocks::default();
    for i in 0..(BLOCKS_MAX + 20) {
        over.guests.insert(format!("guest#{i:04}"));
    }
    over.accounts.insert(BOB, "bob".into());
    let bytes = postcard::to_allocvec(&over).unwrap();
    let read = Blocks::from_bytes(&bytes).unwrap();
    assert_eq!(read.len(), BLOCKS_MAX);
    assert!(read.accounts.contains_key(&BOB));
}

#[test]
fn a_label_is_clipped_and_a_key_must_name_somebody() {
    let me = account(1);
    let (mut s, _) = start_with_items(&me, &[], LogMemory::default());
    s.set_block(&bob_key(), &"b".repeat(500), true).unwrap();
    assert_eq!(s.blocks()[0].1.chars().count(), BLOCK_NAME_MAX);
    for bad in ["", "bob", "a:zz", "x:bob", "g:other"] {
        assert!(s.set_block(bad, "bob", true).is_err(), "{bad}");
    }
}

/// The relay sees that the item changed and its bucket. How many people are
/// on the list it must not read from the size.
#[test]
fn lists_of_different_lengths_in_a_bucket_seal_to_one_size() {
    let vault = Vault::create(RELAY, "me");
    let sealed = |names: &[&str]| {
        let mut b = Blocks::default();
        for n in names {
            b.guests.insert(n.to_string());
        }
        let padded = b.to_padded();
        assert_eq!(padded.len() % BLOCKS_BUCKET, 0);
        (
            padded.len(),
            vault.seal_item(ITEM_BLOCKS, 1, &padded).v.len(),
        )
    };
    let (one, none) = (sealed(&["bob#0001"]), sealed(&[]));
    let many = sealed(&["bob#0001", "eve#0002", "mallory#0003", "trudy#0004"]);
    assert_eq!(none, one, "nobody blocked looks like somebody");
    assert_eq!(one, many, "and one like four");
    // The control: a list past the bucket is the next one, and still opens
    let names: Vec<String> = (0..200).map(|i| format!("someone-long#{i:04}")).collect();
    let long: Vec<&str> = names.iter().map(String::as_str).collect();
    assert!(sealed(&long).0 > one.0);
    let mut b = Blocks::default();
    b.guests.extend(names);
    assert_eq!(Blocks::from_bytes(&b.to_padded()).unwrap(), b);
}

/// A block tells the relay nothing but that an item changed, and the blocked
/// person nothing at all.
#[test]
fn a_block_sends_one_sealed_write_and_names_nobody() {
    let me = account(1);
    let hex = voipc_protocol::conv::hex(&BOB);
    let holds = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    let name = "eve-the-guest#0001";
    for (key, label, who) in [
        (bob_key(), "bob-the-person", &BOB[..]),
        (format!("g:{name}"), name, name.as_bytes()),
    ] {
        let (mut s, _) = start_with_items(&me, &[], LogMemory::default());
        let out = s.set_block(&key, label, true).unwrap();
        assert_eq!(out.len(), 1, "one message: {out:?}");
        let (k, v) = put_of(&out);
        assert_eq!(k, ITEM_BLOCKS, "and the only thing it names");
        for leak in [who, label.as_bytes(), hex.as_bytes()] {
            assert!(!holds(v, leak), "the sealed bytes hold {leak:?}");
        }
        let shown = format!("{out:?}");
        assert!(!shown.contains(label) && !shown.contains(&hex));
        // The control: unsealed, the same list does say who
        let plain = s.item_bytes(ITEM_BLOCKS);
        assert!(holds(&plain, who) && holds(&plain, label.as_bytes()));
    }
}

/// The vault is shared with the pins: a refused write reaches the person,
/// or the block would be lost at the next sign-in without a word.
#[test]
fn a_refused_write_of_the_blocked_list_is_told() {
    let me = account(1);
    let (mut s, _) = start_with_items(&me, &[], LogMemory::default());
    s.set_block(&bob_key(), "bob", true).unwrap();
    let (_, events) = s
        .on_reply(&AccountReply::Error {
            request: "VaultPut".into(),
            reason: "The vault is full.".into(),
        })
        .unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::NotKept { reason } if reason.contains("full"))),
        "{events:?}"
    );
    // And it can be tried again
    assert_eq!(
        sent(
            &s.set_block("g:eve#0001", "eve#0001", true).unwrap(),
            "VaultPut"
        )
        .len(),
        1
    );
}

/// This device's memory of a vault item: the newest generation it saw.
fn saw(items: &[(&str, u64)]) -> LogMemory {
    LogMemory {
        vault_gens: items.iter().map(|(k, gen)| (k.to_string(), *gen)).collect(),
        ..Default::default()
    }
}

/// What a `VaultPut` keeps: its generation and its content.
fn opened(vault: &Vault, out: &[ClientMessage]) -> (&'static str, u64, Vec<u8>) {
    let (k, v) = put_of(out);
    let blob = VaultBlob {
        k: k.into(),
        v: v.to_vec(),
        version: 1,
    };
    let item = vault.open_item(&[blob], k).unwrap();
    (AccountSync::which(k).unwrap(), item.gen, item.payload)
}

/// DEV-7: "slow down" is no answer to a write. What it refused goes again at the next tick,
/// whatever it was, with nothing said; the index of the pins waits for its pages as before.
#[test]
fn a_write_refused_for_now_goes_again_at_the_next_tick() {
    let me = account(1);
    let (mut s, vault) = start_with_items(&me, &[], LogMemory::default());
    s.set_protocol(voipc_protocol::codec::PROTOCOL_VERSION);
    // The kept keys made at this sign-in are out as well
    s.set_block(&bob_key(), "bob", true).unwrap();
    let (out, events) = s.on_reply(&slow_down("VaultPut")).unwrap();
    assert!(sent(&out, "VaultPut").is_empty(), "not in answer to that");
    assert!(events.is_empty(), "{events:?}");
    let puts = |out: &[ClientMessage]| -> Vec<String> {
        let mut keys: Vec<String> = sent(out, "VaultPut")
            .into_iter()
            .map(|r| match r {
                AccountRequest::VaultPut { k, .. } => k.clone(),
                _ => unreachable!(),
            })
            .collect();
        keys.sort();
        keys
    };
    let (out, _) = s.tick();
    // The pins' own way back writes their index, as before
    assert_eq!(puts(&out), [ITEM_BLOCKS, ITEM_KEPT, ITEM_PINS]);
    let blocks = out
        .iter()
        .find(|m| matches!(m, ClientMessage::Account(AccountRequest::VaultPut { k, .. }) if k == ITEM_BLOCKS))
        .unwrap();
    let (_, _, list) = opened(&vault, std::slice::from_ref(blocks));
    let list = Blocks::from_bytes(&list).unwrap().entries();
    assert_eq!(list, blocks_of(&[(&bob_key(), "bob")]));
    assert!(puts(&s.tick().0).is_empty(), "once");
    // The index of the pins, refused with its page: the page goes first
    for k in [ITEM_BLOCKS, ITEM_KEPT, ITEM_PINS] {
        stored(&mut s, k, 1);
    }
    let peer = account(2);
    s.check_peer(&peer.id, "bob", &peer.identity.public_key().serialize());
    assert_eq!(puts(&s.flush_pins()), ["pins.0"]);
    let index = stored(&mut s, "pins.0", 1);
    assert_eq!(puts(&index), [ITEM_PINS]);
    let later = account(3);
    s.check_peer(&later.id, "cat", &later.identity.public_key().serialize());
    assert_eq!(puts(&s.flush_pins()), ["pins.0"]);
    s.on_reply(&slow_down("VaultPut")).unwrap();
    assert_eq!(puts(&s.tick().0), ["pins.0"]);
}

/// The log key refused so while the pages of pins are still out: nothing of this connection
/// is kept before the vault has it, so it waits for no page.
#[test]
fn a_log_key_refused_for_now_waits_for_no_page_of_pins() {
    let me = account(1);
    let vault = Vault::create(RELAY, "me");
    let index = postcard::to_allocvec(&vec![1u64]).unwrap();
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        blobs: vec![VaultBlob {
            version: 1,
            ..vault.seal_item_as(ITEM_PINS, 1, pins::PIN_INDEX_FORMAT, &index)
        }],
        vault,
        identity: me.identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
    };
    let (mut s, _) = AccountSync::start(&signed, me.id, LogMemory::default(), false);
    s.set_protocol(voipc_protocol::codec::PROTOCOL_VERSION);
    assert!(!s.pins_in());
    s.on_reply(&slow_down("VaultPut")).unwrap();
    let (out, _) = s.tick();
    assert_eq!(sent(&out, "VaultPut { k: \"item.logkey\"").len(), 1);
}

/// DEV-2: a blocked list or a cloud choice the relay handed back older than this device saw
/// (its operator put a backup back) is told, and the person's own next change goes over it.
#[test]
fn an_older_list_or_choice_takes_the_persons_next_change() {
    let me = account(1);
    let mut old = Blocks::default();
    old.set("g:eve#0001", "eve#0001", true).unwrap();
    let prefs = Prefs::default();
    let items = [
        (ITEM_BLOCKS, 2, old.to_padded()),
        (ITEM_PREFS, 3, postcard::to_allocvec(&prefs).unwrap()),
    ];
    let memory = saw(&[(ITEM_BLOCKS, 5), (ITEM_PREFS, 9)]);
    let (mut s, vault) = start_with_items(&me, &items, memory);
    let mut told = problems(&mut s);
    told.sort();
    assert_eq!(told, vec![(ITEM_BLOCKS, "older"), (ITEM_PREFS, "older")]);
    let out = s.set_block(&bob_key(), "bob", true).unwrap();
    let (k, gen, list) = opened(&vault, &out);
    assert_eq!((k, gen), (ITEM_BLOCKS, 6), "above what this device saw");
    let both = blocks_of(&[(&bob_key(), "bob"), ("g:eve#0001", "eve#0001")]);
    assert_eq!(Blocks::from_bytes(&list).unwrap().entries(), both);
    let out = s.set_prefs(Prefs {
        cloud: !prefs.cloud,
        ..prefs
    });
    let (k, gen, _) = opened(&vault, &out);
    assert_eq!((k, gen), (ITEM_PREFS, 10));
}

/// The relay answers a write with an older copy than this device saw, or names one nobody asked
/// about: neither undoes a choice ("cloud copies off"), it is told, and the person may go on.
#[test]
fn a_conflict_older_than_seen_undoes_no_choice() {
    let me = account(1);
    let (off, on) = (
        Prefs {
            cloud: false,
            asked: true,
        },
        Prefs {
            cloud: true,
            asked: true,
        },
    );
    let bytes = |p: &Prefs| postcard::to_allocvec(p).unwrap();
    let mut few = Blocks::default();
    few.set("g:eve#0001", "eve#0001", true).unwrap();
    let items = [
        (ITEM_PREFS, 3, bytes(&off)),
        (ITEM_BLOCKS, 3, few.to_padded()),
    ];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    assert!(problems(&mut s).is_empty());
    let conflict = |k: &str, gen, payload: &[u8]| AccountReply::VaultConflict {
        k: k.into(),
        blob: Some(VaultBlob {
            version: 7,
            ..vault.seal_item(k, gen, payload)
        }),
    };
    // Nobody wrote: no answer to anything, however new it says it is
    let (out, told) = s.on_reply(&conflict(ITEM_PREFS, 9, &bytes(&on))).unwrap();
    assert!(out.is_empty() && told.is_empty(), "{out:?}");
    assert!(!s.prefs().cloud, "copies stay off");
    // A write of ours is out, and an old copy comes back for it
    let out = s.set_prefs(off);
    assert_eq!(opened(&vault, &out).1, 4);
    let (out, told) = s.on_reply(&conflict(ITEM_PREFS, 2, &bytes(&on))).unwrap();
    assert!(!s.prefs().cloud, "copies stay off");
    assert!(sent(&out, "VaultPut").is_empty());
    assert!(matches!(
        told[..],
        [Event::VaultProblem {
            item: ITEM_PREFS,
            problem: "older"
        }]
    ));
    // What the person chooses next goes over it
    let (k, gen, kept) = opened(&vault, &s.set_prefs(off));
    assert_eq!((k, gen, kept), (ITEM_PREFS, 4, bytes(&off)));
    // The same for who is blocked: nobody comes back who was taken off the list
    s.set_block("g:eve#0001", "eve#0001", false).unwrap();
    s.on_reply(&conflict(ITEM_BLOCKS, 1, &few.to_padded()));
    assert!(s.blocks().is_empty());
    // One another device wrote since still counts
    s.on_reply(&conflict(ITEM_PREFS, 5, &bytes(&on)));
    assert!(s.prefs().cloud);
}

/// Seat keys put back so are written over at once, told once: left alone, this device would
/// have no seat for good.
#[test]
fn older_seat_keys_in_a_conflict_are_written_over() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let (theirs, ours) = (SeatKeys::generate(2, now), SeatKeys::generate(3, now));
    let items = [(ITEM_SEAT_KEM, 5, ours.to_bytes().to_vec())];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    s.gk_on(true);
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(3));
    let old = AccountReply::VaultConflict {
        k: ITEM_SEAT_KEM.into(),
        blob: Some(VaultBlob {
            version: 7,
            ..vault.seal_item(ITEM_SEAT_KEM, 4, &theirs.to_bytes())
        }),
    };
    assert_eq!(
        put_of(&s.gk_reseated(4, 2)).0,
        ITEM_SEAT_KEM,
        "asks the vault"
    );
    for told in [1, 0] {
        let (out, events) = on(&mut s, old.clone());
        let (k, gen, kept) = opened(&vault, &out);
        assert_eq!((k, gen), (ITEM_SEAT_KEM, 6));
        assert_eq!(SeatKeys::from_bytes(&Zeroizing::new(kept)).unwrap().n, 3);
        assert_eq!(events.len(), told, "{events:?}");
    }
    stored(&mut s, ITEM_SEAT_KEM, 8);
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(3), "ours stay");
}

/// A sign-in that made the vault: what this device remembers is of another one under the same
/// name (the account was deleted and made again), and holds back nothing of this one.
#[test]
fn a_new_vault_owes_nothing_to_the_one_before_it() {
    let me = account(1);
    let vault = Vault::create(RELAY, "me");
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault,
        identity: me.identity,
        recovery: Some("the new key".into()),
        binding: None,
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    let memory = saw(&[(ITEM_LOGKEY, 4), (ITEM_SEAT_KEM, 6), (ITEM_BLOCKS, 2)]);
    let (mut s, out) = AccountSync::start(&signed, me.id, memory, false);
    assert_eq!(sent(&out, "VaultPut { k: \"item.logkey\"").len(), 1);
    assert!(problems(&mut s).is_empty());
    assert_eq!(put_of(&s.gk_on(true)).0, ITEM_SEAT_KEM);
}

// ── the group key (plan 3d, 3e) ──

fn stored(s: &mut AccountSync, k: &str, version: i64) -> Vec<ClientMessage> {
    s.on_reply(&AccountReply::VaultStored {
        k: k.into(),
        version,
    })
    .map(|(out, _)| out)
    .unwrap_or_default()
}

fn published(out: &[ClientMessage]) -> Option<(u32, u64)> {
    match &sent(out, "SeatKeysPublish")[..] {
        [AccountRequest::SeatKeysPublish { n, made, .. }] => Some((*n, *made)),
        [] => None,
        more => panic!("{} publishes", more.len()),
    }
}

/// 3e: an account's seat keys are made at the first need, and published (and handed to
/// `GroupKeying`) only once the vault keeps them, endorsed by its identity; its own counter
/// counts from then.
#[test]
fn seat_keys_are_published_only_once_the_vault_keeps_them() {
    let me = account(1);
    let mut s = sync_for(&me);
    assert!(s.gk_on(false).is_empty(), "a relay without the group key");
    let out = s.gk_on(true);
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    assert_eq!(published(&out), None);
    assert!(s.seat_keys().is_none() && s.take_seat_keys().is_none());
    let out = stored(&mut s, ITEM_SEAT_KEM, 1);
    let (n, made) = published(&out).expect("published now");
    assert_eq!(n, 1);
    let keys = s.take_seat_keys().expect("handed over once");
    assert!(s.take_seat_keys().is_none());
    let AccountRequest::SeatKeysPublish { kem, dh, sig, .. } = sent(&out, "SeatKeysPublish")[0]
    else {
        unreachable!()
    };
    let public = crate::group_key::SeatPublic::from_bytes(kem, dh).unwrap();
    assert_eq!(public.tag_kem(), keys.pair.public().tag_kem());
    let e = crate::group_key::Endorsement {
        origin: crate::group_key::Origin::VaultSeat,
        m: crate::group_key::MemberId::Account(me.id),
        n,
        made,
        sig: sig[..].try_into().unwrap(),
    };
    assert!(e.verify(me.identity.identity_key(), &public));
    assert_eq!(GkPins::seen(&s, &me.id), Some(Seen { n: 1, made }));
}

/// 3e: seat keys the vault holds are published as they are at the next connection; once
/// 30 days old they rotate first, under the next counter.
#[test]
fn seat_keys_are_published_as_kept_and_rotated_first_once_30_days_old() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    for (age, n) in [(24 * 60 * 60, 3), (31 * 24 * 60 * 60, 4)] {
        let keys = SeatKeys::generate(3, now - age);
        let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
        let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
        let out = s.gk_on(true);
        let out = match published(&out) {
            Some(_) => out,
            None => {
                assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
                stored(&mut s, ITEM_SEAT_KEM, 2)
            }
        };
        assert_eq!(published(&out).map(|(n, _)| n), Some(n), "{age}");
    }
}

/// DEV-2: the relay was put back from a backup, and hands out seat keys older than this
/// device saw, or none. Left alone they were never written again: the next rotation never
/// settled, and the account had no seat on this device for good. They rotate at once, above
/// every counter the lost writes can have used, and the old pair is never published.
#[test]
fn seat_keys_older_than_this_device_saw_rotate_above_what_was_lost() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let day = 24 * 60 * 60;
    for age in [day, 31 * day] {
        let keys = SeatKeys::generate(3, now - age);
        let items = [(ITEM_SEAT_KEM, 4, keys.to_bytes().to_vec())];
        let (mut s, vault) = start_with_items(&me, &items, saw(&[(ITEM_SEAT_KEM, 6)]));
        let (_, events) = on(&mut s, AccountReply::LogConvs { convs: Vec::new() });
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    Event::VaultProblem {
                        item: ITEM_SEAT_KEM,
                        problem: "older"
                    }
                ))
                .count(),
            1,
            "the person hears of the item"
        );
        let out = s.gk_on(true);
        assert_eq!(published(&out), None, "the old pair never goes out");
        assert!(s.take_seat_keys().is_none());
        let (_, gen, bytes) = opened(&vault, &out);
        let new = SeatKeys::from_bytes(&Zeroizing::new(bytes.clone())).unwrap();
        assert_eq!(gen, 7, "above what this device saw");
        assert_eq!((new.n, new.old.as_ref().map(|o| o.n)), (6, Some(3)));
        let (out, events) = on(
            &mut s,
            AccountReply::VaultStored {
                k: ITEM_SEAT_KEM.into(),
                version: 2,
            },
        );
        assert_eq!(published(&out).map(|(n, _)| n), Some(6), "age {age}");
        assert_eq!(replaced(&events), 0, "nobody else published keys");
        assert_eq!(s.take_seat_keys().map(|k| k.n), Some(6));
        // The next sign-in finds them as it left them
        let items = [(ITEM_SEAT_KEM, gen, bytes)];
        let (mut s, _) = start_with_items(&me, &items, s.memory());
        assert!(problems(&mut s).iter().all(|(k, _)| *k != ITEM_SEAT_KEM));
        assert_eq!(published(&s.gk_on(true)).map(|(n, _)| n), Some(6));
    }

    // Gone altogether, from a backup older than the account's first
    let (mut s, vault) = start_with_items(&me, &[], saw(&[(ITEM_SEAT_KEM, 2)]));
    let out = s.gk_on(true);
    let (_, gen, bytes) = opened(&vault, &out);
    let new = SeatKeys::from_bytes(&Zeroizing::new(bytes)).unwrap();
    assert_eq!((gen, new.n), (3, 3));
    let out = stored(&mut s, ITEM_SEAT_KEM, 1);
    assert_eq!(published(&out).map(|(n, _)| n), Some(3));

    // However many were lost, no more than the relay takes at once (4 above its own)
    let items = [(
        ITEM_SEAT_KEM,
        4,
        SeatKeys::generate(3, now).to_bytes().to_vec(),
    )];
    let (mut s, vault) = start_with_items(&me, &items, saw(&[(ITEM_SEAT_KEM, 90)]));
    let (_, gen, bytes) = opened(&vault, &s.gk_on(true));
    let new = SeatKeys::from_bytes(&Zeroizing::new(bytes)).unwrap();
    assert_eq!((gen, new.n), (91, 7));
}

/// The same with a rotation's old keys still in the older item: they open rows not sealed
/// again yet, so the pair goes on under a counter above the lost ones and rotates once they go.
#[test]
fn seat_keys_handed_back_mid_rotation_keep_the_old_pair_until_its_rows_are_sealed_again() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let day = 24 * 60 * 60;
    let mid = SeatKeys::rotate(SeatKeys::generate(2, now - 31 * day), now - day).unwrap();
    let pair = mid.pair.public().tag_kem();
    let items = [(ITEM_SEAT_KEM, 4, mid.to_bytes().to_vec())];
    let (mut s, vault) = start_with_items(&me, &items, saw(&[(ITEM_SEAT_KEM, 5)]));
    let out = s.gk_on(true);
    let (_, gen, bytes) = opened(&vault, &out);
    let new = SeatKeys::from_bytes(&Zeroizing::new(bytes)).unwrap();
    assert_eq!((gen, new.n), (6, 5));
    assert_eq!(new.pair.public().tag_kem(), pair, "the same pair for now");
    assert_eq!(new.old.as_ref().map(|o| o.n), Some(2));
    let out = stored(&mut s, ITEM_SEAT_KEM, 2);
    assert_eq!(published(&out).map(|(n, _)| n), Some(5));
    // Every group re-seated and no row left to seal: the old keys go, and the pair rotates
    s.gk_reseated(5, 0);
    s.on_reply(&AccountReply::SelfRows {
        rows: Vec::new(),
        next: None,
    });
    assert_eq!(put_of(&s.tick().0).0, ITEM_SEAT_KEM, "the old keys dropped");
    let out = stored(&mut s, ITEM_SEAT_KEM, 3);
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "the rotation that waited");
    let out = stored(&mut s, ITEM_SEAT_KEM, 4);
    assert_eq!(published(&out).map(|(n, _)| n), Some(6));
}

/// The control: seat keys nobody can read here may be another device's good ones. They are
/// never written over, however long this device goes without a seat.
#[test]
fn seat_keys_it_cannot_read_are_never_written_over() {
    let me = account(1);
    let items = [(ITEM_SEAT_KEM, 4, vec![9u8; 40])];
    let (mut s, _) = start_with_items(&me, &items, saw(&[(ITEM_SEAT_KEM, 6)]));
    assert!(sent(&s.gk_on(true), "VaultPut").is_empty());
    assert!(sent(&s.tick().0, "VaultPut { k: \"item.seat_kem\"").is_empty());
}

/// DEV-7: refused with "slow down", the seat keys go again and settle on this connection.
#[test]
fn seat_keys_refused_for_now_settle_at_the_next_tick() {
    let me = account(1);
    let mut s = sync_for(&me);
    s.gk_on(true);
    s.on_reply(&slow_down("VaultPut")).unwrap();
    assert!(s.take_seat_keys().is_none());
    assert_eq!(put_of(&s.tick().0).0, ITEM_SEAT_KEM);
    stored(&mut s, ITEM_SEAT_KEM, 1);
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(1));
}

/// 3i: with the group key off, the seat keys the vault keeps still go to `GroupKeying`
/// (kept reads open under them), as they are: none is made, rotated or published.
#[test]
fn seat_keys_the_vault_keeps_are_handed_over_with_the_key_off_and_nothing_goes_out() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 31 * 24 * 60 * 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    assert!(s.gk_on(false).is_empty(), "no put, no publish");
    let got = s.take_seat_keys().expect("handed over");
    assert_eq!((got.n, got.made), (keys.n, keys.made), "not rotated");
    assert!(s.take_seat_keys().is_none(), "once");
    let later = s.gk_tick(now);
    assert!(
        published(&later).is_none() && sent(&later, "VaultPut").is_empty(),
        "nor later"
    );
    let mut fresh = sync_for(&me);
    assert!(fresh.gk_on(false).is_empty());
    assert!(fresh.take_seat_keys().is_none(), "none made");
}

/// 3e: a second rotation while the old keys are kept waits for them to go (`rotate` would
/// drop them at once); they go once the relay reports every group re-seated, or 7 days
/// after the rotation; then the waiting rotation runs.
#[test]
fn the_old_seat_keys_go_once_reseated_or_after_seven_days() {
    let me = account(1);
    let mut s = sync_for(&me);
    s.gk_on(true);
    stored(&mut s, ITEM_SEAT_KEM, 1);
    let out = s.seat_keys_rotate();
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let out = stored(&mut s, ITEM_SEAT_KEM, 2);
    assert_eq!(
        sent(&out, "SelfRowsList").len(),
        1,
        "the kept rows go again"
    );
    let keys = s.take_seat_keys().unwrap();
    assert_eq!((keys.n, keys.old.as_ref().map(|o| o.n)), (2, Some(1)));
    assert!(
        s.seat_keys_rotate().is_empty(),
        "waits for the old keys to go"
    );
    s.gk_reseated(1, 0);
    assert!(
        sent(&s.tick().0, "VaultPut").is_empty(),
        "another counter's report"
    );
    s.gk_reseated(2, 3);
    assert!(sent(&s.tick().0, "VaultPut").is_empty(), "groups left");
    s.gk_reseated(2, 0);
    assert!(
        sent(&s.tick().0, "VaultPut").is_empty(),
        "not sealed again yet"
    );
    s.on_reply(&AccountReply::SelfRows {
        rows: Vec::new(),
        next: None,
    });
    let (out, _) = s.tick();
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "the old keys dropped");
    // The rotation that waited runs with it, its write after the drop's
    let out = stored(&mut s, ITEM_SEAT_KEM, 3);
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    assert_eq!(published(&out), None, "not before the vault keeps it");
    assert!(s.take_seat_keys().is_none());
    let out = stored(&mut s, ITEM_SEAT_KEM, 4);
    assert_eq!(published(&out).map(|(n, _)| n), Some(3));
    let keys = s.take_seat_keys().unwrap();
    assert_eq!((keys.n, keys.old.as_ref().map(|o| o.n)), (3, Some(2)));
    // Nobody reports: at 7 days, once this sign-in's re-seal ended, here (no relay
    // answers it) after `OLD_WAIT_TICKS` (dive 3 F4)
    s.gk.rotated_at = Some(crate::time::now_millis() / 1000 - OLD_KEYS_SECS);
    let mut out = vec![];
    for _ in 0..OLD_WAIT_TICKS {
        (out, _) = s.tick();
        if s.gk.rotated_at.is_none() {
            break;
        }
    }
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    assert!(s.gk.rotated_at.is_none());
}

/// §5.11, 3e: another device's rotation reaches this one when the relay names a counter
/// above its own (`EpochReseated` goes to every session of the account): the vault's
/// newer item comes back as the conflict of writing its own again, and is handed on.
#[test]
fn another_devices_rotation_is_taken_when_the_relay_names_its_counter() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    s.gk_on(true);
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(3));
    assert!(s.gk_reseated(3, 0).is_empty(), "its own counter");
    assert!(s.gk_reseated(2, 0).is_empty(), "an older one");
    let out = s.gk_reseated(4, 2);
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let theirs = SeatKeys::rotate(seat_keys::copy(&keys), now).unwrap();
    let blob = VaultBlob {
        version: 2,
        ..vault.seal_item(ITEM_SEAT_KEM, 2, &theirs.to_bytes())
    };
    s.on_reply(&AccountReply::VaultConflict {
        k: ITEM_SEAT_KEM.into(),
        blob: Some(blob),
    });
    let keys = s.take_seat_keys().expect("handed over");
    assert_eq!((keys.n, keys.old.as_ref().map(|o| o.n)), (4, Some(3)));
}

fn replaced(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|e| {
            matches!(e, Event::VaultProblem { item, problem }
                if *item == ITEM_SEAT_KEM && *problem == "replaced")
        })
        .count()
}

fn on(s: &mut AccountSync, reply: AccountReply) -> (Vec<ClientMessage>, Vec<Event>) {
    s.on_reply(&reply).unwrap_or_default()
}

/// `SeatKeysBehind` holding `keys` as `identity` endorsed them for `account`.
fn held_by(identity: &IdentityKeyPair, account: [u8; 16], keys: &SeatKeys) -> AccountReply {
    let AccountRequest::SeatKeysPublish {
        kem,
        dh,
        n,
        made,
        sig,
    } = seat_keys::publish(keys, identity, account)
    else {
        unreachable!("a publish")
    };
    AccountReply::SeatKeysBehind {
        held: voipc_protocol::gk::EndorsedPair {
            origin: voipc_protocol::gk::origin::VAULT_SEAT,
            u: 0,
            kem,
            dh,
            n,
            made,
            sig,
        },
    }
}

/// `SeatKeysBehind` holding new keys at counter `n` that `me`'s identity endorsed (a
/// thief's, published with that identity).
fn held_at(me: &Account, n: u32) -> AccountReply {
    let now = crate::time::now_millis() / 1000;
    held_by(&me.identity, me.id, &SeatKeys::generate(n, now))
}

/// RV q8-q11: a holder of the account's identity key (a lost signed-in device) published
/// seat keys the vault does not hold, above the account's counter, and every group seats
/// them. The account's own device heard only a refusal of its keys ("older"), logged it,
/// and could never go above: locked out of its group text, with no word. Now the relay
/// says the keys it holds, endorsed; the vault, written again, keeps ours (no other
/// device rotated), so the person is told, and ours rotate above that counter.
#[test]
fn seat_keys_the_vault_does_not_hold_are_told_and_gone_above() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    assert_eq!(published(&s.gk_on(true)).map(|(n, _)| n), Some(3));
    let thief = held_at(&me, 7);
    let (out, events) = on(&mut s, thief.clone());
    assert_eq!(
        put_of(&out).0,
        ITEM_SEAT_KEM,
        "the vault says whose they are"
    );
    assert_eq!(replaced(&events), 0, "not before the vault said");
    let (out, events) = on(
        &mut s,
        AccountReply::VaultStored {
            k: ITEM_SEAT_KEM.into(),
            version: 2,
        },
    );
    assert_eq!(replaced(&events), 1, "told");
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "a rotation");
    assert_eq!(published(&out), None, "not before the vault keeps it");
    let out = stored(&mut s, ITEM_SEAT_KEM, 3);
    assert_eq!(
        published(&out).map(|(n, _)| n),
        Some(8),
        "above the relay's"
    );
    let rotated = s.take_seat_keys().unwrap();
    assert_eq!((rotated.n, rotated.old.as_ref().map(|o| o.n)), (8, Some(3)));
    assert_ne!(
        rotated.pair.public().tag_kem(),
        keys.pair.public().tag_kem()
    );
    let (out, events) = on(&mut s, AccountReply::SeatKeysStored { n: 8 });
    assert!(out.is_empty() && replaced(&events) == 0);
    // A late answer to the keys before is nothing now, nor are ours named back
    let (out, events) = on(&mut s, thief);
    assert!(sent(&out, "VaultPut").is_empty() && replaced(&events) == 0);
    let (out, events) = on(&mut s, held_by(&me.identity, me.id, &rotated));
    assert!(sent(&out, "VaultPut").is_empty() && replaced(&events) == 0);
}

/// RV repair: `EpochReseated` and `SeatKeysBehind` are the relay's word, and the app took
/// any counter they named as one to go above. One `EpochReseated` near `u32::MAX` moved
/// the account's counter to the top, where `SeatKeys::rotate` stops for every device of
/// the account, for good. Only keys the account's identity endorsed move it now: a
/// counter the relay names alone is checked by publishing ours again.
#[test]
fn a_relay_cannot_move_the_seat_key_counter_without_the_accounts_endorsement() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    s.gk_on(true);
    s.take_seat_keys();
    // A counter named alone: the vault keeps ours, and ours go out again as they are
    assert_eq!(put_of(&s.gk_reseated(u32::MAX - 1, 1)).0, ITEM_SEAT_KEM);
    let (out, events) = on(
        &mut s,
        AccountReply::VaultStored {
            k: ITEM_SEAT_KEM.into(),
            version: 2,
        },
    );
    assert_eq!(replaced(&events), 0, "no word on the relay's say");
    assert_eq!(published(&out).map(|(n, _)| n), Some(3), "ours as they are");
    // Keys endorsed by another identity
    let other = IdentityKeyPair::generate(&mut crate::rng());
    let forged = held_by(&other, me.id, &SeatKeys::generate(u32::MAX - 1, now));
    let (out, events) = on(&mut s, forged);
    assert!(sent(&out, "VaultPut").is_empty() && replaced(&events) == 0);
    // Of another account
    let theirs = held_by(
        &me.identity,
        [9; 16],
        &SeatKeys::generate(u32::MAX - 1, now),
    );
    let (out, events) = on(&mut s, theirs);
    assert!(sent(&out, "VaultPut").is_empty() && replaced(&events) == 0);
    let kept = s.take_seat_keys().unwrap();
    assert_eq!(kept.n, 3);
    // The next rotation steps once
    s.seat_keys_rotate();
    let out = stored(&mut s, ITEM_SEAT_KEM, 3);
    assert_eq!(published(&out).map(|(n, _)| n), Some(4));
}

/// The same, heard by a device online when the keys were published: `EpochReseated`
/// names a counter above ours, the vault keeps ours, and the relay holds the thief's keys
/// when ours go out again.
#[test]
fn seat_keys_the_vault_does_not_hold_are_told_when_the_relay_reseats_them() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    s.gk_on(true);
    s.on_reply(&AccountReply::SeatKeysStored { n: 3 });
    let out = s.gk_reseated(5, 2);
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let out = stored(&mut s, ITEM_SEAT_KEM, 2);
    assert_eq!(published(&out).map(|(n, _)| n), Some(3));
    let (out, events) = on(&mut s, held_at(&me, 5));
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    assert_eq!(replaced(&events), 0);
    let (out, events) = on(
        &mut s,
        AccountReply::VaultStored {
            k: ITEM_SEAT_KEM.into(),
            version: 3,
        },
    );
    assert_eq!(replaced(&events), 1);
    let out = [out, stored(&mut s, ITEM_SEAT_KEM, 4)].concat();
    assert_eq!(published(&out).map(|(n, _)| n), Some(6));
}

/// No false alarm: keys the relay holds above ours that another device of the account
/// rotated to come back from the vault as the conflict, and are the account's.
#[test]
fn another_devices_rotation_the_relay_holds_above_ours_is_taken_without_a_word() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    s.gk_on(true);
    s.take_seat_keys();
    let theirs = SeatKeys::rotate(seat_keys::copy(&keys), now).unwrap();
    let (out, _) = on(&mut s, held_by(&me.identity, me.id, &theirs));
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let blob = VaultBlob {
        version: 2,
        ..vault.seal_item(ITEM_SEAT_KEM, 2, &theirs.to_bytes())
    };
    let (out, events) = on(
        &mut s,
        AccountReply::VaultConflict {
            k: ITEM_SEAT_KEM.into(),
            blob: Some(blob),
        },
    );
    assert_eq!(replaced(&events), 0);
    assert_eq!(
        published(&out).map(|(n, _)| n),
        Some(4),
        "theirs, as they are"
    );
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(4));
}

/// While a rotation still keeps the old keys (their rows are sealed again first, and a
/// rotation now would drop them), keys the vault does not hold are gone above with the
/// same keys under the next counter. RV repair: groups whose re-seat to the thief's keys
/// was under way when ours came still had ours seated and got nothing from the relay, so
/// they went on to seat the thief's; a rotation follows once the old keys go, and
/// re-seats every group.
#[test]
fn seat_keys_the_vault_does_not_hold_mid_rotation_go_above_under_the_next_counter() {
    let me = account(1);
    let mut s = sync_for(&me);
    s.gk_on(true);
    stored(&mut s, ITEM_SEAT_KEM, 1);
    s.seat_keys_rotate();
    stored(&mut s, ITEM_SEAT_KEM, 2);
    let mine = s.take_seat_keys().unwrap();
    assert_eq!((mine.n, mine.old.as_ref().map(|o| o.n)), (2, Some(1)));
    let (out, _) = on(&mut s, held_at(&me, 5));
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let (out, events) = on(
        &mut s,
        AccountReply::VaultStored {
            k: ITEM_SEAT_KEM.into(),
            version: 3,
        },
    );
    assert_eq!(replaced(&events), 1);
    assert_eq!(published(&out), None);
    let out = stored(&mut s, ITEM_SEAT_KEM, 4);
    assert_eq!(published(&out).map(|(n, _)| n), Some(6));
    let got = s.take_seat_keys().unwrap();
    assert_eq!((got.n, got.old.as_ref().map(|o| o.n)), (6, Some(1)));
    assert_eq!(got.pair.public().tag_kem(), mine.pair.public().tag_kem());
    s.on_reply(&AccountReply::SeatKeysStored { n: 6 });
    // The old keys go (at the latest 7 days on), then new keys follow
    let later = crate::time::now_millis() / 1000 + OLD_KEYS_SECS;
    let seat_put = |out: &[ClientMessage]| {
        sent(out, "VaultPut")
            .iter()
            .any(|r| matches!(r, AccountRequest::VaultPut { k, .. } if k == ITEM_SEAT_KEM))
    };
    // Once this sign-in's re-seal ended, here (no relay answers it) after
    // `OLD_WAIT_TICKS` (dive 3 F4)
    let mut out = vec![];
    for _ in 0..OLD_WAIT_TICKS {
        out = s.gk_tick(later);
        if s.gk.rotated_at.is_none() {
            break;
        }
    }
    assert!(seat_put(&out), "the old keys go");
    let mut version = 5;
    while published(&out).is_none() && seat_put(&out) {
        out = stored(&mut s, ITEM_SEAT_KEM, version);
        version += 1;
    }
    assert_eq!(published(&out).map(|(n, _)| n), Some(7), "a rotation");
    let next = s.take_seat_keys().unwrap();
    assert_ne!(next.pair.public().tag_kem(), mine.pair.public().tag_kem());
}

/// RV q8-q11 (598): after a reset with the recovery key the host rotated the seat keys
/// only after `gk_on`, which had published the old keys again and handed them to
/// `GroupKeying` already. `gk_begin` does both in one call, the rotation first, as for
/// keys 30 days old: the old keys are neither published nor handed over.
#[test]
fn a_rotation_after_a_reset_comes_before_anything_else() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let keys = SeatKeys::generate(3, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    let out = s.gk_begin(true, now, true);
    assert_eq!(published(&out), None, "the old keys are not published");
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "a rotation");
    assert!(s.take_seat_keys().is_none(), "nor handed over");
    let out = stored(&mut s, ITEM_SEAT_KEM, 2);
    assert_eq!(published(&out).map(|(n, _)| n), Some(4));
    let got = s.take_seat_keys().unwrap();
    assert_eq!((got.n, got.old.as_ref().map(|o| o.n)), (4, Some(3)));
    // No reset: published as they are
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    assert_eq!(
        published(&s.gk_begin(true, now, false)).map(|(n, _)| n),
        Some(3)
    );
    // With the group key off, nothing rotates
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    assert!(sent(&s.gk_begin(false, now, true), "VaultPut").is_empty());
}

/// RV repair (598) with dive 3 F4: keys 30 days old whose rotation's old keys are still
/// kept, past their 7 days. A rotation now would drop the old self key that the kept
/// rows are still sealed under, so this sign-in's re-seal runs first (the keys are
/// published as they are meanwhile), the old keys go when it ends, and the rotation
/// follows. After a reset, keys rotate first whatever is kept (below, and
/// `a_rotation_after_a_reset_comes_before_anything_else`).
#[test]
fn keys_due_whose_old_keys_are_past_their_days_rotate_before_anything_else() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let day = 24 * 60 * 60;
    let old = SeatKeys::generate(2, now - 40 * day);
    let keys = SeatKeys::rotate(old, now - 31 * day).unwrap();
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    let out = s.gk_on(true);
    assert_eq!(
        published(&out).map(|(n, _)| n),
        Some(3),
        "published as they are while the re-seal runs"
    );
    assert!(
        s.gk.rotate_due && s.gk.rotated_at.is_some(),
        "the rotation waits"
    );
    let mut dropped = false;
    for _ in 0..=OLD_WAIT_TICKS {
        s.gk_tick(now);
        dropped |=
            s.gk.keys
                .as_ref()
                .is_some_and(|k| k.old.as_ref().is_none_or(|o| o.n != 2));
        if dropped {
            break;
        }
    }
    assert!(
        dropped,
        "the old keys of counter 2 go once the re-seal ended (here: its bound)"
    );
    // Within their days, after a reset: kept, and the keys rotate once they go
    let old = SeatKeys::generate(2, now - 40 * day);
    let keys = SeatKeys::rotate(old, now - day).unwrap();
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    assert_eq!(
        published(&s.gk_begin(true, now, true)).map(|(n, _)| n),
        Some(3)
    );
}

/// RV q8-q11 (257): keys dated more than a day ahead (a rotation on a fast clock, or by a
/// holder of the account's identity key) waited for `made + 30 days`, so no device of the
/// account rotated until then. They rotate first at a sign-in, and only there: two
/// devices whose clocks are 30 days apart would otherwise rotate each other's keys at
/// every tick.
#[test]
fn seat_keys_dated_ahead_rotate_at_a_sign_in_and_not_at_a_tick() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let year = 365 * 24 * 60 * 60;
    let ahead = SeatKeys::generate(3, now + year);
    let items = [(ITEM_SEAT_KEM, 1, ahead.to_bytes().to_vec())];
    let (mut s, _) = start_with_items(&me, &items, LogMemory::default());
    let out = s.gk_begin(true, now, false);
    assert_eq!(published(&out), None, "rotated first");
    assert_eq!(put_of(&out).0, ITEM_SEAT_KEM);
    let out = stored(&mut s, ITEM_SEAT_KEM, 2);
    let (n, made) = published(&out).unwrap();
    assert!(n == 4 && made <= now + 60, "{n} {made}");
    // Another device's, dated ahead, met within a session: left for the next sign-in
    let keys = SeatKeys::generate(1, now - 60);
    let items = [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    assert_eq!(published(&s.gk_on(true)).map(|(n, _)| n), Some(1));
    s.take_seat_keys();
    assert_eq!(put_of(&s.gk_reseated(2, 1)).0, ITEM_SEAT_KEM);
    let theirs = SeatKeys::generate(2, now + year);
    let blob = VaultBlob {
        version: 2,
        ..vault.seal_item(ITEM_SEAT_KEM, 2, &theirs.to_bytes())
    };
    let (out, _) = on(
        &mut s,
        AccountReply::VaultConflict {
            k: ITEM_SEAT_KEM.into(),
            blob: Some(blob),
        },
    );
    assert_eq!(published(&out).map(|(n, _)| n), Some(2), "theirs");
    assert_eq!(s.take_seat_keys().map(|k| k.n), Some(2));
    let out = s.gk_tick(now + 60);
    assert!(
        !sent(&out, "VaultPut")
            .iter()
            .any(|r| matches!(r, AccountRequest::VaultPut { k, .. } if k == ITEM_SEAT_KEM)),
        "no rotation"
    );
}

/// RV repair (257): `dated_ahead` read this device's clock alone, so a device whose
/// clock ran days behind rotated, at each sign-in, keys every correct device made, and
/// a device whose clock ran 30 days ahead rotated those again at its tick: the two
/// rotated each other's keys at every sign-in. Keys count as dated ahead only past the
/// relay's clock too, and are due only by the earlier of the two, so neither rotates
/// the other's.
#[test]
fn a_device_whose_clock_is_off_rotates_no_keys_a_correct_clock_made() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let day = 24 * 60 * 60;
    let made = |at: u64| {
        let keys = SeatKeys::generate(3, at);
        [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())]
    };
    let rotates = |out: &[ClientMessage]| published(out).is_none();
    // This device 40 days behind the relay, keys made at the relay's time
    let (mut s, _) = start_with_items(&me, &made(now + 40 * day), LogMemory::default());
    assert!(!rotates(&s.gk_begin(true, now + 40 * day, false)));
    // 40 days ahead of the relay, keys made at the relay's time: not due, at the tick either
    let (mut s, _) = start_with_items(&me, &made(now - 40 * day), LogMemory::default());
    assert!(!rotates(&s.gk_begin(true, now - 40 * day, false)));
    s.take_seat_keys();
    let out = s.gk_tick(now + 60);
    assert!(
        !sent(&out, "VaultPut")
            .iter()
            .any(|r| matches!(r, AccountRequest::VaultPut { k, .. } if k == ITEM_SEAT_KEM)),
        "no rotation at the tick"
    );
    // Past both clocks: rotated
    let (mut s, _) = start_with_items(&me, &made(now + 50 * day), LogMemory::default());
    assert!(rotates(&s.gk_begin(true, now + 40 * day, false)));
    // Due by both: rotated
    let (mut s, _) = start_with_items(&me, &made(now - 31 * day), LogMemory::default());
    assert!(rotates(&s.gk_begin(true, now + day, false)));
}

/// RV repair (257): the relay's clock moved the earlier of the two clocks with no bound,
/// so a relay that said its clock ran a year behind held off the account's 30-day
/// rotation for that year, and a stolen pair stayed current. A relay's clock behind ours
/// holds a rotation off by at most a rotation's age (30 days).
#[test]
fn a_relay_clock_far_behind_holds_a_rotation_off_by_a_rotations_age_at_most() {
    let me = account(1);
    let now = crate::time::now_millis() / 1000;
    let day = 24 * 60 * 60;
    let made = |at: u64| {
        let keys = SeatKeys::generate(3, at);
        [(ITEM_SEAT_KEM, 1, keys.to_bytes().to_vec())]
    };
    let rotates = |out: &[ClientMessage]| published(out).is_none();
    let behind = now - 365 * day;
    // Keys 61 days old by this device's clock: rotated
    let (mut s, _) = start_with_items(&me, &made(now - 61 * day), LogMemory::default());
    assert!(rotates(&s.gk_begin(true, behind, false)), "at a sign-in");
    // 45 days old: held off, by 30 days at most, and rotated at a tick once past them
    let (mut s, _) = start_with_items(&me, &made(now - 45 * day), LogMemory::default());
    assert!(!rotates(&s.gk_begin(true, behind, false)));
    s.take_seat_keys();
    let out = s.gk_tick(now + 16 * day);
    assert!(
        sent(&out, "VaultPut")
            .iter()
            .any(|r| matches!(r, AccountRequest::VaultPut { k, .. } if k == ITEM_SEAT_KEM)),
        "at a tick"
    );
}

fn floor_row(group: &str, epoch: u32) -> gk_floors::FloorRow {
    gk_floors::FloorRow {
        group: group.into(),
        floor: Floor {
            gen: [1; 16],
            gen_time: 10,
            epoch,
            join: 0,
            d: [epoch as u8; 32],
            d_e: [epoch as u8; 32],
            kh: [2; 32],
            time: 100,
            gated: false,
            gens: vec![([1; 16], 10)],
        },
        names: None,
        last_used: 100,
    }
}

fn floor_page(vault: &Vault, gen: u64, version: i64, rows: &[gk_floors::FloorRow]) -> VaultBlob {
    VaultBlob {
        version,
        ..vault.seal_item("gkf.0", gen, &postcard::to_allocvec(rows).unwrap())
    }
}

/// 3d: no header is answered for before the floor pages are in (`GkPins::ready`, a
/// stored group `Pending`); once in, the host gets every tracked stored group's floor once,
/// and after that only the tracked groups another device raised.
#[test]
fn floors_reach_the_host_once_in_and_only_for_groups_it_tracks() {
    let me = account(1);
    let index = GkIndex {
        format: 1,
        floor_pages: vec![1],
        counter_pages: vec![],
    };
    let items = [(ITEM_GK_FLOORS, 1, index.to_bytes())];
    let (mut s, vault) = start_with_items(&me, &items, LogMemory::default());
    assert_eq!(s.gk_floor("c:a"), VaultFloor::None, "the group key is off");
    let out = s.gk_on(true);
    assert_eq!(sent(&out, "VaultPage").len(), 1);
    assert!(!GkPins::ready(&s));
    assert_eq!(s.gk_floor("c:a"), VaultFloor::Pending);
    assert_eq!(s.gk_floor("r:00:1"), VaultFloor::None, "memory-only");
    assert!(s.gk_floors_moved(&["c:a".into()]).is_empty());
    let page = floor_page(&vault, 1, 1, &[floor_row("c:a", 3), floor_row("c:z", 3)]);
    s.on_reply(&AccountReply::VaultPageFound {
        k: "gkf.0".into(),
        blob: Some(page),
    });
    assert!(GkPins::ready(&s));
    assert!(s.take_gk_news());
    let tracked = vec!["c:a".to_string(), "c:b".to_string(), "r:00:1".to_string()];
    let first = s.gk_floors_moved(&tracked);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].1.as_ref().map(|f| f.0.epoch), Some(3));
    assert_eq!(first[1], ("c:b".to_string(), None));
    assert!(s.gk_floors_moved(&tracked).is_empty());
    // Another device raised c:a and c:z: c:z is not tracked here
    let theirs = floor_page(&vault, 2, 2, &[floor_row("c:a", 5), floor_row("c:z", 5)]);
    s.on_reply(&AccountReply::VaultConflict {
        k: "gkf.0".into(),
        blob: Some(theirs),
    });
    let raised = s.gk_floors_moved(&tracked);
    assert_eq!(raised.len(), 1);
    assert_eq!(raised[0].0, "c:a");
    assert_eq!(raised[0].1.as_ref().map(|f| f.0.epoch), Some(5));
}

/// P3: every pin is timed once the pages are in, at every connection; a pin made or
/// changed later from then. A pin made on a group key's word is a pin like any other.
#[test]
fn pins_are_timed_at_every_connection_and_when_made() {
    let (me, bob) = (account(1), account(2));
    let mut s = sync_for(&me);
    let (check, _) = s.check_peer(&bob.id, "bob", &bob.identity.public_key().serialize());
    assert_eq!(check, PinCheck::New);
    let raw = crate::group_state::raw_ik(&bob.identity.public_key().serialize()).unwrap();
    s.gk_on(true);
    let now = crate::time::now_millis() / 1000;
    let later = now + 2 * crate::group_key::CLOCK_SLACK;
    assert_eq!(GkPins::pin(&s, &bob.id), Some(raw));
    assert_eq!(GkPins::pin_then(&s, &bob.id, later), PinThen::Pin(raw));
    assert_eq!(GkPins::pin_then(&s, &bob.id, now - 3600), PinThen::Unknown);
    let carol = account(3);
    let raw_c = crate::group_state::raw_ik(&carol.identity.public_key().serialize()).unwrap();
    GkPins::pin_new(&mut s, carol.id, raw_c, now);
    assert_eq!(GkPins::pin(&s, &carol.id), Some(raw_c));
    assert_eq!(GkPins::pin_then(&s, &carol.id, later), PinThen::Pin(raw_c));
}

/// A group key's writer blob, joiner or candidate for this account is checked against its
/// own identity, which `learn` never pins: one under another key is not pinned as this
/// account's, nor saved. Its time stays the book's (`pin_then`): none for a pin never made.
#[test]
fn this_accounts_own_pin_for_the_group_key_is_its_identity() {
    let me = account(1);
    let mut s = sync_for(&me);
    let own = crate::group_state::raw_ik(&me.identity.public_key().serialize()).unwrap();
    assert_eq!(GkPins::pin(&s, &me.id), Some(own));
    let other = account(2);
    let theirs = crate::group_state::raw_ik(&other.identity.public_key().serialize()).unwrap();
    s.gk_on(true);
    s.gk.send.clear();
    let now = crate::time::now_millis() / 1000;
    GkPins::pin_new(&mut s, me.id, theirs, now);
    assert_eq!(
        GkPins::pin(&s, &me.id),
        Some(own),
        "a foreign key pinned as ours"
    );
    assert!(s.pins.get(&me.id).is_none(), "our own account is not a pin");
    assert!(s.gk.send.is_empty(), "nothing saved: {:?}", s.gk.send);
    let later = now + 2 * crate::group_key::CLOCK_SLACK;
    assert_eq!(GkPins::pin_then(&s, &me.id, later), PinThen::None);
}

/// A pin for this account an rc of 1.14 saved, from the first blob for it that came: a
/// foreign key there counts for nothing, at a blob or at a fold; this account's own
/// identity there keeps its time.
#[test]
fn a_foreign_pin_saved_for_this_account_counts_for_nothing() {
    let later = crate::time::now_millis() / 1000 + 2 * crate::group_key::CLOCK_SLACK;
    let me = account(1);
    let own = crate::group_state::raw_ik(&me.identity.public_key().serialize()).unwrap();
    let other = account(2);
    let mut s = sync_for(&me);
    s.check_peer(&me.id, "", &other.identity.public_key().serialize());
    s.gk_on(true);
    assert_eq!(GkPins::pin(&s, &me.id), Some(own));
    assert_eq!(GkPins::pin_then(&s, &me.id, later), PinThen::None);
    let mut s = sync_for(&me);
    s.check_peer(&me.id, "", &me.identity.public_key().serialize());
    s.gk_on(true);
    assert_eq!(GkPins::pin_then(&s, &me.id, later), PinThen::Pin(own));
}

/// K1, part 4: kept history under the group key, writer and reader, and the re-seal at
/// a seat-key rotation, against the relay's answers built from the wire types.
mod kept {
    use super::*;
    use crate::group_key::build::world;
    use crate::group_key::{
        chain_seal, history_row, open_chain_seal, open_history_row, open_self_row, self_row, Epoch,
        Group, GroupKind, HistoryEntry, Me, MemberId, RowBase, SeatRef,
    };
    use crate::log::{
        chain_epoch, open_chain_entry, seal_chain_entry, self_open_state, self_wrap_state, Chain,
        StaticKey, MAX_CHAIN, MAX_CHAIN_INDEX,
    };
    use voipc_protocol::gk::{self, GkChainKey, RowMaker, SelfRowIn};
    use voipc_protocol::messages::{ChainKeys, LogEntry, OwnChain};

    const CONV: &str = "c:lounge";
    const GEN: [u8; 16] = [3; 16];

    fn epoch_of(e: u32) -> GkEpoch {
        GkEpoch {
            group: CONV.into(),
            gen: GEN,
            epoch: e,
            d_e: [e as u8; 32],
            ck: Zeroizing::new([0x40 ^ e as u8; 32]),
        }
    }

    fn gk_sync(me: &Account) -> AccountSync {
        let mut s = sync_for(me);
        s.set_protocol(GROUP_KEY_SINCE);
        s
    }

    fn reply(s: &mut AccountSync, r: AccountReply) -> (Vec<ClientMessage>, Vec<Event>) {
        s.on_reply(&r).expect("handled")
    }

    fn own_chains(newest: Option<u32>, chains: Vec<OwnChain>) -> AccountReply {
        AccountReply::OwnChains {
            conv: CONV.into(),
            newest,
            chains,
            more: false,
        }
    }

    /// `(chain epoch, self_wrap, link, sealed)` of the one `EpochChainStart` of `out`.
    #[allow(clippy::type_complexity)]
    fn chain_start(
        out: &[ClientMessage],
        gk_e: u32,
    ) -> (u32, Vec<u8>, Option<(u32, Vec<u8>)>, Vec<u8>) {
        match &sent(out, "EpochChainStart")[..] {
            [AccountRequest::EpochChainStart {
                conv,
                epoch,
                self_wrap,
                link,
                group,
                gen,
                gk_epoch,
                sealed,
                last,
            }] => {
                assert_eq!(
                    (conv.as_str(), group.as_str(), *gen, *gk_epoch, *last),
                    (CONV, CONV, GEN, gk_e, true)
                );
                (*epoch, self_wrap.clone(), link.clone(), sealed.clone())
            }
            other => panic!("not one chain start: {other:?}"),
        }
    }

    fn appended(out: &[ClientMessage]) -> (u32, Vec<u8>) {
        match &sent(out, "LogAppend")[..] {
            [AccountRequest::LogAppend { epoch, ct, .. }] => (*epoch, ct.clone()),
            other => panic!("not one append: {other:?}"),
        }
    }

    fn stored_at(s: &mut AccountSync, epoch: u32) -> Vec<ClientMessage> {
        let r = AccountReply::ChainStored {
            conv: CONV.into(),
            epoch,
            behind: false,
        };
        reply(s, r).0
    }

    fn seal_of(owner: [u8; 16], chain: u32, index: u32, sealed: &[u8]) -> Option<Vec<u8>> {
        let ep = epoch_of(4);
        let g = Group::new(GroupKind::Text, CONV, GEN).unwrap();
        let e = Epoch { e: 4, d_e: ep.d_e };
        let m = MemberId::Account(owner);
        open_chain_seal(&g, &e, &m, chain, index, &ep.ck, sealed)
            .ok()
            .map(|s| s.to_vec())
    }

    /// Part 4, open choice 12: a post under the group key starts a gk chain, one
    /// `EpochChainStart` sealed under its epoch's key, numbered past every 0010 chain and
    /// packed `chain << 1 | index` above every 0010 epoch of the writer. Its posts go on
    /// it in that epoch; the next epoch starts the next chain.
    #[test]
    fn a_post_under_the_group_key_starts_one_chain_per_epoch_sealed_under_its_key() {
        let me = account(1);
        let mut s = gk_sync(&me);
        let out = s.send_channel_gk(CONV, envelope("m1", "one", None), 1, None, epoch_of(4));
        assert_eq!(sent(&out, "OwnChains").len(), 1);
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        let (epoch, self_wrap, link, sealed) = chain_start(&out, 4);
        assert!(
            sent(&out, "LogAppend").is_empty(),
            "not before it is stored"
        );
        let chain = epoch >> 1;
        assert!(chain > MAX_CHAIN, "a gk chain by its number");
        assert!(epoch > chain_epoch(600, MAX_CHAIN_INDEX).unwrap());
        assert_eq!(
            (epoch & 1, link),
            (0, None),
            "no link without the right to share"
        );
        let state = seal_of(me.id, chain, 0, &sealed).expect("sealed under the epoch's key");
        let start = me.kept.open_state(&self_wrap, CONV, &me.id, epoch).unwrap();
        assert_eq!(state, start.to_vec(), "its start for our other devices");
        let (at, ct) = appended(&stored_at(&mut s, epoch));
        assert_eq!(at, epoch);
        let (env, sent_at) =
            open_chain_entry(&start, CONV, &me.id, at, &me.logkey.public(), &ct).unwrap();
        assert_eq!(crate::envelope::open_envelope(&env).text, "one");
        assert_eq!(sent_at, 1);
        // The same epoch: the same chain, at once
        let out = s.send_channel_gk(CONV, envelope("m2", "two", None), 2, None, epoch_of(4));
        assert_eq!(appended(&out).0, epoch);
        // The next epoch: the next chain
        let out = s.send_channel_gk(CONV, envelope("m3", "three", None), 3, None, epoch_of(5));
        assert!(sent(&out, "LogAppend").is_empty());
        let (next, ..) = chain_start(&out, 5);
        assert_eq!(next >> 1, chain + 1);
        // A post whose group is not the channel's is kept by nobody
        let mut other = epoch_of(6);
        other.group = "c:elsewhere".into();
        assert!(s
            .send_channel_gk(CONV, envelope("m4", "x", None), 4, None, other)
            .is_empty());
    }

    /// RV r-attackers:2721: the start of a gk chain is kept for our other devices under
    /// the account's kept key (`item.kept`), and never under the log key. The log key's
    /// public half is in the relay's database, so whoever breaks X25519 holds its private
    /// half: with the chain's stored row and the kept entry, that must open nothing. Every
    /// device of the account, a new one included, opens it from the vault.
    #[test]
    fn a_gk_chains_start_does_not_open_from_the_log_key_alone() {
        let me = account(1);
        let mut s = gk_sync(&me);
        s.send_channel_gk(CONV, envelope("m1", "one", None), 1, None, epoch_of(4));
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        let (epoch, self_wrap, _, _) = chain_start(&out, 4);
        let (at, ct) = appended(&stored_at(&mut s, epoch));
        // The relay's rows and the log key: all a quantum computer has of this account
        let from_logkey = self_open_state(&me.logkey, &self_wrap, CONV, &me.id, epoch);
        assert!(
            from_logkey.is_err(),
            "the log key alone opens the chain's start, and with it the kept post: {:?}",
            from_logkey.ok().map(|start| open_chain_entry(
                &start,
                CONV,
                &me.id,
                at,
                &me.logkey.public(),
                &ct
            )
            .map(|(env, _)| crate::envelope::open_envelope(&env).text))
        );
        // A new device of the account: the kept keys came with the vault
        let again = KeptKeys::from_bytes(&me.kept.to_bytes()).unwrap();
        let start = again.open_state(&self_wrap, CONV, &me.id, epoch).unwrap();
        let (env, _) =
            open_chain_entry(&start, CONV, &me.id, at, &me.logkey.public(), &ct).unwrap();
        assert_eq!(crate::envelope::open_envelope(&env).text, "one");
        assert!(
            KeptKeys::generate()
                .open_state(&self_wrap, CONV, &me.id, epoch)
                .is_err(),
            "another account's kept key"
        );
    }

    /// `bob`, who shares, with one finished gk chain under epoch 4: its number and start.
    fn sharer_with_a_gk_chain(bob: &Account) -> (AccountSync, u32, Zeroizing<[u8; 32]>) {
        let mut w = gk_sync(bob);
        w.set_share(true);
        w.send_channel_gk(CONV, envelope("b1", "before", None), 1, None, epoch_of(4));
        let (out, _) = reply(&mut w, own_chains(Some(600), Vec::new()));
        let (epoch, self_wrap, link, _) = chain_start(&out, 4);
        assert_eq!((epoch & 1, link), (0, None), "nothing to link back to");
        appended(&stored_at(&mut w, epoch));
        let start = bob
            .kept
            .open_state(&self_wrap, CONV, &bob.id, epoch)
            .unwrap();
        (w, epoch >> 1, start)
    }

    /// The keys of `joiner` as the relay answers a `LogKeys`: its kept key first, if it
    /// has one, then its log key.
    fn joiner_keys(w: &mut AccountSync, joiner: &Account, kem: bool) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        if kem {
            let kems = AccountReply::KeptKems {
                keys: vec![joiner.kem()],
            };
            out.extend(reply(w, kems).0);
        }
        let found = AccountReply::LogKeysFound {
            keys: vec![joiner.info("joiner")],
        };
        out.extend(reply(w, found).0);
        out
    }

    /// The one row of `out`'s one `ChainPut`, at the chain epoch `at`.
    fn the_row(out: &[ClientMessage], at: u32) -> voipc_protocol::messages::ChainRow {
        match &sent(out, "ChainPut")[..] {
            [AccountRequest::ChainPut {
                epoch, wraps, last, ..
            }] => {
                assert_eq!((*epoch, *last, wraps.len()), (at, true, 1), "{wraps:?}");
                wraps[0].clone()
            }
            other => panic!("not one ChainPut: {other:?}"),
        }
    }

    /// RV r-attackers:2721, the second path: a sharer gives a newcomer the start of its
    /// newest gk chain, and by the links every older one, in a row sealed to the
    /// newcomer's kept key as well as to the X25519 of the two log keys. Whoever breaks
    /// X25519 holds both log keys' private halves and the row from the relay, and opens
    /// nothing; the newcomer opens it with its kept keys, which a seat-key rotation leaves
    /// as they are.
    #[test]
    fn a_sharers_row_of_a_gk_start_to_a_newcomer_is_sealed_to_its_kept_key_too() {
        let (me, bob, eve) = (account(1), account(2), account(3));
        let (mut w, chain, start) = sharer_with_a_gk_chain(&bob);
        let pending = AccountReply::LogPending {
            conv: CONV.into(),
            joiners: vec![me.id],
        };
        let (out, _) = reply(&mut w, pending);
        assert_eq!(sent(&out, "LogKeys").len(), 1, "{out:?}");
        // A stranger's kept key is not kept, as a stranger's log key is not (R1 F8)
        reply(
            &mut w,
            AccountReply::KeptKems {
                keys: vec![eve.kem()],
            },
        );
        assert!(w.kems_heard.is_empty());
        let out = joiner_keys(&mut w, &me, true);
        assert_eq!(sent(&out, "WrapsFetch").len(), 1, "{out:?}");
        let (out, _) = reply(&mut w, empty_wraps(CONV));
        let row = the_row(&out, chain << 1);
        assert_eq!((row.recipient, row.index), (me.id, 0));
        assert_eq!(row.wrapped.len(), crate::log::PQ_ROW_BYTES);
        // Both log keys, as Shor gives them from the relay's database
        let x = StaticKey::new(&me.logkey, &bob.logkey.public()).unwrap();
        assert!(
            x.open_state(&row.wrapped, CONV, &bob.id, chain << 1, &me.id)
                .is_err(),
            "not of the static shape"
        );
        assert!(
            x.open_state_pq(&eve.kept, &row.wrapped, CONV, &bob.id, chain << 1, &me.id)
                .is_err(),
            "not without the newcomer's kept key"
        );
        let opened = x
            .open_state_pq(&me.kept, &row.wrapped, CONV, &bob.id, chain << 1, &me.id)
            .unwrap();
        assert_eq!(*opened, *start);
        // The newcomer's seat keys rotate; its kept keys, and what they open, stay
        let mut s = gk_sync(&me);
        s.gk_on(true);
        stored(&mut s, ITEM_SEAT_KEM, 1);
        s.seat_keys_rotate();
        stored(&mut s, ITEM_SEAT_KEM, 2);
        let kept = s.kept_keys().unwrap();
        assert_eq!(kept.kem_public(), me.kept.kem_public());
        let opened = x
            .open_state_pq(kept, &row.wrapped, CONV, &bob.id, chain << 1, &me.id)
            .unwrap();
        assert_eq!(*opened, *start);
    }

    /// RV g4 review2 (chains.rs:1461): a sharer answers a newcomer at every gk top it has,
    /// as before the cap of the first repair. A gk chain links back only while its device
    /// shares, so each epoch a device posted in without sharing leaves a top of its own,
    /// and each carries history nothing else reaches. The newest goes last, and its frame
    /// ends the wait. The relay keeps a row at each: it counts the sharer's tops.
    #[test]
    fn a_sharer_answers_a_newcomer_at_every_gk_top() {
        let (me, bob) = (account(1), account(2));
        let mut w = gk_sync(&bob);
        w.send_channel_gk(CONV, envelope("b4", "four", None), 1, None, epoch_of(4));
        let (out, _) = reply(&mut w, own_chains(Some(600), Vec::new()));
        let mut chains = Vec::new();
        let mut out = out;
        for e in 4..=10u32 {
            if e > 4 {
                let env = envelope(&format!("b{e}"), "more", None);
                out = w.send_channel_gk(CONV, env, u64::from(e), None, epoch_of(e));
            }
            let (epoch, _, link, _) = chain_start(&out, e);
            assert_eq!(link, None, "it did not share then");
            appended(&stored_at(&mut w, epoch));
            chains.push(epoch >> 1);
        }
        w.set_share(true);
        let pending = AccountReply::LogPending {
            conv: CONV.into(),
            joiners: vec![me.id],
        };
        let (mut out, _) = reply(&mut w, pending);
        if !sent(&out, "OwnChains").is_empty() {
            out = reply(&mut w, own_chains(Some(600), Vec::new())).0;
        }
        assert_eq!(sent(&out, "LogKeys").len(), 1, "{out:?}");
        joiner_keys(&mut w, &me, true);
        let (mut out, _) = reply(&mut w, empty_wraps(CONV));
        let mut at = Vec::new();
        while let [AccountRequest::ChainPut {
            epoch, wraps, last, ..
        }] = &sent(&out, "ChainPut")[..]
        {
            assert_eq!(wraps.len(), 1);
            assert_eq!(wraps[0].wrapped.len(), crate::log::PQ_ROW_BYTES);
            at.push((*epoch >> 1, *last));
            out = stored_at(&mut w, *epoch);
        }
        assert_eq!(chains.len(), 7);
        let expect: Vec<(u32, bool)> = chains
            .iter()
            .enumerate()
            .map(|(i, c)| (*c, i + 1 == chains.len()))
            .collect();
        assert_eq!(at, expect);
    }

    /// RV g4 review (sync.rs:2949): a kept key the relay asked to send again later goes
    /// again at the next tick, not in answer to the refusal: the relay's answer costs it
    /// no token, so that would loop at round-trip speed.
    #[test]
    fn a_kept_key_refused_for_now_goes_again_at_the_next_tick_only() {
        let me = account(1);
        let mut s = gk_sync(&me);
        assert!(matches!(
            s.kem_first(),
            Some(ClientMessage::Account(
                AccountRequest::KeptKemPublish { .. }
            ))
        ));
        let slow = AccountReply::Error {
            request: "KeptKemPublish".into(),
            reason: "Too many requests at once; slow down.".into(),
        };
        let (out, _) = reply(&mut s, slow);
        assert!(
            sent(&out, "KeptKemPublish").is_empty(),
            "sent again in answer to the refusal"
        );
        assert_eq!(sent(&s.tick().0, "KeptKemPublish").len(), 1);
        assert!(sent(&s.tick().0, "KeptKemPublish").is_empty(), "once");
    }

    /// RV g4 review (sync.rs:1386): what `KeptKems` brings is held only as a Kyber1024 key
    /// and a signature are sized, until its `LogKeysFound`: a relay that never sends that
    /// cannot fill this device's memory with frames of junk for every peer.
    #[test]
    fn a_kept_key_of_the_wrong_size_is_not_held() {
        let (me, bob) = (account(1), account(2));
        let mut s = gk_sync(&me);
        s.ask_keys([bob.id]);
        let mut big = bob.kem();
        big.kem.resize(60_000, 0);
        let mut long_sig = bob.kem();
        long_sig.sig.resize(60_000, 0);
        reply(
            &mut s,
            AccountReply::KeptKems {
                keys: vec![big, long_sig],
            },
        );
        assert!(s.kems_heard.is_empty());
        // The control: one of the right sizes is held
        reply(
            &mut s,
            AccountReply::KeptKems {
                keys: vec![bob.kem()],
            },
        );
        assert_eq!(s.kems_heard.len(), 1);
    }

    /// A newcomer whose kept key the relay did not have at first (it published it a moment
    /// after it joined) is asked about once more; one still without gets a blank row
    /// there, of the hybrid shape, as one without a log key does. Never a row of the
    /// static shape alone.
    #[test]
    fn a_newcomer_without_a_kept_key_is_asked_once_more_then_gets_a_blank() {
        let (me, bob) = (account(1), account(2));
        for second_time in [true, false] {
            let (mut w, chain, start) = sharer_with_a_gk_chain(&bob);
            let pending = AccountReply::LogPending {
                conv: CONV.into(),
                joiners: vec![me.id],
            };
            reply(&mut w, pending);
            joiner_keys(&mut w, &me, false);
            let (out, _) = reply(&mut w, empty_wraps(CONV));
            assert!(sent(&out, "ChainPut").is_empty(), "{out:?}");
            assert_eq!(sent(&out, "LogKeys").len(), 1, "asked once more: {out:?}");
            let out = joiner_keys(&mut w, &me, second_time);
            let row = the_row(&out, chain << 1);
            assert_eq!(row.wrapped.len(), crate::log::PQ_ROW_BYTES);
            let x = StaticKey::new(&me.logkey, &bob.logkey.public()).unwrap();
            let opened = x.open_state_pq(&me.kept, &row.wrapped, CONV, &bob.id, chain << 1, &me.id);
            if second_time {
                assert_eq!(*opened.unwrap(), *start);
            } else {
                assert!(opened.is_err(), "a blank");
                assert!(x
                    .open_state(&row.wrapped, CONV, &bob.id, chain << 1, &me.id)
                    .is_err());
            }
        }
    }

    /// The first sign-in of an account with no kept keys makes them, and starts no gk
    /// chain under them before the vault keeps them: another device's may win, and then
    /// theirs are what this device wraps under and publishes.
    #[test]
    fn kept_keys_made_here_wait_for_the_vault_and_another_devices_win() {
        let me = account(1);
        let vault = Vault::create(RELAY, "me");
        let blobs = vec![VaultBlob {
            version: 1,
            ..vault.seal_item(ITEM_LOGKEY, 1, &me.logkey.to_bytes())
        }];
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault,
            identity: me.identity,
            recovery: None,
            binding: None,
            keyed: false,
            login_key: None,
            blobs,
        };
        let (mut s, first) = AccountSync::start(&signed, me.id, LogMemory::default(), false);
        s.prefs.cloud = true;
        s.set_protocol(GROUP_KEY_SINCE);
        assert_eq!(put_of(&first).0, ITEM_KEPT);
        s.send_channel_gk(CONV, envelope("m1", "one", None), 1, None, epoch_of(4));
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        assert!(
            sent(&out, "EpochChainStart").is_empty(),
            "not before the vault keeps the kept keys: {out:?}"
        );
        assert!(sent(&s.tick().0, "KeptKemPublish").is_empty());
        let theirs = KeptKeys::generate();
        let blob = VaultBlob {
            version: 1,
            ..signed.vault.seal_item(ITEM_KEPT, 1, &theirs.to_bytes())
        };
        let conflict = AccountReply::VaultConflict {
            k: ITEM_KEPT.into(),
            blob: Some(blob),
        };
        let (out, _) = reply(&mut s, conflict);
        match &sent(&out, "KeptKemPublish")[..] {
            [AccountRequest::KeptKemPublish { kem, sig }] => {
                assert_eq!(kem, &theirs.kem_public());
                let ik = me.identity.public_key().serialize();
                assert!(crate::log::kem_endorsed(&ik, &me.id, kem, sig));
            }
            other => panic!("not one KeptKemPublish: {other:?}"),
        }
        let (epoch, self_wrap, _, _) = chain_start(&out, 4);
        assert!(theirs.open_state(&self_wrap, CONV, &me.id, epoch).is_ok());
        // Once a sign-in: not again
        assert!(sent(&s.tick().0, "KeptKemPublish").is_empty());
    }

    fn gone(s: &mut AccountSync) -> (Vec<ClientMessage>, Vec<Event>) {
        let r = AccountReply::Error {
            request: "EpochChainStart".into(),
            reason: "That epoch's key is gone here; the next post starts anew.".into(),
        };
        reply(s, r)
    }

    fn not_kept(events: &[Event]) -> bool {
        events.iter().any(|e| matches!(e, Event::NotKept { .. }))
    }

    /// T1e D/E (J8F): a gk chain start the relay refuses as gone (its epoch is no longer
    /// the head, nor the one before within `HOLD_MS`) loses no post. The post waits to be
    /// filed again under the newer head the host offers it at (`group_state::Copies`),
    /// once; a post under another epoch goes on; a second such refusal of the same post,
    /// or no offer within `GK_GONE_WAIT_MS`, says it is not kept.
    #[test]
    fn a_gk_chain_start_refused_as_gone_is_filed_again_under_a_newer_head_once() {
        let me = account(1);
        let mut s = gk_sync(&me);
        let one = envelope("m1", "one", None);
        s.send_channel_gk(CONV, one.clone(), 1, None, epoch_of(4));
        reply(&mut s, AccountReply::LogJoined { conv: CONV.into() });
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        chain_start(&out, 4);
        // A post under the next epoch waits behind that start
        let two = envelope("m2", "two", None);
        assert!(s
            .send_channel_gk(CONV, two.clone(), 2, None, epoch_of(5))
            .is_empty());
        let (out, events) = gone(&mut s);
        assert!(!not_kept(&events), "{events:?}");
        // The writer starts over: the post under 5 goes on its own chain
        assert_eq!(sent(&out, "OwnChains").len(), 1, "{out:?}");
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        let (five, ..) = chain_start(&out, 5);
        assert_eq!(appended(&stored_at(&mut s, five)).0, five);
        // Offered again under the head, it is filed there, once
        let out = s.send_channel_gk(CONV, one.clone(), 1, None, epoch_of(6));
        let (six, ..) = chain_start(&out, 6);
        let (at, ct) = appended(&stored_at(&mut s, six));
        assert_eq!(at, six);
        assert!(!ct.is_empty());
        assert!(s
            .send_channel_gk(CONV, one.clone(), 1, None, epoch_of(7))
            .is_empty());
        let (_, events) = s.tick();
        assert!(!not_kept(&events), "{events:?}");
        // Refused as gone a second time: told at once
        let three = envelope("m3", "three", None);
        let out = s.send_channel_gk(CONV, three.clone(), 3, None, epoch_of(8));
        chain_start(&out, 8);
        assert!(!not_kept(&gone(&mut s).1));
        let out = s.send_channel_gk(CONV, three.clone(), 3, None, epoch_of(9));
        let (out, _) = match sent(&out, "OwnChains").len() {
            0 => (out, vec![]),
            _ => reply(&mut s, own_chains(Some(600), Vec::new())),
        };
        chain_start(&out, 9);
        assert!(not_kept(&gone(&mut s).1), "lost the second time");
        assert!(s
            .send_channel_gk(CONV, three, 3, None, epoch_of(10))
            .is_empty());
        // Not offered again in time: told when the wait is over, and not filed after
        let four = envelope("m4", "four", None);
        let out = s.send_channel_gk(CONV, four.clone(), 4, None, epoch_of(11));
        let (out, _) = match sent(&out, "OwnChains").len() {
            0 => (out, vec![]),
            _ => reply(&mut s, own_chains(Some(600), Vec::new())),
        };
        chain_start(&out, 11);
        assert!(!not_kept(&gone(&mut s).1));
        let now = crate::time::now_millis();
        s.gk_gone_tick(now + GK_GONE_WAIT_MS - 1_000);
        assert!(!not_kept(&s.later), "still waits");
        s.gk_gone_tick(now + GK_GONE_WAIT_MS + 1_000);
        assert!(not_kept(&std::mem::take(&mut s.later)));
        assert!(s
            .send_channel_gk(CONV, four, 4, None, epoch_of(12))
            .is_empty());
    }

    /// Part 4, open choice 12: chain epochs round-trip past 2²⁰, a 0010 chain's and a gk
    /// chain's, and a writer's first gk chain lies above its last 0010 epoch.
    #[test]
    fn chain_epochs_round_trip_past_2_20_and_gk_chains_lie_above_0010_ones() {
        for chain in [1, 7, MAX_CHAIN] {
            let e = chains::chain_at(chain, 5).unwrap();
            assert_eq!(crate::log::epoch_parts(e), (chain, 5));
        }
        for chain in [MAX_CHAIN + 1, 1 << 24, (1 << 31) - 1] {
            for index in [0, 1] {
                let e = chains::chain_at(chain, index).unwrap();
                assert_eq!((e >> 1, e & 1), (chain, index));
            }
            assert!(
                chains::chain_at(chain, 2).is_none(),
                "a gk chain has two indexes"
            );
        }
        assert!(chains::chain_at(1 << 31, 0).is_none(), "past the u32");
        let me = account(1);
        for newest in [3, 600, MAX_CHAIN - 1] {
            let mut s = gk_sync(&me);
            s.send_channel_gk(CONV, envelope("m", "x", None), 1, None, epoch_of(4));
            let (out, _) = reply(&mut s, own_chains(Some(newest), Vec::new()));
            let (epoch, ..) = chain_start(&out, 4);
            assert!(
                epoch > chain_epoch(newest, MAX_CHAIN_INDEX).unwrap(),
                "{newest}"
            );
        }
        // Past the last 0010 chain no epoch is left above it
        let mut s = gk_sync(&me);
        s.send_channel_gk(CONV, envelope("m", "x", None), 1, None, epoch_of(4));
        let (out, events) = reply(&mut s, own_chains(Some(MAX_CHAIN), Vec::new()));
        assert!(sent(&out, "EpochChainStart").is_empty());
        assert!(events.iter().any(|e| matches!(e, Event::NotKept { .. })));
    }

    /// Part 4: with the right to share, a gk chain links back to the chain before, and
    /// its seal holds index 1, so the link opens for nobody the seal reaches. A newcomer
    /// a sharer gives the start (index 0) reads the chain's entries at index 1 too, and
    /// the older chain by the link; a reader whose past epoch the host cannot give is
    /// read that way.
    #[test]
    fn a_sharers_gk_chain_links_back_and_its_start_reads_its_entries() {
        let (me, bob) = (account(1), account(2));
        let mut w = gk_sync(&bob);
        w.set_share(true);
        let older = epoch_key();
        let older_wrap = self_wrap_state(
            &bob.logkey,
            &older,
            CONV,
            &bob.id,
            chain_epoch(3, 0).unwrap(),
        );
        w.send_channel_gk(CONV, envelope("b1", "linked", None), 1, None, epoch_of(4));
        let older_chain = OwnChain {
            chain: 3,
            top: 2,
            done: true,
            self_wrap: older_wrap,
            older: None,
        };
        let (out, _) = reply(&mut w, own_chains(Some(3), vec![older_chain]));
        let (epoch, self_wrap, link, sealed) = chain_start(&out, 4);
        let chain = epoch >> 1;
        assert_eq!(epoch & 1, 1, "entries at index 1");
        let start = bob
            .kept
            .open_state(&self_wrap, CONV, &bob.id, chain << 1)
            .unwrap();
        let (to, row) = link.expect("a back-link");
        assert_eq!(to, 3);
        let at = Chain {
            conv: CONV,
            owner: &bob.id,
            chain,
        };
        assert_eq!(*at.open_link(&start, 3, &row).unwrap(), *older);
        assert!(
            seal_of(bob.id, chain, 0, &sealed).is_none(),
            "index 0 is sealed to nobody"
        );
        let state1 = seal_of(bob.id, chain, 1, &sealed).unwrap();
        assert_ne!(state1, start.to_vec());
        let (at, ct) = appended(&stored_at(&mut w, epoch));
        assert_eq!(at, epoch);
        assert!(open_chain_entry(
            &Zeroizing::new(state1.try_into().unwrap()),
            CONV,
            &bob.id,
            at,
            &bob.logkey.public(),
            &ct
        )
        .is_ok());

        // A reader: the seal first, then a sharer's rows once the host has no key
        let mut s = gk_sync(&me);
        keys_answer(&mut s, vec![bob.info("bob")]);
        s.enter(CONV);
        let (out, _) = reply(&mut s, AccountReply::LogJoined { conv: CONV.into() });
        assert_eq!(sent(&out, "ChainFetch").len(), 1);
        let page = AccountReply::ChainPage {
            conv: CONV.into(),
            entries: vec![LogEntry {
                seq: 1,
                sender: bob.id,
                epoch,
                server_at: 9,
                ct: ct.clone(),
            }],
            more: false,
            owed: Vec::new(),
            skipped: 0,
            upto: 1,
            floor: 0,
            window: 0,
        };
        let (out, _) = reply(&mut s, page.clone());
        match &sent(&out, "EpochChainKeys")[..] {
            [AccountRequest::EpochChainKeys { chains, .. }] => {
                assert_eq!(chains, &vec![(bob.id, chain)])
            }
            other => panic!("{other:?}"),
        }
        let key = GkChainKey {
            owner: bob.id,
            chain,
            index: 1,
            group: CONV.into(),
            gen: GEN,
            epoch: 4,
            sealed,
        };
        let keys = AccountReply::EpochChainKeys {
            conv: CONV.into(),
            keys: vec![key],
        };
        reply(&mut s, keys);
        assert_eq!(s.take_gk_past(), vec![(CONV.to_string(), GEN, 4)]);
        let out = s.gk_past_none(CONV, GEN, 4);
        assert_eq!(
            sent(&out, "ChainFetch").len(),
            1,
            "read again, by a sharer's rows"
        );
        let (out, _) = reply(&mut s, page);
        let asks = match &sent(&out, "WrapsPage")[..] {
            [AccountRequest::WrapsPage { asks, .. }] => asks.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!((asks[0].owner, asks[0].chain), (bob.id, chain));
        // The sharer's row to us is a hybrid one, to our kept key (RV r-attackers:2721)
        let sk = StaticKey::new(&bob.logkey, &me.logkey.public()).unwrap();
        let kem = crate::log::KemKey::new(&me.kept.kem_public()).unwrap();
        let direct = sk.wrap_state_pq(&kem, &start, CONV, &bob.id, chain << 1, &me.id);
        let wraps = AccountReply::WrapsPage {
            conv: CONV.into(),
            keys: vec![ChainKeys {
                owner: bob.id,
                chain,
                self_wrap: None,
                direct: Some((0, direct)),
                seal: None,
                seat: None,
                down: Vec::new(),
                link: Some((3, row)),
                steps: Vec::new(),
            }],
            served: 1,
        };
        let (_, events) = reply(&mut s, wraps);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::ChannelMessage { seq: 1, .. })),
            "{events:?}"
        );
    }

    /// Part 4: an entry on a gk chain opens by the chain's seal once the host hands in
    /// the past epoch it is under; an entry on a 0010 chain whose number could be a gk
    /// one's is read as a 0010 one when the relay has no seal for it, and an older relay
    /// that refuses the ask has no gk chains.
    #[test]
    fn a_kept_entry_on_a_gk_chain_opens_once_the_host_hands_its_epoch() {
        let (me, bob) = (account(1), account(2));
        let ep = epoch_of(4);
        let chain = MAX_CHAIN + 8;
        let start = epoch_key();
        let g = Group::new(GroupKind::Text, CONV, GEN).unwrap();
        let e = Epoch { e: 4, d_e: ep.d_e };
        let owner = MemberId::Account(bob.id);
        let sealed = chain_seal(&g, &e, &owner, chain, 0, &ep.ck, &start).unwrap();
        let on_gk = chain << 1;
        let on_0010 = chain_epoch(600, 3).unwrap();
        let entry = |seq: i64, epoch: u32, text: &str| LogEntry {
            seq,
            sender: bob.id,
            epoch,
            server_at: 9,
            ct: seal_chain_entry(
                &start,
                CONV,
                &bob.id,
                epoch,
                &bob.logkey,
                &envelope(&format!("b{seq}"), text, None),
                5,
            ),
        };
        let mut s = gk_sync(&me);
        keys_answer(&mut s, vec![bob.info("bob")]);
        s.enter(CONV);
        reply(&mut s, AccountReply::LogJoined { conv: CONV.into() });
        let page = AccountReply::ChainPage {
            conv: CONV.into(),
            entries: vec![entry(1, on_gk, "kept"), entry(2, on_0010, "old")],
            more: false,
            owed: Vec::new(),
            skipped: 0,
            upto: 2,
            floor: 0,
            window: 0,
        };
        let (out, _) = reply(&mut s, page);
        match &sent(&out, "EpochChainKeys")[..] {
            [AccountRequest::EpochChainKeys { chains, .. }] => {
                assert_eq!(chains, &vec![(bob.id, chain), (bob.id, on_0010 >> 1)])
            }
            other => panic!("{other:?}"),
        }
        let key = GkChainKey {
            owner: bob.id,
            chain,
            index: 0,
            group: CONV.into(),
            gen: GEN,
            epoch: 4,
            sealed,
        };
        let keys = AccountReply::EpochChainKeys {
            conv: CONV.into(),
            keys: vec![key],
        };
        let (out, _) = reply(&mut s, keys);
        match &sent(&out, "WrapsPage")[..] {
            [AccountRequest::WrapsPage { asks, .. }] => {
                assert_eq!(
                    (asks[0].owner, asks[0].chain),
                    (bob.id, 600),
                    "a 0010 chain"
                )
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(s.take_gk_past(), vec![(CONV.to_string(), GEN, 4)]);
        assert!(s.take_gk_past().is_empty(), "asked once");
        let (_, events) = s.gk_past_in(&ep);
        let texts: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                Event::ChannelMessage { envelope, .. } => {
                    Some(crate::envelope::open_envelope(envelope).text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["kept".to_string()]);

        // An older relay refuses the ask: its chains are 0010 ones
        let mut s = gk_sync(&me);
        keys_answer(&mut s, vec![bob.info("bob")]);
        s.enter(CONV);
        reply(&mut s, AccountReply::LogJoined { conv: CONV.into() });
        let page = AccountReply::ChainPage {
            conv: CONV.into(),
            entries: vec![entry(2, on_0010, "old")],
            more: false,
            owed: Vec::new(),
            skipped: 0,
            upto: 2,
            floor: 0,
            window: 0,
        };
        reply(&mut s, page);
        let refused = AccountReply::Error {
            request: "EpochChainKeys".into(),
            reason: "This relay does not use the group key.".into(),
        };
        let (out, _) = reply(&mut s, refused);
        assert_eq!(sent(&out, "WrapsPage").len(), 1);
    }

    /// §5.11 step 2: at a rotation every kept row under the old self key is sealed again
    /// under the new one, and the old seat's row bases go into a history row, one per
    /// seed, from every keyholder that made rows to it. The old keys go only once that is
    /// stored and the relay reports every group re-seated.
    #[test]
    fn a_rotation_seals_the_kept_rows_again_and_keeps_the_old_seats_row_bases() {
        let me = account(1);
        let mut s = sync_for(&me);
        s.gk_on(true);
        stored(&mut s, ITEM_SEAT_KEM, 1);
        let old = s.take_seat_keys().unwrap();
        s.seat_keys_rotate();
        let out = stored(&mut s, ITEM_SEAT_KEM, 2);
        assert_eq!(sent(&out, "SelfRowsList").len(), 1);
        let keys = s.take_seat_keys().unwrap();
        let g = Group::new(GroupKind::Text, CONV, GEN).unwrap();
        let m = MemberId::Account(me.id);
        let old_seat = old.pair.public().seat(m);
        let s_m = Zeroizing::new([5u8; 32]);
        let holder = world::Holder::desktop(1);
        let older_seat = SeatRef {
            m,
            tag_sk: [1; 8],
            tag_sx: [2; 8],
        };
        let kept = HistoryEntry {
            k: holder.holder().id(),
            rb: Zeroizing::new([6; 32]),
        };
        let row = |seat: &SeatRef, seed: u32, kind: u8, sealed: Vec<u8>| SelfRowIn {
            group: CONV.into(),
            gen: GEN,
            seed,
            sk: seat.tag_sk,
            sx: seat.tag_sx,
            kind,
            sealed,
        };
        let rows = vec![
            row(
                &old_seat,
                2,
                gk::self_row::SELF_ROW,
                self_row(&g, 2, &old_seat, old.self_key(), &s_m),
            ),
            row(
                &older_seat,
                1,
                gk::self_row::HISTORY_ROW,
                history_row(
                    &g,
                    1,
                    &older_seat,
                    old.self_key(),
                    std::slice::from_ref(&kept),
                ),
            ),
        ];
        let page = AccountReply::SelfRows { rows, next: None };
        let (out, _) = reply(&mut s, page);
        let again = match &sent(&out, "SelfRowPut")[..] {
            [AccountRequest::SelfRowPut { rows }] => rows.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(again.len(), 2);
        let opened = open_self_row(&g, 2, &old_seat, keys.self_key(), &again[0].sealed);
        assert_eq!(*opened.unwrap(), *s_m);
        let opened = open_history_row(&g, 1, &older_seat, keys.self_key(), &again[1].sealed);
        assert_eq!(opened.unwrap(), vec![kept]);
        match &sent(&out, "RowMakers")[..] {
            [AccountRequest::RowMakers {
                group, gen, sk, sx, ..
            }] => assert_eq!(
                (group.as_str(), *gen, *sk, *sx),
                (CONV, GEN, old_seat.tag_sk, old_seat.tag_sx)
            ),
            other => panic!("{other:?}"),
        }
        let makers = AccountReply::RowMakers {
            makers: vec![RowMaker {
                from: holder.by().into(),
                s: 2,
                b: 1,
                v: 1,
            }],
            next: None,
        };
        reply(&mut s, makers);
        s.gk_reseated(2, 0);
        assert!(
            sent(&s.tick().0, "VaultPut").is_empty(),
            "the history row is not stored yet"
        );
        let (out, _) = reply(&mut s, AccountReply::SelfRowsStored { count: 2 });
        let history = match &sent(&out, "SelfRowPut")[..] {
            [AccountRequest::SelfRowPut { rows }] => rows[0].clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            (history.kind, history.seed, history.sk),
            (gk::self_row::HISTORY_ROW, 2, old_seat.tag_sk)
        );
        let entries = open_history_row(&g, 2, &old_seat, keys.self_key(), &history.sealed).unwrap();
        let me_old = Me { m, keys: &old.pair };
        let rb = RowBase::member_side(&g, 2, &me_old, &holder.holder(), &s_m).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].k, *entries[0].rb),
            (holder.holder().id(), *rb.secret())
        );
        reply(&mut s, AccountReply::SelfRowsStored { count: 1 });
        let (out, _) = s.tick();
        assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "the old keys dropped");
    }

    /// §5.11 step 2: a welcome to the old seat opened after the re-seal listed the rows
    /// (its self-row written under the new self key) still gets its history row, and the
    /// old keys wait for it.
    #[test]
    fn an_old_seats_self_row_written_late_gets_its_history_row_before_the_old_keys_go() {
        let me = account(1);
        let mut s = sync_for(&me);
        s.gk_on(true);
        stored(&mut s, ITEM_SEAT_KEM, 1);
        let old = s.take_seat_keys().unwrap();
        s.seat_keys_rotate();
        stored(&mut s, ITEM_SEAT_KEM, 2);
        let keys = s.take_seat_keys().unwrap();
        let listed = AccountReply::SelfRows {
            rows: Vec::new(),
            next: None,
        };
        assert!(sent(&reply(&mut s, listed).0, "RowMakers").is_empty());
        s.gk_reseated(2, 0);
        let g = Group::new(GroupKind::Text, CONV, GEN).unwrap();
        let old_seat = old.pair.public().seat(MemberId::Account(me.id));
        let s_m = Zeroizing::new([5u8; 32]);
        let late = SelfRowIn {
            group: CONV.into(),
            gen: GEN,
            seed: 3,
            sk: old_seat.tag_sk,
            sx: old_seat.tag_sx,
            kind: gk::self_row::SELF_ROW,
            sealed: self_row(&g, 3, &old_seat, keys.self_key(), &s_m),
        };
        let out = s.gk_self_rows(vec![late]);
        assert_eq!(sent(&out, "SelfRowPut").len(), 1);
        assert_eq!(sent(&out, "RowMakers").len(), 1, "its row makers are read");
        assert!(
            sent(&s.tick().0, "VaultPut").is_empty(),
            "the old keys wait"
        );
        let holder = world::Holder::desktop(1);
        let makers = AccountReply::RowMakers {
            makers: vec![RowMaker {
                from: holder.by().into(),
                s: 3,
                b: 1,
                v: 1,
            }],
            next: None,
        };
        reply(&mut s, makers);
        let (out, _) = reply(&mut s, AccountReply::SelfRowsStored { count: 1 });
        let history = match &sent(&out, "SelfRowPut")[..] {
            [AccountRequest::SelfRowPut { rows }] => rows[0].clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!((history.kind, history.seed), (gk::self_row::HISTORY_ROW, 3));
        let entries = open_history_row(&g, 3, &old_seat, keys.self_key(), &history.sealed).unwrap();
        assert_eq!(entries[0].k, holder.holder().id());
        reply(&mut s, AccountReply::SelfRowsStored { count: 1 });
        let (out, _) = s.tick();
        assert_eq!(put_of(&out).0, ITEM_SEAT_KEM, "the old keys dropped");
    }

    /// A 0010 chain made after gk ones (the switch turned off again) is numbered so its
    /// epochs lie above every gk chain's number: none of its entries reads as a gk one's.
    #[test]
    fn a_0010_chain_after_gk_chains_lies_above_them() {
        let me = account(1);
        let mut s = gk_sync(&me);
        let gk_chain = MAX_CHAIN + 5000;
        let start = epoch_key();
        let wrap = me.kept.wrap_state(&start, CONV, &me.id, gk_chain << 1);
        let own = OwnChain {
            chain: gk_chain,
            top: 0,
            done: true,
            self_wrap: wrap,
            older: None,
        };
        s.send_channel(CONV, envelope("m", "x", None), 1, None);
        reply(&mut s, own_chains(Some(gk_chain), vec![own]));
        let buckets = AccountReply::OwnBuckets {
            conv: CONV.into(),
            buckets: Vec::new(),
            more: false,
        };
        reply(&mut s, buckets);
        let ids = AccountReply::LogMemberIdsFound {
            conv: CONV.into(),
            ids: Vec::new(),
            more: false,
        };
        let (out, _) = reply(&mut s, ids);
        let epoch = match &sent(&out, "ChainPut")[..] {
            [AccountRequest::ChainPut { epoch, .. }] => *epoch,
            other => panic!("{other:?}"),
        };
        let (chain, index) = crate::log::epoch_parts(epoch);
        assert_eq!(index, 0);
        assert!(chain << 11 > gk_chain, "chain {chain}");
    }
    /// Plan 3b: a post the group key lets out again (a resend after `OLD_EPOCH` or
    /// `RATE`, under the next epoch) is kept once, under the epoch it first went under.
    #[test]
    fn a_post_let_out_again_is_kept_once() {
        let me = account(1);
        let mut s = gk_sync(&me);
        let post = envelope("m1", "one", None);
        s.send_channel_gk(CONV, post.clone(), 1, None, epoch_of(4));
        let (out, _) = reply(&mut s, own_chains(Some(600), Vec::new()));
        let (epoch, ..) = chain_start(&out, 4);
        assert_eq!(appended(&stored_at(&mut s, epoch)).0, epoch);
        assert!(
            s.send_channel_gk(CONV, post, 2, None, epoch_of(5))
                .is_empty(),
            "kept already"
        );
        let out = s.send_channel_gk(CONV, envelope("m2", "two", None), 3, None, epoch_of(5));
        assert_eq!(
            chain_start(&out, 5).0 >> 1,
            (epoch >> 1) + 1,
            "a new post is"
        );
    }

    /// A 0010 chain numbered 512 or more has entries whose epochs could be gk chains'
    /// (one candidate to every two): once one asked for is none, the rest of that chain's
    /// are not asked for.
    #[test]
    fn a_0010_chain_past_512_is_asked_for_as_gk_once() {
        let (me, bob) = (account(1), account(2));
        let start = epoch_key();
        let entry = |seq: i64, epoch: u32| LogEntry {
            seq,
            sender: bob.id,
            epoch,
            server_at: 9,
            ct: seal_chain_entry(
                &start,
                CONV,
                &bob.id,
                epoch,
                &bob.logkey,
                &envelope(&format!("b{seq}"), "x", None),
                5,
            ),
        };
        let mut s = gk_sync(&me);
        keys_answer(&mut s, vec![bob.info("bob")]);
        s.enter(CONV);
        reply(&mut s, AccountReply::LogJoined { conv: CONV.into() });
        let page = AccountReply::ChainPage {
            conv: CONV.into(),
            entries: (0..200)
                .map(|i| entry(i64::from(i) + 1, chain_epoch(600, i).unwrap()))
                .collect(),
            more: false,
            owed: Vec::new(),
            skipped: 0,
            upto: 200,
            floor: 0,
            window: 0,
        };
        let (out, _) = reply(&mut s, page);
        match &sent(&out, "EpochChainKeys")[..] {
            [AccountRequest::EpochChainKeys { chains, .. }] => {
                assert_eq!(chains.len(), gk::CHAIN_KEYS_MAX, "of 100 candidates")
            }
            other => panic!("{other:?}"),
        }
        let none = AccountReply::EpochChainKeys {
            conv: CONV.into(),
            keys: Vec::new(),
        };
        let (out, _) = reply(&mut s, none);
        assert!(
            sent(&out, "EpochChainKeys").is_empty(),
            "the rest not asked"
        );
        assert_eq!(sent(&out, "WrapsPage").len(), 1);
    }

    /// The account's seat keys rotated, with one kept self-row under the old self key:
    /// its re-sealed row is out in a `SelfRowPut`. The relay has answered every re-seal
    /// ask and re-seated every group.
    fn rotated_with_a_row_out(me: &Account) -> (AccountSync, Vec<SelfRowIn>) {
        let mut s = sync_for(me);
        s.gk_on(true);
        stored(&mut s, ITEM_SEAT_KEM, 1);
        let old = s.take_seat_keys().unwrap();
        s.seat_keys_rotate();
        stored(&mut s, ITEM_SEAT_KEM, 2);
        let g = Group::new(GroupKind::Text, CONV, GEN).unwrap();
        let old_seat = old.pair.public().seat(MemberId::Account(me.id));
        let sealed = self_row(&g, 2, &old_seat, old.self_key(), &Zeroizing::new([5; 32]));
        let rows = vec![SelfRowIn {
            group: CONV.into(),
            gen: GEN,
            seed: 2,
            sk: old_seat.tag_sk,
            sx: old_seat.tag_sx,
            kind: gk::self_row::SELF_ROW,
            sealed,
        }];
        let page = AccountReply::SelfRows { rows, next: None };
        let (out, _) = reply(&mut s, page);
        let put = match &sent(&out, "SelfRowPut")[..] {
            [AccountRequest::SelfRowPut { rows }] => rows.clone(),
            other => panic!("{other:?}"),
        };
        let makers = AccountReply::RowMakers {
            makers: Vec::new(),
            next: None,
        };
        reply(&mut s, makers);
        s.gk_reseated(2, 0);
        (s, put)
    }

    /// §5.11 step 2: the old keys go only once the re-sealed rows are stored. A batch the
    /// relay refuses "slow down" goes again whole at the next tick; one refused for good
    /// keeps the old keys to their 7 days.
    #[test]
    fn a_refused_reseal_batch_goes_again_and_the_old_keys_wait_for_it() {
        let me = account(1);
        let (mut s, put) = rotated_with_a_row_out(&me);
        let slow = AccountReply::Error {
            request: "SelfRowPut".into(),
            reason: "Too many requests at once; slow down.".into(),
        };
        reply(&mut s, slow);
        let (out, _) = s.tick();
        assert!(sent(&out, "VaultPut").is_empty(), "the old keys wait");
        match &sent(&out, "SelfRowPut")[..] {
            [AccountRequest::SelfRowPut { rows }] => assert_eq!(rows, &put, "again whole"),
            other => panic!("{other:?}"),
        }
        let refused = AccountReply::Error {
            request: "SelfRowPut".into(),
            reason: "That row is not this account's to keep.".into(),
        };
        reply(&mut s, refused);
        assert!(sent(&s.tick().0, "VaultPut").is_empty(), "refused for good");
        assert!(sent(&s.tick().0, "VaultPut").is_empty());

        // Stored short is not stored
        let (mut s, _) = rotated_with_a_row_out(&me);
        reply(&mut s, AccountReply::SelfRowsStored { count: 0 });
        assert!(sent(&s.tick().0, "VaultPut").is_empty());
        let (mut s, _) = rotated_with_a_row_out(&me);
        reply(&mut s, AccountReply::SelfRowsStored { count: 1 });
        assert_eq!(put_of(&s.tick().0).0, ITEM_SEAT_KEM, "the control: they go");
    }

    /// A re-seal ask that seemed lost goes again, and the relay answers both: the first
    /// answer counts, the copy's is dropped, and the listing goes on from the first.
    #[test]
    fn a_reseal_page_answered_twice_counts_once() {
        let me = account(1);
        let mut s = sync_for(&me);
        s.gk_on(true);
        stored(&mut s, ITEM_SEAT_KEM, 1);
        s.take_seat_keys();
        s.seat_keys_rotate();
        let out = stored(&mut s, ITEM_SEAT_KEM, 2);
        assert_eq!(sent(&out, "SelfRowsList").len(), 1);
        let mut again = Vec::new();
        for _ in 0..LOST_AFTER_TICKS {
            again = s.tick().0;
        }
        assert_eq!(sent(&again, "SelfRowsList").len(), 1, "sent again");
        // A row, so the page is not the last one (none of its rows opens here)
        let row = SelfRowIn {
            group: CONV.into(),
            gen: GEN,
            seed: 1,
            sk: [1; 8],
            sx: [2; 8],
            kind: gk::self_row::SELF_ROW,
            sealed: vec![0; 10],
        };
        let page = AccountReply::SelfRows {
            rows: vec![row],
            next: Some(vec![1]),
        };
        let (out, _) = reply(&mut s, page.clone());
        assert!(out.is_empty(), "the copy's answer comes next");
        let (out, _) = reply(&mut s, page);
        assert!(
            sent(&out, "RowMakers").is_empty(),
            "the listing is not over"
        );
        match &sent(&out, "SelfRowsList")[..] {
            [AccountRequest::SelfRowsList { after, .. }] => assert_eq!(after, &Some(vec![1])),
            other => panic!("{other:?}"),
        }
    }
}
