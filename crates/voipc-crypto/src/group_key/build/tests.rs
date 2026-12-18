use std::collections::HashSet;

use super::world::*;
use super::*;
use crate::group_key::commit::{Due, DueKind};
use crate::group_key::derive::{confirm_ok, open_seal, ratchet};
use crate::group_key::keyring::take_keyring;
use crate::group_key::merkle::inclusion_path;
use crate::group_key::tree::BucketTree;
use crate::group_key::welcome::{open_keyring_welcome, open_seat_welcome, open_seed_welcome};
use crate::group_key::{ROLL_GAP, SEED_MAX_AGE};

fn accounts(from: u32, n: u32) -> Vec<Member> {
    (from..from + n).map(Member::numbered).collect()
}

fn refs(ms: &[Member]) -> Vec<&Member> {
    ms.iter().collect()
}

#[test]
fn a_genesis_join_and_exits_build_commits_the_relay_takes() {
    let mut w = World::text(true, false);
    assert_eq!(w.head.header().kind, Kind::Genesis);
    assert_eq!(w.leaves.len(), 1);
    let people = accounts(10, 70);
    let guests: Vec<Member> = (100..103).map(Member::conn).collect();
    let b = w.join(&refs(&people));
    assert_eq!(b.made.len(), 2, "70 accounts make buckets of 62 and 8");
    assert!(
        b.made.iter().all(|m| m.rows.is_some()),
        "a stored Join rows every account"
    );
    w.join(&refs(&guests));
    assert_eq!(w.head.header().seats, 1 + 70 + 3);
    assert_eq!(w.head.header().conn_seats, 3);
    let leaving = [people[0].seat, people[69].seat, guests[1].seat];
    let due = w.exits(&leaving, DueKind::Exits);
    w.open(&due);
    let h = w.head.header();
    assert_eq!(
        (h.kind, h.epoch, h.seats, h.exits_upto),
        (Kind::Fresh, 2, 71, 3)
    );
    assert!(!w
        .leaves
        .iter()
        .any(|l| leaving.iter().any(|s| l.seats.contains(s))));
}

#[test]
fn a_refresh_promotion_removal_and_replacement_build_commits_the_relay_takes() {
    let mut w = World::text(true, false);
    let people = accounts(10, 40);
    w.join(&refs(&people));
    let due = w.due(DueKind::Refresh);
    w.open(&due);
    w.promote(Holder::desktop(2));
    assert_eq!(w.kh.header().keyholders.len(), 2);
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    w.step(&due, &b);
    w.holders[0] = new;
    assert_eq!(w.head.header().kind, Kind::KeyholdersReplace);
    w.remove(1);
    assert_eq!(w.kh.header().keyholders.len(), 1);
    assert_eq!(w.head.header().kind, Kind::KeyholdersRemove);
    let due = w.due(DueKind::Exits);
    w.open(&due);
}

#[test]
fn a_regenesis_builds_a_commit_the_relay_takes_after_an_hour() {
    let mut w = World::text(true, false);
    w.join(&refs(&accounts(10, 5)));
    let vol = Holder::desktop(9);
    let due = Due {
        joiners: vec![vol.seat.joiner()],
        volunteer: Some(vol.candidate()),
        ..w.due(DueKind::Regenesis)
    };
    let head = w.head.clone();
    // The set in force holds a desktop's pair, which the builder does not see under a
    // Join head: it makes the commit (the shortest wait, none since J10-B, owner
    // 2026-11-22), and the volunteer's own check refuses it, a minute on or half an hour
    let hour = Some((
        4,
        r#"Generation("a Regenesis comes an hour after its parent")"#.to_string(),
    ));
    w.tick(60);
    let early = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - 60);
    assert_eq!(
        w.check(&due, vol.by(), &early.commit)
            .err()
            .map(|b| (b.rule, b.detail)),
        hour
    );
    w.tick(1740);
    let early = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.no_keyholder_since = Some(w.now - 1800);
    assert_eq!(
        w.check(&due, vol.by(), &early.commit)
            .err()
            .map(|b| (b.rule, b.detail)),
        hour
    );
    w.tick(1800);
    w.no_keyholder_since = Some(w.now - 3600);
    let b = World::build_start(&vol, w.kind, w.id, true, &due, w.now, Some(&head)).unwrap();
    w.holders = vec![vol];
    w.step(&due, &b);
    let h = w.head.header();
    assert_eq!(
        (h.kind, h.seed, h.seed_floor, h.seats),
        (Kind::Regenesis, 2, 2, 1)
    );
    assert_eq!(
        w.leaves.len(),
        1,
        "everyone else is re-seated as they fetch"
    );
}

#[test]
fn a_voice_room_builds_its_commits_and_a_removal_rolls_the_seed_at_once() {
    let mut w = World::voice();
    let people: Vec<Member> = (10..20).map(Member::conn).collect();
    w.join(&refs(&people));
    w.promote(Holder::conn(4));
    w.remove(1);
    let h = w.head.header();
    assert_eq!(
        (h.seed, h.seed_floor),
        (2, 1),
        "a voice removal starts a roll at once"
    );
    w.promote(Holder::conn(5));
    let b = w.remove(1);
    let h = w.head.header();
    assert_eq!((h.seed, h.seed_floor), (3, 2));
    assert_eq!(
        b.commit.seed_welcomes.len(),
        11,
        "every seat still on seed 1 gets its seed welcome in the commit"
    );
    assert!(w.held.values().all(|&s| s >= 2));
}

#[test]
fn a_gated_group_builds_its_commits_with_their_names() {
    let mut w = World::text(true, true);
    let people = accounts(10, 5);
    let b = w.join(&refs(&people));
    assert_eq!(b.header.header().added_list().len(), 5);
    assert_ne!(w.head.header().names_hash, [0; 32]);
    let due = w.exits(&[people[2].seat], DueKind::Exits);
    let b = w.open(&due);
    assert_eq!(
        b.header.header().removed,
        crate::group_key::header::Removed::List(vec![people[2].seat])
    );
}

#[test]
fn turning_gated_on_is_built_only_once_no_connections_bucket_is_left() {
    let mut w = World::text(true, false);
    let guests: Vec<Member> = (100..104).map(Member::conn).collect();
    w.join(&refs(&accounts(10, 3)));
    w.join(&refs(&guests));
    let gate = Due {
        gated: true,
        ..w.due(DueKind::Gate)
    };
    assert_eq!(
        w.opening(&gate).err(),
        Some(BuildError::Refuse(
            "a gated header while a connections bucket is left"
        ))
    );
    let seats: Vec<SeatRef> = guests.iter().map(|g| g.seat).collect();
    let due = w.exits(&seats, DueKind::Exits);
    w.open(&due);
    w.tick(2);
    w.open(&gate);
    assert!(w.head.header().gated);
    assert_eq!(w.head.header().conn_seats, 0);
}

#[test]
fn members_open_their_welcome_row_ratchet_and_seal_and_confirm_passes() {
    let mut w = World::text(true, false);
    let alice = Member::account(10);
    let joined = w.join(&[&alice]);
    let k = w.holders[0].holder();
    let at_of = |b: &Built| {
        let m = b
            .made
            .iter()
            .find(|m| m.seats.contains(&alice.seat))
            .unwrap();
        m.bucket.version()
    };
    // The welcome, made with the agreement its row base shares.
    let at = at_of(&joined);
    let wel = joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == alice.seat)
        .unwrap();
    let (s_m, bk) = open_seat_welcome(&w.g, 1, at, &alice.me(), &k, &wel.bytes).unwrap();
    let seal_of = |b: &Built, at: Version| {
        b.commit
            .seals
            .iter()
            .find(|s| (s.b, s.v) == (at.b, at.v))
            .unwrap()
            .bytes
            .clone()
    };
    let ep = |b: &Built| crate::group_key::ctx::Epoch {
        e: b.header.header().epoch,
        d_e: b.header.d_e(),
    };
    let ck = open_seal(&w.g, &ep(&joined), at, &bk, &seal_of(&joined, at)).unwrap();
    let h = joined.header.header();
    assert!(confirm_ok(&w.g, h.epoch, h.join, &ck, &h.confirm));
    // The stored Join's row opens to the same key from the member's side.
    let rows = joined
        .made
        .iter()
        .find_map(|m| m.rows.clone().filter(|r| (r.b, r.v) == (at.b, at.v)))
        .unwrap();
    let i = joined
        .made
        .iter()
        .find(|m| m.bucket.version() == at)
        .unwrap()
        .seats
        .iter()
        .position(|s| *s == alice.seat)
        .unwrap();
    let rb = RowBase::member_side(&w.g, 1, &alice.me(), &k, &s_m).unwrap();
    assert_eq!(*rb.open_row(at, rows.row(i).unwrap().0).unwrap(), *bk);
}

#[test]
fn a_ratchet_and_a_rekey_reach_the_member_and_open_the_seal() {
    let mut w = World::text(true, false);
    let alice = Member::account(10);
    let joined = w.join(&[&alice]);
    let k = w.holders[0].holder();
    let at = joined.made[0].bucket.version();
    let wel = &joined.commit.welcomes[0];
    let (s_m, bk) = open_seat_welcome(&w.g, 1, at, &alice.me(), &k, &wel.bytes).unwrap();

    let add = w.promote(Holder::desktop(2));
    let ratcheted = add
        .made
        .iter()
        .find(|m| m.seats.contains(&alice.seat))
        .unwrap();
    let e = add.header.header().epoch;
    let bk2 = ratchet(&w.g, e, at, ratcheted.bucket.v, &bk);
    let at2 = ratcheted.bucket.version();
    let seal = add
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (at2.b, at2.v))
        .unwrap();
    let ep = crate::group_key::ctx::Epoch {
        e,
        d_e: add.header.d(),
    };
    let ck = open_seal(&w.g, &ep, at2, &bk2, &seal.bytes).unwrap();
    assert_eq!(*ck, *add.ck);
    assert!(confirm_ok(&w.g, e, 0, &ck, &add.header.header().confirm));

    let rem = w.remove(1);
    let m = rem
        .made
        .iter()
        .find(|m| m.seats.contains(&alice.seat))
        .unwrap();
    let at3 = m.bucket.version();
    let i = m.seats.iter().position(|s| *s == alice.seat).unwrap();
    let (row, s) = m.rows.as_ref().unwrap().row(i).unwrap();
    assert_eq!(s, 1);
    let rb = RowBase::member_side(&w.g, 1, &alice.me(), &k, &s_m).unwrap();
    let bk3 = rb.open_row(at3, row).unwrap();
    let seal = rem
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (at3.b, at3.v))
        .unwrap();
    let e3 = rem.header.header().epoch;
    let ep = crate::group_key::ctx::Epoch {
        e: e3,
        d_e: rem.header.d(),
    };
    let ck = open_seal(&w.g, &ep, at3, &bk3, &seal.bytes).unwrap();
    assert!(confirm_ok(&w.g, e3, 0, &ck, &rem.header.header().confirm));
}

#[test]
fn a_keyholder_takes_the_keyring_every_build_uploads() {
    let mut w = World::text(true, false);
    w.join(&refs(&accounts(10, 30)));
    let add = w.promote(Holder::desktop(2));
    let second = &w.holders[1];
    let ks = keyholder_set_digest(&add.header.header().keyholders);
    let welcome = add.commit.krk.iter().find(|k| k.to == second.by()).unwrap();
    let e = add.header.header().epoch;
    let krk = open_keyring_welcome(
        &w.g,
        add.header.header().seed,
        e,
        &ks,
        &second.me(),
        &w.holders[0].holder(),
        &welcome.bytes,
    )
    .unwrap();
    assert_eq!(*krk, *add.krk);
    let ring = take_keyring(
        &w.g,
        &add.header,
        &add.header,
        &krk,
        &add.commit.keyring,
        &[],
    )
    .unwrap();
    assert_eq!(ring.buckets.len(), add.ring.buckets.len());
    assert_eq!(*ring.ck(), *add.ck);
    let joined = w.join(&refs(&accounts(50, 3)));
    let ring = take_keyring(
        &w.g,
        &joined.header,
        &w.kh,
        &krk,
        &add.commit.keyring,
        std::slice::from_ref(&joined.commit.keyring),
    )
    .unwrap();
    assert_eq!(ring.buckets.len(), joined.ring.buckets.len());
}

#[test]
fn merge_and_repack_stay_within_their_bounds() {
    // 165 small buckets of 15 seats: the most that builds up (§5.3).
    let mut buckets: Vec<BucketNow> = (0..165u64)
        .map(|b| BucketNow {
            b,
            v: b + 1000,
            pool: Pool::Accounts,
            seats: 15,
            made: T0,
            exits: 0,
        })
        .collect();
    let plan = plan_opening(Kind::Fresh, &buckets, false, T0);
    assert!(plan.steps.iter().all(|s| *s == Step::Merge(0)));
    assert_eq!(plan.rows(&buckets), 2475, "at most 165 × 15 merge rows");
    assert_eq!(plan.pack_buckets(&buckets), 40);
    // 15 small buckets merge nothing.
    buckets.truncate(15);
    let plan = plan_opening(Kind::Fresh, &buckets, false, T0);
    assert!(plan.steps.iter().all(|s| *s == Step::Same));
    // Too many half-full buckets: one repack of at most 62 rows.
    let half: Vec<BucketNow> = (0..60u64)
        .map(|b| BucketNow {
            b,
            v: b + 1000,
            pool: Pool::Accounts,
            seats: 20 + (b % 5) as u16,
            made: T0,
            exits: 0,
        })
        .collect();
    let plan = plan_opening(Kind::Fresh, &half, false, T0);
    assert!(
        plan.rows(&half) <= 62 && plan.rows(&half) > 0,
        "{}",
        plan.rows(&half)
    );
    assert_eq!(plan.packs.len(), 1);
    assert!(plan.steps.iter().filter(|s| **s == Step::Merge(0)).count() >= 2);
    // A promotion merges nothing and ratchets the rest.
    let plan = plan_opening(Kind::KeyholdersAdd, &half, false, T0);
    assert!(plan.steps.iter().all(|s| *s == Step::Ratchet));
    // Pools never mix.
    let mixed: Vec<BucketNow> = (0..32u64)
        .map(|b| BucketNow {
            b,
            v: b,
            pool: if b % 2 == 0 {
                Pool::Accounts
            } else {
                Pool::Conns
            },
            seats: 3,
            made: T0,
            exits: 0,
        })
        .collect();
    let plan = plan_opening(Kind::Fresh, &mixed, false, T0);
    assert_eq!(plan.packs, vec![Pool::Accounts, Pool::Conns]);
}

#[test]
fn a_refresh_rekeys_at_least_a_twelfth_and_every_version_over_an_hour() {
    let buckets: Vec<BucketNow> = (0..30u64)
        .map(|b| BucketNow {
            b,
            v: b,
            pool: Pool::Accounts,
            seats: 62,
            made: T0 + b,
            exits: 0,
        })
        .collect();
    let plan = plan_opening(Kind::Fresh, &buckets, true, T0 + 100);
    assert_eq!(plan.by_rows(&buckets), 3, "⌈30 / 12⌉");
    assert_eq!(&plan.steps[..3], &[Step::ReKey; 3], "the oldest first");
    let plan = plan_opening(Kind::Fresh, &buckets, false, T0 + 100);
    assert_eq!(plan.by_rows(&buckets), 0);
    let plan = plan_opening(Kind::Fresh, &buckets, false, T0 + 3600 + 10);
    assert_eq!(plan.by_rows(&buckets), 10, "versions over an hour old");
    let plan = plan_opening(Kind::KeyholdersRemove, &buckets, false, T0);
    assert_eq!(plan.by_rows(&buckets), 30, "a removal re-keys every bucket");

    // And what the builder makes from it passes the validator's slice.
    let mut w = World::text(true, false);
    for i in 0..4 {
        w.join(&refs(&accounts(10 + i * 62, 62)));
    }
    let due = w.due(DueKind::Refresh);
    let b = w.open(&due);
    let by_rows = b.made.iter().filter(|m| m.rows.is_some()).count();
    assert!(by_rows >= w.leaves.len().div_ceil(12));
    w.tick(3700);
    let due = w.due(DueKind::Exits);
    let b = w.open(&due);
    assert_eq!(
        b.made.len(),
        w.leaves.len(),
        "every version over an hour old"
    );
}

#[test]
fn a_rebase_reuses_only_versions_the_winner_did_not_touch() {
    let mut w = World::text(true, false);
    let a = accounts(10, 62);
    let b = accounts(80, 62);
    w.join(&refs(&a));
    w.join(&refs(&b));
    w.promote(Holder::desktop(2));
    // Both keyholders build an opening for different exits on one head.
    let mine = w.exits(&[a[0].seat], DueKind::Exits);
    let theirs = w.exits(&[b[0].seat], DueKind::Exits);
    let stale = w.opening_by(0, &mine, false, None, None).unwrap();
    let winner = w.opening_by(1, &theirs, false, None, None).unwrap();
    w.step_by(1, &theirs, &winner);
    // Rebase: the exits not yet dealt with, onto the winner's head.
    let again = Due {
        exits_upto: mine.exits_upto,
        ..mine.clone()
    };
    let rebased = w.opening_by(0, &again, false, None, Some(&stale)).unwrap();
    let in_a = |m: &Made| m.seats.contains(&a[1].seat);
    let in_b = |m: &Made| m.seats.contains(&b[1].seat);
    let s_a = stale.made.iter().find(|m| in_a(m)).unwrap();
    let r_a = rebased.made.iter().find(|m| in_a(m)).unwrap();
    assert_eq!(
        s_a.bucket.version(),
        r_a.bucket.version(),
        "untouched: reused"
    );
    assert_eq!(*s_a.bucket.bk, *r_a.bucket.bk);
    assert_eq!(s_a.rows, r_a.rows);
    assert!(
        !rebased.made.iter().any(in_b),
        "the winner re-keyed b already"
    );
    assert_ne!(*rebased.ck, *stale.ck, "a new CK every attempt");
    w.step(&again, &rebased);

    // A promotion's ratchets are never reused: a ratchet binds its epoch.
    let d1 = w.promote_due(&Holder::desktop(3));
    let stale = w.opening_by(0, &d1, false, None, None).unwrap();
    assert!(stale
        .made
        .iter()
        .all(|m| matches!(m.bucket.via, Via::Ratchet { .. })));
    let old: HashSet<u64> = stale.made.iter().map(|m| m.bucket.v).collect();
    let again = w.opening_by(0, &d1, false, None, Some(&stale)).unwrap();
    assert!(again.made.iter().all(|m| !old.contains(&m.bucket.v)));
}

#[test]
fn a_rebase_after_the_winner_rolled_the_seed_makes_everything_again() {
    let mut w = World::text(true, false);
    let a = accounts(10, 20);
    w.join(&refs(&a));
    w.promote(Holder::desktop(2));
    w.promote(Holder::desktop(3));
    w.tick(25 * 3600);
    let mine = w.exits(&[a[0].seat], DueKind::Exits);
    let stale = w.opening_by(0, &mine, false, None, None).unwrap();
    let rm = w.remove_due(2);
    let winner = w.opening_by(1, &rm, false, None, None).unwrap();
    w.step_by(1, &rm, &winner);
    w.holders.remove(2);
    assert_eq!(w.head.header().seed, 2, "the winner rolled");
    let rebased = w.opening_by(0, &mine, false, None, Some(&stale)).unwrap();
    let old: HashSet<u64> = stale.made.iter().map(|m| m.bucket.v).collect();
    assert!(rebased.made.iter().all(|m| !old.contains(&m.bucket.v)));
    w.step(&mine, &rebased);
}

#[test]
fn a_join_rebased_onto_a_new_epoch_names_its_seats_again_with_the_same_welcomes() {
    let mut w = World::text(false, false);
    w.join(&refs(&accounts(10, 3)));
    let late = accounts(40, 4);
    let due = w.join_due(&refs(&late));
    let stale = w.build_join(&due, None).unwrap();
    let fresh = w.due(DueKind::Refresh);
    w.open(&fresh);
    let rebased = w.build_join(&due, Some(&stale)).unwrap();
    assert_eq!(stale.commit.welcomes, rebased.commit.welcomes);
    assert_ne!(
        stale.commit.seals, rebased.commit.seals,
        "sealed to the new epoch's CK"
    );
    assert_eq!(stale.sealed_to, rebased.sealed_to);
    w.step(&due, &rebased);
}

/// Each seat a commit gives a seed welcome opens its row under the
/// `s_m` that welcome carries.
fn rows_open_under_the_seed_welcomes(w: &World, b: &Built, people: &[Member]) {
    let k = w.holders[0].holder();
    let s = b.header.header().seed;
    let mut opened = 0;
    for p in people {
        let Some(wel) = b.commit.seed_welcomes.iter().find(|x| x.seat == p.seat) else {
            continue;
        };
        let s_m = open_seed_welcome(&w.g, s, &p.me(), &k, &wel.bytes).unwrap();
        let m = b.made.iter().find(|m| m.seats.contains(&p.seat)).unwrap();
        let i = m.seats.iter().position(|x| *x == p.seat).unwrap();
        let (row, under) = m.rows.as_ref().unwrap().row(i).unwrap();
        assert_eq!(under, u64::from(s));
        let rb = RowBase::member_side(&w.g, s, &p.me(), &k, &s_m).unwrap();
        let bk = rb
            .open_row(m.bucket.version(), row)
            .expect("the row opens under the seed its welcome gave");
        assert_eq!(*bk, *m.bucket.bk);
        opened += 1;
    }
    assert!(opened > 0);
}

#[test]
fn an_attempt_that_rolled_makes_its_rows_again_under_the_seed_it_draws_next() {
    // A voice room with a roll running: the next removal starts another,
    // and every seat still on seed 1 gets its seed welcome under 3.
    let mut w = World::voice();
    let first: Vec<Member> = (10..20).map(Member::conn).collect();
    let second: Vec<Member> = (30..40).map(Member::conn).collect();
    w.join(&refs(&first));
    w.join(&refs(&second));
    w.promote(Holder::conn(4));
    w.remove(1);
    w.promote(Holder::conn(5));
    let rm = w.remove_due(1);
    let stale = w.opening_by(0, &rm, false, None, None).unwrap();
    assert_eq!(stale.header.header().seed, 3);
    assert!(!stale.commit.seed_welcomes.is_empty());
    // An exit Fresh from the other keyholder wins.
    let ex = w.exits(&[first[0].seat], DueKind::Exits);
    let winner = w.opening_by(1, &ex, false, None, None).unwrap();
    w.step_by(1, &ex, &winner);
    let everyone: Vec<Member> = first.into_iter().skip(1).chain(second).collect();

    // The rebase reuses the untouched bucket's id and BK, not its rows.
    let rebased = w.opening_by(0, &rm, false, None, Some(&stale)).unwrap();
    assert_ne!(stale.ring.seed(3), rebased.ring.seed(3));
    let who = &everyone[12];
    let find = |b: &Built| {
        b.made
            .iter()
            .find(|m| m.seats.contains(&who.seat))
            .unwrap()
            .clone()
    };
    let (was, now) = (find(&stale), find(&rebased));
    assert_eq!(was.bucket.version(), now.bucket.version());
    assert_eq!(*was.bucket.bk, *now.bucket.bk);
    assert_ne!(was.rows, now.rows);
    w.check(&rm, w.holders[0].by(), &rebased.commit).unwrap();
    rows_open_under_the_seed_welcomes(&w, &rebased, &everyone);

    // A retry with nothing to reuse makes no row from the lost draw,
    // though the keyholder's row bases were made under it.
    let retry = w.opening_by(0, &rm, false, None, None).unwrap();
    w.check(&rm, w.holders[0].by(), &retry.commit).unwrap();
    rows_open_under_the_seed_welcomes(&w, &retry, &everyone);
    w.step(&rm, &retry);
}

fn seeds(b: &Built) -> (u32, u32) {
    let h = b.header.header();
    (h.seed, h.seed_floor)
}

/// The seeds a commit's rows are under.
fn rows_under(b: &Built) -> HashSet<u64> {
    b.made
        .iter()
        .filter_map(|m| m.rows.as_ref().map(|r| (r, m.seats.len())))
        .flat_map(|(r, n)| (0..n).map(move |i| r.row(i).unwrap().1))
        .collect()
}

/// A text roll that a removal started, with seats 10..80 (two buckets) on seed 1, a
/// day after the last start; the second keyholder is gone. Gives the start's `time`,
/// and the people.
fn roll_held_open(w: &mut World) -> (u64, Vec<Member>) {
    let people = accounts(10, 70);
    w.join(&refs(&people));
    w.promote(Holder::desktop(9));
    w.tick(ROLL_GAP);
    w.remove(1);
    assert_eq!((w.head.header().seed, w.head.header().seed_floor), (2, 1));
    (w.head.header().time, people)
}

/// §5.6, RV q1-q2:1210: a text roll ends 24 h after its start, whatever the relay says.
/// The relay here never says it may finish, names every seat as still on seed 1 and
/// sends no keys for seed welcomes. Within the 24 h the roll runs as it always did. A
/// day on, the next opening raises the floor and makes every row under seed 2, and so
/// does every opening after it; each seat opens its row once the relay's sweep brings
/// its seed welcome.
#[test]
fn a_text_roll_the_relay_holds_open_ends_24_h_after_its_start() {
    let mut w = World::text(true, false);
    w.seed_keys = false;
    let (started, people) = roll_held_open(&mut w);

    w.now = started + ROLL_GAP - 60;
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (2, 1), "within the day the relay's word holds");
    assert_eq!(rows_under(&b), HashSet::from([1]));
    w.step(&due, &b);

    w.now = started + ROLL_GAP;
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (2, 2), "the roll ends at its 24 h");
    assert_eq!(rows_under(&b), HashSet::from([2]), "no row under seed 1");
    assert!(b.commit.seed_welcomes.is_empty(), "the relay sent no keys");
    w.step(&due, &b);
    assert!(w.held.values().any(|n| *n == 1), "seats still behind");

    w.tick(2 * 3600);
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (2, 2));
    assert_eq!(
        rows_under(&b),
        HashSet::from([2]),
        "a seat behind the floor gets its row under the head's seed"
    );
    w.step(&due, &b);

    // The sweep's seed welcome under seed 2 opens each row
    let k = w.holders[0].holder();
    let seed = Zeroizing::new(*w.ring.seed(2).unwrap());
    let mut opened = 0;
    for p in &people {
        let Some(m) = b.made.iter().find(|m| m.seats.contains(&p.seat)) else {
            continue;
        };
        let i = m.seats.iter().position(|x| *x == p.seat).unwrap();
        let (row, under) = m.rows.as_ref().unwrap().row(i).unwrap();
        assert_eq!(under, 2);
        let s_m = member_secret(&w.g, 2, &seed, &p.seat);
        let rb = RowBase::member_side(&w.g, 2, &p.me(), &k, &s_m).unwrap();
        assert_eq!(*rb.open_row(m.bucket.version(), row).unwrap(), *m.bucket.bk);
        opened += 1;
    }
    assert!(opened > 0);
}

/// The same with the seats' keys in the due: each seat still on seed 1 that the ending
/// commit makes a row to gets its seed welcome in it, under seed 2.
#[test]
fn a_text_roll_ending_at_its_24_h_gives_seed_welcomes_where_the_keys_came() {
    let mut w = World::text(true, false);
    let (started, people) = roll_held_open(&mut w);
    w.now = started + ROLL_GAP;
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (2, 2));
    assert_eq!(rows_under(&b), HashSet::from([2]));
    assert!(!b.commit.seed_welcomes.is_empty());
    rows_open_under_the_seed_welcomes(&w, &b, &people);
    w.step(&due, &b);
}

/// §5.6: a seed the relay keeps in use for 30 days by holding its roll open. The roll
/// ends at the first opening past its 24 h; the opening after it starts the roll the
/// seed's age makes due, though the relay never asks for one, and every seat still on
/// seed 1 gets its row under the new seed.
#[test]
fn a_seed_the_relay_keeps_past_30_days_rolls_at_the_opening_after_its_roll_ends() {
    let mut w = World::text(true, false);
    w.seed_keys = false;
    let (started, _) = roll_held_open(&mut w);
    assert!(!w.rolls.removal, "no roll due but by age");
    w.now = started + SEED_MAX_AGE;
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (2, 2));
    w.step(&due, &b);
    w.tick(60);
    let due = w.due(DueKind::Refresh);
    let b = w.opening(&due).unwrap();
    assert_eq!(seeds(&b), (3, 2), "the 30-day roll starts");
    assert_eq!(rows_under(&b), HashSet::from([3]), "every seat was behind");
    w.step(&due, &b);
}

/// A KeyholdersReplace past a roll's 24 h ends it too; within them it never does.
#[test]
fn a_keyholders_replace_ends_a_roll_only_past_its_24_h() {
    let mut w = World::text(true, false);
    w.seed_keys = false;
    let (started, _) = roll_held_open(&mut w);
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    w.now = started + ROLL_GAP - 60;
    let b = w.opening_by(0, &due, true, Some(&new), None).unwrap();
    assert_eq!(seeds(&b), (2, 1), "in time it finishes nothing");
    w.now = started + ROLL_GAP;
    let b = w.opening_by(0, &due, false, Some(&new), None).unwrap();
    assert_eq!(seeds(&b), (2, 2));
    assert_eq!(rows_under(&b), HashSet::from([2]));
    w.step(&due, &b);
    w.holders[0] = new;
    assert_eq!(w.head.header().kind, Kind::KeyholdersReplace);
}

#[test]
fn a_join_rebased_across_a_new_generation_makes_everything_again() {
    let mut w = World::text(false, false);
    let late = accounts(40, 3);
    let due = w.join_due(&refs(&late));
    let stale = w.build_join(&due, None).unwrap();
    // A new generation with the same seed numbers.
    let gd = World::genesis_due(&w.holders[0], false);
    let gb = World::build_start(&w.holders[0], w.kind, w.id, false, &gd, w.now, None).unwrap();
    let a = w.check(&gd, w.holders[0].by(), &gb.commit).unwrap();
    w.take(&gd, a, &gb);
    assert_eq!(stale.parent_seeds, (1, 1));
    let rebased = w.build_join(&due, Some(&stale)).unwrap();
    let old: HashSet<u64> = stale.made.iter().map(|m| m.bucket.v).collect();
    assert!(rebased.made.iter().all(|m| !old.contains(&m.bucket.v)));
    assert_ne!(stale.commit.welcomes, rebased.commit.welcomes);
    w.step(&due, &rebased);
}

#[test]
fn keyholder_side_dh_gives_the_row_base_keyholder_side_gives() {
    let w = World::text(false, false);
    let alice = Member::account(10);
    let k = &w.holders[0];
    let s_m = [7u8; 32];
    let public = alice.pair.public();
    let them = crate::group_key::keys::Them {
        m: alice.seat.m,
        keys: &public,
    };
    let full = RowBase::keyholder_side(&w.g, 1, &k.me(), &them, &s_m).unwrap();
    let dh = RowBase::keyholder_side_dh(
        &w.g,
        1,
        &k.me(),
        &alice.seat.m,
        &alice.seat.tag_sx,
        &public.dh_bytes(),
        &s_m,
    )
    .unwrap();
    assert_eq!(full.secret(), dh.secret());
    assert_eq!(full.key(), dh.key());
    let other = Member::account(11);
    assert_eq!(
        RowBase::keyholder_side_dh(
            &w.g,
            1,
            &k.me(),
            &alice.seat.m,
            &alice.seat.tag_sx,
            &other.pair.public().dh_bytes(),
            &s_m,
        )
        .err(),
        Some(GkError::Forged),
        "a dh its seat's tag does not name"
    );
    assert_eq!(
        RowBase::keyholder_side_dh(
            &w.g,
            1,
            &k.me(),
            &alice.seat.m,
            &alice.seat.tag_sx,
            &[&[5u8][..], &[0u8; 32]].concat(),
            &s_m,
        )
        .err(),
        Some(GkError::WeakKey),
        "a dh of low order"
    );
}

#[test]
fn a_seed_welcome_page_opens_for_each_seat() {
    let w = World::text(false, false);
    let people = accounts(10, 3);
    let seed = [9u8; 32];
    let seats: Vec<(SeatRef, SeatPublic)> =
        people.iter().map(|p| (p.seat, p.pair.public())).collect();
    let out = build_seed_welcomes(&w.g, 2, &seed, &w.holders[0].me(), &seats).unwrap();
    for (p, sw) in people.iter().zip(&out) {
        let s_m = open_seed_welcome(&w.g, 2, &p.me(), &w.holders[0].holder(), &sw.bytes).unwrap();
        assert_eq!(*s_m, *member_secret(&w.g, 2, &seed, &p.seat));
    }
    let wrong = vec![(people[0].seat, people[1].pair.public())];
    assert_eq!(
        build_seed_welcomes(&w.g, 2, &seed, &w.holders[0].me(), &wrong).err(),
        Some(BuildError::Key(GkError::Forged))
    );
}

#[test]
fn a_keyholder_builds_no_removal_of_its_own_entry() {
    let mut w = World::text(false, false);
    w.promote(Holder::desktop(2));
    let due = w.remove_due(0);
    assert_eq!(
        w.opening(&due).err(),
        Some(BuildError::Refuse(
            "a keyholder never signs its own removal"
        ))
    );
}

#[test]
fn a_list_unlike_its_digest_is_refused_before_any_row() {
    let mut w = World::text(false, false);
    let people = accounts(10, 4);
    w.join(&refs(&people));
    let due = w.exits(&[people[0].seat], DueKind::Exits);
    let intruder = Member::account(99);
    w.keys.insert(intruder.seat, intruder.pair.public());
    let b = w.bucket_of(&people[1].seat);
    let l = w.leaves.iter_mut().find(|l| l.leaf.b == b).unwrap();
    l.seats.push(intruder.seat);
    assert_eq!(
        w.opening(&due).err(),
        Some(BuildError::Key(GkError::Sealed))
    );
}

#[test]
fn an_exit_naming_a_seat_its_bucket_does_not_hold_is_refused() {
    let mut w = World::text(false, false);
    let people = accounts(10, 4);
    w.join(&refs(&people));
    let mut due = w.exits(&[people[0].seat], DueKind::Exits);
    due.exits[0].seat = w.holders[0].seat.seat;
    assert_eq!(
        w.opening(&due).err(),
        Some(BuildError::Refuse(
            "an exit names a seat its bucket does not hold"
        ))
    );
}

#[test]
fn a_bucket_tree_of_a_built_head_cuts_the_paths_inclusion_path_gives() {
    let mut w = World::text(false, false);
    for i in 0..3 {
        w.join(&refs(&accounts(10 + i * 50, 50)));
    }
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let tree = BucketTree::new(&leaves).unwrap();
    assert_eq!(tree.root(), w.head.header().bucket_root);
    for i in 0..leaves.len() {
        assert_eq!(tree.path(i), inclusion_path(&leaves, i));
    }
}

// ── Builds in steps (`steps`) ─────────────────────────────────────────

use std::cell::Cell;
use std::future::Future;
use std::time::Duration;

use crate::group_key::commit::Joiner;
use crate::group_key::ctx::MemberId;

/// What a build run in steps did.
#[derive(Debug, Default)]
struct Ran {
    steps: u64,
    units: u64,
    /// The most units one step did.
    most: u64,
}

/// `f` run in steps of `budget` on `clock`, to its end.
fn in_steps<F: Future>(f: F, budget: Duration, clock: fn() -> f64) -> (F::Output, Ran) {
    let mut f = std::pin::pin!(f);
    let mut ran = Ran::default();
    loop {
        let (out, units) = steps::step_by(f.as_mut(), budget, clock);
        ran.steps += 1;
        ran.units += units;
        ran.most = ran.most.max(units);
        if let Some(out) = out {
            return (out, ran);
        }
        assert!(ran.steps < 10_000_000, "a build in steps ends");
    }
}

/// In steps of a zero budget: one unit each.
fn unit_steps<F: Future>(f: F) -> (F::Output, Ran) {
    in_steps(f, Duration::ZERO, steps::clock_ms)
}

thread_local! {
    static TICKS: Cell<f64> = const { Cell::new(0.0) };
}

/// A clock that moves on a millisecond each time it is read: as if each unit took one.
fn ticking() -> f64 {
    TICKS.with(|t| {
        t.set(t.get() + 1.0);
        t.get()
    })
}

/// What a commit makes, less what its build draws at random (the ids of new buckets
/// and versions, `BK`, `CK`, `KRK`, a new seed, the welcomes' KEM and ephemeral keys):
/// whole or in steps, the same.
#[derive(Debug, PartialEq, Eq)]
struct Shape {
    header: Vec<String>,
    versions: Vec<(String, Pool, Make)>,
    drops: Vec<u64>,
    rows: Vec<(String, u32, u64, usize)>,
    welcomes: Vec<(SeatRef, String, u32)>,
    seed_welcomes: Vec<SeatRef>,
    krk: Vec<(HolderRef, [u8; 32])>,
    seals: Vec<String>,
    refused: Vec<Refused>,
    sealed_to: Vec<SeatRef>,
    made: Vec<(Vec<SeatRef>, Vec<Leaf>, bool)>,
}

fn shape(b: &Built) -> Shape {
    let h = b.header.header();
    // A version by the bucket it goes on from, else (a new bucket) by its first seat
    let mut name: HashMap<(u64, u64), String> = HashMap::new();
    for vo in &b.commit.versions {
        let n = match &vo.make {
            Make::Seats(seats) => format!("new {:?}", seats.first()),
            Make::Keep { from_v, .. } | Make::Ratchet { from_v } => {
                format!("{} from {from_v}", vo.b)
            }
        };
        name.insert((vo.b, vo.v), n);
    }
    let named = |b: u64, v: u64| {
        name.get(&(b, v))
            .cloned()
            .unwrap_or_else(|| format!("{b}.{v} as it was"))
    };
    let mut seals: Vec<String> = b.commit.seals.iter().map(|x| named(x.b, x.v)).collect();
    seals.sort();
    Shape {
        header: vec![
            format!(
                "{:?}",
                (h.group_kind, &h.group, h.gen, h.epoch, h.join, h.kind)
            ),
            format!(
                "{:?}",
                (h.time, h.parent, h.epoch_parent, h.kh_parent, h.signer)
            ),
            format!(
                "{:?}",
                (&h.keyholders, h.gated, h.seed, h.seed_floor, h.exits_upto)
            ),
            format!(
                "{:?}",
                (h.seats, h.buckets, h.conn_seats, &h.added, &h.removed)
            ),
            format!("{:?}", h.names_hash),
        ],
        versions: b
            .commit
            .versions
            .iter()
            .map(|vo| (named(vo.b, vo.v), vo.pool, vo.make.clone()))
            .collect(),
        drops: b.commit.drops.clone(),
        rows: b
            .commit
            .rows
            .iter()
            .map(|r| (named(r.b, r.v), r.s, r.up, r.rows.len() / ROW_BYTES))
            .collect(),
        welcomes: b
            .commit
            .welcomes
            .iter()
            .map(|x| (x.seat, named(x.b, x.v), x.s))
            .collect(),
        seed_welcomes: b.commit.seed_welcomes.iter().map(|x| x.seat).collect(),
        krk: b.commit.krk.iter().map(|x| (x.to, x.from_kx)).collect(),
        seals,
        refused: b.commit.refused.clone(),
        sealed_to: b.sealed_to.clone(),
        made: b
            .made
            .iter()
            .map(|m| (m.seats.clone(), m.from.clone(), m.rows.is_some()))
            .collect(),
    }
}

/// `whole` and `stepped`, both built for `due` by holder `i` on the same head: the
/// relay's check takes both, they make the same, and the steps did one unit each, at
/// least one for each row, welcome and seal.
fn twins(w: &World, i: usize, due: &Due, whole: &Built, stepped: &Built, ran: &Ran) {
    let by = w.holders[i].by();
    w.check(due, by, &whole.commit)
        .unwrap_or_else(|bad| panic!("whole: {bad}"));
    w.check(due, by, &stepped.commit)
        .unwrap_or_else(|bad| panic!("in steps: {bad}"));
    assert_eq!(shape(whole), shape(stepped));
    let c = &stepped.commit;
    let rows: usize = c.rows.iter().map(|r| r.rows.len() / ROW_BYTES).sum();
    let least = rows + c.welcomes.len() + c.seed_welcomes.len() + c.krk.len() + c.seals.len();
    assert!(
        ran.units >= least as u64,
        "a unit for each row, welcome and seal: {ran:?}, at least {least}"
    );
    assert_eq!(ran.most, 1, "a zero budget does one unit a step: {ran:?}");
    assert_eq!(
        ran.steps,
        ran.units + 1,
        "every step but the last stops at its unit"
    );
}

/// A Join of `seats` by holder 0, whole and in steps; the one in steps is taken.
fn join_twins(w: &mut World, seats: &[&Member]) -> Built {
    let due = w.join_due(seats);
    let whole = w.build_join(&due, None).unwrap();
    let (stepped, ran) = w.with_holding(0, |hold, cache, w| {
        let js: Vec<&Joiner> = due.joiners.iter().collect();
        unit_steps(join_in_steps(hold, &js, vec![], w.now, cache, None))
    });
    let stepped = stepped.unwrap();
    twins(w, 0, &due, &whole, &stepped, &ran);
    for m in seats {
        if let MemberId::Conn(u) = m.seat.m {
            w.roster.push(u);
        }
    }
    w.step(&due, &stepped);
    stepped
}

/// An opening for `due` by holder `i`, whole and in steps; the one in steps is taken.
fn opening_twins(w: &mut World, i: usize, due: &Due, replacing: Option<&Holder>) -> Built {
    let whole = w.opening_by(i, due, false, replacing, None).unwrap();
    let (stepped, ran) = w.opening_with(i, due, false, replacing, |hold, ask, cache| {
        unit_steps(opening_in_steps(hold, ask, cache, None))
    });
    let stepped = stepped.unwrap();
    twins(w, i, due, &whole, &stepped, &ran);
    w.step_by(i, due, &stepped);
    stepped
}

#[test]
fn builds_in_steps_make_what_whole_builds_make_and_the_relay_takes_both() {
    let mut w = World::text(true, false);
    let people = accounts(10, 300);
    let guests: Vec<Member> = (100..120).map(Member::conn).collect();
    // A Join of 300 seats: a due seats 256 at most (`JOIN_BATCH_MAX`)
    join_twins(&mut w, &refs(&people[..256]));
    join_twins(&mut w, &refs(&people[256..]));
    join_twins(&mut w, &refs(&guests));
    assert_eq!(w.head.header().seats, 1 + 300 + 20);
    // Exits from every bucket, and from the guests': re-keys by rows
    let mut leaving: Vec<SeatRef> = people.iter().step_by(9).map(|p| p.seat).collect();
    leaving.push(guests[3].seat);
    let due = w.exits(&leaving, DueKind::Exits);
    let b = opening_twins(&mut w, 0, &due, None);
    assert!(
        b.commit.versions.len() >= 5,
        "re-keys: {:?}",
        b.commit.versions.len()
    );
    // The other guests leave: their bucket is dropped
    let gone: Vec<SeatRef> = guests
        .iter()
        .map(|g| g.seat)
        .filter(|s| *s != guests[3].seat)
        .collect();
    let due = w.exits(&gone, DueKind::Exits);
    let b = opening_twins(&mut w, 0, &due, None);
    assert_eq!(b.commit.drops.len(), 1);
    // A refresh, an hour on: every version over an hour old is re-keyed (Fresh)
    w.tick(3700);
    let due = w.due(DueKind::Refresh);
    let b = opening_twins(&mut w, 0, &due, None);
    assert_eq!(b.header.header().kind, Kind::Fresh);
    assert!(!b.commit.rows.is_empty());
    // A second keyholder's Add (ratchets), its pair replaced, then its Remove (re-keys all)
    let cand = Holder::desktop(2);
    let due = w.promote_due(&cand);
    opening_twins(&mut w, 0, &due, None);
    w.holders.push(cand);
    let new = w.holders[0].rotated();
    let due = w.replace_due(&new);
    opening_twins(&mut w, 0, &due, Some(&new));
    w.holders[0] = new;
    let due = w.remove_due(1);
    let b = opening_twins(&mut w, 0, &due, None);
    w.holders.remove(1);
    assert_eq!(b.header.header().kind, Kind::KeyholdersRemove);
    assert_eq!(b.commit.krk.len(), 1);
}

#[test]
fn a_voice_removal_in_steps_welcomes_every_seat_behind_as_the_whole_one_does() {
    let mut w = World::voice();
    let people: Vec<Member> = (10..40).map(Member::conn).collect();
    join_twins(&mut w, &refs(&people));
    w.promote(Holder::conn(4));
    let due = w.remove_due(1);
    opening_twins(&mut w, 0, &due, None);
    w.holders.remove(1);
    assert_eq!(w.head.header().seed, 2, "a voice removal rolls the seed");
    // Every seat is still on seed 1: the next removal welcomes each to seed 3
    w.promote(Holder::conn(5));
    let due = w.remove_due(1);
    let b = opening_twins(&mut w, 0, &due, None);
    w.holders.remove(1);
    assert_eq!(b.commit.seed_welcomes.len(), 31);
    rows_open_under_the_seed_welcomes(&w, &b, &people);
}

#[test]
fn a_seed_welcome_page_in_steps_gives_each_seat_what_the_whole_page_gives() {
    let w = World::text(false, false);
    let people = accounts(10, 40);
    let seed = [9u8; 32];
    let seats: Vec<(SeatRef, SeatPublic)> =
        people.iter().map(|p| (p.seat, p.pair.public())).collect();
    let me = w.holders[0].me();
    let whole = build_seed_welcomes(&w.g, 2, &seed, &me, &seats).unwrap();
    let (stepped, ran) = unit_steps(seed_welcomes_in_steps(&w.g, 2, &seed, &me, &seats));
    let stepped = stepped.unwrap();
    assert_eq!((ran.units, ran.most, ran.steps), (40, 1, 41));
    let k = w.holders[0].holder();
    for (p, (a, b)) in people.iter().zip(whole.iter().zip(&stepped)) {
        assert_eq!((a.seat, b.seat), (p.seat, p.seat));
        let open = |x: &SeedWelcomeOut| open_seed_welcome(&w.g, 2, &p.me(), &k, &x.bytes).unwrap();
        assert_eq!(*open(b), *open(a));
        assert_eq!(*open(b), *member_secret(&w.g, 2, &seed, &p.seat));
    }
}

#[test]
fn a_step_stops_at_the_first_unit_past_its_budget_and_the_next_goes_on_from_there() {
    let mut w = World::text(true, false);
    let people = accounts(10, 100);
    let due = w.join_due(&refs(&people));
    // Each unit takes a millisecond of this clock: a step does `budget` units, the last
    // what is left
    let mut units = None;
    for budget in [1u64, 7, 40] {
        let (b, ran) = w.with_holding(0, |hold, cache, w| {
            let js: Vec<&Joiner> = due.joiners.iter().collect();
            let f = join_in_steps(hold, &js, vec![], w.now, cache, None);
            in_steps(f, Duration::from_millis(budget), ticking)
        });
        w.check(&due, w.holders[0].by(), &b.unwrap().commit)
            .unwrap_or_else(|bad| panic!("{bad}"));
        assert_eq!(ran.most, budget, "{ran:?}");
        assert_eq!(ran.steps, ran.units / budget + 1, "{ran:?}");
        assert_eq!(
            *units.get_or_insert(ran.units),
            ran.units,
            "the same units at any budget"
        );
    }
    // On the real clock, a zero or one-microsecond budget: a step a unit (or few), done
    for budget in [Duration::ZERO, Duration::from_micros(1)] {
        let (b, ran) = w.with_holding(0, |hold, cache, w| {
            let js: Vec<&Joiner> = due.joiners.iter().collect();
            in_steps(
                join_in_steps(hold, &js, vec![], w.now, cache, None),
                budget,
                steps::clock_ms,
            )
        });
        let b = b.unwrap();
        w.check(&due, w.holders[0].by(), &b.commit)
            .unwrap_or_else(|bad| panic!("{bad}"));
        assert!(
            ran.steps > b.commit.welcomes.len() as u64,
            "a step for each welcome at least: {ran:?}"
        );
    }
    // A budget no build spends: one step
    let (_, ran) = w.with_holding(0, |hold, cache, w| {
        let js: Vec<&Joiner> = due.joiners.iter().collect();
        let f = join_in_steps(hold, &js, vec![], w.now, cache, None);
        in_steps(f, Duration::MAX, steps::clock_ms)
    });
    assert_eq!(ran.steps, 1);
    assert_eq!(Some(ran.units), units);
}

/// RV r-keyholders:118: a list that gives a seat another X25519 key than the one it was
/// seated with is not the list the keyring names. The digest binds `ser(SX)` in full, so
/// the 8-byte `tag_sx` (about 2^64 / N tries to match) is not what keeps the relay from
/// putting a key of its own into the rows of a re-key.
#[test]
fn a_rekey_refuses_a_list_that_gives_a_seat_another_x25519_key() {
    let mut w = World::text(true, false);
    let people = accounts(10, 5);
    w.join(&refs(&people));
    // The relay serves people[1] with a key of its own; the exit makes its bucket re-key
    // to a keyholder that did not seat it (no row base kept from the Join)
    let theirs = crate::group_key::keys::SeatPair::generate().public();
    w.keys.insert(people[1].seat, theirs);
    w.cache = RowBases::new();
    let due = w.exits(&[people[0].seat], DueKind::Exits);
    let r = w.opening_by(0, &due, true, None, None);
    assert_eq!(
        r.err(),
        Some(BuildError::Key(GkError::Sealed)),
        "the list is refused by its digest, before any row"
    );
}

/// RV q4-q5:748: in a gated group a KeyholdersAdd promotes only a seated candidate
/// (§5.6). The candidate's pair gets the keyring and every post from its promotion on,
/// and a seat there needs a name in `added`, which the relay cannot make; the candidate
/// is the relay's word. A seat leaving in the same commit is no seat.
#[test]
fn a_gated_promotion_of_a_candidate_seated_nowhere_is_refused() {
    let mut w = World::text(true, true);
    w.join(&refs(&accounts(10, 3)));
    let cand = Holder::desktop(9);
    let unseated = w.promote_due(&cand);
    assert_eq!(
        w.opening(&unseated).err(),
        Some(BuildError::Candidate("the candidate is seated nowhere"))
    );
    // Seated by an honest Join, but leaving in the commit that would promote it
    w.join(&[&cand.seat]);
    let leaving = Due {
        candidate: Some(cand.candidate()),
        ..w.exits(&[cand.seat.seat], DueKind::Promote)
    };
    assert_eq!(
        w.opening(&leaving).err(),
        Some(BuildError::Candidate("the candidate is seated nowhere"))
    );
    // Seated and staying: promoted
    let due = w.promote_due(&cand);
    assert!(w.opening(&due).is_ok());
}

#[test]
fn a_whole_run_inside_a_step_never_stops_and_counts_no_unit() {
    let f = async {
        steps::whole(async {
            for _ in 0..10 {
                steps::unit().await;
            }
        });
        for _ in 0..3 {
            steps::unit().await;
        }
        steps::fresh().await;
    };
    let ((), ran) = unit_steps(f);
    assert_eq!((ran.units, ran.steps, ran.most), (3, 4, 1));
    // `fresh` stops a step that did any unit, before what follows it
    let f = async {
        steps::unit().await;
        steps::fresh().await;
    };
    let ((), ran) = in_steps(f, Duration::MAX, steps::clock_ms);
    assert_eq!((ran.units, ran.steps), (1, 2));
    // Outside a step, nothing stops
    steps::whole(async {
        steps::unit().await;
        steps::fresh().await;
    });
}
