use super::*;
use crate::group_key::build::world::*;
use crate::group_key::build::Built;
use crate::group_key::header::HeaderV1;

fn accounts(from: u32, n: u32) -> Vec<Member> {
    (from..from + n).map(Member::numbered).collect()
}

fn refs(ms: &[Member]) -> Vec<&Member> {
    ms.iter().collect()
}

/// The rule a check broke, 0 for none.
fn rule(r: Result<Applied, Bad>) -> u8 {
    r.map_or_else(|b| b.rule, |_| 0)
}

/// The commit's header changed by `edit` and signed again by `by`, its
/// names hash following from the head, as a keyholder would sign it.
fn resign(w: &World, c: &mut Commit, by: &Holder, edit: impl FnOnce(&mut HeaderV1)) {
    let sh = SignedHeader::decode(&c.body, &c.sig, w.kind, w.id).unwrap();
    let mut h = sh.header().clone();
    edit(&mut h);
    h.canonicalize();
    if h.kind != Kind::Genesis {
        h.names_hash = names_hash(Some(w.head.header()), &h);
    }
    let sh = SignedHeader::sign(h, &by.ik).unwrap();
    c.body = sh.body().to_vec();
    c.sig = sh.sig().to_vec();
}

/// A stored text group of 70 accounts and 3 guests, keyholder desktop 1.
fn group() -> (World, Vec<Member>, Vec<Member>) {
    let mut w = World::text(true, false);
    let people = accounts(10, 70);
    let guests: Vec<Member> = (100..103).map(Member::conn).collect();
    w.join(&refs(&people));
    w.join(&refs(&guests));
    (w, people, guests)
}

fn fresh_with_exits(w: &mut World, seats: &[SeatRef]) -> (Due, Built) {
    let due = w.exits(seats, DueKind::Exits);
    let b = w.opening(&due).unwrap();
    (due, b)
}

#[test]
fn every_honest_kind_passes_and_says_what_it_did() {
    let (mut w, people, guests) = group();
    let by = w.holders[0].by();
    let more = accounts(200, 3);
    let due = w.join_due(&refs(&more));
    let b = w.build_join(&due, None).unwrap();
    let a = w.check(&due, by, &b.commit).unwrap();
    assert_eq!(a.seated.len(), 3);
    assert!(a.gone.is_empty() && a.exits_done.is_empty() && a.keyholders.is_none());
    assert_eq!(a.tree.root(), a.header.header().bucket_root);
    assert!(a.held.iter().all(|(_, s)| *s == 1));
    w.take(&due, a, &b);

    let (due, b) = fresh_with_exits(&mut w, &[people[3].seat, guests[0].seat]);
    let a = w.check(&due, by, &b.commit).unwrap();
    assert_eq!(a.exits_done, vec![1, 2]);
    assert_eq!(a.removed, vec![people[3].seat, guests[0].seat]);
    assert_eq!(a.gone.len(), 2);
    assert_eq!(a.made.len(), 2);
    assert_eq!(a.leaves.len(), w.leaves.len());
    w.take(&due, a, &b);

    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert!(w.check(&due, by, &b.commit).unwrap().keyholders.is_none());
    w.take(&due, w.check(&due, by, &b.commit).unwrap(), &b);

    let cand = Holder::desktop(2);
    let due = w.promote_due(&cand);
    let b = w.opening(&due).unwrap();
    let a = w.check(&due, by, &b.commit).unwrap();
    assert_eq!(a.keyholders.as_ref().map(Vec::len), Some(2));
    assert!(a
        .made
        .iter()
        .all(|m| matches!(m.leaf.via, Via::Ratchet { .. })));
    w.take(&due, a, &b);
    w.holders.push(cand);

    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    let a = w.check(&due, by, &b.commit).unwrap();
    w.take(&due, a, &b);
    w.holders[0] = new;

    let due = w.remove_due(1);
    let b = w.opening(&due).unwrap();
    let a = w.check(&due, w.holders[0].by(), &b.commit).unwrap();
    assert_eq!(
        a.made.len(),
        w.leaves.len(),
        "a removal re-keys every bucket"
    );
    assert_eq!(a.keyholders.as_ref().map(Vec::len), Some(1));
    w.take(&due, a, &b);
}

#[test]
fn a_due_kind_reads_back_from_its_code() {
    for c in 0..=10u8 {
        match DueKind::from_code(c) {
            Some(d) => assert_eq!(d.code(), c),
            None => assert!(c == 8 || c == 10, "8 is the seed-welcome page"),
        }
    }
}

#[test]
fn a_commit_breaking_rule_1_is_refused() {
    let (mut w, people, _) = group();
    let (due, mut b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let by = w.holders[0].by();
    b.commit.body.push(0);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 1, "bytes past the body");
    b.commit.body.pop();
    b.commit.sig.pop();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 1, "a short signature");

    // A voice group's id is an r: id.
    let k = Holder::conn(3);
    let due = World::genesis_due(&k, false);
    let b = World::build_start(&k, GroupKind::Voice, "c:room", false, &due, T0, None).unwrap();
    let r = World::check_start(
        GroupKind::Voice,
        "c:room",
        false,
        &due,
        k.by(),
        &b.commit,
        T0,
        &[3],
    );
    assert_eq!(rule(r), 1);
    let b = World::build_start(&k, GroupKind::Voice, VOICE_ID, false, &due, T0, None).unwrap();
    let r = World::check_start(
        GroupKind::Voice,
        VOICE_ID,
        false,
        &due,
        k.by(),
        &b.commit,
        T0,
        &[3],
    );
    assert_eq!(rule(r), 0);
}

#[test]
fn a_commit_breaking_rule_2_is_refused() {
    let (mut w, people, _) = group();
    let (due, mut b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let k = &w.holders[0];
    let outsider = Holder::desktop(9);
    assert_eq!(
        rule(w.check(&due, outsider.by(), &b.commit)),
        2,
        "sent by no keyholder"
    );
    let mut other = b.commit.clone();
    resign(&w, &mut other, &outsider, |_| {});
    assert_eq!(
        rule(w.check(&due, k.by(), &other)),
        2,
        "signed by another identity"
    );
    resign(&w, &mut b.commit, k, |_| {});
    assert_eq!(rule(w.check(&due, k.by(), &b.commit)), 0);

    // A Remove's signer stays in the set.
    w.promote(Holder::desktop(2));
    let due = w.remove_due(0);
    let b = w.opening_by(1, &due, false, None, None).unwrap();
    let mut c = b.commit.clone();
    let (first, second) = (
        w.holders[0].entry(GroupKind::Text),
        w.holders[1].entry(GroupKind::Text),
    );
    resign(&w, &mut c, &w.holders[1], |h| h.keyholders = vec![first]);
    let due1 = Due {
        remove: Some(HolderRef::of(&second)),
        ..due.clone()
    };
    assert_eq!(rule(w.check(&due1, w.holders[1].by(), &c)), 2);
    assert_eq!(rule(w.check(&due, w.holders[1].by(), &b.commit)), 0);

    // A Genesis by someone other than the volunteer asked.
    let vol = Holder::desktop(5);
    let due = World::genesis_due(&vol, false);
    let b = World::build_start(&outsider, GroupKind::Text, TEXT_ID, false, &due, T0, None).unwrap();
    let r = World::check_start(
        GroupKind::Text,
        TEXT_ID,
        false,
        &due,
        vol.by(),
        &b.commit,
        T0,
        &[],
    );
    assert_eq!(rule(r), 2);
}

#[test]
fn rule_2_takes_the_set_its_kh_parent_names_under_a_fresh_and_a_join_head() {
    let mut w = World::text(false, false);
    w.join(&refs(&accounts(10, 4)));
    assert_eq!(w.head.header().kind, Kind::Join);
    let by = w.holders[0].by();
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let kh = std::mem::replace(&mut w.kh, w.head.clone());
    assert_eq!(
        rule(w.check(&due, by, &b.commit)),
        2,
        "the Join head is no keyholder set"
    );
    w.kh = kh;
    w.step(&due, &b);

    assert_eq!(w.head.header().kind, Kind::Fresh);
    let due = w.join_due(&refs(&accounts(40, 2)));
    let b = w.build_join(&due, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let kh = std::mem::replace(&mut w.kh, w.head.clone());
    assert_eq!(
        rule(w.check(&due, by, &b.commit)),
        2,
        "the Fresh head is no keyholder set"
    );
    w.kh = kh;
}

#[test]
fn a_commit_breaking_rule_3_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let join = Due {
        exits: vec![],
        ..w.due(DueKind::Join)
    };
    assert_eq!(rule(w.check(&join, by, &b.commit)), 3);
    let promote = Due {
        kind: DueKind::Promote,
        ..due.clone()
    };
    assert_eq!(rule(w.check(&promote, by, &b.commit)), 3);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
}

#[test]
fn a_commit_breaking_rule_4_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    w.join(&refs(&accounts(300, 2)));
    assert_eq!(rule(w.check(&due, by, &b.commit)), 4, "the head moved");

    // A Genesis under a generation the group had.
    let vol = Holder::desktop(5);
    let due = World::genesis_due(&vol, false);
    let mut b =
        World::build_start(&vol, GroupKind::Text, TEXT_ID, true, &due, w.now, None).unwrap();
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
    let gen = w.head.header().gen;
    let sh = SignedHeader::decode(&b.commit.body, &b.commit.sig, w.kind, w.id).unwrap();
    let mut h = sh.header().clone();
    h.gen = gen;
    let sh = SignedHeader::sign(h, &vol.ik).unwrap();
    b.commit.body = sh.body().to_vec();
    b.commit.sig = sh.sig().to_vec();
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 4);

    // A Regenesis only after an hour with no keyholder online.
    let due = Due {
        joiners: vec![vol.seat.joiner()],
        volunteer: Some(vol.candidate()),
        ..w.due(DueKind::Regenesis)
    };
    w.tick(3700);
    let head = w.head.clone();
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - 60);
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 4);
    w.no_keyholder_since = None;
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 4);
    w.no_keyholder_since = Some(w.now - 3600);
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
}

/// "Fast new start" (owner, 2026-11-19), at once (J10-B option A, owner 2026-11-22): its
/// wait written out in seconds, none, so the hour and the old 2 minutes both fail it.
const FAST: u64 = 0;

fn regenesis_due(w: &World, vol: &Holder) -> Due {
    Due {
        joiners: vec![vol.seat.joiner()],
        volunteer: Some(vol.candidate()),
        ..w.due(DueKind::Regenesis)
    }
}

fn rule_detail(r: Result<Applied, Bad>) -> Option<(u8, String)> {
    r.err().map(|b| (b.rule, b.detail))
}

fn refuse(why: &'static str) -> Option<crate::group_key::build::BuildError> {
    Some(crate::group_key::build::BuildError::Refuse(why))
}

const SOON: &str = r#"Generation("a Regenesis is earlier than its parent")"#;
const HOUR: &str = r#"Generation("a Regenesis comes an hour after its parent")"#;

/// Under a set of connection entries alone (a browser's or a guest's pair) the volunteer
/// builds a Regenesis at once after its parent, and the relay takes it as soon as no
/// keyholder is online (J10-B option A, owner 2026-11-22). A volunteer whose clock is behind
/// the parent's dates it at its parent's time; one dated before its parent is refused.
#[test]
fn a_regenesis_over_connection_entries_alone_is_built_and_taken_at_once() {
    let mut w = World::start(GroupKind::Text, TEXT_ID, true, false, Holder::conn(3));
    w.join(&refs(&accounts(10, 5)));
    let vol = Holder::conn(9);
    let due = regenesis_due(&w, &vol);
    let head = w.head.clone();
    let p_time = head.header().time;
    let start = |w: &World| World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head));
    let time_of = |c: &Commit| {
        SignedHeader::decode(&c.body, &c.sig, GroupKind::Text, TEXT_ID)
            .unwrap()
            .header()
            .time
    };
    w.now = p_time - 1;
    let lags = start(&w).unwrap();
    assert_eq!(time_of(&lags.commit), p_time, "dated at its parent's time");
    w.now = p_time + FAST;
    let b = start(&w).unwrap();
    assert_eq!(time_of(&b.commit), p_time);
    // Taken only with no keyholder online, and from the moment none is
    let none_online = Some((4, "a Regenesis only with no keyholder online".into()));
    w.no_keyholder_since = None;
    assert_eq!(rule_detail(w.check(&due, vol.by(), &b.commit)), none_online);
    w.no_keyholder_since = Some(w.now + 1);
    assert_eq!(rule_detail(w.check(&due, vol.by(), &b.commit)), none_online);
    w.no_keyholder_since = Some(w.now - FAST);
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
    // Dated a second before its parent (a volunteer whose clock lags): refused, as members
    // refuse it
    let mut early = b.commit.clone();
    resign(&w, &mut early, &vol, |h| h.time -= 1);
    assert_eq!(
        rule_detail(w.check(&due, vol.by(), &early)),
        Some((4, SOON.into()))
    );
    w.holders = vec![vol];
    w.step(&due, &b);
    assert_eq!(w.head.header().kind, Kind::Regenesis);
}

/// A set with a desktop's pair keeps the hour. The builder refuses on its own where it
/// sees the set (the head sets keyholders); under any other head it does not see it, and
/// the volunteer's own check (this validator, over the keyholder header it holds) and the
/// relay refuse what it made.
#[test]
fn a_regenesis_over_a_set_with_a_desktop_entry_is_taken_only_after_the_hour() {
    let mut w = World::start(GroupKind::Text, TEXT_ID, true, false, Holder::conn(3));
    w.join(&refs(&accounts(10, 5)));
    w.promote(Holder::desktop(5));
    assert_eq!(w.head.header().kind, Kind::KeyholdersAdd);
    let vol = Holder::conn(9);
    let due = regenesis_due(&w, &vol);
    let head = w.head.clone();
    w.now = head.header().time + FAST;
    assert_eq!(
        World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).err(),
        refuse("a Regenesis waits an hour after its parent")
    );

    w.join(&refs(&accounts(30, 2)));
    let due = regenesis_due(&w, &vol);
    let head = w.head.clone();
    assert_eq!(head.header().kind, Kind::Join);
    w.now = head.header().time + FAST;
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - 2 * REGENESIS_WAIT);
    assert_eq!(
        rule_detail(w.check(&due, vol.by(), &b.commit)),
        Some((4, HOUR.into()))
    );
    w.now = head.header().time + REGENESIS_WAIT;
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - REGENESIS_WAIT + 1);
    assert_eq!(
        rule_detail(w.check(&due, vol.by(), &b.commit)),
        Some((
            4,
            "a Regenesis only after an hour with no keyholder online".into()
        ))
    );
    w.no_keyholder_since = Some(w.now - REGENESIS_WAIT);
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
}

/// The churn bound at the relay: the set a Regenesis started keeps the hour for an hour
/// after it, whatever head the next one is built on; then at once again.
#[test]
fn a_set_a_regenesis_started_is_started_anew_again_only_an_hour_on() {
    let mut w = World::start(GroupKind::Text, TEXT_ID, true, false, Holder::conn(3));
    w.join(&refs(&accounts(10, 5)));
    let vol = Holder::conn(9);
    let due = regenesis_due(&w, &vol);
    let head = w.head.clone();
    w.now = head.header().time + FAST;
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - FAST);
    w.holders = vec![vol];
    w.step(&due, &b);
    let r1 = w.head.header().time;

    // The page goes again: over the Regenesis itself, the builder sees the set
    let vol2 = Holder::conn(11);
    let due = regenesis_due(&w, &vol2);
    let head = w.head.clone();
    w.now = r1 + FAST;
    assert_eq!(
        World::build_start(&vol2, w.kind, w.id, true, &due, w.now, Some(&head)).err(),
        refuse("a Regenesis waits an hour after its parent")
    );
    // Over a Join under it, it does not; the relay refuses it
    w.join(&refs(&accounts(40, 2)));
    let due = regenesis_due(&w, &vol2);
    let head = w.head.clone();
    w.now = head.header().time + FAST;
    let b = World::build_start(&vol2, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - FAST);
    assert_eq!(
        rule_detail(w.check(&due, vol2.by(), &b.commit)),
        Some((4, HOUR.into()))
    );
    // An hour after the first, after its parent and with nobody online: taken
    w.now = r1 + REGENESIS_WAIT;
    assert!(w.now >= head.header().time + FAST);
    let b = World::build_start(&vol2, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - FAST);
    assert_eq!(rule(w.check(&due, vol2.by(), &b.commit)), 0);
}

/// A volunteer that dates its Regenesis back to its parent's time would start the churn
/// hour (`REGENESIS_FAST_GAP`) from then, and the next fast new start could come minutes
/// on: the relay takes a Regenesis dated at most `CLOCK_SLACK` back (J9 review).
#[test]
fn a_regenesis_dated_further_back_than_the_clock_slack_is_refused() {
    let mut w = World::start(GroupKind::Text, TEXT_ID, true, false, Holder::conn(3));
    w.join(&refs(&accounts(10, 5)));
    let vol = Holder::conn(9);
    let due = regenesis_due(&w, &vol);
    let head = w.head.clone();
    w.now = head.header().time + REGENESIS_WAIT;
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - FAST);
    let mut back = b.commit.clone();
    let t = head.header().time + FAST;
    resign(&w, &mut back, &vol, |h| h.time = t);
    assert_eq!(
        rule_detail(w.check(&due, vol.by(), &back)),
        Some((5, BACKDATED.into()))
    );
    let mut edge = b.commit.clone();
    let t = w.now - CLOCK_SLACK;
    resign(&w, &mut edge, &vol, |h| h.time = t);
    assert_eq!(rule(w.check(&due, vol.by(), &edge)), 0);
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
}

#[test]
fn a_commit_breaking_rule_5_is_refused() {
    let (mut w, people, _) = group();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let k = &w.holders[0];
    let mut ahead = b.commit.clone();
    let now = w.now;
    resign(&w, &mut ahead, k, |h| h.time = now + 601);
    assert_eq!(rule(w.check(&due, k.by(), &ahead)), 5);
    let mut early = b.commit.clone();
    let before = w.head.header().time - 1;
    resign(&w, &mut early, k, |h| h.time = before);
    assert_eq!(rule(w.check(&due, k.by(), &early)), 5);
    let mut ok = b.commit.clone();
    resign(&w, &mut ok, k, |h| h.time = now + 600);
    assert_eq!(rule(w.check(&due, k.by(), &ok)), 0);
}

#[test]
fn a_commit_breaking_rule_6_is_refused() {
    let (mut w, people, guests) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let gated = Due {
        gated: true,
        ..due.clone()
    };
    assert_eq!(
        rule(w.check(&gated, by, &b.commit)),
        6,
        "not the gated asked for"
    );

    // A gated header over a connections-pool bucket.
    let mut c = b.commit.clone();
    let exited = vec![people[0].seat];
    resign(&w, &mut c, &w.holders[0], |h| {
        h.gated = true;
        h.conn_seats = 0;
        h.added = Added::List(vec![]);
        h.removed = Removed::List(exited);
    });
    assert_eq!(rule(w.check(&gated, by, &c)), 6);
    let _ = guests;

    // `gated` changes only at an opening header.
    let more = accounts(300, 2);
    let due = w.join_due(&refs(&more));
    let mut b = w.build_join(&due, None).unwrap();
    let added: Vec<AddedSeat> = due.joiners.iter().map(Joiner::added).collect();
    resign(&w, &mut b.commit, &w.holders[0], |h| {
        h.gated = true;
        h.conn_seats = 0;
        h.added = Added::List(added);
        h.removed = Removed::List(vec![]);
    });
    let due = Due { gated: true, ..due };
    assert_eq!(rule(w.check(&due, by, &b.commit)), 6);
}

#[test]
fn a_commit_breaking_rule_7_is_refused() {
    let (mut w, _, _) = group();
    let by = w.holders[0].by();
    let c1 = Holder::desktop(2);
    let c2 = Holder::desktop(3);
    let due = w.promote_due(&c1);
    let b = w.opening(&due).unwrap();
    let other = w.promote_due(&c2);
    assert_eq!(
        rule(w.check(&other, by, &b.commit)),
        7,
        "not the candidate proposed"
    );
    w.step(&due, &b);
    w.holders.push(c1);
    w.promote(c2);

    let due = w.remove_due(1);
    let b = w.opening(&due).unwrap();
    let other = w.remove_due(2);
    assert_eq!(
        rule(w.check(&other, by, &b.commit)),
        7,
        "not the entry named"
    );
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);

    // A Replace's new entry is the endorsed pair, its old entry the one named.
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let elsewhere = w.holders[0].rotated();
    let unlike = Due {
        replace: Some(ReplaceAsk {
            old: due.replace.as_ref().unwrap().old,
            pair: elsewhere.pair(),
        }),
        ..due.clone()
    };
    assert_eq!(
        rule(w.check(&unlike, by, &b.commit)),
        7,
        "a pair other than endorsed"
    );
    let other_old = Due {
        replace: Some(ReplaceAsk {
            old: [0; 8],
            pair: new.pair(),
        }),
        ..due.clone()
    };
    assert_eq!(
        rule(w.check(&other_old, by, &b.commit)),
        7,
        "another old tag"
    );

    // A Genesis set unlike the volunteer's pair, by the same identity.
    let vol = Holder::desktop(5);
    let due = World::genesis_due(&vol, false);
    let mut b = World::build_start(&vol, GroupKind::Text, TEXT_ID, false, &due, T0, None).unwrap();
    let sh = SignedHeader::decode(&b.commit.body, &b.commit.sig, GroupKind::Text, TEXT_ID).unwrap();
    let mut h = sh.header().clone();
    h.keyholders = vec![vol.rotated().entry(GroupKind::Text)];
    let sh = SignedHeader::sign(h, &vol.ik).unwrap();
    b.commit.body = sh.body().to_vec();
    b.commit.sig = sh.sig().to_vec();
    let r = World::check_start(
        GroupKind::Text,
        TEXT_ID,
        false,
        &due,
        vol.by(),
        &b.commit,
        T0,
        &[],
    );
    assert_eq!(rule(r), 7);
}

#[test]
fn a_third_guest_keyholder_and_a_voice_keyholder_past_the_lowest_ids_are_refused() {
    let mut w = World::start(GroupKind::Text, TEXT_ID, false, false, Holder::conn(5));
    w.promote(Holder::conn(6));
    let due = w.promote_due(&Holder::conn(7));
    let b = w.opening(&due).unwrap();
    assert_eq!(rule(w.check(&due, w.holders[0].by(), &b.commit)), 7);

    let mut v = World::voice();
    v.join(&refs(&(10..20).map(Member::conn).collect::<Vec<_>>()));
    let due = v.promote_due(&Holder::conn(50));
    let b = v.opening(&due).unwrap();
    assert_eq!(rule(v.check(&due, v.holders[0].by(), &b.commit)), 7);
    let due = v.promote_due(&Holder::conn(4));
    let b = v.opening(&due).unwrap();
    v.roster.push(4);
    assert_eq!(rule(v.check(&due, v.holders[0].by(), &b.commit)), 0);
}

#[test]
fn a_commit_breaking_rule_8_is_refused() {
    let (mut w, people, guests) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let mut c = b.commit.clone();
    if let Make::Keep { from_v, .. } = &mut c.versions[0].make {
        *from_v ^= 1;
    }
    assert_eq!(
        rule(w.check(&due, by, &c)),
        8,
        "a Keep from no current version"
    );
    let mut c = b.commit.clone();
    c.drops.push(12345);
    assert_eq!(
        rule(w.check(&due, by, &c)),
        8,
        "a drop of no current bucket"
    );
    let mut c = b.commit.clone();
    c.versions.push(c.versions[0].clone());
    assert_eq!(rule(w.check(&due, by, &c)), 8, "one bucket twice");

    // A Join that makes more than 62 seats in one version, or mixes pools.
    let more = accounts(300, 63);
    let due = w.join_due(&refs(&more));
    let b = w.build_join(&due, None).unwrap();
    let mut c = b.commit.clone();
    let mut all: Vec<SeatRef> = more.iter().map(|m| m.seat).collect();
    list_order(&mut all);
    c.versions[0].make = Make::Seats(all);
    c.versions.truncate(1);
    assert_eq!(rule(w.check(&due, by, &c)), 8);
    let mut c = b.commit.clone();
    if let Make::Seats(s) = &mut c.versions[0].make {
        s.pop();
        s.push(guests[0].seat);
        list_order(s);
    }
    assert_eq!(
        rule(w.check(&due, by, &c)),
        8,
        "accounts and connections in one bucket"
    );
    let mut c = b.commit.clone();
    let current = w.leaves[0].version();
    c.versions[0] = VersionOut {
        b: current.b,
        v: 77,
        pool: Pool::Accounts,
        make: Make::Keep {
            from_v: current.v,
            mask: 1,
        },
    };
    assert_eq!(rule(w.check(&due, by, &c)), 8, "a Join re-versions nothing");

    // A promotion re-versions by rows only for exits.
    let cand = Holder::desktop(2);
    let due = w.promote_due(&cand);
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    let vo = &mut c.versions[0];
    let Make::Ratchet { from_v } = vo.make else {
        panic!("a promotion ratchets");
    };
    let n = w
        .leaves
        .iter()
        .find(|l| l.leaf.b == vo.b)
        .unwrap()
        .seats
        .len();
    vo.make = Make::Keep {
        from_v,
        mask: (1u64 << n) - 1,
    };
    assert_eq!(rule(w.check(&due, by, &c)), 8);

    // A refresh re-keys at least a twelfth by rows.
    let quiet = w.due(DueKind::Exits);
    let b = w.opening(&quiet).unwrap();
    assert!(b.commit.rows.is_empty());
    assert_eq!(rule(w.check(&quiet, by, &b.commit)), 0);
    let refresh = w.due(DueKind::Refresh);
    assert_eq!(rule(w.check(&refresh, by, &b.commit)), 8);
}

#[test]
fn a_commit_breaking_rule_9_is_refused() {
    let (mut w, people, _) = group();
    let (due, mut b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let k = &w.holders[0];
    let mut c = b.commit.clone();
    resign(&w, &mut c, k, |h| h.bucket_root = [9; 32]);
    assert_eq!(rule(w.check(&due, k.by(), &c)), 9);
    resign(&w, &mut b.commit, k, |h| h.seats += 1);
    assert_eq!(rule(w.check(&due, k.by(), &b.commit)), 9);
    let mut c = b.commit.clone();
    resign(&w, &mut c, k, |h| {
        h.seats -= 1;
        h.conn_seats -= 1;
    });
    assert_eq!(rule(w.check(&due, k.by(), &c)), 9);
}

#[test]
fn a_commit_breaking_rule_10_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);

    // A seat dropped from every leaf without an exit.
    let mut c = b.commit.clone();
    let Make::Keep { mask, .. } = &mut c.versions[0].make else {
        panic!("exits re-key by rows");
    };
    *mask &= *mask - 1;
    assert_eq!(rule(w.check(&due, by, &c)), 10);

    // A seat in two leaves.
    let untouched = w
        .leaves
        .iter()
        .find(|l| !l.seats.contains(&people[0].seat) && l.leaf.pool == Pool::Accounts)
        .unwrap();
    let mut c = b.commit.clone();
    c.versions.push(VersionOut {
        b: 4242,
        v: 4343,
        pool: Pool::Accounts,
        make: Make::Seats(vec![untouched.seats[0]]),
    });
    assert_eq!(rule(w.check(&due, by, &c)), 10);

    // A merge seat never seated before.
    let stranger = Member::numbered(900);
    let mut c = b.commit.clone();
    c.versions.push(VersionOut {
        b: 4242,
        v: 4343,
        pool: Pool::Accounts,
        make: Make::Seats(vec![stranger.seat]),
    });
    assert_eq!(rule(w.check(&due, by, &c)), 10);

    // An exited seat that stays in a leaf, and an exits_upto past the batch.
    let quiet = w.due(DueKind::Exits);
    let b0 = w.opening(&quiet).unwrap();
    assert_eq!(rule(w.check(&due, by, &b0.commit)), 10);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| h.exits_upto += 1);
    assert_eq!(rule(w.check(&due, by, &c)), 10);

    // A Join seat the due did not name, and a due joiner left out.
    let (a, z) = (Member::numbered(500), Member::numbered(501));
    let due2 = w.join_due(&[&a, &z]);
    let b2 = w.build_join(&due2, None).unwrap();
    let only_a = w.join_due(&[&a]);
    assert_eq!(rule(w.check(&only_a, by, &b2.commit)), 10);
    let c3 = Member::numbered(502);
    let three = w.join_due(&[&a, &z, &c3]);
    assert_eq!(rule(w.check(&three, by, &b2.commit)), 10);
    let mut refusing = b2.commit.clone();
    refusing.refused.push(Refused {
        seat: c3.seat,
        why: 1,
    });
    assert_eq!(
        rule(w.check(&three, by, &refusing)),
        0,
        "a refused joiner is accounted for"
    );
    refusing.refused.push(Refused {
        seat: c3.seat,
        why: 1,
    });
    assert_eq!(rule(w.check(&three, by, &refusing)), 10, "refused twice");

    // A joiner already seated would sit in two leaves.
    let again = w.join_due(&[&people[5]]);
    let b3 = w.build_join(&again, None).unwrap();
    assert_eq!(rule(w.check(&again, by, &b3.commit)), 10);
}

#[test]
fn a_commit_breaking_rule_11_is_refused() {
    let mut w = World::text(true, true);
    let by = w.holders[0].by();
    let people = accounts(10, 3);
    let due = w.join_due(&refs(&people));
    let b = w.build_join(&due, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    let other = Member::numbered(77).ik_raw();
    resign(&w, &mut c, &w.holders[0], |h| {
        if let Added::List(l) = &mut h.added {
            l[0].ik = other;
        }
    });
    assert_eq!(
        rule(w.check(&due, by, &c)),
        11,
        "an added IK unlike its joiner's"
    );
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        if let Added::List(l) = &mut h.added {
            l.pop();
        }
    });
    assert_eq!(rule(w.check(&due, by, &c)), 11, "a new seat unnamed");
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        if let Added::List(l) = &mut h.added {
            l[0].n += 1;
        }
    });
    assert_eq!(
        rule(w.check(&due, by, &c)),
        11,
        "a counter unlike its endorsement's"
    );
    w.step(&due, &b);

    let due = w.exits(&[people[1].seat], DueKind::Exits);
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.removed = Removed::List(vec![])
    });
    assert_eq!(rule(w.check(&due, by, &c)), 11, "a removed seat unnamed");

    // Open groups count.
    let mut o = World::text(false, false);
    let due = o.join_due(&refs(&accounts(10, 3)));
    let mut b = o.build_join(&due, None).unwrap();
    resign(&o, &mut b.commit, &o.holders[0], |h| {
        h.added = Added::Count(4)
    });
    assert_eq!(rule(o.check(&due, o.holders[0].by(), &b.commit)), 11);
}

#[test]
fn a_commit_breaking_rule_12_is_refused() {
    let mut w = World::text(true, false);
    w.join(&refs(&accounts(10, 5)));
    let by = w.holders[0].by();
    // The seed rises with no roll due.
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 2;
        h.seed_floor = 1;
    });
    assert_eq!(rule(w.check(&due, by, &c)), 12);

    // A removal 25 h on starts a roll; a Fresh may not finish it before
    // every seat holds the new seed.
    w.promote(Holder::desktop(2));
    w.tick(25 * 3600);
    w.remove(1);
    assert_eq!((w.head.header().seed, w.head.header().seed_floor), (2, 1));
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| h.seed_floor = 2);
    assert_eq!(
        rule(w.check(&due, by, &c)),
        12,
        "seed_floor raised before every seat holds it"
    );

    // A text roll never starts over a running one: past its 24 h the builder ends
    // it instead (§5.6), and the roll this removal makes due starts at the next opening.
    w.promote(Holder::desktop(3));
    w.tick(25 * 3600);
    let due = w.remove_due(1);
    let b = w.opening(&due).unwrap();
    assert_eq!(
        (b.header.header().seed, b.header.header().seed_floor),
        (2, 2),
        "the builder ends the running roll and starts none over it"
    );
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 3;
        h.seed_floor = 2;
    });
    assert_eq!(rule(w.check(&due, by, &c)), 12);
    w.step(&due, &b);
    w.holders.remove(1);
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    assert_eq!(
        (b.header.header().seed, b.header.header().seed_floor),
        (3, 2)
    );
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
}

#[test]
fn a_text_roll_within_24_h_of_the_last_and_a_join_or_replace_raising_the_seed_are_refused() {
    let mut w = World::text(true, false);
    w.join(&refs(&accounts(10, 5)));
    let by = w.holders[0].by();
    w.promote(Holder::desktop(2));
    w.promote(Holder::desktop(3));
    w.tick(25 * 3600);
    w.remove(1);
    assert_eq!((w.head.header().seed, w.head.header().seed_floor), (2, 1));
    w.welcome_every_seat();
    let due = w.due(DueKind::Exits);
    let b = w.opening_by(0, &due, true, None, None).unwrap();
    w.step(&due, &b);
    assert_eq!((w.head.header().seed, w.head.header().seed_floor), (2, 2));

    // A removal within 24 h of that raise makes a roll due, not a start.
    let due = w.remove_due(1);
    let b = w.opening(&due).unwrap();
    assert_eq!(b.header.header().seed, 2);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 3;
        h.seed_floor = 2;
    });
    assert_eq!(rule(w.check(&due, by, &c)), 12, "within 24 h");
    w.step(&due, &b);
    w.holders.remove(1);

    // Past the 24 h the due roll may start; a Join or Replace never.
    w.tick(25 * 3600);
    let due = w.join_due(&refs(&accounts(80, 2)));
    let b = w.build_join(&due, None).unwrap();
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 3;
        h.seed_floor = 2;
    });
    assert_eq!(rule(w.check(&due, by, &c)), 12, "a Join");
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    assert_eq!(b.header.header().seed, 2);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 3;
        h.seed_floor = 2;
    });
    assert_eq!(rule(w.check(&due, by, &c)), 12, "a Replace");
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    assert_eq!(b.header.header().seed, 3, "the due roll starts");
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
}

#[test]
fn a_guest_keyholder_left_in_a_gated_set_is_refused() {
    let mut w = World::text(false, false);
    w.join(&refs(&accounts(10, 3)));
    w.promote(Holder::conn(7));
    let by = w.holders[0].by();
    let gate = Due {
        gated: true,
        ..w.due(DueKind::Gate)
    };
    assert_eq!(
        w.opening(&gate).err(),
        Some(crate::group_key::build::BuildError::Refuse(
            "a guest keyholder in a gated group"
        ))
    );
    let open = w.due(DueKind::Gate);
    let b = w.opening(&open).unwrap();
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.gated = true;
        h.added = Added::List(vec![]);
        h.removed = Removed::List(vec![]);
    });
    assert_eq!(rule(w.check(&gate, by, &c)), 7);
}

#[test]
fn a_replace_whose_krk_welcomes_come_from_the_new_pair_is_refused() {
    let (mut w, _, _) = group();
    let by = w.holders[0].by();
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    assert!(b.commit.krk.iter().all(|k| k.from_kx == by.kx));
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    c.krk[0].from_kx = new.by().kx;
    assert_eq!(rule(w.check(&due, by, &c)), 14);
    assert_eq!(
        rule(w.check(&due, new.by(), &b.commit)),
        2,
        "sent from the new pair"
    );
}

#[test]
fn a_commit_breaking_rule_13_is_refused() {
    // A stored Join without its rows, a welcome short or to another
    // version, a seal missing.
    let mut w = World::text(true, false);
    let by = w.holders[0].by();
    let people = accounts(10, 5);
    let due = w.join_due(&refs(&people));
    let b = w.build_join(&due, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    c.rows.clear();
    assert_eq!(
        rule(w.check(&due, by, &c)),
        13,
        "a stored Join without its row"
    );
    let mut c = b.commit.clone();
    c.welcomes[0].bytes.pop();
    assert_eq!(rule(w.check(&due, by, &c)), 13);
    let mut c = b.commit.clone();
    c.welcomes[0].v ^= 1;
    assert_eq!(rule(w.check(&due, by, &c)), 13);
    let mut c = b.commit.clone();
    c.welcomes.pop();
    assert_eq!(
        rule(w.check(&due, by, &c)),
        13,
        "a new seat without its welcome"
    );
    let mut c = b.commit.clone();
    c.seals.clear();
    assert_eq!(rule(w.check(&due, by, &c)), 13);
    let mut c = b.commit.clone();
    c.rows[0].s += 1;
    assert_eq!(rule(w.check(&due, by, &c)), 13, "rows under another seed");
    let mut c = b.commit.clone();
    c.seed_welcomes.push(SeedWelcomeOut {
        seat: people[0].seat,
        bytes: vec![0; SMALL_WELCOME_BYTES],
    });
    assert_eq!(
        rule(w.check(&due, by, &c)),
        13,
        "a seed welcome nothing needs"
    );
    w.step(&due, &b);

    // In voice a removal over a running roll carries every seed welcome.
    let mut v = World::voice();
    v.join(&refs(&(10..20).map(Member::conn).collect::<Vec<_>>()));
    v.promote(Holder::conn(4));
    v.remove(1);
    v.promote(Holder::conn(5));
    let due = v.remove_due(1);
    let b = v.opening(&due).unwrap();
    let vby = v.holders[0].by();
    assert_eq!(rule(v.check(&due, vby, &b.commit)), 0);
    let mut c = b.commit.clone();
    c.seed_welcomes.pop();
    assert_eq!(rule(v.check(&due, vby, &c)), 13, "a missing seed welcome");
    let mut c = b.commit.clone();
    c.seed_welcomes.push(c.seed_welcomes[0].clone());
    assert_eq!(rule(v.check(&due, vby, &c)), 13, "two to one seat");
}

#[test]
fn a_regenesis_or_genesis_carrying_a_seed_welcome_is_refused() {
    let mut w = World::text(true, false);
    let people = accounts(10, 5);
    w.join(&refs(&people));
    let vol = Holder::desktop(9);
    let due = Due {
        joiners: vec![vol.seat.joiner()],
        volunteer: Some(vol.candidate()),
        ..w.due(DueKind::Regenesis)
    };
    let head = w.head.clone();
    w.tick(3600);
    w.no_keyholder_since = Some(w.now - 3600);
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
    // An old seat the Regenesis does not seat would count as seated.
    let mut c = b.commit.clone();
    c.seed_welcomes.push(SeedWelcomeOut {
        seat: people[0].seat,
        bytes: vec![0; SMALL_WELCOME_BYTES],
    });
    assert_eq!(rule(w.check(&due, vol.by(), &c)), 13);

    let k = Holder::desktop(5);
    let due = World::genesis_due(&k, false);
    let mut b = World::build_start(&k, GroupKind::Text, TEXT_ID, false, &due, T0, None).unwrap();
    b.commit.seed_welcomes.push(SeedWelcomeOut {
        seat: k.seat.seat,
        bytes: vec![0; SMALL_WELCOME_BYTES],
    });
    let r = World::check_start(
        GroupKind::Text,
        TEXT_ID,
        false,
        &due,
        k.by(),
        &b.commit,
        T0,
        &[],
    );
    assert_eq!(rule(r), 13);
}

#[test]
fn a_genesis_due_with_an_exit_batch_is_taken_and_its_header_names_no_exit() {
    let vol = Holder::desktop(5);
    let gone = Member::numbered(1).seat;
    let mut due = World::genesis_due(&vol, false);
    due.exits = vec![Exit {
        seq: 7,
        seat: gone,
        b: 99,
    }];
    due.exits_upto = 7;
    let check = |c: &Commit| {
        World::check_start(GroupKind::Text, TEXT_ID, false, &due, vol.by(), c, T0, &[])
    };
    let b = World::build_start(&vol, GroupKind::Text, TEXT_ID, false, &due, T0, None).unwrap();
    let a = check(&b.commit).unwrap();
    let h = a.header.header();
    assert_eq!((h.exits_upto, &h.removed), (0, &Removed::Count(0)));
    assert_eq!(a.exits_done, vec![7], "the new generation closes the batch");
    assert_eq!(a.removed, vec![gone]);
    // A Genesis naming the old generation's exit is refused.
    let sh = SignedHeader::decode(&b.commit.body, &b.commit.sig, GroupKind::Text, TEXT_ID).unwrap();
    let mut h = sh.header().clone();
    h.exits_upto = 7;
    let sh = SignedHeader::sign(h, &vol.ik).unwrap();
    let mut c = b.commit.clone();
    c.body = sh.body().to_vec();
    c.sig = sh.sig().to_vec();
    assert_eq!(rule(check(&c)), 10);
}

#[test]
fn a_returning_joiner_gets_a_row_under_the_head_seed_and_no_welcome() {
    let mut w = World::text(false, false);
    let by = w.holders[0].by();
    let back = Member::numbered(40);
    let new = Member::numbered(41);
    let mut due = w.join_due(&[&back, &new]);
    due.joiners[0].returning = true;
    let b = w.build_join(&due, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    assert_eq!(b.commit.welcomes.len(), 1);
    assert_eq!(b.commit.welcomes[0].seat, new.seat);
    // The returning seat opens its row with the s_m it holds.
    let m = b
        .made
        .iter()
        .find(|m| m.seats.contains(&back.seat))
        .unwrap();
    let rows = m
        .rows
        .as_ref()
        .expect("a returning seat's version has rows");
    let i = m.seats.iter().position(|s| *s == back.seat).unwrap();
    let (row, s) = rows.row(i).unwrap();
    assert_eq!(s, 1);
    let s_m = crate::group_key::derive::member_secret(&w.g, 1, w.ring.seed(1).unwrap(), &back.seat);
    let rb = crate::group_key::derive::RowBase::member_side(
        &w.g,
        1,
        &back.me(),
        &w.holders[0].holder(),
        &s_m,
    )
    .unwrap();
    assert_eq!(*rb.open_row(m.bucket.version(), row).unwrap(), *m.bucket.bk);
    // A welcome to it, or its version without rows, is refused.
    let mut c = b.commit.clone();
    c.welcomes.push(WelcomeOut {
        seat: back.seat,
        ..c.welcomes[0].clone()
    });
    assert_eq!(rule(w.check(&due, by, &c)), 13);
    let mut c = b.commit.clone();
    c.rows.clear();
    assert_eq!(rule(w.check(&due, by, &c)), 13);
    // Without `returning`, the same commit owes it a welcome.
    let mut plain = due.clone();
    plain.joiners[0].returning = false;
    assert_eq!(rule(w.check(&plain, by, &b.commit)), 13);
}

#[test]
fn a_commit_breaking_rule_14_is_refused() {
    let (mut w, _, _) = group();
    let by = w.holders[0].by();
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    c.keyring[20] ^= 1;
    assert_eq!(
        rule(w.check(&due, by, &c)),
        14,
        "another keyring than the header chains"
    );
    let mut c = b.commit.clone();
    c.krk.push(KrkOut {
        to: by,
        from_kx: by.kx,
        bytes: vec![0; SMALL_WELCOME_BYTES],
    });
    assert_eq!(
        rule(w.check(&due, by, &c)),
        14,
        "a KRK welcome where the KRK stays"
    );

    let due = w.promote_due(&Holder::desktop(2));
    let b = w.opening(&due).unwrap();
    assert_eq!(b.commit.krk.len(), 2);
    let mut c = b.commit.clone();
    c.krk.pop();
    assert_eq!(
        rule(w.check(&due, by, &c)),
        14,
        "an entry without its KRK welcome"
    );
    let mut c = b.commit.clone();
    c.krk[0].from_kx = [1; 32];
    assert_eq!(
        rule(w.check(&due, by, &c)),
        14,
        "not from the signer's pair"
    );
    let mut c = b.commit.clone();
    c.krk[1] = c.krk[0].clone();
    assert_eq!(rule(w.check(&due, by, &c)), 14, "twice to one entry");

    let due = w.join_due(&refs(&accounts(300, 2)));
    let b = w.build_join(&due, None).unwrap();
    let mut c = b.commit.clone();
    c.keyring.pop();
    assert_eq!(
        rule(w.check(&due, by, &c)),
        14,
        "a delta the header does not chain"
    );
}

#[test]
fn a_commit_breaking_rule_15_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let one = Member::numbered(600);
    let due = Due {
        joiners: vec![one.joiner(); 257],
        ..w.due(DueKind::Join)
    };
    let small = w.join_due(&[&one]);
    let b = w.build_join(&small, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 15);
    let (due, mut b) = fresh_with_exits(&mut w, &[people[0].seat]);
    b.commit.keyring = vec![0; COMMIT_MAX_BYTES];
    assert_eq!(rule(w.check(&due, by, &b.commit)), 15, "over 12 MB");
}

#[test]
fn a_commit_breaking_rule_16_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    w.used_v.insert(b.made[0].bucket.v);
    assert_eq!(
        rule(w.check(&due, by, &b.commit)),
        16,
        "a version id used before"
    );
    w.used_v.remove(&b.made[0].bucket.v);
    let mut c = b.commit.clone();
    let mut twin = c.versions[0].clone();
    twin.b = 777;
    twin.make = Make::Seats(vec![people[1].seat]);
    c.versions.push(twin);
    assert_eq!(rule(w.check(&due, by, &c)), 16, "one id twice in a commit");
}

#[test]
fn arbitrary_commits_are_refused_without_a_panic() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat, people[63].seat]);
    let bytes = postcard::to_allocvec(&b.commit).unwrap();
    w.view_with(&due, by, |v| {
        assert_eq!(fuzz_validate(v, &bytes), Some(0));
        assert_eq!(fuzz_validate(v, &[]), None);
        let mut n = 0x9e37_79b9_u32;
        for i in 0..3000usize {
            let mut m = bytes.clone();
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = (n as usize) % m.len();
            m[at] ^= (n >> 24) as u8 | 1;
            if i % 7 == 0 {
                m.truncate(at);
            }
            fuzz_validate(v, &m);
        }
        assert!(validate(v, &b.commit).is_ok());
    });
    let mut wide = b.commit.clone();
    wide.rows[0].up = u64::MAX;
    assert_eq!(rule(w.check(&due, by, &wide)), 13);
    let mut wide = b.commit.clone();
    if let Make::Keep { mask, .. } = &mut wide.versions[0].make {
        *mask = u64::MAX;
    }
    assert_eq!(rule(w.check(&due, by, &wide)), 8);
}

#[test]
fn a_commit_weighs_every_field_it_carries_and_a_row_reads_its_seed() {
    let seat = Member::numbered(1).seat;
    let c = Commit {
        body: vec![0; 100],
        sig: vec![0; 64],
        versions: vec![
            VersionOut {
                b: 1,
                v: 2,
                pool: Pool::Accounts,
                make: Make::Seats(vec![seat, seat]),
            },
            VersionOut {
                b: 3,
                v: 4,
                pool: Pool::Accounts,
                make: Make::Keep { from_v: 5, mask: 1 },
            },
        ],
        drops: vec![1, 2, 3],
        welcomes: vec![
            WelcomeOut {
                seat,
                b: 1,
                v: 2,
                s: 1,
                bytes: vec![0; 5],
            };
            2
        ],
        rows: vec![RowsOut {
            b: 1,
            v: 2,
            s: 1,
            up: 0,
            rows: vec![0; 7],
        }],
        seals: vec![SealOut {
            b: 1,
            v: 2,
            bytes: vec![0; 11],
        }],
        seed_welcomes: vec![SeedWelcomeOut {
            seat,
            bytes: vec![0; 13],
        }],
        keyring: vec![0; 17],
        krk: vec![KrkOut {
            to: HolderRef {
                m: seat.m,
                kx: [0; 32],
            },
            from_kx: [0; 32],
            bytes: vec![0; 19],
        }],
        refused: vec![Refused { seat, why: 1 }; 2],
    };
    // A seat ref weighs 33: body and signature 164, versions
    // (26 + 2 × 33) + 26, drops 3 × 10, welcomes 2 × (33 + 25 + 5),
    // rows 40 + 7, seals 20 + 11, seed welcomes 33 + 3 + 13, keyring
    // 17, KRK 17 + 64 + 3 + 19, refusals 2 × 34.
    assert_eq!(SEAT_BYTES, 33);
    assert_eq!(c.bytes(), 753);

    // Rows are 60 bytes each, in order; a set bit puts a row one seed up.
    let rows: Vec<u8> = (0..3u8).flat_map(|i| [i; ROW_BYTES]).collect();
    let r = RowsOut {
        b: 1,
        v: 2,
        s: 2,
        up: 0b010,
        rows,
    };
    for (i, seed) in [(0, 2), (1, 3), (2, 2)] {
        let (row, s) = r.row(i).unwrap();
        assert_eq!((row, s), (&[i as u8; ROW_BYTES][..], seed));
    }
    assert!(r.row(3).is_none());
}

#[test]
fn a_pair_makes_an_entry_only_for_the_member_and_kind_its_endorsement_names() {
    let desk = Holder::desktop(2);
    let ik = raw_ik(&desk.ik);
    let e = desk.pair().entry(GroupKind::Text, desk.m, ik).unwrap();
    assert_eq!((e.m, e.u, e.ik, e.kx), (desk.m, None, ik, desk.pair().kx()));
    let other = MemberId::Account([3; 16]);
    assert!(desk.pair().entry(GroupKind::Text, other, ik).is_none());
    assert!(desk.pair().entry(GroupKind::Voice, desk.m, ik).is_none());
    let conn = Holder::conn(7);
    let ik = raw_ik(&conn.ik);
    let v = conn.pair().entry(GroupKind::Voice, conn.m, ik).unwrap();
    assert_eq!(v.u, Some(7));
    let t = conn.pair().entry(GroupKind::Text, conn.m, ik).unwrap();
    assert_eq!(t.u, None);
}

#[test]
fn a_refusal_reads_as_its_rule_and_why() {
    let b = Bad {
        rule: 13,
        detail: "a version has no seal".into(),
    };
    assert_eq!(b.to_string(), "rule 13: a version has no seal");
}

#[test]
fn the_caps_refuse_past_256_and_12_mb_and_not_at_them() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let one = Member::numbered(600);
    let small = w.join_due(&[&one]);
    let b = w.build_join(&small, None).unwrap();
    let at = |n: usize| Due {
        joiners: vec![one.joiner(); n],
        ..w.due(DueKind::Join)
    };
    assert_eq!(rule(w.check(&at(257), by, &b.commit)), 15);
    assert_ne!(rule(w.check(&at(256), by, &b.commit)), 15);
    let refusals = |n: usize| {
        let mut c = b.commit.clone();
        c.refused = vec![
            Refused {
                seat: one.seat,
                why: 1
            };
            n
        ];
        c
    };
    assert_eq!(rule(w.check(&small, by, &refusals(257))), 15);
    assert_ne!(rule(w.check(&small, by, &refusals(256))), 15);
    let welcomes = |n: usize| {
        let mut c = b.commit.clone();
        c.welcomes = vec![c.welcomes[0].clone(); n];
        c
    };
    assert_eq!(rule(w.check(&small, by, &welcomes(257))), 15);
    assert_ne!(rule(w.check(&small, by, &welcomes(256))), 15);

    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let sized = |n: usize| {
        let mut c = b.commit.clone();
        let rest = c.bytes() - c.keyring.len();
        c.keyring = vec![0; n - rest];
        c
    };
    assert_eq!(rule(w.check(&due, by, &sized(COMMIT_MAX_BYTES + 1))), 15);
    assert_eq!(
        rule(w.check(&due, by, &sized(COMMIT_MAX_BYTES))),
        14,
        "12 MB is not over the cap"
    );
}

#[test]
fn a_new_bucket_out_of_list_order_with_a_seat_twice_or_empty_is_refused() {
    let mut w = World::text(false, false);
    let by = w.holders[0].by();
    let people = accounts(10, 3);
    let due = w.join_due(&refs(&people));
    let b = w.build_join(&due, None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let with = |edit: &dyn Fn(&mut Vec<SeatRef>)| {
        let mut c = b.commit.clone();
        if let Make::Seats(s) = &mut c.versions[0].make {
            edit(s);
        }
        rule(w.check(&due, by, &c))
    };
    assert_eq!(with(&|s| s.reverse()), 8, "out of list order");
    assert_eq!(
        with(&|s| {
            let first = s[0];
            s.insert(0, first);
        }),
        8,
        "a seat twice"
    );
    assert_eq!(with(&|s| s.clear()), 8, "no seat");
}

#[test]
fn a_names_hash_that_does_not_follow_its_parent_is_refused_under_rule_11() {
    let mut w = World::text(true, true);
    let by = w.holders[0].by();
    let due = w.join_due(&refs(&accounts(10, 2)));
    let mut b = w.build_join(&due, None).unwrap();
    let sh = SignedHeader::decode(&b.commit.body, &b.commit.sig, w.kind, w.id).unwrap();
    let mut h = sh.header().clone();
    h.names_hash = [7; 32];
    let sh = SignedHeader::sign(h, &w.holders[0].ik).unwrap();
    b.commit.body = sh.body().to_vec();
    b.commit.sig = sh.sig().to_vec();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 11);
}

#[test]
fn a_replace_that_swaps_another_keyholders_entry_is_refused_under_rule_2() {
    let mut w = World::text(false, false);
    w.promote(Holder::desktop(2));
    let by = w.holders[0].by();
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let theirs = w.holders[1].rotated().entry(GroupKind::Text);
    let mine = w.holders[0].entry(GroupKind::Text);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.keyholders = vec![mine, theirs];
    });
    assert_eq!(rule(w.check(&due, by, &c)), 2);
}

/// Why a check refused, empty for none.
fn detail(r: Result<Applied, Bad>) -> String {
    r.err().map_or_else(String::new, |b| b.detail)
}

#[test]
fn a_commit_at_its_parents_time_is_taken() {
    let (mut w, people, _) = group();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let k = &w.holders[0];
    let t = w.head.header().time;
    let mut c = b.commit.clone();
    resign(&w, &mut c, k, |h| h.time = t);
    assert_eq!(rule(w.check(&due, k.by(), &c)), 0);
}

#[test]
fn a_genesis_under_a_generation_the_group_had_or_its_heads_is_refused() {
    let mut w = World::text(false, false);
    let first = w.head.header().gen;
    let gd = World::genesis_due(&w.holders[0], false);
    let gb = World::build_start(&w.holders[0], w.kind, w.id, false, &gd, w.now, None).unwrap();
    let a = w.check(&gd, w.holders[0].by(), &gb.commit).unwrap();
    w.take(&gd, a, &gb);
    let vol = Holder::desktop(5);
    let due = World::genesis_due(&vol, false);
    let b = World::build_start(&vol, w.kind, w.id, false, &due, w.now, None).unwrap();
    let with_gen = |gen: [u8; 16]| {
        let sh = SignedHeader::decode(&b.commit.body, &b.commit.sig, w.kind, w.id).unwrap();
        let mut h = sh.header().clone();
        h.gen = gen;
        let sh = SignedHeader::sign(h, &vol.ik).unwrap();
        Commit {
            body: sh.body().to_vec(),
            sig: sh.sig().to_vec(),
            ..b.commit.clone()
        }
    };
    assert_eq!(rule(w.check(&due, vol.by(), &b.commit)), 0);
    assert_eq!(
        rule(w.check(&due, vol.by(), &with_gen(first))),
        4,
        "a generation the group had before its head's"
    );
    let head_gen = w.head.header().gen;
    w.gens.clear();
    assert_eq!(
        rule(w.check(&due, vol.by(), &with_gen(head_gen))),
        4,
        "the head's own, though the relay lists none"
    );
}

#[test]
fn a_genesis_signed_by_another_identity_of_the_volunteers_account_is_refused() {
    let vol = Holder::desktop(5);
    let other = Holder::desktop(5);
    let due = World::genesis_due(&vol, false);
    let b = World::build_start(&other, GroupKind::Text, TEXT_ID, false, &due, T0, None).unwrap();
    let r = World::check_start(
        GroupKind::Text,
        TEXT_ID,
        false,
        &due,
        vol.by(),
        &b.commit,
        T0,
        &[],
    );
    assert_eq!(rule(r), 2);
}

#[test]
fn a_commit_sent_by_one_device_and_signed_by_another_of_its_account_is_refused() {
    let mut w = World::text(false, false);
    w.join(&refs(&accounts(10, 3)));
    w.promote(Holder::desktop(2));
    w.promote(Holder::desktop(2));
    let due = w.due(DueKind::Exits);
    let b = w.opening_by(2, &due, false, None, None).unwrap();
    assert_eq!(rule(w.check(&due, w.holders[2].by(), &b.commit)), 0);
    assert_eq!(rule(w.check(&due, w.holders[1].by(), &b.commit)), 2);
}

#[test]
fn a_promotion_with_exits_rekeys_and_drops_only_their_buckets() {
    let (mut w, people, guests) = group();
    let by = w.holders[0].by();
    let mut seats: Vec<SeatRef> = guests.iter().map(|g| g.seat).collect();
    seats.push(people[0].seat);
    let due = Due {
        candidate: Some(Holder::desktop(2).candidate()),
        ..w.exits(&seats, DueKind::Promote)
    };
    let b = w.opening(&due).unwrap();
    assert_eq!(b.commit.drops.len(), 1, "the guests' bucket empties");
    assert!(b
        .commit
        .versions
        .iter()
        .any(|v| matches!(v.make, Make::Keep { .. })));
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let kept = b
        .commit
        .versions
        .iter()
        .find(|v| matches!(v.make, Make::Ratchet { .. }))
        .unwrap()
        .b;
    let mut c = b.commit.clone();
    c.versions.retain(|v| v.b != kept);
    c.drops.push(kept);
    assert_eq!(rule(w.check(&due, by, &c)), 8, "a drop no exit empties");
}

#[test]
fn an_exit_whose_bucket_the_commit_leaves_alone_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let due = w.exits(&[people[0].seat], DueKind::Exits);
    let quiet = w.due(DueKind::Exits);
    let b = w.opening(&quiet).unwrap();
    let upto = due.exits_upto;
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.exits_upto = upto;
        h.removed = Removed::Count(1);
    });
    assert_eq!(rule(w.check(&due, by, &c)), 10);
}

#[test]
fn a_gated_removed_list_naming_another_seat_is_refused() {
    let mut w = World::text(true, true);
    let people = accounts(10, 3);
    w.join(&refs(&people));
    let by = w.holders[0].by();
    let due = w.exits(&[people[1].seat], DueKind::Exits);
    let b = w.opening(&due).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let other = people[2].seat;
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.removed = Removed::List(vec![other])
    });
    assert_eq!(rule(w.check(&due, by, &c)), 11);
}

#[test]
fn a_running_text_roll_keeps_its_floor_and_starts_no_other() {
    let mut w = World::text(true, false);
    w.join(&refs(&accounts(10, 5)));
    let by = w.holders[0].by();
    w.promote(Holder::desktop(2));
    w.promote(Holder::desktop(3));
    w.tick(25 * 3600);
    w.remove(1);
    // Within its 24 h (§5.6) the running roll keeps its floor
    w.tick(23 * 3600);
    let due = w.remove_due(1);
    let b = w.opening(&due).unwrap();
    assert_eq!(
        (b.header.header().seed, b.header.header().seed_floor),
        (2, 1)
    );
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    // Every bucket is re-keyed, yet no seat holds seed 2.
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| h.seed_floor = 2);
    assert_eq!(rule(w.check(&due, by, &c)), 12);
    // Past them it ends there, and a start over it stays refused
    w.tick(3600);
    let b = w.opening(&due).unwrap();
    assert_eq!(
        (b.header.header().seed, b.header.header().seed_floor),
        (2, 2)
    );
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| {
        h.seed = 3;
        h.seed_floor = 2;
    });
    assert_eq!(
        detail(w.check(&due, by, &c)),
        "a text roll never starts over a running one"
    );
}

/// §5.6, RV q1-q2:1210: the validator lets no text roll run past its 24 h. A keyholder
/// that counts the roll from later leaves it open there, and is refused; within the 24
/// h a floor rise past seats still behind stays refused, and so does a Replace's.
#[test]
fn a_text_opening_that_leaves_a_roll_open_past_its_24_h_is_refused() {
    let mut w = World::text(true, false);
    w.seed_keys = false;
    w.join(&refs(&accounts(10, 5)));
    let by = w.holders[0].by();
    w.promote(Holder::desktop(2));
    w.tick(25 * 3600);
    w.remove(1);
    let started = w.head.header().time;

    w.now = started + crate::group_key::ROLL_GAP - 60;
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| h.seed_floor = 2);
    assert_eq!(
        detail(w.check(&due, by, &c)),
        "seed_floor rises before every seat holds the seed",
        "in time"
    );
    let new = w.holders[0].rotated();
    let rd = w.replace_due(&new);
    let r = w.opening_by(0, &rd, false, Some(&new), None).unwrap();
    let mut c = r.commit.clone();
    resign(&w, &mut c, &w.holders[0], |h| h.seed_floor = 2);
    assert_eq!(rule(w.check(&rd, by, &c)), 12, "a Replace in time");

    w.now = started + crate::group_key::ROLL_GAP;
    let truth = w.rolls;
    w.rolls.raised = w.now;
    let late = w.opening(&due).unwrap();
    w.rolls = truth;
    assert_eq!(
        (late.header.header().seed, late.header.header().seed_floor),
        (2, 1)
    );
    assert_eq!(
        detail(w.check(&due, by, &late.commit)),
        "a text seed roll runs past its 24 h"
    );
    let b = w.opening(&due).unwrap();
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0, "the roll ends");
    assert_eq!(
        b.ring.base.rolls,
        SeedRolls {
            raised: started,
            removal: false
        },
        "the keyring carries the roll's start on"
    );
}

#[test]
fn a_commit_that_keeps_the_floor_reads_no_seats_seed() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    w.held.remove(&people[5].seat);
    let due = w.due(DueKind::Exits);
    let b = w.opening(&due).unwrap();
    assert!(b.commit.rows.is_empty());
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
}

#[test]
fn a_krk_welcome_to_no_entry_of_the_new_set_is_refused() {
    let (mut w, _, _) = group();
    let by = w.holders[0].by();
    let due = w.promote_due(&Holder::desktop(2));
    let b = w.opening(&due).unwrap();
    let mut c = b.commit.clone();
    c.krk[0].to = HolderRef {
        m: MemberId::Account([9; 16]),
        kx: [9; 32],
    };
    assert_eq!(rule(w.check(&due, by, &c)), 14);
}

#[test]
fn a_seed_welcome_to_a_seat_on_the_new_floor_or_to_an_exiting_one_is_refused() {
    let mut v = World::voice();
    let first: Vec<Member> = (10..20).map(Member::conn).collect();
    v.join(&refs(&first));
    v.promote(Holder::conn(4));
    v.remove(1);
    let late: Vec<Member> = (30..33).map(Member::conn).collect();
    v.join(&refs(&late));
    v.promote(Holder::conn(5));
    let due = Due {
        remove: Some(v.holders[1].by()),
        ..v.exits(&[first[0].seat], DueKind::Remove)
    };
    let b = v.opening(&due).unwrap();
    let by = v.holders[0].by();
    assert_eq!(rule(v.check(&due, by, &b.commit)), 0);
    let welcomed: Vec<SeatRef> = b.commit.seed_welcomes.iter().map(|x| x.seat).collect();
    assert!(!welcomed.contains(&late[0].seat) && !welcomed.contains(&first[0].seat));
    let extra = |seat: SeatRef| {
        let mut c = b.commit.clone();
        c.seed_welcomes.push(SeedWelcomeOut {
            seat,
            bytes: vec![0; SMALL_WELCOME_BYTES],
        });
        detail(v.check(&due, by, &c))
    };
    let unneeded = "a seed welcome the new floor does not need";
    assert_eq!(extra(late[0].seat), unneeded, "a seat already on it");
    assert_eq!(extra(first[0].seat), unneeded, "an exiting seat");
}

#[test]
fn rows_short_of_their_version_or_across_two_seeds_are_checked_row_by_row() {
    let mut w = World::text(true, false);
    let people = accounts(10, 6);
    w.join(&refs(&people));
    let by = w.holders[0].by();
    w.promote(Holder::desktop(2));
    w.promote(Holder::desktop(3));
    w.tick(25 * 3600);
    w.remove(1);
    // Two seats took their seed welcome under 2; the rest hold 1.
    for p in &people[1..3] {
        w.held.insert(p.seat, 2);
    }
    let due = w.exits(&[people[0].seat], DueKind::Exits);
    let b = w.opening(&due).unwrap();
    let r = b.commit.rows.iter().find(|r| r.up != 0).unwrap();
    assert_eq!(r.s, 1);
    assert_eq!(rule(w.check(&due, by, &b.commit)), 0);
    let mut c = b.commit.clone();
    c.rows[0].rows.pop();
    assert_eq!(rule(w.check(&due, by, &c)), 13, "a byte short");
}

#[test]
fn a_seal_of_another_size_twice_or_to_another_version_is_refused() {
    let (mut w, people, _) = group();
    let by = w.holders[0].by();
    let (due, b) = fresh_with_exits(&mut w, &[people[0].seat]);
    let mut c = b.commit.clone();
    c.seals[0].bytes.pop();
    assert_eq!(rule(w.check(&due, by, &c)), 13, "short");
    let mut c = b.commit.clone();
    c.seals.push(c.seals[0].clone());
    assert_eq!(rule(w.check(&due, by, &c)), 13, "twice");
    let mut c = b.commit.clone();
    c.seals[0].v ^= 1;
    assert_eq!(rule(w.check(&due, by, &c)), 13, "another version");
}
