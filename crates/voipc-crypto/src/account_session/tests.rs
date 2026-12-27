use super::*;
use crate::account::Vault;
use libsignal_protocol::IdentityKeyPair;

const RELAY: [u8; 16] = [7; 16];
const ME: [u8; 16] = [1; 16];

fn info(needs_2fa: bool) -> AccountInfo {
    AccountInfo {
        id: ME,
        name: "me".into(),
        scopes: Vec::new(),
        needs_2fa,
        totp_enabled: false,
    }
}

fn session(password_based: bool, needs_2fa: bool) -> (AccountSession, Actions) {
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault: Vault::create(RELAY, "me"),
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    AccountSession::start(
        signed,
        &info(needs_2fa),
        LogMemory::default(),
        false,
        password_based,
        voipc_protocol::codec::PROTOCOL_VERSION,
    )
}

/// A session on a relay of its own: the ask budget goes by relay, for the whole run.
fn fresh() -> AccountSession {
    let relay = crate::aead::random::<16>();
    let signed = SignedIn {
        relay_id: relay,
        name: "me".into(),
        vault: Vault::create(relay, "me"),
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    AccountSession::start(
        signed,
        &info(false),
        LogMemory::default(),
        false,
        true,
        voipc_protocol::codec::PROTOCOL_VERSION,
    )
    .0
}

fn asked_msg(pair: u64, new: &crate::pair::PairRequest) -> AccountReply {
    AccountReply::PairAsked {
        pair,
        commitment: new.commitment().to_vec(),
    }
}

/// Up to the person's yes to looking: the key that went out.
fn looked(s: &mut AccountSession, pair: u64, new: &crate::pair::PairRequest) -> Vec<u8> {
    s.on_reply(&asked_msg(pair, new));
    let a = s.pair_look(pair);
    let [ClientMessage::Account(AccountRequest::PairNonce { nonce, .. })] = &a.send[..] else {
        panic!("no answer: {:?}", a.send)
    };
    nonce.clone()
}

/// Up to the prompt that wants the code typed: the code the new device shows.
fn at_the_code(s: &mut AccountSession, pair: u64, new: &mut crate::pair::PairRequest) -> String {
    let raw = looked(s, pair, new);
    let shown = new.take_answer(&raw).unwrap();
    let (ephemeral, blind) = new.reveal();
    let a = s.on_reply(&AccountReply::PairRevealed {
        pair,
        ephemeral,
        blind,
    });
    assert!(a.send.is_empty(), "nothing leaves before the person types");
    assert_eq!(a.emit[0].0, "account-pair-ask");
    shown
}

fn declined(a: &Actions, pair: u64) -> bool {
    matches!(&a.send[..], [ClientMessage::Account(AccountRequest::PairDecline { pair: p })] if *p == pair)
}

/// W1-8: an answer that goes out unseen lets a relay retry until a code matches.
#[test]
fn no_answer_leaves_before_the_person_agrees_to_look() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    let a = s.on_reply(&asked_msg(5, &new));
    assert!(
        a.send.is_empty(),
        "sent before the person agreed: {:?}",
        a.send
    );
    assert_eq!(a.emit[0].0, "account-pair-look");
    assert_eq!(a.emit[0].1["pair"], 5);
    let a = s.pair_look(5);
    assert!(
        matches!(
            &a.send[..],
            [ClientMessage::Account(AccountRequest::PairNonce {
                pair: 5,
                ..
            })]
        ),
        "{:?}",
        a.send
    );
    assert!(s.pair_look(5).send.is_empty(), "one answer per ask");
    assert!(s.pair_look(6).send.is_empty(), "and only to this ask");
}

#[test]
fn a_no_to_looking_declines() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    s.on_reply(&asked_msg(5, &new));
    assert!(declined(&s.pair_decline(5), 5));
    assert!(s.pair_look(5).send.is_empty(), "it is over");
    assert!(s.pair_decline(5).send.is_empty());
}

#[test]
fn a_reveal_before_the_look_shows_nothing() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    s.on_reply(&asked_msg(5, &new));
    let (ephemeral, blind) = new.reveal();
    let a = s.on_reply(&AccountReply::PairRevealed {
        pair: 5,
        ephemeral,
        blind,
    });
    assert!(
        !a.emit.iter().any(|(n, _)| *n == "account-pair-ask"),
        "asked"
    );
    assert!(a.send.is_empty());
}

/// The old device never shows the code: a stale or fake prompt has nothing to agree to.
#[test]
fn the_old_device_asks_for_the_code_and_does_not_show_it() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let raw = looked(&mut s, 5, &new);
    let shown = new.take_answer(&raw).unwrap();
    let (ephemeral, blind) = new.reveal();
    let a = s.on_reply(&AccountReply::PairRevealed {
        pair: 5,
        ephemeral,
        blind,
    });
    let (name, payload) = &a.emit[0];
    assert_eq!(*name, "account-pair-ask");
    assert!(
        !payload.to_string().contains(&shown),
        "the code is on the old device's screen: {payload}"
    );
}

#[test]
fn the_vault_key_goes_only_on_the_code_the_new_device_shows() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 5, &mut new);
    let wrong = if shown == "000000" {
        "000001"
    } else {
        "000000"
    };
    let a = s.pair_answer(5, wrong);
    assert!(
        a.send.is_empty(),
        "a wrong code handed something over: {:?}",
        a.send
    );
    // Spaces are no typo
    let a = s.pair_answer(5, &format!(" {} {} ", &shown[..3], &shown[3..]));
    let [ClientMessage::Account(AccountRequest::PairApprove { pair: 5, wrapped })] = &a.send[..]
    else {
        panic!("no key: {:?}", a.send)
    };
    assert_eq!(new.open(wrapped, &s.relay_id, "me"), Some(*s.dek));
    assert!(s.pair_answer(5, &shown).send.is_empty(), "answered once");
}

/// W1-3: the code covers this key, so the wrap has to come from it.
#[test]
fn the_wrap_comes_from_the_key_that_answered() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let raw = looked(&mut s, 5, &new);
    let shown = new.take_answer(&raw).unwrap();
    let (ephemeral, blind) = new.reveal();
    s.on_reply(&AccountReply::PairRevealed {
        pair: 5,
        ephemeral,
        blind,
    });
    let a = s.pair_answer(5, &shown);
    let [ClientMessage::Account(AccountRequest::PairApprove { wrapped, .. })] = &a.send[..] else {
        panic!("no key: {:?}", a.send)
    };
    assert_eq!(&wrapped[1..33], &raw[..]);
}

/// The owner's rule: a typo may be retried three times, and then it says no
/// and warns, with nothing handed over.
#[test]
fn three_retries_of_a_wrong_code_then_it_declines_and_warns() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 5, &mut new);
    let wrong = if shown == "000000" {
        "000001"
    } else {
        "000000"
    };
    for left in [3, 2, 1] {
        let a = s.pair_answer(5, wrong);
        assert!(a.send.is_empty(), "{:?}", a.send);
        assert_eq!(a.emit[0].0, "account-pair-ask", "asked again");
        assert_eq!(a.emit[0].1["left"], left);
        assert_eq!(a.emit[0].1["pair"], 5);
    }
    let a = s.pair_answer(5, wrong);
    assert!(declined(&a, 5), "{:?}", a.send);
    assert_eq!(a.emit[0].0, "account-pair-ended");
    assert_eq!(a.emit[0].1["wrong"], true, "the person is warned");
    assert!(
        s.pair_answer(5, &shown).send.is_empty(),
        "too late for the right one"
    );
}

/// The control for the rule above: the last retry can still be the right code.
#[test]
fn the_right_code_on_the_last_retry_still_counts() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 5, &mut new);
    let wrong = if shown == "000000" {
        "000001"
    } else {
        "000000"
    };
    for _ in 0..3 {
        s.pair_answer(5, wrong);
    }
    let a = s.pair_answer(5, &shown);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::PairApprove {
            pair: 5,
            ..
        })]
    ));
    assert_eq!(a.emit[0].0, "account-pair-ended", "the prompt closes");
    assert_eq!(a.emit[0].1["handed"], true);
}

#[test]
fn a_no_at_the_code_declines() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    at_the_code(&mut s, 5, &mut new);
    assert!(declined(&s.pair_decline(5), 5));
}

/// The attack: a prompt left over from a pairing that ended, answered when a
/// new one holds the same id, with the relay's key behind it.
#[test]
fn a_prompt_for_an_ended_pairing_cannot_answer_the_next() {
    let mut s = fresh();
    let mut honest = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 5, &mut honest);
    s.on_reply(&AccountReply::PairEnded { pair: 5 });
    let mut relays = crate::pair::PairRequest::new();
    at_the_code(&mut s, 5, &mut relays);
    let a = s.pair_answer(5, &shown);
    assert!(
        a.send.is_empty(),
        "the new device's code opened the relay's ask: {:?}",
        a.send
    );
}

#[test]
fn a_swapped_key_is_declined_and_the_person_told() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    looked(&mut s, 5, &new);
    // A relay revealing a key of its own under the commitment it was shown
    let (theirs, blind) = crate::pair::PairRequest::new().reveal();
    let a = s.on_reply(&AccountReply::PairRevealed {
        pair: 5,
        ephemeral: theirs,
        blind,
    });
    assert!(declined(&a, 5), "{:?}", a.send);
    assert_eq!(
        a.emit[0].0, "account-pair-ended",
        "the miss is not invisible"
    );
    assert_eq!(a.emit[0].1["looked"], true);
    assert!(s.pair_answer(5, "000000").send.is_empty());
}

#[test]
fn a_second_reveal_changes_nothing() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 5, &mut new);
    let (ephemeral, blind) = new.reveal();
    let a = s.on_reply(&AccountReply::PairRevealed {
        pair: 5,
        ephemeral,
        blind,
    });
    assert!(!a.emit.iter().any(|(n, _)| *n == "account-pair-ask"));
    assert!(matches!(
        &s.pair_answer(5, &shown).send[..],
        [ClientMessage::Account(AccountRequest::PairApprove { .. })]
    ));
}

#[test]
fn a_second_ask_waits_its_turn_and_an_ended_one_goes() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    looked(&mut s, 5, &new);
    let a = s.on_reply(&asked_msg(6, &new));
    assert!(declined(&a, 6), "{:?}", a.send);
    assert!(a.emit.is_empty(), "no prompt for it");
    let a = s.on_reply(&AccountReply::PairEnded { pair: 5 });
    assert_eq!(a.emit[0].0, "account-pair-ended");
    assert_eq!(
        a.emit[0].1["looked"], true,
        "a key was out and no code followed"
    );
    looked(&mut s, 7, &new);
}

#[test]
fn an_ask_that_ends_unlooked_warns_of_nothing() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    s.on_reply(&asked_msg(5, &new));
    let a = s.on_reply(&AccountReply::PairEnded { pair: 5 });
    assert_eq!(a.emit[0].1["looked"], false, "nothing was out");
    assert_eq!(a.emit[0].1["typing"], false);
}

/// A relay can take the field away just as it asks the new device whether the code
/// took: going quietly, that looks like the code being taken. So it is said.
#[test]
fn an_ask_that_ends_at_the_code_says_nothing_was_handed_over() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    at_the_code(&mut s, 6, &mut new);
    let a = s.on_reply(&AccountReply::PairEnded { pair: 6 });
    assert_eq!(a.emit[0].0, "account-pair-ended");
    assert_eq!(a.emit[0].1["looked"], false, "the code came");
    assert_eq!(a.emit[0].1["typing"], true);
    // And the same when nobody ended it
    let mut new = crate::pair::PairRequest::new();
    at_the_code(&mut s, 7, &mut new);
    s.pairing.as_mut().unwrap().since -= PAIR_EXPIRY_MS + 1;
    let a = s.tick();
    let (_, ended) = a
        .emit
        .iter()
        .find(|(n, _)| *n == "account-pair-ended")
        .expect("it never expired");
    assert_eq!(ended["typing"], true);
}

/// The control: the honest end of a pairing brings no such warning.
#[test]
fn a_handed_key_is_no_ask_ended_at_the_code() {
    let mut s = fresh();
    let mut new = crate::pair::PairRequest::new();
    let shown = at_the_code(&mut s, 6, &mut new);
    let a = s.pair_answer(6, &shown);
    assert_eq!(a.emit[0].1["handed"], true);
    assert!(a.emit[0].1["typing"].is_null());
    // The relay's own `PairEnded` follows it, and has nothing left to end
    let a = s.on_reply(&AccountReply::PairEnded { pair: 6 });
    assert!(!a.emit.iter().any(|(n, _)| *n == "account-pair-ended"));
}

/// "Asking again after a death fails within a second": an ask whose new device
/// died with no `PairEnded` kept the next one declined, for good.
#[test]
fn an_ask_nobody_ended_goes_from_tick_and_the_next_is_heard() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    s.on_reply(&asked_msg(5, &new));
    assert!(
        !s.tick()
            .emit
            .iter()
            .any(|(n, _)| *n == "account-pair-ended"),
        "not yet"
    );
    assert!(declined(&s.on_reply(&asked_msg(6, &new)), 6), "still open");
    s.pairing.as_mut().unwrap().since -= PAIR_EXPIRY_MS + 1;
    let a = s.tick();
    let (_, ended) = a
        .emit
        .iter()
        .find(|(n, _)| *n == "account-pair-ended")
        .expect("it never expired");
    assert_eq!(ended["pair"], 5);
    assert_eq!(ended["looked"], false);
    let a = s.on_reply(&asked_msg(7, &new));
    assert_eq!(
        a.emit[0].0, "account-pair-look",
        "the next ask reaches the person"
    );
}

/// A key out with no reveal behind it: someone may be trying codes. It must
/// not go unseen when the relay simply stays silent.
#[test]
fn a_look_held_with_no_reveal_expires_and_warns() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    looked(&mut s, 5, &new);
    s.pairing.as_mut().unwrap().since -= PAIR_EXPIRY_MS + 1;
    let a = s.tick();
    let (_, ended) = a
        .emit
        .iter()
        .find(|(n, _)| *n == "account-pair-ended")
        .expect("it never expired");
    assert_eq!(ended["looked"], true);
}

/// The relay's limit binds an honest relay only. Past this one a hostile relay
/// gets a no and no prompt, so the window stays usable.
#[test]
fn asks_past_the_budget_are_declined_with_one_notice() {
    let mut s = fresh();
    let new = crate::pair::PairRequest::new();
    for pair in 1..=3 {
        let a = s.on_reply(&asked_msg(pair, &new));
        assert_eq!(a.emit[0].0, "account-pair-look", "ask {pair}");
        assert!(declined(&s.pair_decline(pair), pair));
    }
    let a = s.on_reply(&asked_msg(4, &new));
    assert!(declined(&a, 4), "{:?}", a.send);
    assert_eq!(a.emit.len(), 1, "one notice");
    assert_eq!(a.emit[0].0, "account-pair-limit");
    let a = s.on_reply(&asked_msg(5, &new));
    assert!(declined(&a, 5));
    assert!(a.emit.is_empty(), "and only one");
    assert!(s.pair_look(5).send.is_empty(), "no prompt stands behind it");
}

/// Per relay and past a reconnect, with its own clock: a new session is no new budget.
#[test]
fn the_budget_outlives_the_connection_and_refills_one_per_ten_minutes() {
    let relay = crate::aead::random::<16>();
    let t = 1_000_000_000_000u64;
    for _ in 0..3 {
        assert_eq!(spend_pair_ask(relay, t), PairBudget::Ask);
    }
    assert_eq!(spend_pair_ask(relay, t), PairBudget::SpentNow);
    assert_eq!(spend_pair_ask(relay, t + 1), PairBudget::Spent);
    assert_eq!(
        spend_pair_ask(relay, t + 599_000),
        PairBudget::Spent,
        "not yet"
    );
    assert_eq!(
        spend_pair_ask(relay, t + 601_000),
        PairBudget::Ask,
        "one back"
    );
    assert_eq!(spend_pair_ask(relay, t + 601_001), PairBudget::SpentNow);
    assert_eq!(
        spend_pair_ask(crate::aead::random::<16>(), t),
        PairBudget::Ask,
        "another relay has its own"
    );
}

fn sends(a: &Actions, what: &str) -> usize {
    a.send
        .iter()
        .filter(|m| matches!(m, ClientMessage::Account(r) if format!("{r:?}").starts_with(what)))
        .count()
}

fn user(user_id: u32, account: [u8; 16], name: &str) -> UserInfo {
    UserInfo {
        user_id,
        username: name.into(),
        channel_id: 1,
        is_muted: false,
        is_deafened: false,
        is_screen_sharing: false,
        is_admin: false,
        shares_history: false,
        account: Some(account),
        is_moderator: false,
        badges: vec![],
    }
}

// ── Sharing with joiners: the switch and the right, on a real `AccountSync` ──

const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;

fn held(scopes: &[&str]) -> AccountInfo {
    AccountInfo {
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
        ..info(false)
    }
}

/// A session that wrote in `CONV` under a key of its own, so it has older keys to give.
fn writer(switch: bool, scopes: &[&str], proto: u32) -> (AccountSession, Actions) {
    let relay = crate::aead::random::<16>();
    let vault = Vault::create(relay, "me");
    let logkey = crate::log::LogKey::generate();
    let blobs = vec![voipc_protocol::types::VaultBlob {
        version: 1,
        ..vault.seal_item(crate::sync::ITEM_LOGKEY, 1, &logkey.to_bytes())
    }];
    let signed = SignedIn {
        relay_id: relay,
        name: "me".into(),
        vault,
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs,
    };
    let (mut s, started) = AccountSession::start(
        signed,
        &held(scopes),
        LogMemory::default(),
        switch,
        true,
        proto,
    );
    s.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    s.on_reply(&AccountReply::LogJoined {
        conv: CONV.to_string(),
    });
    s.on_reply(&AccountReply::Wraps {
        conv: CONV.to_string(),
        wraps: Vec::new(),
    });
    s.sync
        .send_channel(CONV, crate::envelope::envelope("m", "hello", None), 1, None);
    // Nobody else is a member yet: the key that goes out is for ourselves
    if proto >= voipc_protocol::types::KEPT_CHAINS_SINCE {
        s.on_reply(&AccountReply::OwnChains {
            conv: CONV.to_string(),
            newest: None,
            chains: Vec::new(),
            more: false,
        });
        s.on_reply(&AccountReply::OwnBuckets {
            conv: CONV.to_string(),
            buckets: Vec::new(),
            more: false,
        });
        s.on_reply(&AccountReply::LogMemberIdsFound {
            conv: CONV.to_string(),
            ids: Vec::new(),
            more: false,
        });
        s.on_reply(&AccountReply::ChainStored {
            conv: CONV.to_string(),
            epoch: 1 << 12,
            behind: false,
        });
    } else {
        s.on_reply(&AccountReply::LogMembersFound {
            conv: CONV.to_string(),
            members: Vec::new(),
        });
    }
    (s, started)
}

const CONV: &str = "c:1";

/// Someone joins the channel's log: does this writer hand over its older keys?
fn gives_older_keys(s: &mut AccountSession) -> bool {
    let identity = IdentityKeyPair::generate(&mut crate::rng());
    let logkey = crate::log::LogKey::generate();
    let joiner = [0x55; 16];
    s.on_reply(&AccountReply::LogPending {
        conv: CONV.to_string(),
        joiners: vec![joiner],
    });
    let a = s.on_reply(&AccountReply::LogKeysFound {
        keys: vec![voipc_protocol::messages::LogKeyInfo {
            account: joiner,
            name: "newcomer".into(),
            identity: identity.public_key().serialize().to_vec(),
            logkey: logkey.public(),
            sig: logkey.endorse(&identity),
        }],
    });
    let put = |m: &ClientMessage, older: bool| {
        matches!(
            m,
            ClientMessage::Account(AccountRequest::ChainPut { step, wraps, .. })
                if !wraps.is_empty() && step.is_none() == older
        )
    };
    let given = sends(&a, "EpochPut") > 0 || a.send.iter().any(|m| put(m, true));
    assert!(
        given || sends(&a, "LogMembers") > 0 || a.send.iter().any(|m| put(m, false)),
        "the control: it did answer, with a new key or a fresh step: {:?}",
        a.send
    );
    given
}

fn told_right(a: &Actions) -> Vec<bool> {
    a.emit
        .iter()
        .filter(|(n, _)| *n == "share-right")
        .map(|(_, v)| v["may"].as_bool().unwrap())
        .collect()
}

fn flag_sent(a: &Actions) -> Vec<bool> {
    a.send
        .iter()
        .filter_map(|m| match m {
            ClientMessage::SetHistorySharing { enabled } => Some(*enabled),
            _ => None,
        })
        .collect()
}

const NOW: u32 = voipc_protocol::types::SHARE_HISTORY_SINCE;

#[test]
fn older_keys_go_by_switch_and_right() {
    for (switch, scopes, want) in [
        (true, &[SHARE][..], true),
        (true, &["*"], true),
        (false, &[SHARE], false),
        (true, &[], false),
        (false, &[], false),
    ] {
        let (mut s, started) = writer(switch, scopes, NOW);
        assert_eq!(gives_older_keys(&mut s), want, "{switch} {scopes:?}");
        assert_eq!(told_right(&started), [!scopes.is_empty()], "{scopes:?}");
    }
}

#[test]
fn losing_the_privilege_stops_older_keys_at_once() {
    let (mut s, _) = writer(true, &[SHARE], NOW);
    assert!(s.may_share());
    let a = s.on_reply(&AccountReply::Info(held(&[])));
    assert_eq!(told_right(&a), [false]);
    assert!(flag_sent(&a).is_empty(), "the relay cleared it itself");
    assert!(!s.may_share());
    assert!(!gives_older_keys(&mut s));
}

#[test]
fn gaining_the_privilege_with_the_switch_on_says_so() {
    let (mut s, _) = writer(true, &[], NOW);
    assert!(!gives_older_keys(&mut s));
    let (mut s, _) = writer(true, &[], NOW);
    let a = s.on_reply(&AccountReply::Info(held(&[SHARE])));
    assert_eq!(told_right(&a), [true]);
    assert_eq!(flag_sent(&a), [true], "only the app ever asks for the flag");
    assert!(gives_older_keys(&mut s));
    let a = s.on_reply(&AccountReply::Info(held(&[SHARE])));
    assert!(
        told_right(&a).is_empty() && flag_sent(&a).is_empty(),
        "no change"
    );

    // The control: with the switch off the relay hears nothing, and nothing is offered
    let (mut s, _) = writer(false, &[], NOW);
    let a = s.on_reply(&AccountReply::Info(held(&[SHARE])));
    assert_eq!(told_right(&a), [true]);
    assert!(flag_sent(&a).is_empty());
    assert!(!gives_older_keys(&mut s));
}

#[test]
fn an_older_relay_goes_by_the_switch_alone() {
    let (mut s, started) = writer(true, &[], NOW - 1);
    assert_eq!(told_right(&started), [true]);
    assert!(gives_older_keys(&mut s));
    let (mut s, _) = writer(false, &[], NOW - 1);
    assert!(!gives_older_keys(&mut s));
}

/// One server's account cannot be switched into sharing by a change meant for all.
#[test]
fn a_set_share_with_no_right_stays_off() {
    let (mut s, _) = writer(false, &[], NOW);
    s.set_share(true);
    assert!(!gives_older_keys(&mut s));
    let (mut s, _) = writer(false, &[SHARE], NOW);
    s.set_share(true);
    assert!(gives_older_keys(&mut s));
    let (mut s, _) = writer(true, &[SHARE], NOW);
    s.set_share(false);
    assert!(!gives_older_keys(&mut s));
}

/// W2-31: the page goes by the number to tell whose an answer is, a refusal most of all.
/// W3: on a keyed account the password goes as a step-up with its login key, and the
/// request after it without any secret; a refusal of the step-up is the request's own.
#[test]
fn a_keyed_account_steps_up_with_its_key_and_sends_no_secret() {
    use crate::bind::{login_ok, Binding};
    let session_at = |keyed: bool, login_key: Option<[u8; 32]>, proto: u32| {
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault: Vault::create(RELAY, "me"),
            identity: IdentityKeyPair::generate(&mut crate::rng()),
            recovery: None,
            binding: Some(Binding::Tls([5; 32])),
            keyed,
            login_key,
            blobs: Vec::new(),
        };
        AccountSession::start(
            signed,
            &info(false),
            LogMemory::default(),
            false,
            true,
            proto,
        )
        .0
    };
    let master = [3u8; 32];
    let key = LoginKey::from_master(&master).public_key();

    let mut s = session_at(true, None, 22);
    let a = s.delete_account(Some(&master), Some("123 456".into()), None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
    let a = s.on_reply(&AccountReply::KeyChallenge {
        challenge: "tok".into(),
    });
    let [ClientMessage::Account(AccountRequest::KeyStepUp {
        signature,
        totp,
        web: false,
        ..
    })] = &a.send[..]
    else {
        panic!("{:?}", a.send)
    };
    assert!(login_ok(
        &key,
        &RELAY,
        "me",
        "tok",
        &Binding::Tls([5; 32]),
        signature
    ));
    assert_eq!(totp.as_deref(), Some("123456"));
    let a = s.on_reply(&AccountReply::SteppedUp);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::DeleteAccount { secret, totp: None, .. })] if secret.is_empty()
    ));
    // A refused step-up reaches the page as the request's
    s.provider_unlink(ProviderKind::Discord, Some(&master), None, None);
    s.on_reply(&AccountReply::KeyChallenge {
        challenge: "tok".into(),
    });
    let a = s.on_reply(&AccountReply::Error {
        request: "KeyStepUp".into(),
        reason: "Wrong password.".into(),
    });
    let (_, page) = a.emit.iter().find(|(n, _)| *n == "account-reply").unwrap();
    assert_eq!(page["Error"]["request"], "ProviderUnlink");
    assert!(a.send.is_empty());
    // A relay before 22 gets the secret, as before
    let mut s = session_at(true, None, 21);
    let a = s.delete_account(Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::DeleteAccount { secret, .. })] if secret.len() == 32
    ));

    // A sign-in with the secret at 22: the move to the key goes first thing
    let mut s = session_at(false, Some(key), 22);
    let a = s.after_connect();
    let Some(ClientMessage::Account(AccountRequest::LoginKeySet {
        login_key,
        pass_slot: None,
        ..
    })) = a.send.iter().find(|m| {
        matches!(
            m,
            ClientMessage::Account(AccountRequest::LoginKeySet { .. })
        )
    })
    else {
        panic!("no move to the key")
    };
    assert_eq!(login_key[..], key[..]);
    // Refused: the account stays as it was, and the page hears nothing of it
    let a = s.on_reply(&AccountReply::Error {
        request: "LoginKeySet".into(),
        reason: "no".into(),
    });
    assert!(a.emit.is_empty() && a.send.is_empty());
    let a = s.delete_account(Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::DeleteAccount { secret, .. })] if secret.len() == 32
    ));

    // Refused for its connection: the secret went through a server in between, and the
    // person is told what to do about it (rc.2 device run: refused unseen before)
    let mut s = session_at(false, Some(key), 22);
    let _ = s.after_connect();
    let a = s.on_reply(&AccountReply::Error {
        request: "LoginKeySet".into(),
        reason: crate::bind::NOT_THIS_CONNECTION.into(),
    });
    let (_, page) = a.emit.iter().find(|(n, _)| *n == "account-reply").unwrap();
    assert_eq!(page["Error"]["reason"], MOVE_INTERCEPTED);
    assert!(a.send.is_empty());
}

/// An account that signs in only by a remembered device or a provider: the first request
/// that proves its password the old way moves it to its login key, as a sign-in with the
/// password would (1.12 gap). Not behind a deletion.
#[test]
fn a_password_proven_the_old_way_moves_to_its_login_key() {
    use crate::bind::Binding;
    let identity = IdentityKeyPair::generate(&mut crate::rng());
    let public = identity.identity_key().serialize().to_vec();
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault: Vault::create(RELAY, "me"),
        identity,
        recovery: None,
        binding: Some(Binding::Tls([5; 32])),
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    let mut s =
        AccountSession::start(signed, &info(false), LogMemory::default(), false, false, 22).0;
    let master = [3u8; 32];
    let (a, _) = s.recovery_key_new(Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
    let a = s.on_reply(&AccountReply::Error {
        request: "KeyChallenge".into(),
        reason: voipc_protocol::messages::NOT_KEYED.into(),
    });
    let [ClientMessage::Account(AccountRequest::RecoveryKeyNew { secret, .. }), ClientMessage::Account(AccountRequest::LoginKeySet {
        login_key,
        identity_sig,
        pass_slot: None,
        web: false,
    })] = &a.send[..]
    else {
        panic!("{:?}", a.send)
    };
    assert_eq!(secret.len(), 32);
    let key = LoginKey::from_master(&master).public_key();
    assert_eq!(
        login_key[..],
        key[..],
        "the key of the password just proven"
    );
    assert!(crate::account::login_key_proof_ok(
        &public,
        &RELAY,
        "me",
        &key,
        None,
        &Binding::Tls([5; 32]),
        identity_sig,
    ));
    // Moved: the next request that wants the password steps up with the key
    let a = s.on_reply(&AccountReply::LoginKeySaved);
    assert!(a.send.is_empty() && a.emit.is_empty());
    let a = s.provider_start(ProviderKind::Discord, true, Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));

    // A relay before 22 has no login key: the secret goes alone, as ever
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault: Vault::create(RELAY, "me"),
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        recovery: None,
        binding: Some(Binding::Tls([5; 32])),
        keyed: false,
        login_key: None,
        blobs: Vec::new(),
    };
    let mut old =
        AccountSession::start(signed, &info(false), LogMemory::default(), false, false, 21).0;
    let a = old.provider_unlink(ProviderKind::Discord, Some(&master), None, None);
    assert!(
        matches!(
            &a.send[..],
            [ClientMessage::Account(AccountRequest::ProviderUnlink {
                secret: Some(_),
                ..
            })]
        ),
        "{:?}",
        a.send
    );
}

/// A device's key is no proof of the password, which the relay wants shortly before codes go
/// on: the step-up goes first, and the same code behind it (ACC-2).
#[test]
fn codes_go_on_behind_the_password_where_a_device_signed_in() {
    let session = || {
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault: Vault::create(RELAY, "me"),
            identity: IdentityKeyPair::generate(&mut crate::rng()),
            recovery: None,
            binding: Some(crate::bind::Binding::Tls([5; 32])),
            keyed: false,
            login_key: None,
            blobs: Vec::new(),
        };
        AccountSession::start(signed, &info(false), LogMemory::default(), false, false, 22)
    };
    let enable = |a: &Actions| {
        matches!(
            &a.send[..],
            [ClientMessage::Account(AccountRequest::TotpEnable { sealed, code })]
                if sealed == "sealed" && code == "123456"
        )
    };
    let on = |s: &mut AccountSession, master: Option<&[u8; 32]>| {
        s.totp_enable("sealed".into(), "123456".into(), master)
    };
    let (mut s, first) = session();
    let (_, signed_in) = first
        .emit
        .iter()
        .find(|(n, _)| *n == "account-signed-in")
        .unwrap();
    assert_eq!(signed_in["remembered"], true, "the page asks for it");
    let a = on(&mut s, Some(&[3; 32]));
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
    let a = s.on_reply(&AccountReply::KeyChallenge {
        challenge: "tok".into(),
    });
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyStepUp { .. })]
    ));
    assert!(enable(&s.on_reply(&AccountReply::SteppedUp)));

    // A wrong password reaches the page as the setup's own refusal
    on(&mut s, Some(&[4; 32]));
    let a = s.on_reply(&AccountReply::Error {
        request: "KeyChallenge".into(),
        reason: "Too many tries.".into(),
    });
    let (_, page) = a.emit.iter().find(|(n, _)| *n == "account-reply").unwrap();
    assert_eq!(page["Error"]["request"], "TotpEnable");

    // Not keyed: it goes as it is, with no key behind it, and the relay says what it wants
    let (mut s, _) = session();
    on(&mut s, Some(&[3; 32]));
    assert!(enable(&s.on_reply(&AccountReply::Error {
        request: "KeyChallenge".into(),
        reason: voipc_protocol::messages::NOT_KEYED.into(),
    })));
    // No password typed: as ever
    let (mut s, _) = session();
    assert!(enable(&on(&mut s, None)));
}

/// After a sign-in with a remembered device or a provider the session does not know
/// whether the password is a login key yet: it asks, and a relay that says no gets the
/// request with the secret, once; a challenge says yes.
#[test]
fn a_session_that_does_not_know_asks_and_falls_back_to_the_secret() {
    use crate::bind::Binding;
    let session = || {
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault: Vault::create(RELAY, "me"),
            identity: IdentityKeyPair::generate(&mut crate::rng()),
            recovery: None,
            binding: Some(Binding::Tls([5; 32])),
            keyed: false,
            login_key: None,
            blobs: Vec::new(),
        };
        AccountSession::start(signed, &info(false), LogMemory::default(), false, false, 22).0
    };
    let master = [3u8; 32];
    let not_keyed = AccountReply::Error {
        request: "KeyChallenge".into(),
        reason: voipc_protocol::messages::NOT_KEYED.into(),
    };
    let mut s = session();
    let a = s.delete_account(Some(&master), Some("123456".into()), None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
    let a = s.on_reply(&not_keyed);
    assert!(
        matches!(&a.send[..], [ClientMessage::Account(AccountRequest::DeleteAccount { secret, totp: Some(c), .. })]
            if secret.len() == 32 && c == "123456"),
        "{:?}",
        a.send
    );
    assert!(a.emit.is_empty(), "the page hears nothing of the ask");
    // Known now: the next one goes straight, and the password moves behind it
    let a = s.provider_unlink(ProviderKind::Discord, Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [
            ClientMessage::Account(AccountRequest::ProviderUnlink {
                secret: Some(_),
                ..
            }),
            ClientMessage::Account(AccountRequest::LoginKeySet {
                pass_slot: None,
                ..
            })
        ]
    ));
    // The relay says no (that request did not hold): nothing on the page
    let a = s.on_reply(&AccountReply::Error {
        request: "LoginKeySet".into(),
        reason: "Sign in with your password first.".into(),
    });
    assert!(a.emit.is_empty() && a.send.is_empty());
    let a = s.password_change(&master, &[4; 32], None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(
            AccountRequest::PasswordChange { .. }
        )]
    ));

    // A challenge says it is keyed, and a password change goes as the new key
    let mut s = session();
    let a = s.password_change(&master, &[4; 32], None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
    let a = s.on_reply(&AccountReply::KeyChallenge {
        challenge: "tok".into(),
    });
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyStepUp { .. })]
    ));
    let a = s.on_reply(&AccountReply::SteppedUp);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::LoginKeySet {
            pass_slot: Some(_),
            ..
        })]
    ));
    let a = s.delete_account(Some(&master), None, None);
    assert!(matches!(
        &a.send[..],
        [ClientMessage::Account(AccountRequest::KeyChallenge)]
    ));
}

/// W1-24: from 22 the app shows the code it derives from its own end of the connection,
/// never the one the relay sends (a server passing the flow on would send the relay's).
#[test]
fn a_link_shows_the_code_of_this_end_of_the_connection() {
    use crate::bind::{provider_code, Binding};
    const PAGE: &str = "https://discord.com/oauth2/authorize?response_type=code&client_id=1&redirect_uri=https%3A%2F%2Fr.example%2Fcb&state=AAAAAAAAAAAAAAAAAAAAAA&code_challenge=BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB&code_challenge_method=S256&scope=identify";
    let shown_at = |b: Option<Binding>, proto: u32, url: &str| {
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault: Vault::create(RELAY, "me"),
            identity: IdentityKeyPair::generate(&mut crate::rng()),
            recovery: None,
            binding: b,
            keyed: false,
            login_key: None,
            blobs: Vec::new(),
        };
        let (mut s, _) = AccountSession::start(
            signed,
            &info(false),
            LogMemory::default(),
            false,
            true,
            proto,
        );
        let a = s.on_reply(&AccountReply::ProviderBrowser {
            url: url.into(),
            code: "111111".into(),
        });
        let (_, v) = a.emit.iter().find(|(n, _)| *n == "account-reply").unwrap();
        v.clone()
    };
    let shown = |b: Option<Binding>, proto: u32| shown_at(b, proto, PAGE);
    let ours = provider_code(&[3; 32], PAGE.as_bytes());
    assert_ne!(ours, "111111");
    assert_eq!(
        shown(Some(Binding::Tls([3; 32])), 22)["ProviderBrowser"]["code"],
        ours.as_str()
    );
    assert_eq!(
        shown(Some(Binding::Web), 22)["ProviderBrowser"]["code"],
        "111111"
    );
    assert_eq!(
        shown(Some(Binding::Tls([3; 32])), 21)["ProviderBrowser"]["code"],
        "111111",
        "an older relay's code is the only one there is"
    );
    let none = shown(None, 22);
    assert!(none.get("ProviderBrowser").is_none(), "{none}");
    assert_eq!(none["Error"]["request"], "ProviderStart");
    // A page a server in between added to, to make the two codes agree: no code at all
    let ground = shown_at(Some(Binding::Tls([3; 32])), 22, &format!("{PAGE}&x=649654"));
    assert!(ground.get("ProviderBrowser").is_none(), "{ground}");
    assert_eq!(ground["Error"]["reason"], crate::account::PAGE_NOT_EXACT);
    // A browser shows the relay's code, having nothing else to check (W1-24)
    let web = shown_at(Some(Binding::Web), 22, &format!("{PAGE}&x=1"));
    assert_eq!(web["ProviderBrowser"]["code"], "111111");
}

#[test]
fn a_numbered_answer_reaches_the_page_as_itself_with_its_number() {
    let (mut s, _) = session(true, false);
    let inner = AccountReply::Error {
        request: "Admin".into(),
        reason: "No such run.".into(),
    };
    let numbered = voipc_protocol::codec::encode_asked(9, &inner).unwrap();
    let a = s.on_reply(&numbered);
    let (_, value) = a.emit.iter().find(|(n, _)| *n == "account-reply").unwrap();
    assert_eq!(value["ask"], 9);
    assert_eq!(value["Error"]["reason"], "No such run.");
    // The control, and what is not a reply at all
    let plain = s.on_reply(&inner);
    let (_, value) = plain
        .emit
        .iter()
        .find(|(n, _)| *n == "account-reply")
        .unwrap();
    assert!(value.get("ask").is_none());
    let junk = AccountReply::Asked {
        ask: 1,
        reply: vec![0xff; 8],
    };
    assert!(s.on_reply(&junk).emit.is_empty());
}

/// A conversation's tombstone goes only after the relay purged it: sent
/// before, the purge would take it too. A purge of everything sends none.
#[test]
fn a_purge_sends_its_tombstone_after_the_relay_did_it() {
    let (mut s, _) = session(true, false);
    s.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    let conv = format!("c:{}", "ab".repeat(16));
    let a = s.purge(Some(&conv));
    assert_eq!(sends(&a, "LogPurge"), 1);
    assert!(
        s.on_reply(&AccountReply::LogPurged {
            conv: Some("c:other".into()),
            entries: 0
        })
        .send
        .is_empty(),
        "not one we asked for"
    );
    let a = s.on_reply(&AccountReply::LogPurged {
        conv: Some(conv.clone()),
        entries: 2,
    });
    assert!(
        !a.send.is_empty(),
        "the tombstone is on its way (its first ask)"
    );
    assert!(a.emit.iter().any(|(n, _)| *n == "account-reply"));
    assert!(
        s.on_reply(&AccountReply::LogPurged {
            conv: Some(conv),
            entries: 0
        })
        .send
        .is_empty(),
        "once"
    );
    s.purge(None);
    assert!(s
        .on_reply(&AccountReply::LogPurged {
            conv: None,
            entries: 5
        })
        .send
        .is_empty());
}

#[test]
fn a_password_sign_in_remembers_the_device_once_and_hands_its_key_over() {
    let (mut s, started) = session(true, false);
    assert_eq!(started.emit[0].0, "account-signed-in");
    let a = s.after_connect();
    assert_eq!(sends(&a, "DeviceChallenge"), 1);
    // An Info while the challenge is out starts no second enrolment.
    let info_reply = AccountReply::Info(info(false));
    assert_eq!(sends(&s.on_reply(&info_reply), "DeviceChallenge"), 0);
    let a = s.on_reply(&AccountReply::DeviceChallenge {
        challenge: "c".into(),
    });
    assert_eq!(
        sends(&a, "DeviceAdd"),
        1,
        "the challenge is answered, nothing emitted"
    );
    assert!(a.emit.is_empty());
    let a = s.on_reply(&AccountReply::DeviceAdded);
    let kept = a.remember.expect("the key to keep");
    assert_eq!((kept.relay_id, kept.name.as_str()), (RELAY, "me"));
    assert!(
        s.on_reply(&AccountReply::DeviceAdded).remember.is_none(),
        "once"
    );
    assert_eq!(
        sends(&s.on_reply(&info_reply), "DeviceChallenge"),
        0,
        "remembered already"
    );
}

/// Remembered again by password: the key of the record it held goes, once the new one
/// is in, and only on a relay that knows the request (protocol v24). Its answer, or a
/// refusal, is no news for the person.
#[test]
fn remembered_again_the_device_drops_the_key_it_held() {
    let at = |proto: u32, held: Option<Vec<u8>>| {
        let signed = SignedIn {
            relay_id: RELAY,
            name: "me".into(),
            vault: Vault::create(RELAY, "me"),
            identity: IdentityKeyPair::generate(&mut crate::rng()),
            recovery: None,
            binding: None,
            keyed: false,
            login_key: None,
            blobs: Vec::new(),
        };
        let (mut s, _) = AccountSession::start(
            signed,
            &info(false),
            LogMemory::default(),
            false,
            true,
            proto,
        );
        if let Some(id) = held {
            s.set_held_device(id);
        }
        assert_eq!(sends(&s.after_connect(), "DeviceChallenge"), 1);
        s.on_reply(&AccountReply::DeviceChallenge {
            challenge: "c".into(),
        });
        let a = s.on_reply(&AccountReply::DeviceAdded);
        let forgets: Vec<_> = a
            .send
            .iter()
            .filter_map(|m| match m {
                ClientMessage::Account(AccountRequest::DeviceForget { device_id }) => {
                    Some(device_id.clone())
                }
                _ => None,
            })
            .collect();
        (s, a.remember.expect("the new key").device_id, forgets)
    };
    let old = vec![9u8; 16];
    let (mut s, new, forgets) = at(24, Some(old.clone()));
    assert_eq!(forgets, vec![old.clone()], "the old key goes");
    assert_ne!(new.as_slice(), old.as_slice());
    assert!(s.on_reply(&AccountReply::DeviceForgotten).emit.is_empty());
    let refused = AccountReply::Error {
        request: "DeviceForget".into(),
        reason: "gone".into(),
    };
    assert!(s.on_reply(&refused).emit.is_empty(), "no news");
    // Control: nothing held, nothing to drop; a relay before 24 hears none
    assert!(at(24, None).2.is_empty());
    assert!(at(23, Some(old)).2.is_empty(), "a relay at 23");
}

#[test]
fn a_role_that_waits_for_codes_asks_for_their_setup_not_for_the_device() {
    let (mut s, _) = session(true, true);
    let a = s.after_connect();
    assert_eq!(
        (sends(&a, "TotpSetup"), sends(&a, "DeviceChallenge")),
        (1, 0)
    );
    // Codes on: the relay forgot device keys; the next Info remembers this one.
    s.on_reply(&AccountReply::TotpEnabled {
        recovery_codes: Vec::new(),
    });
    assert_eq!(
        sends(
            &s.on_reply(&AccountReply::Info(info(false))),
            "DeviceChallenge"
        ),
        1
    );
}

#[test]
fn a_device_key_sign_in_never_enrols() {
    let (mut s, _) = session(false, false);
    assert_eq!(sends(&s.after_connect(), "DeviceChallenge"), 0);
    assert_eq!(
        sends(
            &s.on_reply(&AccountReply::Info(info(false))),
            "DeviceChallenge"
        ),
        0
    );
}

/// Codes turned on from a remembered device (MOV-1): the relay dropped every device key with
/// them, this one's too, so it is remembered again, whatever it signed in with.
#[test]
fn a_remembered_device_that_turns_codes_on_is_remembered_again() {
    let (mut s, _) = session(false, true);
    assert_eq!(sends(&s.after_connect(), "DeviceChallenge"), 0);
    s.on_reply(&AccountReply::TotpEnabled {
        recovery_codes: Vec::new(),
    });
    let codes_on = AccountReply::Info(info(false));
    assert_eq!(sends(&s.on_reply(&codes_on), "DeviceChallenge"), 1);
    assert_eq!(sends(&s.on_reply(&codes_on), "DeviceChallenge"), 0, "once");
    s.on_reply(&AccountReply::DeviceChallenge {
        challenge: "c".into(),
    });
    let a = s.on_reply(&AccountReply::DeviceAdded);
    assert!(a.remember.is_some(), "the new key to keep");
    assert_eq!(sends(&a, "DeviceForget"), 0, "the old one is gone already");
}

#[test]
fn identities_of_report_takers_are_checked() {
    let (mut s, _) = session(false, false);
    let key = || {
        IdentityKeyPair::generate(&mut crate::rng())
            .public_key()
            .serialize()
            .to_vec()
    };
    let (k1, k2) = (key(), key());
    let taker = |user_id, account, name: &str| ReportTaker {
        user_id,
        account,
        name: name.into(),
    };
    assert!(
        s.check_identity(5, &k1).emit.is_empty() && s.check_identity(5, &k2).emit.is_empty(),
        "on no roster and not noted: nothing checks them"
    );
    s.note_takers(&[
        taker(Some(5), Some([5; 16]), "bob"),
        // Neither of these is anyone to check, by id or by account
        taker(None, Some([6; 16]), "away"),
        taker(Some(7), None, "admin"),
    ]);
    assert!(s.check_identity(5, &k1).emit.is_empty(), "pinned");
    let a = s.check_identity(5, &k2);
    assert_eq!(a.emit.len(), 1);
    assert_eq!(
        (
            a.emit[0].0,
            a.emit[0].1["user_id"].as_u64(),
            a.emit[0].1["name"].as_str()
        ),
        ("identity-key-changed", Some(5), Some("bob"))
    );
    s.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    assert!(
        s.kept_for(5),
        "and a copy is kept for them, as for a roster"
    );
    assert!(!s.kept_for(7), "the token has no account");
}

#[test]
fn identities_are_checked_for_the_accounts_the_rosters_name() {
    let (mut s, _) = session(false, false);
    let key = || {
        IdentityKeyPair::generate(&mut crate::rng())
            .public_key()
            .serialize()
            .to_vec()
    };
    let (k1, k2) = (key(), key());
    assert!(
        s.check_identity(5, &k1).emit.is_empty(),
        "a guest: nothing to check"
    );
    s.note_roster(&[user(5, [5; 16], "bob")]);
    assert!(
        s.check_identity(5, &k1).emit.is_empty(),
        "first sight is pinned"
    );
    assert!(s.check_identity(5, &k1).emit.is_empty());
    let a = s.check_identity(5, &k2);
    assert_eq!(a.emit.len(), 1);
    assert_eq!(
        (
            a.emit[0].0,
            a.emit[0].1["user_id"].as_u64(),
            a.emit[0].1["name"].as_str()
        ),
        ("identity-key-changed", Some(5), Some("bob"))
    );
    // "bob" again, under another account id: a change too.
    s.note_roster(&[user(6, [9; 16], "bob")]);
    assert_eq!(
        s.check_identity(6, &k2).emit.len(),
        1,
        "the name was another account's"
    );
    assert!(
        s.safety_number(6, &k1, Some(&k1)).is_err(),
        "a live key that is not the pin has no number"
    );
    assert!(s.safety_number(6, &k1, Some(&k2)).is_ok());
    assert!(s.safety_number(7, &k1, None).is_err(), "not an account");
}

/// A relay inventing an id for a pinned person, on the live path, where no roster has
/// to name them: the post itself feeds the check.
#[test]
fn a_post_under_a_pinned_name_with_another_key_warns() {
    let (mut s, _) = session(false, false);
    let (k1, k2) = (vec![1u8; 33], vec![2u8; 33]);
    s.note_person(5, Some([5; 16]), "bob");
    assert!(s.check_identity(5, &k1).emit.is_empty());
    // Off the roster, an identity goes unchecked: why a first sight is checked at all
    assert!(s.check_identity(9999, &k2).emit.is_empty());
    s.note_person(9999, Some([5; 16]), "bob");
    let a = s.check_identity(9999, &k2);
    assert_eq!(a.emit.len(), 1);
    assert_eq!(a.emit[0].0, "identity-key-changed");
    assert_eq!(a.emit[0].1["user_id"], 9999);
}

#[test]
fn a_known_name_as_a_guest_in_a_post_warns() {
    let (mut s, _) = session(false, false);
    s.note_person(5, Some([5; 16]), "bob");
    s.check_identity(5, &[1u8; 33]);
    let a = s.note_person(9999, None, "bob");
    assert_eq!(a.emit.len(), 1);
    assert_eq!(a.emit[0].1["as_guest"], true);
    // The control: a name nobody knows
    assert!(s.note_person(9998, None, "stranger").emit.is_empty());
}

#[test]
fn a_keys_owed_target_is_checked_against_the_pins() {
    let (mut s, _) = session(false, false);
    let (k1, k2) = (vec![1u8; 33], vec![2u8; 33]);
    s.note_person(5, Some([5; 16]), "bob");
    s.check_identity(5, &k1);
    // A hello for an id only `KeysOwed` named, as a row: noted, then checked
    s.note_roster(&[user(6, [5; 16], "bob")]);
    assert!(s.check_identity(6, &k1).emit.is_empty(), "the pinned key");
    assert_eq!(s.check_identity(6, &k2).emit.len(), 1);
    assert_eq!(s.account_of(6), Some([5; 16]));
    assert_eq!(s.account_of(7), None);
}

#[test]
fn copies_go_where_an_account_is_and_cloud_copies_are_on() {
    let (mut s, _) = session(false, false);
    s.note_roster(&[user(5, [5; 16], "bob")]);
    assert!(
        s.outgoing_dm(5, b"x".to_vec(), 1, None).send.is_empty(),
        "cloud copies are off"
    );
    assert!(!s.kept_for(5));
    assert!(s
        .kept_dm(&hex(&[5; 16]), b"x".to_vec(), 1, None, false)
        .is_err());
    assert!(
        s.kept_dm(&hex(&[5; 16]), b"x".to_vec(), 1, None, true)
            .is_ok(),
        "a report kept for this one message"
    );
    s.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    assert!(s.kept_for(5) && !s.kept_for(6), "a guest has no log");
    assert!(
        s.outgoing_channel("", b"x".to_vec(), 1, None)
            .send
            .is_empty(),
        "no log in that channel"
    );
    assert!(s.kept_dm("zz", b"x".to_vec(), 1, None, false).is_err());
    assert_eq!(s.memory_key(), memory_key(&RELAY, "me"));
}

/// What the rosters and sessions show while the pages of pins are out waits, as a whole
/// sign-in's worth of them may. Then it is decided against them, and the host hears the
/// key jobs may go on, once.
#[test]
fn identities_wait_for_the_pages_of_pins() {
    let vault = Vault::create(RELAY, "me");
    // `item.pins` as an index of one page, which a build reads by its format
    let index = postcard::to_allocvec(&vec![1u64]).unwrap();
    let blobs = vec![vault.seal_item_as(crate::account::ITEM_PINS, 2, 2, &index)];
    let dek = vault.dek();
    let signed = SignedIn {
        relay_id: RELAY,
        name: "me".into(),
        vault,
        identity: IdentityKeyPair::generate(&mut crate::rng()),
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs,
    };
    let (mut s, _) = AccountSession::start(
        signed,
        &info(false),
        LogMemory::default(),
        false,
        false,
        voipc_protocol::codec::PROTOCOL_VERSION,
    );
    assert!(!s.pins_in());
    assert!(!s.take_pins_in(), "still out");
    let a = s.after_connect();
    assert_eq!(sends(&a, "VaultPage"), 1);

    let (k1, k2) = (vec![1u8; 33], vec![2u8; 33]);
    s.note_person(5, Some([5; 16]), "bobby");
    assert!(s.check_identity(5, &k2).emit.is_empty(), "before its pin");
    assert!(
        s.note_person(6, None, "bobby").emit.is_empty(),
        "as a guest"
    );
    assert!(s.safety_number(5, &k1, None).is_err());

    let vault = Vault::from_dek(RELAY, "me", dek);
    let mut pins = crate::account::Pins::default();
    pins.check(&[5; 16], "bobby", &k1);
    let page = vault.seal_item("pins.0", 1, &pins.to_bytes());
    let a = s.on_reply(&AccountReply::VaultPageFound {
        k: "pins.0".into(),
        blob: Some(page),
    });
    assert!(s.take_pins_in());
    assert!(!s.take_pins_in(), "once");
    let told: Vec<&Value> = a
        .emit
        .iter()
        .filter(|(name, _)| *name == "identity-key-changed")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[0]["user_id"], 5);
    assert_eq!(told[1]["as_guest"], true);
}

/// Who the person writes to keeps the half open channels cannot fill, whichever way the
/// words went; a safety number opened saves at once.
#[test]
fn a_direct_conversation_and_a_gated_channel_claim_the_reserved_half() {
    let (mut s, _) = session(false, false);
    s.note_person(5, Some([5; 16]), "bobby");
    s.note_direct(5);
    s.note_gated_people(&[[6; 16]]);
    s.outgoing_dm(5, b"x".to_vec(), 1, None);
    assert!(s.check_identity(5, &[1u8; 33]).send.is_empty(), "coalesced");
    let a = s.verified(5);
    assert_eq!(sends(&a, "VaultPut"), 1, "{:?}", a.send);
}

/// The front end starts from the list and hears each change from here, on
/// both backends. The relay hears one sealed item, the person nothing.
#[test]
fn a_block_is_told_to_the_front_end_and_nobody_else() {
    let (mut s, started) = session(false, false);
    assert_eq!(started.emit[0].1["blocks"], json!([]));
    let key = format!("a:{}", hex(&[5; 16]));
    let a = s.set_block(&key, "bob", true).unwrap();
    assert_eq!(a.send.len(), 1);
    assert_eq!(sends(&a, "VaultPut"), 1, "{:?}", a.send);
    assert_eq!(a.emit[0].0, "account-blocks");
    assert_eq!(a.emit[0].1["blocks"], json!([[key, "bob"]]));
    assert!(
        s.set_block("nobody", "x", true).is_err(),
        "an error for the front end to show"
    );
    // The list goes with the next sign-in: from the vault, in `AccountSync`'s tests
    let a = s.set_block(&key, "bob", false).unwrap();
    assert_eq!(a.emit[0].1["blocks"], json!([]));
}
/// §5.11: a password change rotates the seat keys, and so does a device of the account
/// removed; the drop of this device's own old key at a re-enrolment does not.
#[test]
fn a_password_change_or_a_removed_device_rotates_the_seat_keys() {
    let (mut s, _) = session(false, false);
    let item = crate::group_key::ITEM_SEAT_KEM;
    assert_eq!(sends(&s.gk_begin(true, 0, false), "VaultPut"), 1);
    let a = s.on_reply(&AccountReply::VaultStored {
        k: item.into(),
        version: 1,
    });
    assert_eq!(sends(&a, "SeatKeysPublish"), 1);
    assert_eq!(a.seat_keys.as_ref().map(|k| k.n), Some(1));
    s.own_forgets = 1;
    let a = s.on_reply(&AccountReply::DeviceForgotten);
    assert_eq!(sends(&a, "VaultPut"), 0, "its own drop at a re-enrolment");
    let a = s.on_reply(&AccountReply::DeviceForgotten);
    assert_eq!(sends(&a, "VaultPut"), 1, "a device removed");
    let a = s.on_reply(&AccountReply::VaultStored {
        k: item.into(),
        version: 2,
    });
    assert_eq!(a.seat_keys.as_ref().map(|k| k.n), Some(2));
    assert_eq!(sends(&a, "SelfRowsList"), 1, "the kept rows go again");
    // Mid-rotation a password change waits for the old keys to go, then rotates
    let a = s.on_reply(&AccountReply::PasswordChanged);
    assert_eq!(sends(&a, "VaultPut"), 0);
    s.gk_reseated(2, 0);
    s.on_reply(&AccountReply::SelfRows {
        rows: Vec::new(),
        next: None,
    });
    assert_eq!(sends(&s.tick(), "VaultPut"), 1, "the old keys dropped");
    let a = s.on_reply(&AccountReply::VaultStored {
        k: item.into(),
        version: 3,
    });
    assert_eq!(sends(&a, "VaultPut"), 1, "the password change's rotation");
    assert_eq!(sends(&a, "SeatKeysPublish"), 0);
    let a = s.on_reply(&AccountReply::VaultStored {
        k: item.into(),
        version: 4,
    });
    assert_eq!(a.seat_keys.as_ref().map(|k| k.n), Some(3));
}
