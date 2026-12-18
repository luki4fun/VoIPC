use libsignal_protocol::IdentityKeyPair;
use voipc_protocol::gk;
use voipc_protocol::messages::{ClientMessage, ServerMessage};

use super::super::{
    seat_keys, GkCtx, GkStart, GkTrack, GroupKeying, MemoryPins, PastEpoch, Platform, VaultFloor,
};
use crate::group_key::build::world::{World, T0, TEXT_ID};
use crate::group_key::build::Built;
use crate::group_key::commit::{Due, DueKind, Joiner};
use crate::group_key::{
    history_row, inclusion_path, open_seat_welcome, seed_welcome, self_row, Endorsement, GroupKind,
    HistoryEntry, Leaf, Me, MemberId, Origin, RowBase, SeatKeys, SeatRef, SignedHeader, Them,
    Version,
};
use crate::stores::SignalStores;

const RUN: [u8; 16] = [0x11; 16];
const A: [u8; 16] = [7; 16];

fn header_in(h: &SignedHeader) -> gk::HeaderIn {
    gk::HeaderIn {
        body: h.body().to_vec(),
        sig: h.sig().to_vec(),
    }
}

/// A device of account `A` on a fresh connection, in the stored text group, that has
/// taken no header of it.
struct Device {
    keying: GroupKeying,
    st: SignalStores,
    pins: MemoryPins,
}

impl Device {
    fn new(ik: IdentityKeyPair, keys: SeatKeys) -> Device {
        let mut keying = GroupKeying::default();
        let _ = keying.start(GkStart {
            on: true,
            run: RUN,
            relay_clock: T0,
            platform: Platform::Desktop,
            help_hold_keys: false,
            user_id: 20,
            identity: ik,
            account: Some(A),
            seat_keys: Some(keys),
            local: None,
            visible: true,
        });
        let t = GkTrack {
            channel_id: 1,
            group: TEXT_ID.into(),
            kind: GroupKind::Text,
            anonymous: false,
            hide_members: false,
            viewer_admin: false,
            keeps_history: true,
        };
        let _ = keying.track(t, VaultFloor::None);
        Device {
            keying,
            st: SignalStores::new(&ik, 20),
            pins: MemoryPins::default(),
        }
    }

    fn take(&mut self, piece: gk::InPiece) -> super::GkOut {
        self.frame(ServerMessage::EpochIn {
            group: TEXT_ID.into(),
            part: 0,
            last: true,
            piece: Box::new(piece),
        })
    }

    fn not_stored(&mut self) -> super::GkOut {
        self.frame(ServerMessage::EpochRefused {
            group: TEXT_ID.into(),
            what: gk::refused_what::FETCH,
            why: gk::refused_why::NOT_STORED,
            detail: String::new(),
        })
    }

    fn rate(&mut self) -> super::GkOut {
        self.frame(ServerMessage::EpochRefused {
            group: TEXT_ID.into(),
            what: gk::refused_what::FETCH,
            why: gk::refused_why::RATE,
            detail: String::new(),
        })
    }

    fn frame(&mut self, msg: ServerMessage) -> super::GkOut {
        let c = GkCtx {
            pins: &mut self.pins,
            now: T0 * 1000,
        };
        self.keying.frame(&mut self.st, &msg, c)
    }

    fn tick(&mut self, now: u64) -> super::GkOut {
        let c = GkCtx {
            pins: &mut self.pins,
            now,
        };
        self.keying.tick(&mut self.st, c)
    }
}

/// Whether `out` sends a live fetch (no `at`).
fn live_fetch(out: &super::GkOut) -> bool {
    out.send
        .iter()
        .any(|m| matches!(m, ClientMessage::EpochFetch { at, .. } if at.is_empty()))
}

/// The account's seat (`A`, its seat keys) and another account's, joined in one Join;
/// then the other leaves, so the next opening re-keys their bucket by a row to ours.
struct Case {
    w: World,
    ik: IdentityKeyPair,
    seat: SeatRef,
    joined: Built,
    past: Built,
}

fn joiner(ik: &IdentityKeyPair, a: [u8; 16], keys: &SeatKeys) -> Joiner {
    let public = keys.pair.public();
    let m = MemberId::Account(a);
    Joiner {
        seat: public.seat(m),
        ik: ik.public_key().public_key_bytes().try_into().unwrap(),
        endorsement: Endorsement::sign(ik, Origin::VaultSeat, m, keys.n, keys.made, &public)
            .unwrap(),
        keys: public,
        returning: false,
    }
}

fn case(keys: &SeatKeys) -> Case {
    let mut w = World::text(true, false);
    let ik = IdentityKeyPair::generate(&mut crate::rng());
    let other_ik = IdentityKeyPair::generate(&mut crate::rng());
    let other_keys = SeatKeys::generate(1, T0);
    let mine = joiner(&ik, A, keys);
    let other = joiner(&other_ik, [8; 16], &other_keys);
    let (seat, gone) = (mine.seat, other.seat);
    let due = Due {
        joiners: vec![mine, other],
        ..w.due(DueKind::Join)
    };
    let joined = w.build_join(&due, None).unwrap();
    w.step(&due, &joined);
    let due = w.exits(&[gone], DueKind::Exits);
    let past = w.open(&due);
    Case {
        w,
        ik,
        seat,
        joined,
        past,
    }
}

/// `s_m` of our seat from its welcome, with the seed.
fn s_m(c: &Case, keys: &SeatKeys) -> (u32, zeroize::Zeroizing<[u8; 32]>) {
    let x = c
        .joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == c.seat)
        .unwrap();
    let me = Me {
        m: MemberId::Account(A),
        keys: &keys.pair,
    };
    let at = Version { b: x.b, v: x.v };
    let from = c.w.holders[0].holder();
    let (s_m, _) = open_seat_welcome(&c.w.g, x.s, at, &me, &from, &x.bytes).unwrap();
    (x.s, s_m)
}

/// What the relay sends for the past epoch: its opening header, our leaf then with its
/// path, the seal, and the row to our seat's version (no anchor: a fresh device).
fn answer(c: &Case, rows: Vec<gk::SelfRowIn>) -> gk::InPiece {
    let leaves: Vec<Leaf> = c.w.leaves.iter().map(|l| l.leaf).collect();
    let i =
        c.w.leaves
            .iter()
            .position(|l| l.seats.contains(&c.seat))
            .unwrap();
    let leaf = leaves[i];
    let r = c
        .past
        .commit
        .rows
        .iter()
        .find(|r| (r.b, r.v) == (leaf.b, leaf.v))
        .expect("our bucket is re-keyed by a row");
    let at = c.w.leaves[i]
        .seats
        .iter()
        .position(|x| *x == c.seat)
        .unwrap();
    let (row, s) = r.row(at).unwrap();
    let seal = c
        .past
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (leaf.b, leaf.v))
        .unwrap();
    gk::InPiece {
        head: Some(gk::WalkLinkIn {
            header: header_in(&c.past.header),
            parent: None,
        }),
        leaf: Some(leaf.into()),
        path: Some(inclusion_path(&leaves, i).unwrap().try_into().unwrap()),
        seal: Some(seal.bytes.clone()),
        seat: Some(gk::SeatKeying {
            b: r.b,
            base_v: r.v,
            s: s as u32,
            from: c.w.holders[0].by().into(),
            welcome: None,
            row: Some(row.to_vec()),
            ratchets: vec![],
        }),
        self_rows: rows,
        past: Some(gk::EpochRef {
            gen: c.w.g.gen(),
            epoch: c.past.header.header().epoch,
        }),
        ..Default::default()
    }
}

fn self_row_of(c: &Case, seat: &SeatRef, s: u32, kind: u8, sealed: Vec<u8>) -> gk::SelfRowIn {
    gk::SelfRowIn {
        group: TEXT_ID.into(),
        gen: c.w.g.gen(),
        seed: s,
        sk: seat.tag_sk,
        sx: seat.tag_sx,
        kind,
        sealed,
    }
}

fn asked(out: &super::GkOut) -> Vec<gk::EpochRef> {
    out.send
        .iter()
        .flat_map(|m| match m {
            ClientMessage::EpochFetch { at, .. } => at.clone(),
            _ => Vec::new(),
        })
        .collect()
}

/// Part 4, open choice 22: a device that took no header of the group reads a past epoch:
/// asked by `at`, taken on the binding alone, from its row to our seat opened by the
/// account's self-row; then handed over, and the floor never moved for it.
#[test]
fn a_past_epoch_is_asked_then_taken_by_its_row_and_self_row_and_handed_over() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Asked
    ));
    let out = d.keying.past_asks();
    assert_eq!(asked(&out), vec![gk::EpochRef { gen, epoch: e }]);
    assert!(asked(&d.keying.past_asks()).is_empty(), "asked once");
    let row = self_row(&c.w.g, s, &c.seat, keys.self_key(), &s_m);
    let rows = vec![self_row_of(&c, &c.seat, s, gk::self_row::SELF_ROW, row)];
    let out = d.take(answer(&c, rows));
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    let PastEpoch::Ready(k) = d.keying.past_epoch(TEXT_ID, gen, e) else {
        panic!("taken");
    };
    assert_eq!((*k.ck, k.d_e), (*c.past.ck, c.past.header.d()));
    assert!(d.keying.current_epoch(TEXT_ID).is_none(), "no head for it");
}

/// §5.11, §3.11: after a rotation and once the old keys are gone, the history row the
/// rotation wrote under the new self key opens the rows made to the old seat.
#[test]
fn a_history_row_opens_a_row_to_the_old_seat_once_its_keys_are_gone() {
    let old = SeatKeys::generate(1, T0);
    let c = case(&old);
    let (s, s_m) = s_m(&c, &old);
    let me_old = Me {
        m: MemberId::Account(A),
        keys: &old.pair,
    };
    let from = c.w.holders[0].holder();
    let rb = RowBase::member_side(&c.w.g, s, &me_old, &from, &s_m).unwrap();
    let mut new = seat_keys::copy(&old).rotate(T0 + 60).unwrap();
    new.drop_old();
    let entries = [HistoryEntry {
        k: from.id(),
        rb: zeroize::Zeroizing::new(*rb.secret()),
    }];
    let sealed = history_row(&c.w.g, s, &c.seat, new.self_key(), &entries);
    let rows = vec![self_row_of(
        &c,
        &c.seat,
        s,
        gk::self_row::HISTORY_ROW,
        sealed,
    )];
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, new);
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    let out = d.take(answer(&c, rows));
    assert_eq!(out.past_ready.len(), 1);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Ready(_)
    ));
}

/// R1b sends the seed welcome with a row to our seat after a seed roll: where the walk
/// from the device's anchor reaches the epoch, the row opens by it with no self-row, and
/// does not without it. On the binding alone it does not: the relay names the seed
/// welcome's maker (J8K review), so only a self-row's `s_m` is our own there.
#[test]
fn a_row_opens_by_the_seed_welcome_its_answer_carries_where_an_anchor_reaches_the_epoch() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let holder = &c.w.holders[0];
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let bytes = seed_welcome(&c.w.g, s, &holder.me(), &to, &s_m).unwrap();
    assert_eq!(c.past.header.kh(), c.w.kh.d(), "the set the device holds");
    let read = |p: gk::InPiece, anchored: bool| {
        let mut d = Device::new(c.ik, seat_keys::copy(&keys));
        if anchored {
            // A floor at the past epoch's opening, with the keyholder header it names
            let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
            m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
            m.kh = Some(c.w.kh.clone());
        }
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        let ready = d.take(p).past_ready.len();
        let got = matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Ready(_));
        (ready, got)
    };
    // The control: a row and no s_m anywhere in the answer. The epoch is left unanswered
    // (its account's sync asks again: the secret may come in a new Join's welcome, dive
    // 3 F2), and no key is taken
    assert_eq!(
        read(answer(&c, Vec::new()), true),
        (0, false),
        "the control: no s_m, no key, and the epoch still asked"
    );
    let read = |p: gk::InPiece, anchored: bool| {
        let (ready, got) = read(p, anchored);
        assert_eq!(ready, 1);
        got
    };
    let mut p = answer(&c, Vec::new());
    p.seed_welcome = Some(gk::SeedWelcomeIn {
        s,
        from: holder.by().into(),
        bytes,
    });
    assert!(read(p.clone(), true));
    // On the binding alone, no seed welcome. Sent with no anchor, the epoch is left
    // unanswered: the sync's next try may go with one (fix review P3-R1)
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    assert!(
        d.take(p).past_ready.is_empty(),
        "on the binding alone, no seed welcome: the epoch waits for an anchor"
    );
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Asked
    ));
}

/// dive 3 P3: a kept read that opened our row by a seed welcome's `s_m`, anchored and from
/// a maker of the epoch's keyholder set, writes the self-row for that `s_m`, once a run: a
/// seat-key rotation's history rows come from self-rows (§5.11 step 2), and the seed welcome
/// opens only with the old KEM key, so without it the read lasts until the rotation. A row
/// from a pair outside the set opens to the true `BK` too (a bucket-mate holds `BK`, the
/// relay names the maker and makes its seed welcome, under an `s_m` they chose): it is read,
/// but writes no self-row.
#[test]
fn a_kept_row_opened_by_a_seed_welcome_writes_its_self_row_only_from_a_maker_of_the_set() {
    use crate::group_key::build::world::Holder;
    use crate::group_key::open_self_row;
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let holder = &c.w.holders[0];
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let read = |p: gk::InPiece| {
        let mut d = Device::new(c.ik, seat_keys::copy(&keys));
        let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
        m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
        m.kh = Some(c.w.kh.clone());
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        let mut out = d.take(p.clone());
        // The same epoch answered again (a second ask) writes it no second time
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        out.self_rows.extend(d.take(p).self_rows);
        let got = matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Ready(_));
        (got, out.self_rows)
    };
    let mut p = answer(&c, Vec::new());
    p.seed_welcome = Some(gk::SeedWelcomeIn {
        s,
        from: holder.by().into(),
        bytes: seed_welcome(&c.w.g, s, &holder.me(), &to, &s_m).unwrap(),
    });
    let (got, rows) = read(p.clone());
    assert!(got, "read by the seed welcome");
    assert_eq!(rows.len(), 1, "one self-row: {rows:?}");
    let r = &rows[0];
    assert_eq!(
        (r.kind, r.gen, r.seed, r.sk, r.sx),
        (gk::self_row::SELF_ROW, gen, s, c.seat.tag_sk, c.seat.tag_sx)
    );
    let kept = open_self_row(&c.w.g, s, &c.seat, keys.self_key(), &r.sealed).unwrap();
    assert_eq!(*kept, *s_m, "it keeps the seed welcome's s_m");

    // A pair outside the set, named the maker, with a row to our seat under its own s_m
    let k = p.seat.as_ref().unwrap();
    let at = Version {
        b: k.b,
        v: k.base_v,
    };
    let me = Me {
        m: MemberId::Account(A),
        keys: &keys.pair,
    };
    let bk = RowBase::member_side(&c.w.g, s, &me, &holder.holder(), &s_m)
        .unwrap()
        .open_row(at, k.row.as_ref().unwrap())
        .unwrap();
    let rogue = Holder::conn(99);
    let chosen = zeroize::Zeroizing::new([9u8; 32]);
    let rb = RowBase::keyholder_side(&c.w.g, s, &rogue.me(), &to, &chosen).unwrap();
    let mut q = p.clone();
    let k = q.seat.as_mut().unwrap();
    k.from = rogue.by().into();
    k.row = Some(rb.row(at, &bk));
    q.seed_welcome = Some(gk::SeedWelcomeIn {
        s,
        from: rogue.by().into(),
        bytes: seed_welcome(&c.w.g, s, &rogue.me(), &to, &chosen).unwrap(),
    });
    let (got, rows) = read(q);
    assert!(got, "the row opens to the true BK: the epoch is read");
    assert!(rows.is_empty(), "but its s_m is no self-row: {rows:?}");
}

/// Fix review P3-R1: a kept read writes a self-row only under a seed no higher than the
/// epoch's (§3.11, as the live path refuses `sk.s > hd.seed`). A keyholder of the epoch's
/// set (with the relay, which names the seed) makes its row and seed welcome under a seed
/// it never held, above the head, with an `s_m` of its choosing: the row opens to the true
/// `BK`, so the epoch is read, but no self-row is written. Under the epoch's own seed (the
/// control) the same maker's chosen `s_m` is written: the seed bound is what refuses it.
#[test]
fn a_kept_read_writes_no_self_row_under_a_seed_above_the_epochs() {
    use crate::group_key::open_self_row;
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    assert_eq!(c.past.header.header().seed, s, "harness: the epoch's seed");
    let holder = &c.w.holders[0];
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let read = |p: gk::InPiece| {
        let mut d = Device::new(c.ik, seat_keys::copy(&keys));
        let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
        m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
        m.kh = Some(c.w.kh.clone());
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        let out = d.take(p);
        let got = matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Ready(_));
        (got, out.self_rows)
    };
    let p = answer(&c, Vec::new());
    let k = p.seat.as_ref().unwrap();
    let at = Version {
        b: k.b,
        v: k.base_v,
    };
    let me = Me {
        m: MemberId::Account(A),
        keys: &keys.pair,
    };
    // The true BK, as a keyholder of the set holds it
    let bk = RowBase::member_side(&c.w.g, s, &me, &holder.holder(), &s_m)
        .unwrap()
        .open_row(at, k.row.as_ref().unwrap())
        .unwrap();
    let chosen = zeroize::Zeroizing::new([9u8; 32]);
    let under = |seed: u32| {
        let rb = RowBase::keyholder_side(&c.w.g, seed, &holder.me(), &to, &chosen).unwrap();
        let mut q = p.clone();
        let k = q.seat.as_mut().unwrap();
        k.s = seed;
        k.row = Some(rb.row(at, &bk));
        q.seed_welcome = Some(gk::SeedWelcomeIn {
            s: seed,
            from: holder.by().into(),
            bytes: seed_welcome(&c.w.g, seed, &holder.me(), &to, &chosen).unwrap(),
        });
        q
    };
    let (got, rows) = read(under(s));
    assert!(got, "the control: read");
    let planted: Vec<bool> = rows
        .iter()
        .map(|r| {
            open_self_row(&c.w.g, r.seed, &c.seat, keys.self_key(), &r.sealed)
                .is_ok_and(|x| *x == *chosen)
        })
        .collect();
    assert_eq!(
        planted,
        vec![true],
        "the control: under the epoch's seed the maker's s_m is written"
    );
    let (got, rows) = read(under(s + 5));
    assert!(got, "the row opens to the true BK: the epoch is read");
    assert!(
        rows.is_empty(),
        "no self-row under a seed above the epoch's: {rows:?}"
    );
}

/// A past answer for our seat at the Join that seated it (`joined`, under the genesis
/// opening `genesis`), keyed by that Join's welcome, with `self_rows`.
fn join_answer(
    w: &World,
    genesis: &SignedHeader,
    joined: &Built,
    seat: &SeatRef,
    self_rows: Vec<gk::SelfRowIn>,
) -> gk::InPiece {
    let x = joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == *seat)
        .unwrap();
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let i = leaves
        .iter()
        .position(|l| (l.b, l.v) == (x.b, x.v))
        .unwrap();
    let seal = joined
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (x.b, x.v))
        .unwrap();
    gk::InPiece {
        head: Some(gk::WalkLinkIn {
            header: header_in(&joined.header),
            parent: None,
        }),
        opening: Some(header_in(genesis)),
        leaf: Some(leaves[i].into()),
        path: Some(inclusion_path(&leaves, i).unwrap().try_into().unwrap()),
        seal: Some(seal.bytes.clone()),
        seat: Some(gk::SeatKeying {
            b: x.b,
            base_v: x.v,
            s: x.s,
            from: w.holders[0].by().into(),
            welcome: Some(x.bytes.clone()),
            row: None,
            ratchets: vec![],
        }),
        self_rows,
        past: Some(gk::EpochRef {
            gen: w.g.gen(),
            epoch: joined.header.header().epoch,
        }),
        ..Default::default()
    }
}

/// Fix review P3-R2: an eager seat whose bucket was first re-keyed under the next seed reads
/// the epochs from its Join only by that Join's welcome, which opens only with the KEM key
/// a seat-key rotation deletes, and no device wrote its self-row. An anchored kept read keyed
/// by it writes the self-row (once a run, the maker an entry of the set), so the rotation's
/// history rows cover that seed (§5.11 step 2). With the self-row in the answer the welcome
/// is ours and nothing is written; on the binding alone, sent with no anchor, nothing is
/// written and the epoch waits for a try with one.
#[test]
fn a_kept_read_by_a_welcome_no_self_row_showed_ours_writes_its_self_row() {
    use crate::group_key::open_self_row;
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let keys = SeatKeys::generate(1, T0);
    let ik = IdentityKeyPair::generate(&mut crate::rng());
    let mine = joiner(&ik, A, &keys);
    let seat = mine.seat;
    let due = Due {
        joiners: vec![mine],
        ..w.due(DueKind::Join)
    };
    let joined = w.build_join(&due, None).unwrap();
    w.step(&due, &joined);
    let x = joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == seat)
        .unwrap();
    let gen = w.g.gen();
    let e = joined.header.header().epoch;
    let me = Me {
        m: MemberId::Account(A),
        keys: &keys.pair,
    };
    let at = Version { b: x.b, v: x.v };
    let (s_m, _) = open_seat_welcome(&w.g, x.s, at, &me, &w.holders[0].holder(), &x.bytes).unwrap();
    // Whether answered, whether taken, and the self-rows written over two answers
    let read = |p: gk::InPiece, anchored: bool| {
        let mut d = Device::new(ik, seat_keys::copy(&keys));
        if anchored {
            let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
            m.floor = Some(crate::group_key::Floor::after(None, &joined.header, T0));
            m.kh = Some(w.kh.clone());
        }
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        let mut out = d.take(p.clone());
        let answered = out.past_ready.len() == 1;
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        out.self_rows.extend(d.take(p).self_rows);
        let got = matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Ready(_));
        (answered, got, out.self_rows)
    };
    let (answered, got, rows) = read(join_answer(&w, &genesis, &joined, &seat, vec![]), true);
    assert!(answered && got, "read by the welcome");
    assert_eq!(rows.len(), 1, "one self-row: {rows:?}");
    let r = &rows[0];
    assert_eq!(
        (r.kind, r.gen, r.seed, r.sk, r.sx),
        (gk::self_row::SELF_ROW, gen, x.s, seat.tag_sk, seat.tag_sx)
    );
    let kept = open_self_row(&w.g, x.s, &seat, keys.self_key(), &r.sealed).unwrap();
    assert_eq!(*kept, *s_m, "it keeps the welcome's s_m");
    // With the self-row in the answer the welcome is ours: nothing more to write
    let held = gk::SelfRowIn {
        group: TEXT_ID.into(),
        gen,
        seed: x.s,
        sk: seat.tag_sk,
        sx: seat.tag_sx,
        kind: gk::self_row::SELF_ROW,
        sealed: self_row(&w.g, x.s, &seat, keys.self_key(), &s_m),
    };
    let (_, got, rows) = read(join_answer(&w, &genesis, &joined, &seat, vec![held]), true);
    assert!(got && rows.is_empty(), "ours already: {rows:?}");
    // No anchor: not read, nothing written, asked again
    let (answered, got, rows) = read(join_answer(&w, &genesis, &joined, &seat, vec![]), false);
    assert!(!answered && !got && rows.is_empty(), "no anchor: {rows:?}");
}

/// Fix review P3-R1: a kept ask sent before this run held the floor's keyholder header (a
/// sign-in's catch-up reads before the live answer) is answered on the binding alone, where
/// a seed welcome counts for nothing. It was put in `none`, so the run never read that epoch
/// again, and an account whose app rotates its seat keys at that sign-in lost those posts
/// with the old keys. It waits now, and the next try, with the anchor, reads it by the seed
/// welcome and writes the self-row.
#[test]
fn a_kept_read_sent_with_no_anchor_waits_for_one_to_open_by_a_seed_welcome() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let holder = &c.w.holders[0];
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let mut p = answer(&c, Vec::new());
    p.seed_welcome = Some(gk::SeedWelcomeIn {
        s,
        from: holder.by().into(),
        bytes: seed_welcome(&c.w.g, s, &holder.me(), &to, &s_m).unwrap(),
    });
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    d.keying.past_epoch(TEXT_ID, gen, e);
    let out = d.keying.past_asks();
    assert!(
        out.send.iter().any(
            |m| matches!(m, ClientMessage::EpochFetch { have: None, at, .. } if !at.is_empty())
        ),
        "harness: asked with no anchor"
    );
    let out = d.take(p.clone());
    assert!(
        out.past_ready.is_empty() && out.self_rows.is_empty(),
        "not answered"
    );
    assert!(
        matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Asked),
        "asked again, not given up"
    );
    // The live answer brought the floor's keyholder header: the next try has the anchor
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
    m.kh = Some(c.w.kh.clone());
    let out = d.keying.past_asks();
    assert!(
        out.send.iter().any(
            |m| matches!(m, ClientMessage::EpochFetch { have: Some(_), at, .. } if !at.is_empty())
        ),
        "the try goes with the anchor"
    );
    let out = d.take(p.clone());
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Ready(_)
    ));
    assert_eq!(out.self_rows.len(), 1, "and its self-row");
    assert!(
        d.keying.kept.anchor_wait.is_empty(),
        "no wait kept once read"
    );

    // A relay that withholds the live answer: the epoch waits `ANCHOR_WAIT_MS` from its
    // first answer at most, then is given up as before
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    assert!(d.take(p.clone()).past_ready.is_empty(), "waits");
    let key = (TEXT_ID.to_string(), gen, e);
    let first = d.keying.kept.anchor_wait[&key];
    d.keying
        .kept
        .anchor_wait
        .insert(key.clone(), first - super::ANCHOR_WAIT_MS);
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    assert_eq!(d.take(p).past_ready, vec![key], "given up past the wait");
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Unknown
    ));
    assert!(d.keying.kept.anchor_wait.is_empty());
}

/// The account's seat joined with another's, then a keyholder promoted, then the other's
/// exit re-keys our bucket by a row: the past epoch stands on a newer keyholder set than
/// the Genesis. With the Genesis and its set, as a desktop's local floor kept them from
/// before the promotion (`LocalFloor.kh`), and the past answer keyed by a row and a seed
/// welcome under the welcome's `s_m`, which only an anchor that reaches the epoch counts.
fn promoted_while_away(keys: &SeatKeys) -> (Case, SignedHeader, SignedHeader, gk::InPiece) {
    use crate::group_key::build::world::Holder;
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let local_kh = w.kh.clone();
    assert_eq!(
        genesis.kh(),
        local_kh.d(),
        "harness: the genesis names its own set"
    );
    let ik = IdentityKeyPair::generate(&mut crate::rng());
    let other_ik = IdentityKeyPair::generate(&mut crate::rng());
    let other_keys = SeatKeys::generate(1, T0);
    let mine = joiner(&ik, A, keys);
    let other = joiner(&other_ik, [8; 16], &other_keys);
    let (seat, gone) = (mine.seat, other.seat);
    let due = Due {
        joiners: vec![mine, other],
        ..w.due(DueKind::Join)
    };
    let joined = w.build_join(&due, None).unwrap();
    w.step(&due, &joined);
    w.promote(Holder::desktop(2));
    let due = w.exits(&[gone], DueKind::Exits);
    let past = w.open(&due);
    let c = Case {
        w,
        ik,
        seat,
        joined,
        past,
    };
    assert_ne!(
        c.past.header.kh(),
        local_kh.d(),
        "harness: the past epoch stands on a newer set than the local floor's"
    );
    let (s, s_m) = s_m(&c, keys);
    let holder = &c.w.holders[0];
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let mut p = answer(&c, Vec::new());
    p.seed_welcome = Some(gk::SeedWelcomeIn {
        s,
        from: holder.by().into(),
        bytes: seed_welcome(&c.w.g, s, &holder.me(), &to, &s_m).unwrap(),
    });
    (c, genesis, local_kh, p)
}

/// Review R2b-F1: a desktop signing in holds its local floor and that floor's keyholder
/// header (`LocalFloor.kh`), so its catch-up kept asks go with `have`. Where the keyholder
/// set changed while it was away (here a KeyholdersAdd; in life a keyholder's 30-day
/// Replace), that anchor is older than the past epoch's set and reaches it by no backward
/// walk (`anchors`): the answer is taken on the binding alone, as an anchorless one, and
/// fails only for want of an anchor (`NOT_OURS`). It waits for the live answer's anchor as
/// the anchorless ask does (P3-R1). Given up into `none`, the epoch was never asked again
/// that run, and at a sign-in that rotates first the old seat's seed-welcome `s_m` was
/// never self-rowed before the old keys went.
#[test]
fn a_kept_read_sent_with_a_stale_local_anchor_waits_for_the_live_one() {
    let keys = SeatKeys::generate(1, T0);
    let (c, genesis, local_kh, p) = promoted_while_away(&keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &genesis, T0));
    m.kh = Some(local_kh);
    d.keying.past_epoch(TEXT_ID, gen, e);
    let out = d.keying.past_asks();
    assert!(
        out.send.iter().any(
            |m| matches!(m, ClientMessage::EpochFetch { have: Some(_), at, .. } if !at.is_empty())
        ),
        "harness: asked with the local floor as the anchor"
    );
    // The relay walks back from no header older than the epoch's set: no walk
    let out = d.take(p.clone());
    assert!(
        out.past_ready.is_empty() && out.self_rows.is_empty(),
        "a stale anchor's answer, on the binding alone, waits as an anchorless one: past_ready {:?}",
        out.past_ready
    );
    assert!(
        matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Asked),
        "asked again, not given up"
    );
    // The live answer brought the head and its set: the next try has a reaching anchor
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
    m.kh = Some(c.w.kh.clone());
    d.keying.past_asks();
    let out = d.take(p);
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert_eq!(out.self_rows.len(), 1, "and its self-row");
    assert!(
        d.keying.kept.anchor_wait.is_empty(),
        "no wait kept once read"
    );
}

/// The order the test above leaves out, and the likely one at a desktop sign-in that does
/// not rotate: the ask goes with the stale local anchor, and the live head and its set come
/// in BEFORE the past answer. This run holds the head now, but the next try goes with
/// another anchor (the head's set, which reaches the epoch), so the answer on the binding
/// alone still waits for that try (`better`'s next-anchor half), and that try reads it.
#[test]
fn a_stale_anchors_answer_after_the_live_head_came_in_waits_for_the_next_try() {
    let keys = SeatKeys::generate(1, T0);
    let (c, genesis, local_kh, p) = promoted_while_away(&keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &genesis, T0));
    m.kh = Some(local_kh);
    d.keying.past_epoch(TEXT_ID, gen, e);
    let out = d.keying.past_asks();
    assert!(
        out.send.iter().any(
            |m| matches!(m, ClientMessage::EpochFetch { have: Some(_), at, .. } if !at.is_empty())
        ),
        "harness: asked with the local floor as the anchor"
    );
    // The live answer comes first: the head and its set
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
    m.kh = Some(c.w.kh.clone());
    m.head = Some(c.past.header.clone());
    // Then the past answer to the stale anchor's ask, on the binding alone
    let out = d.take(p.clone());
    assert!(
        out.past_ready.is_empty() && out.self_rows.is_empty(),
        "given up though the next try goes with a reaching anchor: past_ready {:?}",
        out.past_ready
    );
    assert!(
        matches!(d.keying.past_epoch(TEXT_ID, gen, e), PastEpoch::Asked),
        "asked again, not given up"
    );
    d.keying.past_asks();
    let out = d.take(p);
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert_eq!(out.self_rows.len(), 1, "and its self-row");
}

/// The control for the test above: the same answer, asked with the reaching anchor from
/// the start, is read and self-rowed at once (only the stale anchor makes it wait).
#[test]
fn a_kept_read_asked_with_a_reaching_anchor_is_read_at_once() {
    let keys = SeatKeys::generate(1, T0);
    let (c, _genesis, _local_kh, p) = promoted_while_away(&keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
    m.kh = Some(c.w.kh.clone());
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    let out = d.take(p);
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert_eq!(out.self_rows.len(), 1, "and its self-row");
}

/// The bound on the wait above: an answer on the binding alone to an ask that went with
/// the anchor this run's head stands on, which the next try would carry again, is given up
/// at once, as before the wait. No later answer brings a better anchor (in life, an epoch of
/// another generation), so waiting would only hold the read.
#[test]
fn a_kept_read_asked_with_the_heads_own_anchor_is_given_up_at_once() {
    let keys = SeatKeys::generate(1, T0);
    let (c, genesis, local_kh, p) = promoted_while_away(&keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
    m.floor = Some(crate::group_key::Floor::after(None, &genesis, T0));
    m.kh = Some(local_kh);
    // This run took that head: the live answer is in
    m.head = Some(genesis);
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    let out = d.take(p);
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert!(out.self_rows.is_empty());
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Unknown
    ));
    assert!(d.keying.kept.anchor_wait.is_empty());
}

/// J9M (a reloaded page's kept read): a floor whose keyholder header this device does not
/// hold (the vault's, before the live answer brings the header) is no anchor. The kept ask
/// goes without `have`, so the relay answers it in the binding alone's shape (for a Join,
/// with the set its opening names) and does not walk back from a header this device cannot
/// check a walk from. With the header held, the floor goes as `have`.
#[test]
fn a_kept_ask_names_the_floor_only_with_its_keyholder_header_held() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    assert_eq!(c.past.header.kh(), c.w.kh.d(), "the set the floor names");
    let have = |held: bool| {
        let mut d = Device::new(c.ik, seat_keys::copy(&keys));
        let m = d.keying.groups.get_mut(TEXT_ID).unwrap();
        m.floor = Some(crate::group_key::Floor::after(None, &c.past.header, T0));
        if held {
            m.kh = Some(c.w.kh.clone());
        }
        d.keying.past_epoch(TEXT_ID, gen, e - 1);
        let out = d.keying.past_asks();
        out.send.iter().find_map(|m| match m {
            ClientMessage::EpochFetch { have, at, .. } if !at.is_empty() => {
                Some(have.as_ref().map(|h| (h.epoch, h.kh)))
            }
            _ => None,
        })
    };
    assert_eq!(
        have(false),
        Some(None),
        "with no keyholder header held, no have"
    );
    assert_eq!(
        have(true),
        Some(Some((e, c.w.kh.d()))),
        "held: the floor goes as have"
    );
}

/// C1 leaves it to the caller (P1): an answer whose header is another epoch's than the
/// one asked is not taken, and the epoch is then not to be had; an answer nobody asked
/// for is not taken either. `NOT_STORED` answers the oldest ask out, and only that one.
#[test]
fn a_past_answer_is_taken_only_as_the_epoch_asked_for() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let row = self_row(&c.w.g, s, &c.seat, keys.self_key(), &s_m);
    let rows = vec![self_row_of(&c, &c.seat, s, gk::self_row::SELF_ROW, row)];
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    assert!(
        d.take(answer(&c, rows.clone())).past_ready.is_empty(),
        "not asked"
    );
    d.keying.past_epoch(TEXT_ID, gen, e + 1);
    d.keying.past_asks();
    let mut swapped = answer(&c, rows);
    swapped.past = Some(gk::EpochRef { gen, epoch: e + 1 });
    let out = d.take(swapped);
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e + 1)]);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e + 1),
        PastEpoch::Unknown
    ));
    // `NOT_STORED`, through the frame: the first of the two asked
    d.keying.past_epoch(TEXT_ID, gen, e + 2);
    d.keying.past_epoch(TEXT_ID, gen, e + 3);
    assert_eq!(asked(&d.keying.past_asks()).len(), 2);
    let out = d.not_stored();
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e + 2)]);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e + 2),
        PastEpoch::Unknown
    ));
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e + 3),
        PastEpoch::Asked
    ));
    assert_eq!(d.not_stored().past_ready[0].2, e + 3);
    assert!(d.not_stored().past_ready.is_empty(), "none out");
}

/// The asks out are paced: 16 a frame, four frames out at once, the next once 16 are
/// answered. A group not tracked has no past epoch here yet: it waits for its `track`
/// (W-1, `GroupKeying::past_epoch`).
#[test]
fn past_asks_go_sixteen_a_frame_four_frames_at_once() {
    let keys = SeatKeys::generate(1, T0);
    let mut d = Device::new(IdentityKeyPair::generate(&mut crate::rng()), keys);
    for e in 0..100 {
        d.keying.past_epoch(TEXT_ID, [1; 16], e);
    }
    let out = d.keying.past_asks();
    let frames: Vec<usize> = out
        .send
        .iter()
        .map(|m| match m {
            ClientMessage::EpochFetch { at, have, .. } => {
                assert!(have.is_none(), "no floor yet");
                at.len()
            }
            _ => 0,
        })
        .collect();
    assert_eq!(frames, vec![16, 16, 16, 16]);
    assert!(d.keying.past_asks().send.is_empty());
    for _ in 0..15 {
        assert!(d.not_stored().send.is_empty(), "no room for a frame yet");
    }
    assert_eq!(asked(&d.not_stored()).len(), 16, "a whole frame");
    assert!(matches!(
        d.keying.past_epoch("c:other", [1; 16], 1),
        PastEpoch::Asked
    ));
}
/// R2 refuses a fetch over its budget `RATE` as it reads it, and R1b answers `at` entries
/// in order: a `RATE` that finds the oldest kept frame unanswered is that frame's. Its
/// asks go again after a pause, and the live fetch is not held back for it; a `RATE` once
/// that frame is being answered is the live fetch's.
#[test]
fn a_rate_to_an_unanswered_kept_frame_is_its_own_and_holds_back_no_live_fetch() {
    let keys = SeatKeys::generate(1, T0);
    let mut d = Device::new(IdentityKeyPair::generate(&mut crate::rng()), keys);
    for e in 0..20 {
        d.keying.past_epoch(TEXT_ID, [1; 16], e);
    }
    assert_eq!(asked(&d.keying.past_asks()).len(), 20);
    assert!(d.rate().send.is_empty(), "its asks wait out the pause");
    assert!(d.keying.past_asks().send.is_empty(), "paused");
    assert!(
        live_fetch(&d.tick(T0 * 1000)),
        "the live fetch, unanswered, goes again as before"
    );
    d.keying.kept.pace.paused_until = 0;
    let again = asked(&d.keying.past_asks());
    let epochs: Vec<u32> = again.iter().map(|r| r.epoch).collect();
    assert_eq!(
        epochs,
        (0..16).collect::<Vec<u32>>(),
        "the refused frame again"
    );
    assert_eq!(
        d.not_stored().past_ready,
        vec![(TEXT_ID.to_string(), [1; 16], 16)],
        "the second frame is answered first"
    );
    assert!(d.rate().send.is_empty());
    assert!(
        !live_fetch(&d.tick(T0 * 1000 + crate::group_key::timers::CHECK_WAIT_MS)),
        "the live fetch's own RATE paces it"
    );
    assert_eq!(
        d.not_stored().past_ready[0].2,
        17,
        "nothing of ours given up"
    );
}

/// The kept frames of every group together go at most `PACE_BURST` at once: the relay's
/// fetch budget is the live fetches' too.
#[test]
fn kept_frames_of_every_group_go_under_the_relays_fetch_budget() {
    let keys = SeatKeys::generate(1, T0);
    let mut d = Device::new(IdentityKeyPair::generate(&mut crate::rng()), keys);
    let mut groups = vec![TEXT_ID.to_string()];
    for i in 2..=5 {
        let t = GkTrack {
            channel_id: i,
            group: format!("c:lounge-{i}"),
            kind: GroupKind::Text,
            anonymous: false,
            hide_members: false,
            viewer_admin: false,
            keeps_history: true,
        };
        groups.push(t.group.clone());
        let _ = d.keying.track(t, VaultFloor::None);
    }
    for g in &groups {
        for e in 0..64 {
            d.keying.past_epoch(g, [1; 16], e);
        }
    }
    let frames = d.keying.past_asks().send.len();
    assert_eq!(frames, super::PACE_BURST as usize, "not all 20 at once");
}

/// An ask that went with no floor (`have: None`) got no walk: its answer is taken on the
/// binding alone, even when a live answer brought a newer keyholder header meanwhile.
#[test]
fn a_past_answer_is_walked_back_from_the_anchor_its_ask_went_with() {
    let keys = SeatKeys::generate(1, T0);
    let mut c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let row = self_row(&c.w.g, s, &c.seat, keys.self_key(), &s_m);
    let rows = vec![self_row_of(&c, &c.seat, s, gk::self_row::SELF_ROW, row)];
    let p = answer(&c, rows);
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    let promoted =
        c.w.promote(crate::group_key::build::world::Holder::desktop(9));
    let h = promoted.header.header();
    assert!(h.kind.sets_keyholders() && h.gen == gen && h.epoch > e);
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    d.keying.past_epoch(TEXT_ID, gen, e);
    d.keying.past_asks();
    // The live answer's keyholder header, taken while the ask was out
    d.keying.groups.get_mut(TEXT_ID).unwrap().kh = Some(promoted.header.clone());
    assert_eq!(d.take(p).past_ready.len(), 1);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Ready(_)
    ));
}

/// An ask sent again (out `AGAIN_MS`) leaves its first reply owed: a `NOT_STORED` to that
/// first send is matched to it, the next ask's answer is still taken, and the reply to
/// the second send answers nothing more.
#[test]
fn an_ask_sent_again_leaves_its_first_reply_owed() {
    let keys = SeatKeys::generate(1, T0);
    let c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let row = self_row(&c.w.g, s, &c.seat, keys.self_key(), &s_m);
    let rows = vec![self_row_of(&c, &c.seat, s, gk::self_row::SELF_ROW, row)];
    let gen = c.w.g.gen();
    let e = c.past.header.header().epoch;
    assert!(e >= 1);
    let mut d = Device::new(c.ik, seat_keys::copy(&keys));
    d.keying.past_epoch(TEXT_ID, gen, e - 1);
    d.keying.past_epoch(TEXT_ID, gen, e);
    assert_eq!(asked(&d.keying.past_asks()).len(), 2);
    let asks = d.keying.kept.asks.get_mut(TEXT_ID).unwrap();
    asks.sent.insert((gen, e - 1), Some(0));
    d.keying.past_epoch(TEXT_ID, gen, e - 1);
    assert_eq!(
        asked(&d.keying.past_asks()),
        vec![gk::EpochRef { gen, epoch: e - 1 }],
        "asked again"
    );
    assert_eq!(
        d.not_stored().past_ready,
        vec![(TEXT_ID.to_string(), gen, e - 1)]
    );
    let out = d.take(answer(&c, rows));
    assert_eq!(out.past_ready, vec![(TEXT_ID.to_string(), gen, e)]);
    assert!(matches!(
        d.keying.past_epoch(TEXT_ID, gen, e),
        PastEpoch::Ready(_)
    ));
    assert!(d.not_stored().past_ready.is_empty(), "the second send's");
}

/// T1e A, §5.10 "a reader opens it from its seat at epoch `e`": a seat a Join added
/// after the epoch's opening (the Genesis here) is in no opening's root. The relay
/// answers at the epoch's last Join with the opening (R1b `store::past`), and a fresh
/// device takes the epoch's key from its welcome there, whose `s_m` is its account's
/// self-row's; without the opening, or with a Join in its place, nothing is taken, nor
/// by the welcome with no self-row to show it is ours (J8K review).
#[test]
fn a_past_epoch_a_join_seated_us_in_is_taken_at_its_last_join_with_its_opening() {
    let keys = SeatKeys::generate(1, T0);
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let ik = IdentityKeyPair::generate(&mut crate::rng());
    let mine = joiner(&ik, A, &keys);
    let seat = mine.seat;
    let due = Due {
        joiners: vec![mine],
        ..w.due(DueKind::Join)
    };
    let joined = w.build_join(&due, None).unwrap();
    w.step(&due, &joined);
    let last = w.join(&[&crate::group_key::build::world::Member::account(8)]);
    assert_eq!(
        (last.header.header().epoch, last.header.header().join),
        (1, 2)
    );
    let x = joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == seat)
        .unwrap();
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let i = leaves
        .iter()
        .position(|l| (l.b, l.v) == (x.b, x.v))
        .unwrap();
    let seal = joined
        .commit
        .seals
        .iter()
        .find(|s| (s.b, s.v) == (x.b, x.v))
        .unwrap();
    let gen = w.g.gen();
    // The account's self-row of that seat and seed, as its device that took the
    // welcome live wrote it (`Member::write_self_row`)
    let me = Me {
        m: MemberId::Account(A),
        keys: &keys.pair,
    };
    let at = Version { b: x.b, v: x.v };
    let (s_m, _) = open_seat_welcome(&w.g, x.s, at, &me, &w.holders[0].holder(), &x.bytes).unwrap();
    let rows = vec![gk::SelfRowIn {
        group: TEXT_ID.into(),
        gen,
        seed: x.s,
        sk: seat.tag_sk,
        sx: seat.tag_sx,
        kind: gk::self_row::SELF_ROW,
        sealed: self_row(&w.g, x.s, &seat, keys.self_key(), &s_m),
    }];
    let answer_with = |opening: Option<&SignedHeader>, self_rows: Vec<gk::SelfRowIn>| gk::InPiece {
        head: Some(gk::WalkLinkIn {
            header: header_in(&last.header),
            parent: None,
        }),
        opening: opening.map(header_in),
        leaf: Some(leaves[i].into()),
        path: Some(inclusion_path(&leaves, i).unwrap().try_into().unwrap()),
        seal: Some(seal.bytes.clone()),
        seat: Some(gk::SeatKeying {
            b: x.b,
            base_v: x.v,
            s: x.s,
            from: w.holders[0].by().into(),
            welcome: Some(x.bytes.clone()),
            row: None,
            ratchets: vec![],
        }),
        self_rows,
        past: Some(gk::EpochRef { gen, epoch: 1 }),
        ..Default::default()
    };
    let answer = |opening: Option<&SignedHeader>| answer_with(opening, rows.clone());
    // Whether the epoch was answered, and the key taken
    let read = |p: gk::InPiece| {
        let mut d = Device::new(ik, seat_keys::copy(&keys));
        d.keying.past_epoch(TEXT_ID, gen, 1);
        d.keying.past_asks();
        let answered = d.take(p).past_ready.len() == 1;
        let k = match d.keying.past_epoch(TEXT_ID, gen, 1) {
            PastEpoch::Ready(k) => Some((k.ck, k.d_e)),
            _ => None,
        };
        (answered, k)
    };
    let read_answered = |p: gk::InPiece| {
        let (answered, k) = read(p);
        assert!(answered);
        k
    };
    assert!(
        read_answered(answer(None)).is_none(),
        "the control: no opening"
    );
    assert!(
        read_answered(answer(Some(&joined.header))).is_none(),
        "a Join is no opening"
    );
    let (ck, d_e) = read_answered(answer(Some(&genesis))).expect("taken");
    assert_eq!((*ck, d_e), (*joined.ck, genesis.d()));
    // Sent with no anchor, it waits for one (fix review P3-R1)
    assert_eq!(
        read(answer_with(Some(&genesis), Vec::new())),
        (false, None),
        "on the binding alone, a welcome no self-row shows ours"
    );
}

/// J8K review: a welcome binds its sender, and with no anchor the relay names the
/// sender. A relay that makes its own keyholder pair, seats our account's published
/// seat keys under a `BK` of its choosing (a seat welcome; or a seed welcome and a row),
/// and forges the epoch's header around a `CK` of its choosing (an opening of its own;
/// or an opening naming it a keyholder with a Join it signs) hands a fresh device no key.
/// On the binding alone a past epoch is taken only under the device's own `BK` (§5.10):
/// a row under the `s_m` of its self-row, or its history row's, or a welcome whose `s_m`
/// is the self-row's. The genuine answer, with that self-row, is taken.
#[test]
fn a_fresh_device_takes_no_past_epoch_on_a_welcome_from_a_keyholder_the_relay_made() {
    use crate::group_key::build::world::{Holder, Member};
    use crate::group_key::{confirm, seal, seat_welcome, Epoch};
    let keys = SeatKeys::generate(1, T0);
    let mut c = case(&keys);
    let (s, s_m) = s_m(&c, &keys);
    let row = self_row(&c.w.g, s, &c.seat, keys.self_key(), &s_m);
    let rows = vec![self_row_of(&c, &c.seat, s, gk::self_row::SELF_ROW, row)];
    let (ik, gen, g) = (c.ik, c.w.g.gen(), c.w.g.clone());
    let past = c.past.header.clone();
    let e = past.header().epoch;
    let real = answer(&c, rows);
    // Answered, or left for a try with an anchor (fix review P3-R1): either way, the key
    // taken if any
    let read = |p: gk::InPiece| {
        let mut d = Device::new(ik, seat_keys::copy(&keys));
        d.keying.past_epoch(TEXT_ID, gen, e);
        d.keying.past_asks();
        assert!(d.take(p).past_ready.len() <= 1);
        match d.keying.past_epoch(TEXT_ID, gen, e) {
            PastEpoch::Ready(k) => Some(*k.ck),
            _ => None,
        }
    };
    assert_eq!(read(real.clone()), Some(*c.past.ck), "the control: genuine");
    // The relay's own keyholder pair, named a keyholder by an opening it signs
    let promoted = c.w.promote(Holder::desktop(9)).header;
    let join = c.w.join(&[&Member::account(41)]).header;
    let relay = c.w.holders.last().unwrap();
    let (bk, ck) = ([0x5a; 32], [0xa5; 32]);
    let leaf = Leaf::try_from(real.leaf.unwrap()).unwrap();
    let at = Version {
        b: leaf.b,
        v: leaf.v,
    };
    let sign = |h: crate::group_key::HeaderV1| SignedHeader::sign(h, &relay.ik).unwrap();
    let own_opening = sign({
        let mut h = past.header().clone();
        h.signer = relay.m;
        h.confirm = confirm(&g, e, 0, &ck);
        h
    });
    let named = sign({
        let mut h = promoted.header().clone();
        h.epoch = e;
        h.signer = relay.m;
        h.bucket_root = past.header().bucket_root;
        h.buckets = past.header().buckets;
        h.confirm = confirm(&g, e, 0, &ck);
        h
    });
    assert!(named
        .header()
        .keyholders
        .contains(&relay.entry(GroupKind::Text)));
    let signed_join = sign({
        let o = named.header();
        let mut h = join.header().clone();
        h.epoch = e;
        h.epoch_parent = named.d();
        h.kh_parent = named.kh();
        h.signer = relay.m;
        (h.gated, h.seed, h.seed_floor, h.exits_upto) =
            (o.gated, o.seed, o.seed_floor, o.exits_upto);
        h.bucket_root = past.header().bucket_root;
        h.buckets = past.header().buckets;
        h.confirm = confirm(&g, e, h.join, &ck);
        h
    });
    // Our account's seat keys, as the relay publishes them
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let welcome = seat_welcome(&g, s, at, &relay.me(), &to, &[0x33; 32], &bk).unwrap();
    let by_welcome = gk::SeatKeying {
        b: at.b,
        base_v: at.v,
        s,
        from: relay.by().into(),
        welcome: Some(welcome),
        row: None,
        ratchets: vec![],
    };
    let relay_s_m = [0x44; 32];
    let by_row = gk::SeatKeying {
        welcome: None,
        row: Some(
            RowBase::keyholder_side(&g, s, &relay.me(), &to, &relay_s_m)
                .unwrap()
                .row(at, &bk),
        ),
        ..by_welcome.clone()
    };
    let seed = gk::SeedWelcomeIn {
        s,
        from: relay.by().into(),
        bytes: seed_welcome(&g, s, &relay.me(), &to, &relay_s_m).unwrap(),
    };
    let forge = |head: &SignedHeader, opening: Option<&SignedHeader>, seat: &gk::SeatKeying| {
        let d_e = opening.unwrap_or(head).d();
        gk::InPiece {
            head: Some(gk::WalkLinkIn {
                header: header_in(head),
                parent: None,
            }),
            opening: opening.map(header_in),
            seal: Some(seal(&g, &Epoch { e, d_e }, at, &bk, &ck)),
            seat: Some(seat.clone()),
            ..real.clone()
        }
    };
    let mut seed_row = forge(&own_opening, None, &by_row);
    seed_row.seed_welcome = Some(seed);
    let taken: Vec<(&str, [u8; 32])> = [
        (
            "an opening, a seat welcome",
            forge(&own_opening, None, &by_welcome),
        ),
        ("an opening, a seed welcome and a row", seed_row),
        (
            "a Join it signs, under an opening naming it a keyholder",
            forge(&signed_join, Some(&named), &by_welcome),
        ),
    ]
    .into_iter()
    .filter_map(|(what, p)| read(p).map(|k| (what, k)))
    .collect();
    assert_eq!(taken, vec![], "no key of the relay's taken");
}

/// J8K review: the binding alone trusts the account's self-row to hold an `s_m` a key
/// passed `confirm` under. `Member::key_in` wrote one for the `s_m` of whatever seat keying
/// came with an answer whose head key it held, though no key came through that keying: a
/// relay that rides a welcome of its own pair, under a seed number of its choosing, on a
/// real push of the next Join got its `s_m` sealed as the account's (then a fresh device's
/// past read under that seed counted the relay's welcome as its own). Now a keying's `s_m`
/// is kept, and sealed, only once its own `BK` opened the seal of a confirmed key.
#[test]
fn no_self_row_is_written_for_an_s_m_no_confirmed_key_came_through() {
    use crate::group_key::build::world::{Holder, Member};
    use crate::group_key::{open_self_row, seat_welcome};
    let mut w = World::text(true, false);
    let genesis = w.head.clone();
    let keys = SeatKeys::generate(1, T0);
    let ik = IdentityKeyPair::generate(&mut crate::rng());
    let mine = joiner(&ik, A, &keys);
    let seat = mine.seat;
    let due = Due {
        joiners: vec![mine],
        ..w.due(DueKind::Join)
    };
    let joined = w.build_join(&due, None).unwrap();
    w.step(&due, &joined);
    let x = joined
        .commit
        .welcomes
        .iter()
        .find(|x| x.seat == seat)
        .unwrap();
    let leaves: Vec<Leaf> = w.leaves.iter().map(|l| l.leaf).collect();
    let i = leaves
        .iter()
        .position(|l| (l.b, l.v) == (x.b, x.v))
        .unwrap();
    let link = |h: &SignedHeader| gk::WalkLinkIn {
        header: header_in(h),
        parent: None,
    };
    let mut d = Device::new(ik, seat_keys::copy(&keys));
    let take = |d: &mut Device, piece: gk::InPiece, now: u64| {
        let msg = ServerMessage::EpochIn {
            group: TEXT_ID.into(),
            part: 0,
            last: true,
            piece: Box::new(piece),
        };
        let c = GkCtx {
            pins: &mut d.pins,
            now: now * 1000,
        };
        d.keying.frame(&mut d.st, &msg, c)
    };
    // Seated by the Join: its welcome opens, `confirm` passes, the self-row for seed `s`
    let out = take(
        &mut d,
        gk::InPiece {
            walk: vec![link(&genesis)],
            head: Some(link(&w.head)),
            opening: Some(header_in(&w.kh)),
            leaf: Some(leaves[i].into()),
            path: Some(inclusion_path(&leaves, i).unwrap().try_into().unwrap()),
            seal: joined
                .commit
                .seals
                .iter()
                .find(|s| (s.b, s.v) == (x.b, x.v))
                .map(|s| s.bytes.clone()),
            seat: Some(gk::SeatKeying {
                b: x.b,
                base_v: x.v,
                s: x.s,
                from: w.holders[0].by().into(),
                welcome: Some(x.bytes.clone()),
                row: None,
                ratchets: vec![],
            }),
            ..Default::default()
        },
        w.now,
    );
    assert!(d.keying.current_epoch(TEXT_ID).is_some(), "seated");
    assert_eq!(out.self_rows.len(), 1, "the self-row for seed s");
    // The next Join, pushed, with a welcome of the relay's own pair under seed s + 1
    w.join(&[&Member::account(8)]);
    let relay = Holder::desktop(9);
    let public = keys.pair.public();
    let to = Them {
        m: MemberId::Account(A),
        keys: &public,
    };
    let at = Version { b: x.b, v: x.v };
    let s2 = x.s + 1;
    let forged = seat_welcome(&w.g, s2, at, &relay.me(), &to, &[0x33; 32], &[0x5a; 32]);
    let out = take(
        &mut d,
        gk::InPiece {
            head: Some(link(&w.head)),
            pushed: true,
            seat: Some(gk::SeatKeying {
                b: x.b,
                base_v: x.v,
                s: s2,
                from: relay.by().into(),
                welcome: Some(forged.unwrap()),
                row: None,
                ratchets: vec![],
            }),
            ..Default::default()
        },
        w.now,
    );
    assert_eq!(
        d.keying.current_epoch(TEXT_ID).map(|e| e.epoch),
        Some(w.head.header().epoch),
        "the push is taken"
    );
    let sealed: Vec<(u32, bool)> = out
        .self_rows
        .iter()
        .map(|r| {
            let s_m = open_self_row(&w.g, r.seed, &seat, keys.self_key(), &r.sealed).unwrap();
            (r.seed, *s_m == [0x33; 32])
        })
        .collect();
    assert_eq!(sealed, vec![], "no self-row for the relay's s_m");
}
