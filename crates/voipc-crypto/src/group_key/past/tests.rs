use zeroize::Zeroizing;

use super::*;
use crate::group_key::build::world::*;
use crate::group_key::build::Built;
use crate::group_key::commit::DueKind;
use crate::group_key::ctx::Version;
use crate::group_key::derive::seal;
use crate::group_key::merkle::inclusion_path;
use crate::group_key::welcome::open_seat_welcome;

/// A past epoch of alice's: a Fresh at epoch 2, then a promotion (the
/// keyholder header the device holds) and another Fresh.
struct Case {
    w: World,
    genesis: SignedHeader,
    past: SignedHeader,
    leaf: Leaf,
    path: Path,
    seal: Vec<u8>,
    bk: Zeroizing<[u8; 32]>,
    ck: Zeroizing<[u8; 32]>,
}

fn case() -> Case {
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let alice = Member::account(10);
    let joined = w.join(&[&alice]);
    let at = joined.made[0].bucket.version();
    let (_, bk) = open_seat_welcome(
        &w.g,
        1,
        at,
        &alice.me(),
        &w.holders[0].holder(),
        &joined.commit.welcomes[0].bytes,
    )
    .unwrap();
    let due = w.due(DueKind::Exits);
    let fresh = w.open(&due);
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let i = leaves
        .iter()
        .position(|l| (l.b, l.v) == (at.b, at.v))
        .unwrap();
    let seal = fresh
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (at.b, at.v))
        .unwrap()
        .bytes
        .clone();
    w.promote(Holder::desktop(2));
    let due = w.due(DueKind::Exits);
    w.open(&due);
    Case {
        genesis,
        past: fresh.header.clone(),
        leaf: leaves[i],
        path: inclusion_path(&leaves, i).unwrap(),
        seal,
        bk,
        ck: fresh.ck.clone(),
        w,
    }
}

fn take(
    c: &Case,
    anchor: Option<&SignedHeader>,
    khs: &[SignedHeader],
    past: &SignedHeader,
    seal: &[u8],
) -> Result<PastEpoch, Refusal> {
    let p = PastIn {
        header: past,
        khs,
        leaf: &c.leaf,
        path: &c.path,
        seal,
    };
    take_past(GroupKind::Text, TEXT_ID, anchor, &p, &c.bk)
}

/// `past`'s body signed again, after `edit`, by `ik`.
fn forged(
    past: &SignedHeader,
    ik: &libsignal_protocol::IdentityKeyPair,
    edit: impl FnOnce(&mut super::super::header::HeaderV1),
) -> SignedHeader {
    let mut h = past.header().clone();
    edit(&mut h);
    SignedHeader::sign(h, ik).unwrap()
}

#[test]
fn a_past_header_reached_backward_by_kh_parent_digests_is_taken() {
    let c = case();
    let anchor = c.w.kh.clone();
    assert_eq!(
        anchor.header().kind,
        super::super::header::Kind::KeyholdersAdd
    );
    let khs = [c.genesis.clone()];
    let got = take(&c, Some(&anchor), &khs, &c.past, &c.seal).unwrap();
    assert!(got.anchored);
    assert_eq!(*got.ck, *c.ck);
    assert_eq!((got.epoch.e, got.epoch.d_e), (2, c.past.d()));
    // The anchor's own epoch's set, with no link to walk.
    let own = take(&c, Some(&c.genesis), &[], &c.past, &c.seal).unwrap();
    assert!(own.anchored);
}

#[test]
fn a_walk_from_the_anchor_that_does_not_reach_the_past_epochs_set_is_refused() {
    let c = case();
    let anchor = c.w.kh.clone();
    assert!(matches!(
        take(&c, Some(&anchor), &[], &c.past, &c.seal),
        Err(Refusal::Walk(_))
    ));
    let wrong = [c.past.clone()];
    assert!(matches!(
        take(&c, Some(&anchor), &wrong, &c.past, &c.seal),
        Err(Refusal::Walk(_))
    ));
    assert!(matches!(
        take(&c, Some(&c.past), &[], &c.past, &c.seal),
        Err(Refusal::Walk("the anchor is no keyholder header"))
    ));
    // A header the walk's set never signed, even one whose seal opens.
    let outsider = Holder::desktop(9);
    let forged = forged(&c.past, &outsider.ik, |h| h.signer = outsider.m);
    let resealed = seal(
        &c.w.g,
        &crate::group_key::ctx::Epoch {
            e: 2,
            d_e: forged.d(),
        },
        Version {
            b: c.leaf.b,
            v: c.leaf.v,
        },
        &c.bk,
        &c.ck,
    );
    assert_eq!(
        take(
            &c,
            Some(&anchor),
            std::slice::from_ref(&c.genesis),
            &forged,
            &resealed
        )
        .err(),
        Some(Refusal::NotKeyholder)
    );
}

#[test]
fn a_past_header_with_no_anchor_is_taken_only_when_its_seal_opens_and_confirm_passes() {
    let c = case();
    // A fresh device never met the signer: the binding alone takes it.
    let got = take(&c, None, &[], &c.past, &c.seal).unwrap();
    assert!(!got.anchored);
    assert_eq!(*got.ck, *c.ck);
    // An anchor of another generation is no anchor.
    let elsewhere = World::text(true, false);
    let got = take(&c, Some(&elsewhere.kh), &[], &c.past, &c.seal).unwrap();
    assert!(!got.anchored);
    // An unseen signer's header with the genuine seal: it names another
    // `D_e`, so it does not open.
    let outsider = Holder::desktop(9);
    let forged = forged(&c.past, &outsider.ik, |h| h.signer = outsider.m);
    assert_eq!(
        take(&c, None, &[], &forged, &c.seal).err(),
        Some(Refusal::Confirm)
    );
    // A seal under another bucket key does not open either.
    let other = Zeroizing::new([5u8; 32]);
    let p = PastIn {
        header: &c.past,
        khs: &[],
        leaf: &c.leaf,
        path: &c.path,
        seal: &c.seal,
    };
    assert_eq!(
        take_past(GroupKind::Text, TEXT_ID, None, &p, &other).err(),
        Some(Refusal::Confirm)
    );
}

#[test]
fn a_past_epoch_whose_set_is_newer_than_the_anchor_is_taken_on_the_binding_alone() {
    // The device's floor stayed at the Genesis; it reads a kept epoch
    // after a promotion it never took.
    let mut c = case();
    let alice_leaf = c.leaf;
    let add = c.w.kh.clone();
    assert_eq!(add.header().kind, super::super::header::Kind::KeyholdersAdd);
    let fresh = c.w.head.clone();
    let leaves: Vec<Leaf> = c.w.leaves.iter().map(|l| l.leaf).collect();
    let i = leaves.iter().position(|l| l.b == alice_leaf.b).unwrap();
    let ring_bk =
        c.w.ring
            .buckets
            .iter()
            .find(|k| k.b == alice_leaf.b)
            .unwrap();
    let built_seal = seal(
        &c.w.g,
        &crate::group_key::ctx::Epoch {
            e: fresh.header().epoch,
            d_e: fresh.d(),
        },
        ring_bk.version(),
        &ring_bk.bk,
        c.w.ring.ck(),
    );
    c.leaf = leaves[i];
    c.path = inclusion_path(&leaves, i).unwrap();
    c.bk = ring_bk.bk.clone();
    let khs = [add.clone()];
    let got = take(&c, Some(&c.genesis), &khs, &fresh, &built_seal).unwrap();
    assert!(!got.anchored, "no backward walk reaches the newer set");
    assert_eq!(*got.ck, *c.w.ring.ck());
    // An anchor at or after that set still walks.
    let got = take(&c, Some(&add), &[], &fresh, &built_seal).unwrap();
    assert!(got.anchored);
    // And the binding still holds: a seal under another key is refused.
    let other = Zeroizing::new([5u8; 32]);
    let p = PastIn {
        header: &fresh,
        khs: &khs,
        leaf: &c.leaf,
        path: &c.path,
        seal: &built_seal,
    };
    assert_eq!(
        take_past(GroupKind::Text, TEXT_ID, Some(&c.genesis), &p, &other).err(),
        Some(Refusal::Confirm)
    );
}

#[test]
fn a_past_header_whose_confirm_fails_is_refused() {
    let c = case();
    let k = &c.w.holders[0];
    let forged = forged(&c.past, &k.ik, |h| h.confirm = [7; 32]);
    let resealed = seal(
        &c.w.g,
        &crate::group_key::ctx::Epoch {
            e: 2,
            d_e: forged.d(),
        },
        Version {
            b: c.leaf.b,
            v: c.leaf.v,
        },
        &c.bk,
        &c.ck,
    );
    assert_eq!(
        take(&c, None, &[], &forged, &resealed).err(),
        Some(Refusal::Confirm)
    );
    let anchor = c.w.kh.clone();
    assert_eq!(
        take(
            &c,
            Some(&anchor),
            std::slice::from_ref(&c.genesis),
            &forged,
            &resealed
        )
        .err(),
        Some(Refusal::Confirm),
        "signed by the set, but its CK is not the one it names"
    );
}

#[test]
fn a_past_join_header_without_its_opening_or_a_leaf_outside_its_root_is_refused() {
    let mut c = case();
    let join = c.w.join(&[&Member::account(40)]).header;
    assert_eq!(
        take(&c, None, &[], &join, &c.seal).err(),
        Some(Refusal::Chain(
            "a past Join header comes with its epoch's opening"
        ))
    );
    c.leaf.seats += 1;
    assert_eq!(
        take(&c, None, &[], &c.past, &c.seal).err(),
        Some(Refusal::Chain(
            "the leaf is not in the header's bucket root"
        ))
    );
    let p = PastIn {
        header: &c.past,
        khs: &[],
        leaf: &c.leaf,
        path: &c.path,
        seal: &c.seal,
    };
    assert_eq!(
        take_past(GroupKind::Voice, TEXT_ID, None, &p, &c.bk).err(),
        Some(Refusal::WrongGroup)
    );
}

// ── Seats a Join added (T1e A, §5.10 "from its seat at epoch e") ──────

/// One reader's seat then: its leaf with a path in the header it is
/// taken at, its version's seal, and its `BK` from its welcome.
struct Seat {
    leaf: Leaf,
    path: Path,
    seal: Vec<u8>,
    bk: Zeroizing<[u8; 32]>,
}

/// Epoch 1 opened by the Genesis, alice seated by its one Join; epoch 2
/// opened by a Fresh (which sets no keyholders: its set is the
/// Genesis's), then bob seated by its first Join and carol by its
/// second, its last. Then a promotion (a keyholder header a device may
/// hold after) and a Join in epoch 3.
struct JoinCase {
    w: World,
    genesis: SignedHeader,
    /// Epoch 1's Join, alice's.
    old_join: SignedHeader,
    alice: Seat,
    /// Alice's version at epoch 2's opening, sealed by it.
    alice_open: Seat,
    opening: SignedHeader,
    first: SignedHeader,
    last: SignedHeader,
    bob: Seat,
    carol: Seat,
    /// Bob's leaf with its path in his own Join's root.
    bob_at_first: Path,
    ck: Zeroizing<[u8; 32]>,
    /// Epoch 3's first Join, after the promotion.
    next_join: SignedHeader,
}

fn seat_of(w: &World, m: &Member, built: &Built, leaves: &[Leaf]) -> Seat {
    let x = built
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == m.seat)
        .unwrap();
    let at = Version { b: x.b, v: x.v };
    let (_, bk) =
        open_seat_welcome(&w.g, x.s, at, &m.me(), &w.holders[0].holder(), &x.bytes).unwrap();
    let i = leaves
        .iter()
        .position(|l| (l.b, l.v) == (at.b, at.v))
        .unwrap();
    let seal = built
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (at.b, at.v))
        .unwrap()
        .bytes
        .clone();
    Seat {
        leaf: leaves[i],
        path: inclusion_path(leaves, i).unwrap(),
        seal,
        bk,
    }
}

fn join_case() -> JoinCase {
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let alice = Member::account(10);
    let a = w.join(&[&alice]);
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let alice_seat = seat_of(&w, &alice, &a, &leaves);
    let due = w.due(DueKind::Exits);
    let fresh = w.open(&due);
    assert_eq!(
        fresh.header.header().kind,
        super::super::header::Kind::Fresh
    );
    let at_open: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let i = at_open
        .iter()
        .position(|l| (l.b, l.v) == (alice_seat.leaf.b, alice_seat.leaf.v))
        .expect("alice's version stays at the Fresh");
    let alice_open = Seat {
        leaf: at_open[i],
        path: inclusion_path(&at_open, i).unwrap(),
        seal: fresh
            .commit
            .seals
            .iter()
            .find(|s| (s.b, s.v) == (at_open[i].b, at_open[i].v))
            .unwrap()
            .bytes
            .clone(),
        bk: alice_seat.bk.clone(),
    };
    let bob = Member::account(11);
    let b = w.join(&[&bob]);
    let at_first: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let carol = Member::account(12);
    let c = w.join(&[&carol]);
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let bob_seat = seat_of(&w, &bob, &b, &leaves);
    let carol_seat = seat_of(&w, &carol, &c, &leaves);
    let i = at_first
        .iter()
        .position(|l| l.b == bob_seat.leaf.b)
        .unwrap();
    let bob_at_first = inclusion_path(&at_first, i).unwrap();
    assert_eq!((c.header.header().epoch, c.header.header().join), (2, 2));
    w.promote(Holder::desktop(2));
    let next_join = w.join(&[&Member::account(13)]).header;
    assert_eq!(next_join.header().epoch, 3);
    JoinCase {
        genesis,
        old_join: a.header.clone(),
        alice: alice_seat,
        alice_open,
        opening: fresh.header.clone(),
        first: b.header.clone(),
        last: c.header.clone(),
        bob: bob_seat,
        carol: carol_seat,
        bob_at_first,
        ck: c.ck.clone(),
        next_join,
        w,
    }
}

#[allow(clippy::too_many_arguments)]
fn take_at(
    anchor: Option<&SignedHeader>,
    khs: &[SignedHeader],
    header: &SignedHeader,
    opening: Option<&SignedHeader>,
    seat: &Seat,
    path: &Path,
    seal: &[u8],
) -> Result<PastEpoch, Refusal> {
    let p = PastIn {
        header,
        khs,
        leaf: &seat.leaf,
        path,
        seal,
    };
    take_past_at(
        GroupKind::Text,
        TEXT_ID,
        anchor,
        &p,
        opening,
        PastBk::Own(&seat.bk),
    )
}

/// Takes `seat` at `header` with `opening`, its own seal and path.
fn take_seat(
    anchor: Option<&SignedHeader>,
    khs: &[SignedHeader],
    header: &SignedHeader,
    opening: Option<&SignedHeader>,
    seat: &Seat,
) -> Result<PastEpoch, Refusal> {
    take_at(anchor, khs, header, opening, seat, &seat.path, &seat.seal)
}

#[test]
fn a_seat_a_join_added_takes_its_epochs_key_at_a_join_with_the_epochs_opening() {
    let c = join_case();
    let gen = std::slice::from_ref(&c.genesis);
    for seat in [&c.carol, &c.bob] {
        // On the binding alone: the set the Fresh names comes along
        let got = take_seat(None, gen, &c.last, Some(&c.opening), seat).unwrap();
        assert!(!got.anchored);
        assert_eq!(*got.ck, *c.ck);
        assert_eq!((got.epoch.e, got.epoch.d_e), (2, c.opening.d()));
        // Walked back from a keyholder header after the epoch
        let got = take_seat(Some(&c.w.kh), gen, &c.last, Some(&c.opening), seat).unwrap();
        assert!(got.anchored);
        assert_eq!(*got.ck, *c.ck);
        // Anchored at the epoch's own set, no link to walk
        let got = take_seat(Some(&c.genesis), &[], &c.last, Some(&c.opening), seat).unwrap();
        assert!(got.anchored);
        assert_eq!((got.epoch.e, got.epoch.d_e), (2, c.opening.d()));
    }
    // Bob at the Join that seated him, too
    let got = take_at(
        None,
        gen,
        &c.first,
        Some(&c.opening),
        &c.bob,
        &c.bob_at_first,
        &c.bob.seal,
    )
    .unwrap();
    assert_eq!(*got.ck, *c.ck);
    // Under an opening that sets keyholders (the Genesis), nothing more comes
    let got = take_seat(None, &[], &c.old_join, Some(&c.genesis), &c.alice).unwrap();
    assert_eq!((got.epoch.e, got.epoch.d_e), (1, c.genesis.d()));
}

/// A seat the opening sealed to reads the epoch at the opening, as before,
/// though Joins followed it.
#[test]
fn a_seat_at_the_opening_still_takes_the_epoch_there_after_joins_followed() {
    let c = join_case();
    for anchor in [None, Some(&c.genesis), Some(&c.w.kh)] {
        let khs = match anchor {
            Some(a) if a.d() != c.genesis.d() => std::slice::from_ref(&c.genesis),
            _ => &[],
        };
        let p = PastIn {
            header: &c.opening,
            khs,
            leaf: &c.alice_open.leaf,
            path: &c.alice_open.path,
            seal: &c.alice_open.seal,
        };
        let got = take_past(GroupKind::Text, TEXT_ID, anchor, &p, &c.alice_open.bk).unwrap();
        assert_eq!(got.anchored, anchor.is_some());
        assert_eq!(*got.ck, *c.ck);
        assert_eq!((got.epoch.e, got.epoch.d_e), (2, c.opening.d()));
    }
}

/// The hostile relay of the past path: a Join of another epoch, a Join
/// whose set or signer is not the epoch's, a keyholder's Join moved to
/// another epoch, an opening that is not the Join's: none gives a key.
#[test]
fn a_forged_or_out_of_epoch_join_header_is_refused() {
    let c = join_case();
    let gen = std::slice::from_ref(&c.genesis);
    let k = &c.w.holders[0];
    let both = |header: &SignedHeader, opening: Option<&SignedHeader>| {
        let alone = take_seat(None, gen, header, opening, &c.carol).err();
        let walked = take_seat(Some(&c.w.kh), gen, header, opening, &c.carol).err();
        (alone, walked)
    };
    // Joins of the epochs before and after, with epoch 2's opening
    for other in [&c.old_join, &c.next_join] {
        let named = Some(Refusal::Chain("a Join names its epoch's opening"));
        assert_eq!(both(other, Some(&c.opening)), (named.clone(), named));
    }
    // Epoch 2's last Join with another epoch's opening, or a Join as the opening
    let (a, _) = both(&c.last, Some(&c.genesis));
    assert_eq!(a, Some(Refusal::Chain("a Join names its epoch's opening")));
    let (a, w) = both(&c.last, Some(&c.first));
    assert_eq!(
        a,
        Some(Refusal::Chain(
            "the opening a Join comes with opens no epoch"
        ))
    );
    assert_eq!(a, w);
    // No opening, or an opening with an opening
    assert_eq!(
        both(&c.last, None).0,
        Some(Refusal::Chain(
            "a past Join header comes with its epoch's opening"
        ))
    );
    assert_eq!(
        take_seat(None, gen, &c.opening, Some(&c.genesis), &c.carol).err(),
        Some(Refusal::Chain(
            "an opening header comes with no other opening"
        ))
    );
    // Signed by someone outside the epoch's set, as itself or as the keyholder
    let outsider = Holder::desktop(9);
    let as_outsider = forged(&c.last, &outsider.ik, |h| h.signer = outsider.m);
    assert_eq!(
        both(&as_outsider, Some(&c.opening)),
        (Some(Refusal::NotKeyholder), Some(Refusal::NotKeyholder))
    );
    let as_keyholder = forged(&c.last, &outsider.ik, |_| {});
    assert_eq!(
        both(&as_keyholder, Some(&c.opening)),
        (Some(Refusal::Signature), Some(Refusal::Signature))
    );
    // On the binding alone, the set the opening names must come, and be that one
    assert_eq!(
        take_seat(None, &[], &c.last, Some(&c.opening), &c.carol).err(),
        Some(Refusal::Walk(
            "the keyholder header the opening names did not come"
        ))
    );
    assert_eq!(
        take_seat(
            None,
            std::slice::from_ref(&c.w.kh),
            &c.last,
            Some(&c.opening),
            &c.carol
        )
        .err(),
        Some(Refusal::Walk(
            "the keyholder header the opening names did not come"
        ))
    );
    // A Join on another set than its opening's
    let other_set = forged(&c.last, &k.ik, |h| h.kh_parent = c.w.kh.d());
    assert_eq!(
        both(&other_set, Some(&c.opening)).0,
        Some(Refusal::Chain(
            "a Join stands on its opening's keyholder set"
        ))
    );
    // Seeds a Join never changes
    let seeds = forged(&c.last, &k.ik, |h| h.seed += 1);
    assert_eq!(
        both(&seeds, Some(&c.opening)).0,
        Some(Refusal::Chain("the seed does not follow"))
    );
    // The epoch's own keyholder moves its Join to epoch 1, under epoch 1's opening:
    // every link holds, and the seal (which names epoch 2 and its opening) does not open
    let moved = forged(&c.last, &k.ik, |h| {
        h.epoch = 1;
        h.epoch_parent = c.genesis.d();
    });
    assert_eq!(
        take_seat(None, &[], &moved, Some(&c.genesis), &c.carol).err(),
        Some(Refusal::Confirm)
    );
    // A confirm that is not the key's
    let confirm = forged(&c.last, &k.ik, |h| h.confirm = [7; 32]);
    assert_eq!(
        both(&confirm, Some(&c.opening)),
        (Some(Refusal::Confirm), Some(Refusal::Confirm))
    );
    // A Join before the seat's own does not hold its leaf
    assert_eq!(
        take_seat(None, gen, &c.first, Some(&c.opening), &c.carol).err(),
        Some(Refusal::Chain(
            "the leaf is not in the header's bucket root"
        ))
    );
    // Another seat's seal
    assert_eq!(
        take_at(
            None,
            gen,
            &c.last,
            Some(&c.opening),
            &c.carol,
            &c.carol.path,
            &c.bob.seal
        )
        .err(),
        Some(Refusal::Confirm)
    );
    // A Join and an opening of another generation
    let mut elsewhere = World::text(true, false);
    let other_gen = elsewhere.join(&[&Member::account(14)]).header;
    assert_eq!(
        both(&other_gen, Some(&c.opening)).0,
        Some(Refusal::Chain(
            "a Join and its opening are of one group and generation"
        ))
    );
}

/// J8K review: on the binding alone the seal binds the header only under a
/// `BK` the relay could not choose. A key that came on a sender the relay
/// named (`PastBk::Relayed`) is refused there, at an opening or a Join, and
/// taken where the walk from an anchor reaches the header; `anchors` says
/// which, as `take_past_at` decides it.
#[test]
fn a_bk_the_relay_could_have_chosen_is_taken_only_where_an_anchor_reaches_the_header() {
    let refused = Some(Refusal::Walk(
        "no anchor reaches the past epoch, and its BK is not the device's own",
    ));
    let c = case();
    let elsewhere = World::text(true, false);
    let gen = std::slice::from_ref(&c.genesis);
    let opening = |anchor, khs: &[SignedHeader], bk| {
        let p = PastIn {
            header: &c.past,
            khs,
            leaf: &c.leaf,
            path: &c.path,
            seal: &c.seal,
        };
        take_past_at(GroupKind::Text, TEXT_ID, anchor, &p, None, bk)
    };
    let relayed = PastBk::Relayed(&c.bk);
    assert_eq!(opening(None, &[], relayed).err(), refused);
    assert_eq!(
        opening(Some(&elsewhere.kh), &[], relayed).err(),
        refused,
        "an anchor of another generation"
    );
    let got = opening(Some(&c.w.kh), gen, relayed).unwrap();
    assert!(got.anchored);
    assert_eq!(*got.ck, *c.ck);
    assert!(!opening(None, &[], PastBk::Own(&c.bk)).unwrap().anchored);
    assert!(!anchors(None, &c.past, None));
    assert!(!anchors(Some(&elsewhere.kh), &c.past, None));
    assert!(anchors(Some(&c.w.kh), &c.past, None));
    // A Join, with the set its opening names
    let j = join_case();
    let gen = std::slice::from_ref(&j.genesis);
    let join = |anchor, bk| {
        let p = PastIn {
            header: &j.last,
            khs: gen,
            leaf: &j.carol.leaf,
            path: &j.carol.path,
            seal: &j.carol.seal,
        };
        take_past_at(GroupKind::Text, TEXT_ID, anchor, &p, Some(&j.opening), bk)
    };
    let relayed = PastBk::Relayed(&j.carol.bk);
    assert_eq!(join(None, relayed).err(), refused);
    let got = join(Some(&j.w.kh), relayed).unwrap();
    assert!(got.anchored);
    assert_eq!(*got.ck, *j.ck);
    assert!(!anchors(None, &j.last, Some(&j.opening)));
    assert!(
        !anchors(Some(&j.w.kh), &j.last, None),
        "a Join with no opening"
    );
    assert!(anchors(Some(&j.w.kh), &j.last, Some(&j.opening)));
}
