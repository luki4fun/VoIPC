use voipc_crypto::group_key::Seen;
use voipc_crypto::group_state::{GkEvent, GkState};
use voipc_crypto::sync::LogMemory;
use voipc_protocol::gk::{self as wire, GkMember, GkWriter};
use voipc_protocol::types::UserInfo;

use super::*;
use crate::account::reset_done;
use crate::signal::SignalCore;

const RUN: [u8; 16] = [0x22; 16];
const TEXT: u32 = 3;
const ROOM: u32 = 5;

fn start(core: &mut SignalCore, in_call: bool) -> Out {
    core.set_own_user_id(7);
    let s = Start {
        on: true,
        run: RUN,
        clock: now_millis() / 1000,
        help: true,
        visible: true,
        in_call,
        local: None,
        mirror: None,
    };
    core.gk_start(s).unwrap()
}

/// Each `KeyholdVolunteer`'s `on` and `platform`.
fn volunteers(out: &Out) -> Vec<(bool, u8)> {
    out.send
        .iter()
        .filter_map(|m| match m {
            ClientMessage::KeyholdVolunteer { on, platform, .. } => Some((*on, *platform)),
            _ => None,
        })
        .collect()
}

fn fetched(out: &Out) -> Vec<String> {
    out.send
        .iter()
        .filter_map(|m| match m {
            ClientMessage::EpochFetch { group, .. } => Some(group.clone()),
            _ => None,
        })
        .collect()
}

fn row(user_id: u32, name: &str, channel_id: u32, account: Option<[u8; 16]>) -> UserInfo {
    UserInfo {
        user_id,
        username: name.into(),
        channel_id,
        is_muted: false,
        is_deafened: false,
        is_screen_sharing: false,
        is_admin: false,
        shares_history: false,
        account,
        is_moderator: false,
        badges: vec![],
    }
}

#[test]
fn every_group_key_frame_and_only_those_is_handed_over_undecoded() {
    let gk = [
        ServerMessage::EpochIn {
            group: "g".into(),
            part: 0,
            last: true,
            piece: Box::default(),
        },
        ServerMessage::EpochWait {
            group: "g".into(),
            why: 1,
            detail: String::new(),
        },
        ServerMessage::EpochDue {
            group: "g".into(),
            due: 1,
            part: 0,
            last: true,
            piece: Box::default(),
        },
        ServerMessage::EpochStale {
            group: "g".into(),
            due: 1,
            reason: 1,
            detail: String::new(),
            head: None,
        },
        ServerMessage::EpochLists {
            group: "g".into(),
            gen: [1; 16],
            lists: vec![],
            more: false,
        },
        ServerMessage::KeyringIn {
            group: "g".into(),
            gen: [1; 16],
            epoch: 1,
            join: 0,
            part: 0,
            last: true,
            piece: Default::default(),
        },
        ServerMessage::EpochExit {
            group: "g".into(),
            gen: [1; 16],
            seq: 1,
        },
        ServerMessage::EpochPostIn {
            channel_id: 1,
            group: "g".into(),
            gen: [1; 16],
            epoch: 1,
            user_id: 2,
            username: "a".into(),
            account: None,
            is_admin: false,
            is_moderator: false,
            writer: GkMember::Conn(2),
            blob: None,
            ciphertext: vec![1; 64],
            timestamp: 1,
        },
        ServerMessage::EpochBlob {
            group: "g".into(),
            gen: [1; 16],
            epoch: 1,
            writer: GkWriter {
                m: GkMember::Conn(2),
                u: 2,
            },
            blobs: vec![],
        },
        ServerMessage::EpochNamesIn {
            group: "g".into(),
            part: 0,
            last: true,
            piece: Default::default(),
        },
        ServerMessage::EpochRefused {
            group: "g".into(),
            what: 1,
            why: 1,
            detail: String::new(),
        },
        ServerMessage::VoiceSeats {
            channel_id: 1,
            group: "g".into(),
            part: 0,
            last: true,
            piece: Default::default(),
        },
        ServerMessage::EpochReseated { n: 1, left: 0 },
        ServerMessage::EpochPostTaken {
            group: "g".into(),
            post: [7; 16],
        },
    ];
    for m in &gk {
        assert!(is_gk_frame(&postcard::to_allocvec(m).unwrap()), "{m:?}");
    }
    let others = [
        ServerMessage::GroupKeys {
            on: true,
            run: RUN,
            clock: 1,
        },
        ServerMessage::Ping { timestamp: 1 },
        ServerMessage::TextJoined {
            joined: vec![(1, false, false, 0)],
            refused: vec![],
        },
    ];
    for m in &others {
        assert!(!is_gk_frame(&postcard::to_allocvec(m).unwrap()), "{m:?}");
    }
    assert!(!is_gk_frame(&[]));
}

#[test]
fn a_browser_offers_as_a_browser_while_shown_and_out_of_a_call_else_as_the_fallback() {
    const SHOWN: (bool, u8) = (true, wire::platform::BROWSER);
    const BUSY: (bool, u8) = (true, wire::platform::BROWSER_BUSY);
    let mut core = SignalCore::new().unwrap();
    assert_eq!(volunteers(&start(&mut core, true)), [BUSY], "in a call");
    assert_eq!(volunteers(&core.gk.visibility(true, false)), [SHOWN]);
    assert_eq!(volunteers(&core.gk.visibility(false, false)), [BUSY]);
    assert!(volunteers(&core.gk.visibility(false, true)).is_empty());
    assert_eq!(volunteers(&core.gk.visibility(true, false)), [SHOWN]);

    let mut shown = SignalCore::new().unwrap();
    assert_eq!(volunteers(&start(&mut shown, false)), [SHOWN]);
    assert_eq!(
        volunteers(&shown.gk.set_volunteer(false)),
        [(false, wire::platform::BROWSER)]
    );
}

#[test]
fn a_text_channel_goes_by_its_log_and_a_voice_room_by_the_relays_run() {
    let mut core = SignalCore::new().unwrap();
    start(&mut core, false);
    assert_eq!(
        fetched(&core.gk.track(TEXT, true, "c:abc", false, false, false)),
        ["c:abc"]
    );
    let room = core.gk.track(ROOM, false, "c:ignored", false, false, false);
    let run = voipc_protocol::conv::hex(&RUN);
    assert_eq!(fetched(&room), [format!("r:{run}:{ROOM}")]);
    assert!(
        fetched(&core.gk.track(TEXT, true, "c:abc", false, false, true)).is_empty(),
        "the same channel again keeps what it holds"
    );
}

/// What `GkOut.voice` handed out goes into the ring of the room we stand in, once: keys
/// of a room we left are dropped, not kept for the next.
#[test]
fn voice_keys_go_into_the_ring_of_the_room_we_stand_in_once() {
    let keys = |channel_id: u32| VoiceKeys {
        channel_id,
        group: format!("r:{}:{channel_id}", voipc_protocol::conv::hex(&RUN)),
        gen: [1; 16],
        epochs: vec![(1, [1; 32], [2; 32].into())],
        own: (MemberId::Conn(7), [7; 8]),
        seats: vec![(7, MemberId::Conn(7), [7; 8])],
        switch_at: 0,
        new_generation: true,
    };
    let (mut gk, mut ring) = (Gk::default(), MediaKeyRing::default());
    gk.voice.extend([keys(ROOM + 1), keys(ROOM)]);
    assert!(gk.voice_into(&mut ring, ROOM));
    assert!(ring.has_channel(ROOM) && ring.current().is_some_and(|k| k.key_id == 1));
    assert!(!gk.voice_into(&mut ring, ROOM), "once");
    gk.voice.push(keys(ROOM + 1));
    assert!(!gk.voice_into(&mut ring, ROOM));
    assert!(gk.voice.is_empty() && ring.has_channel(ROOM));
}

#[test]
fn nothing_is_tracked_before_group_keys() {
    let mut core = SignalCore::new().unwrap();
    assert!(fetched(&core.gk.track(TEXT, true, "", false, false, false)).is_empty());
    assert!(core.gk_tick().send.is_empty());
}

#[test]
fn a_post_without_the_key_waits_and_says_so() {
    let mut core = SignalCore::new().unwrap();
    start(&mut core, false);
    core.gk.track(TEXT, true, "", false, false, false);
    let out = core.gk_post(TEXT, [9; 16], b"hello".to_vec(), String::new(), None);
    let states: Vec<&Value> = out
        .emit
        .iter()
        .filter(|(n, _)| n == "gk-state")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(
        states,
        [&json!({ "channel_id": TEXT, "state": "late", "why": "waiting" })]
    );
    assert!(!out
        .send
        .iter()
        .any(|m| matches!(m, ClientMessage::EpochPost { .. })));
    assert_eq!(
        core.gk.copies.went_under(&[9; 16]),
        None,
        "a guest files no kept copy"
    );
}

#[test]
fn a_keyholder_named_after_the_set_was_told_is_told_again() {
    // A-1: after a relay restart the set can come before any list names its holder, and
    // "Keys held by …" said nothing until the set changed. The list that names the holder
    // tells it again, once.
    let mut gk = Gk::default();
    let acct = [4; 16];
    let e = GkEvent::Keyholders {
        channel_id: TEXT,
        holders: vec![Some(MemberId::Account(acct))],
    };
    gk.holders.told(&e, &gk.roster);
    assert!(gk.again().is_empty());
    // A list naming someone else tells nothing again
    gk.note_rows(&[row(3, "bob#2", 9, None)]);
    assert!(gk.again().is_empty());
    gk.note_rows(&[row(2, "ann#1", 0, Some(acct))]);
    let again = gk.again();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].0, "gk-keyholders");
    assert_eq!(again[0].1["holders"][0]["name"], json!("ann#1"));
    // Named now: the next list of her tells it no more
    gk.note_rows(&[row(2, "ann#1", 0, Some(acct))]);
    assert!(gk.again().is_empty());
    // A channel left forgets its line
    gk.holders.told(&e, &Roster::default());
    gk.untrack(TEXT);
    gk.note_rows(&[row(2, "ann#1", 0, Some(acct))]);
    assert!(gk.again().is_empty());
}

#[test]
fn events_name_people_as_the_relays_lists_do() {
    let mut roster = Roster::default();
    let acct = [4; 16];
    roster.note(&[row(2, "ann#1", 0, Some(acct)), row(3, "bob#2", 9, None)]);
    let e = GkEvent::Keyholders {
        channel_id: TEXT,
        holders: vec![Some(MemberId::Conn(9)), Some(MemberId::Account(acct)), None],
    };
    let (name, v) = e.to_wire(&roster);
    assert_eq!(name, "gk-keyholders");
    assert_eq!(
        v["holders"][0],
        json!({ "name": "ann#1", "online": true, "kind": "" })
    );
    assert_eq!(v["holders"][1]["online"], false);
    // Leaving a text channel is not leaving the relay; the room they stood in is
    roster.left(2, 7);
    assert!(roster.online(&MemberId::Account(acct)));
    roster.left(2, 0);
    assert!(!roster.online(&MemberId::Account(acct)));
    assert_eq!(roster.name(&MemberId::Conn(3)).as_deref(), Some("bob#2"));

    let state = GkEvent::State {
        channel_id: TEXT,
        state: GkState::NoKeyholder { waiting: false },
    };
    assert_eq!(
        state.to_wire(&roster).1,
        json!({ "channel_id": TEXT, "state": "no_keyholder", "why": "" })
    );
}

#[test]
fn an_opened_post_reads_as_the_live_paths_chat_message() {
    let p = OpenedPost {
        channel_id: TEXT,
        group: "c:abc".into(),
        user_id: 2,
        username: "ann#1".into(),
        account: Some([4; 16]),
        is_admin: true,
        is_moderator: false,
        envelope: voipc_crypto::envelope::envelope("0123", "hi there", Some(60)),
        timestamp: 77,
    };
    let v = post_event(&p);
    assert_eq!(v["content"], "hi there");
    assert_eq!(v["message_id"], "0123");
    assert_eq!(v["ttl_secs"], 60);
    assert_eq!(v["username"], "ann#1");
    assert_eq!(v["is_admin"], true);
    assert_eq!(v["encrypted"], true);
    assert_eq!(v["timestamp"], 77);
}

fn named<'a>(out: &'a Out, name: &str) -> Vec<&'a Value> {
    out.emit
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, v)| v)
        .collect()
}

/// G (J8F): a post sent before its channel's group is tracked (its `TextJoined` not in
/// yet, or before `GroupKeys`) is not dropped at once as "late": it waits, and goes to
/// the group key at the first call after the channel is tracked. The group key holds it
/// then for the channel's keys (and gives it up when the channel is left).
#[test]
fn a_post_before_its_channel_is_tracked_waits_and_goes_to_the_group_key_once_it_is() {
    let mut core = SignalCore::new().unwrap();
    let out = core.gk_post(TEXT, [8; 16], b"early".to_vec(), "c:abc".into(), None);
    assert!(named(&out, "gk-post-dropped").is_empty(), "{:?}", out.emit);
    start(&mut core, false);
    let out = core.gk_post(TEXT, [9; 16], b"hi".to_vec(), "c:abc".into(), None);
    assert!(named(&out, "gk-post-dropped").is_empty(), "{:?}", out.emit);
    assert_eq!(
        named(&out, "gk-state"),
        [&json!({ "channel_id": TEXT, "state": "late", "why": "waiting" })]
    );
    assert!(out.send.is_empty());
    core.gk.track(TEXT, true, "c:abc", false, false, false);
    let out = core.gk_tick();
    assert!(named(&out, "gk-post-dropped").is_empty(), "{:?}", out.emit);
    assert!(core.gk.early.is_empty(), "both went to the group key");
    // The group key holds them: leaving the channel gives both up
    let out = core.gk.untrack(TEXT);
    let given_up = |id: &str| json!({ "channel_id": TEXT, "message_id": id, "why": "late" });
    assert_eq!(
        named(&out, "gk-post-dropped"),
        [&given_up(&"08".repeat(16)), &given_up(&"09".repeat(16))]
    );
}

/// G: a post to a channel the relay does not let us into is dropped then, the refusal
/// told first; one to a channel left before it was tracked is given up.
#[test]
fn a_post_to_a_channel_whose_join_is_refused_is_dropped_and_says_why() {
    let mut core = SignalCore::new().unwrap();
    start(&mut core, false);
    core.gk_post(TEXT, [9; 16], b"hi".to_vec(), String::new(), None);
    let out = core.gk.join_refused(TEXT);
    assert_eq!(
        named(&out, "gk-state"),
        [&json!({
            "channel_id": TEXT,
            "state": "refused",
            "why": voipc_crypto::group_state::JOIN_REFUSED
        })]
    );
    assert_eq!(
        named(&out, "gk-post-dropped"),
        [&json!({ "channel_id": TEXT, "message_id": "09".repeat(16), "why": "refused" })]
    );
    assert!(core.gk.join_refused(TEXT).emit.is_empty(), "said once");
    core.gk_post(ROOM, [7; 16], b"hi".to_vec(), String::new(), None);
    assert_eq!(
        named(&core.gk.untrack(ROOM), "gk-post-dropped"),
        [&json!({ "channel_id": ROOM, "message_id": "07".repeat(16), "why": "late" })]
    );
}

/// T1e D (J8F), J9: the browser files a post's kept copy by the desktop's rule
/// (`group_state::Copies`), not at its first `released`: the copy waits for the relay to
/// take its post (`EpochPostTaken`) and is filed in that frame's call, not at a tick; a
/// refusal as `OLD_EPOCH` sends it waiting for the post's next send, and only that send's
/// word files it, under the epoch it went under.
#[test]
fn a_kept_copy_is_filed_when_the_relay_takes_its_post_and_old_epoch_rearms_it() {
    let mut core = SignalCore::new().unwrap();
    core.gk.account = Some(Rc::new(AccountLink::default()));
    start(&mut core, false);
    core.gk.track(TEXT, true, "c:abc", false, false, false);
    core.gk_post(TEXT, [9; 16], b"hi".to_vec(), "c:abc".into(), None);
    assert_eq!(core.gk.copies.went_under(&[9; 16]), Some(None));
    let ep = |epoch: u32| GkEpoch {
        group: "c:abc".into(),
        gen: [1; 16],
        epoch,
        d_e: [epoch as u8; 32],
        ck: [0; 32].into(),
    };
    let went = |epoch: u32, ciphertext: Vec<u8>| GkOut {
        send: vec![ClientMessage::EpochPost {
            channel_id: TEXT,
            group: "c:abc".into(),
            gen: [1; 16],
            epoch,
            blob: Some(vec![1]),
            ciphertext,
        }],
        released: vec![(TEXT, [9; 16], ep(epoch))],
        ..GkOut::default()
    };
    let taken = |ciphertext: &[u8]| {
        let msg = ServerMessage::EpochPostTaken {
            group: "c:abc".into(),
            post: voipc_crypto::group_key::wire::post_digest(ciphertext),
        };
        postcard::to_allocvec(&msg).unwrap()
    };
    let mut out = Out::default();
    core.gk.take(went(4, vec![2]), &mut out);
    assert_eq!(
        core.gk.copies.went_under(&[9; 16]),
        Some(Some(4)),
        "not filed at the release"
    );
    core.gk_frame(&taken(&[5])).unwrap();
    assert_eq!(
        core.gk.copies.went_under(&[9; 16]),
        Some(Some(4)),
        "not for another post"
    );
    let refused = ServerMessage::EpochRefused {
        group: "c:abc".into(),
        what: wire::refused_what::POST,
        why: wire::refused_why::OLD_EPOCH,
        detail: String::new(),
    };
    core.gk_frame(&postcard::to_allocvec(&refused).unwrap())
        .unwrap();
    assert_eq!(core.gk.copies.went_under(&[9; 16]), Some(None));
    core.gk.take(went(6, vec![3]), &mut out);
    core.gk_frame(&taken(&[2])).unwrap();
    assert_eq!(
        core.gk.copies.went_under(&[9; 16]),
        Some(Some(6)),
        "not for the send refused"
    );
    core.gk_frame(&taken(&[3])).unwrap();
    assert_eq!(
        core.gk.copies.went_under(&[9; 16]),
        None,
        "filed in the frame's call"
    );
    // Filed under epoch 6: offered again only under a newer head
    let now = now_millis();
    assert!(core.gk.copies.file(now, |_| Some(ep(6))).is_empty());
    let again = core.gk.copies.file(now, |_| Some(ep(7)));
    assert_eq!(again.len(), 1);
    assert_eq!(
        (again[0].0.envelope.as_slice(), again[0].1.epoch),
        (&b"hi"[..], 7)
    );
}

#[test]
fn what_the_accounts_actions_say_for_the_page_waits_for_its_next_call_of_the_account() {
    let link = Rc::new(AccountLink::default());
    let mut core = SignalCore::new().unwrap();
    core.gk.account = Some(link.clone());
    let past = Actions {
        send: vec![ClientMessage::Disconnect],
        emit: vec![(
            "stored-channel-message",
            json!({ "conv": "c:abc", "seq": 4 }),
        )],
        memory: Some(("k".into(), LogMemory::default())),
        memory_named: true,
        ..Actions::default()
    };
    let mut out = Out::default();
    core.gk.actions(past, &mut out);
    assert_eq!(out.send.len(), 1, "frames go at once");
    assert!(out.emit.is_empty(), "events only through the account's run");
    assert!(out.held);
    // The page's next call of the account, which marks a replay and writes the cursors
    let mut next = Actions {
        emit: vec![("dm-kept", json!({}))],
        ..Actions::default()
    };
    link.held.borrow_mut().give(&mut next);
    let names: Vec<&str> = next.emit.iter().map(|(n, _)| *n).collect();
    assert_eq!(names, ["stored-channel-message", "dm-kept"]);
    assert!(next.memory.is_some() && next.memory_named);
    assert!(link.held.borrow().is_empty());
}

#[test]
fn whoever_posts_is_noted_against_the_pins_as_on_the_live_path() {
    let mut core = SignalCore::new().unwrap();
    let p = OpenedPost {
        channel_id: TEXT,
        group: "c:abc".into(),
        user_id: 2,
        username: "ann#1".into(),
        account: None,
        is_admin: false,
        is_moderator: false,
        envelope: voipc_crypto::envelope::envelope("0123", "hi", None),
        timestamp: 77,
    };
    let mut out = Out::default();
    let o = GkOut {
        posts: vec![p],
        ..GkOut::default()
    };
    core.gk.take(o, &mut out);
    assert_eq!(out.seen, [(2, None, "ann#1".to_string())]);
    assert_eq!(out.emit[0].0, "channel-chat-message");
}

#[test]
fn a_reset_rotates_the_seat_keys_only_once_the_group_key_is_on() {
    let link = Rc::new(AccountLink::default());
    *link.whose.borrow_mut() = Some(([1; 16], "alice".into()));
    let begin = |on: bool| {
        let mut core = SignalCore::new().unwrap();
        core.gk.account = Some(link.clone());
        core.set_own_user_id(7);
        let s = Start {
            on,
            run: RUN,
            clock: now_millis() / 1000,
            help: true,
            visible: true,
            in_call: false,
            local: None,
            mirror: None,
        };
        core.gk_start(s).unwrap();
    };
    reset_done([1; 16], "alice".into());
    begin(false);
    begin(true);
    assert!(!link.take_reset(), "taken by the sign-in with the key on");
    reset_done([1; 16], "alice".into());
    begin(false);
    assert!(link.take_reset(), "kept past a relay with the key off");
}

#[test]
fn a_guests_highest_counters_seen_go_on_to_the_next_connection_in_this_page() {
    let mut core = SignalCore::new().unwrap();
    start(&mut core, false);
    let seen = Seen { n: 3, made: 100 };
    core.gk.pins.counters.raise([4; 16], seen, true);
    core.gk.end();
    let kept = core.gk.keep().expect("kept");
    let mut next = SignalCore::new().unwrap();
    next.set_own_user_id(8);
    let s = Start {
        on: true,
        run: RUN,
        clock: now_millis() / 1000,
        help: false,
        visible: true,
        in_call: false,
        local: Some(kept),
        mirror: None,
    };
    next.gk_start(s).unwrap();
    assert_eq!(next.gk.pins.counters.seen(&[4; 16]).map(|s| s.n), Some(3));
}

#[test]
fn floors_go_on_to_the_next_connection_in_this_page() {
    let mut core = SignalCore::new().unwrap();
    assert!(core.gk.keep().is_none(), "never started");
    start(&mut core, false);
    core.gk.end();
    let kept = core.gk.keep().expect("kept for the page's life");
    let mut next = SignalCore::new().unwrap();
    next.set_own_user_id(8);
    let s = Start {
        on: true,
        run: RUN,
        clock: now_millis() / 1000,
        help: false,
        visible: true,
        in_call: false,
        local: Some(kept),
        mirror: None,
    };
    assert!(
        volunteers(&next.gk_start(s).unwrap()).is_empty(),
        "help off"
    );
}
