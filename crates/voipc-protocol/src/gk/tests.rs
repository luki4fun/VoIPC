use super::*;
use crate::messages::{ClientMessage, ServerMessage};
use serde::de::DeserializeOwned;
use std::fmt::Debug;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn rt<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: &T) {
    let bytes = postcard::to_allocvec(v).unwrap();
    let (back, rest) = postcard::take_from_bytes::<T>(&bytes).unwrap();
    assert!(rest.is_empty(), "{v:?} left bytes over");
    assert_eq!(&back, v);
    assert_eq!(encoded_len(v), bytes.len());
}

/// splitmix64, for values that fill their varints.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        for b in out.iter_mut() {
            *b = self.next() as u8;
        }
        out
    }
}

fn seat(n: u8) -> GkSeat {
    GkSeat {
        m: GkMember::Account([n; 16]),
        sk: [n ^ 0x10; 8],
        sx: [n ^ 0x20; 8],
    }
}

fn conn_seat(u: u32) -> GkSeat {
    GkSeat {
        m: GkMember::Conn(u),
        sk: [0x31; 8],
        sx: [0x32; 8],
    }
}

fn holder(n: u8) -> HolderRef {
    HolderRef {
        m: GkMember::Account([n; 16]),
        kx: [n; 32],
    }
}

fn pair(origin: u8, u: u32) -> EndorsedPair {
    EndorsedPair {
        origin,
        u,
        kem: vec![0x08; KEM_PUBLIC_BYTES],
        dh: vec![0x05; DH_PUBLIC_BYTES],
        n: 3,
        made: 1_763_000_000,
        sig: vec![0x55; SIG_BYTES],
    }
}

fn header(len: usize) -> HeaderIn {
    HeaderIn {
        body: vec![0x11; len],
        sig: vec![0x22; SIG_BYTES],
    }
}

fn row(n: u8) -> Vec<u8> {
    vec![n; ROW_BYTES]
}

#[test]
fn codes_keep_their_values() {
    let frozen: &[(u8, u8)] = &[
        (due::JOIN, 0),
        (due::EXITS, 1),
        (due::REFRESH, 2),
        (due::PROMOTE, 3),
        (due::REMOVE, 4),
        (due::REPLACE, 5),
        (due::GENESIS, 6),
        (due::REGENESIS, 7),
        (due::SEED_WELCOMES, 8),
        (due::GATE, 9),
        (stale::NOT_HEAD, 0),
        (stale::NOT_KEYHOLDER, 1),
        (stale::NOT_DUE, 2),
        (stale::CHECK, 3),
        (stale::TIMED_OUT, 4),
        (stale::HEAD_MOVED, 5),
        (stale::TOO_LARGE, 6),
        (stale::STORE, 7),
        (wait::QUEUED, 0),
        (wait::NO_KEYHOLDER, 1),
        (wait::REFUSED, 2),
        (wait::NO_SEAT_KEYS, 3),
        (wait::GUEST_IN_GATED, 4),
        (wait::NEW_GENERATION, 5),
        (decline::PLATFORM, 0),
        (decline::GUEST_LIMIT, 1),
        (decline::CLOCK, 2),
        (decline::CONN_BUCKET, 3),
        (decline::CANDIDATE, 4),
        (decline::NOT_READY, 5),
        (refused_what::FETCH, 0),
        (refused_what::POST, 1),
        (refused_what::BLOB, 2),
        (refused_what::NAMES, 3),
        (refused_what::COMMIT, 4),
        (refused_what::VOLUNTEER, 5),
        (refused_what::LEGACY, 6),
        (refused_what::ROWS, 7),
        (refused_why::OFF, 0),
        (refused_why::NOT_MEMBER, 1),
        (refused_why::OLD_EPOCH, 2),
        (refused_why::THIRD_BLOB, 3),
        (refused_why::RATE, 4),
        (refused_why::NOT_GATED, 5),
        (refused_why::LEGACY_PATH, 6),
        (refused_why::TOO_LARGE, 7),
        (refused_why::NOT_STORED, 8),
        (platform::DESKTOP, 1),
        (platform::PHONE, 2),
        (platform::BROWSER, 3),
        (platform::BROWSER_BUSY, 4),
        (join_refused::ENDORSEMENT, 0),
        (join_refused::PIN, 1),
        (join_refused::OLD_COUNTER, 2),
        (join_refused::GUEST_IN_GATED, 3),
        (join_refused::ALREADY_SEATED, 4),
        (origin::VAULT_SEAT, 1),
        (origin::CONNECTION, 2),
        (origin::DESKTOP, 3),
        (pool::ACCOUNTS, 0),
        (pool::CONNS, 1),
        (self_row::SELF_ROW, 0),
        (self_row::HISTORY_ROW, 1),
        (group_kind::TEXT, 0),
        (group_kind::VOICE, 1),
    ];
    for (i, (got, want)) in frozen.iter().enumerate() {
        assert_eq!(got, want, "code #{i}");
    }
    assert_eq!(stale::name(stale::STORE), "STORE");
    assert_eq!(refused_why::name(8), "NOT_STORED");
    assert_eq!(due::name(10), "unknown");
}

#[test]
fn every_type_round_trips() {
    let mut rng = Rng(7);
    let members = [
        GkMember::Account([0xa5; 16]),
        GkMember::Conn(0),
        GkMember::Conn(u32::MAX),
    ];
    for m in members {
        rt(&m);
        rt(&GkWriter { m, u: 42 });
        rt(&HolderRef { m, kx: [9; 32] });
    }
    rt(&seat(1));
    rt(&conn_seat(70_000));
    rt(&ListSeat {
        seat: seat(2),
        dh: vec![5; DH_PUBLIC_BYTES],
    });
    rt(&pair(origin::CONNECTION, 77));
    rt(&header(383));
    rt(&WalkLinkIn {
        header: header(1119),
        parent: Some(header(400)),
    });
    rt(&WalkLinkIn {
        header: header(1),
        parent: None,
    });
    rt(&FloorRef {
        gen: rng.bytes(),
        epoch: u32::MAX,
        join: 5,
        d: rng.bytes(),
        kh: rng.bytes(),
    });
    rt(&EpochRef {
        gen: rng.bytes(),
        epoch: 1,
    });
    rt(&NamesRef {
        gen: rng.bytes(),
        epoch: 2,
        join: 3,
    });
    rt(&LeafIn {
        b: rng.next(),
        v: rng.next(),
        pool: pool::CONNS,
        seats: 62,
        list: rng.bytes(),
        via: Some(rng.next()),
    });
    rt(&PathIn {
        index: 3,
        n: 1613,
        siblings: vec![[1; 32]; 11],
    });
    let keying = SeatKeying {
        b: rng.next(),
        base_v: 10,
        s: 4,
        from: holder(3),
        welcome: Some(vec![1; SEAT_WELCOME_BYTES]),
        row: None,
        ratchets: vec![
            RatchetStep {
                e: 8,
                from: 10,
                to: 11,
            },
            RatchetStep {
                e: 9,
                from: 11,
                to: 12,
            },
        ],
    };
    rt(&keying);
    rt(&SeedWelcomeIn {
        s: 5,
        from: holder(4),
        bytes: vec![2; SEED_WELCOME_BYTES],
    });
    rt(&SelfRowIn {
        group: "c:general".into(),
        gen: rng.bytes(),
        seed: 6,
        sk: [1; 8],
        sx: [2; 8],
        kind: self_row::HISTORY_ROW,
        sealed: vec![3; 500],
    });
    for make in [
        VersionMake::Ratchet { from_v: rng.next() },
        VersionMake::Keep {
            from_v: rng.next(),
            mask: (1 << 62) - 1,
        },
        VersionMake::Seats(vec![seat(1), seat(2)]),
    ] {
        rt(&make);
        rt(&VersionOut {
            b: rng.next(),
            v: rng.next(),
            pool: pool::ACCOUNTS,
            make,
        });
    }
    rt(&WelcomeOut {
        seat: seat(5),
        b: 1,
        v: 2,
        s: 3,
        bytes: vec![4; SEAT_WELCOME_BYTES],
    });
    rt(&RowsOut {
        b: 1,
        v: 2,
        s: 3,
        up: 0b101,
        rows: [row(1), row(2), row(3)].concat(),
    });
    rt(&SealOut {
        b: 1,
        v: 2,
        bytes: row(9),
    });
    rt(&KrkOut {
        to: holder(1),
        from_kx: [2; 32],
        bytes: vec![3; KRK_WELCOME_BYTES],
    });
    rt(&JoinRefused {
        seat: seat(6),
        why: join_refused::PIN,
    });
    rt(&SeedWelcomeOut {
        seat: seat(7),
        bytes: vec![8; SEED_WELCOME_BYTES],
    });
    let mut keyring = Vec::new();
    put_keyring_entry(&mut keyring, &[0x44; 300]).unwrap();
    rt(&CommitPiece {
        header: Some(header(1119)),
        versions: vec![VersionOut {
            b: 1,
            v: 2,
            pool: 0,
            make: VersionMake::Ratchet { from_v: 1 },
        }],
        drops: vec![u64::MAX, 3],
        welcomes: vec![WelcomeOut {
            seat: seat(5),
            b: 1,
            v: 2,
            s: 3,
            bytes: vec![4; SEAT_WELCOME_BYTES],
        }],
        rows: vec![RowsOut {
            b: 1,
            v: 2,
            s: 3,
            up: 0,
            rows: row(1),
        }],
        seals: vec![SealOut {
            b: 1,
            v: 2,
            bytes: row(9),
        }],
        seed_welcomes: vec![SeedWelcomeOut {
            seat: seat(7),
            bytes: vec![8; SEED_WELCOME_BYTES],
        }],
        keyring,
        krk: vec![KrkOut {
            to: holder(1),
            from_kx: [2; 32],
            bytes: vec![3; KRK_WELCOME_BYTES],
        }],
        refused: vec![JoinRefused {
            seat: seat(6),
            why: 4,
        }],
    });
    rt(&CommitPiece::default());
    rt(&Joiner {
        seat: seat(8),
        ik: [8; 32],
        keys: pair(origin::VAULT_SEAT, 0),
        returning: true,
    });
    rt(&ExitIn {
        seq: u64::MAX,
        seat: conn_seat(3),
        b: 4,
    });
    rt(&Candidate {
        m: GkMember::Conn(9),
        ik: [9; 32],
        pair: pair(origin::CONNECTION, 9),
    });
    rt(&SeedSeat {
        seat: seat(10),
        ik: [10; 32],
        keys: pair(origin::VAULT_SEAT, 0),
    });
    rt(&ListIn {
        b: 1,
        v: 2,
        seats: vec![
            ListSeat {
                seat: seat(1),
                dh: vec![5; 33],
            },
            ListSeat {
                seat: seat(2),
                dh: vec![5; 33],
            },
        ],
    });
    rt(&KrkIn {
        from: holder(2),
        bytes: vec![1; KRK_WELCOME_BYTES],
    });
    rt(&NamesListIn {
        time: 1_700_000_000,
        epoch: 1,
        join: 2,
        added: vec![0],
        removed: vec![],
    });
    rt(&NamesListIn {
        time: 1_700_000_000,
        epoch: 3,
        join: 0,
        added: vec![0],
        removed: unhex(&C1_REMOVED[2..]),
    });
    rt(&NamesStepIn {
        before: [1; 32],
        time: u64::MAX,
        epoch: 0,
        join: u32::MAX,
        list: [2; 32],
    });
    rt(&GkChainKey {
        owner: [1; 16],
        chain: (1 << 31) | 1,
        index: 1,
        group: "c:x".into(),
        gen: [2; 16],
        epoch: 3,
        sealed: row(4),
    });
    rt(&RowMaker {
        from: holder(5),
        s: 6,
        b: 7,
        v: 8,
    });
}

// ── C1's encodings ──
//
// The hex below is from voipc-crypto/src/group_key/kat.rs, the `PY` table that C1's
// `python_known_answers` checks its own encodings against (C1 at 0f91a11).

/// C1's `Keyholder`, field for field, to read "postcard(keyholders) for KS".
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct C1Keyholder {
    m: GkMember,
    u: Option<u32>,
    origin: u8,
    n: u32,
    ik: [u8; 32],
    kx: [u8; 32],
    tag_kk: [u8; 8],
}

/// C1's `Removed`, to read "postcard(removed) list".
#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum C1Removed {
    Count(u32),
    List(Vec<GkSeat>),
}

const C1_KEYHOLDERS: &str = "0200020202020202020202020202020202020003043f3e5f6d86926c9c128cf84581574f96840d98ee5ab53b1ec3b76e2bb25b945edc2cca31e8e43bbd91dff7e475cca3347eb478107d5bd765aba4ae4a30c35d445890a708318c0bbd0109000200d89e3bad79437dbed9f843418304f460ff05c7fe81fe4a9577a804cb9367ff6634e42d4af5ef94a07a3a84201b889d4cd1a743cb27b11b6a10438a8feb8e58472acd85d268a738f8";
const C1_REMOVED: &str = "010200010101010101010101010101010101014a7d5eaad621eda8fcb6d7fc1937f21f0003030303030303030303030303030303c3c3c3c3c3c3c3c3c4c4c4c4c4c4c4c4";

#[test]
fn member_encodes_as_c1_member_id() {
    let bytes = unhex(C1_KEYHOLDERS);
    let holders: Vec<C1Keyholder> = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(holders[0].m, GkMember::Account([2; 16]));
    assert_eq!(holders[1].m, GkMember::Conn(9));
    assert_eq!(postcard::to_allocvec(&holders).unwrap(), bytes);
    assert_eq!(hex(&postcard::to_allocvec(&holders[1].m).unwrap()), "0109");
    assert_eq!(
        hex(&postcard::to_allocvec(&holders[0].m).unwrap()),
        format!("00{}", "02".repeat(16))
    );
}

#[test]
fn seat_encodes_as_c1_seat_ref() {
    let bytes = unhex(C1_REMOVED);
    let C1Removed::List(seats) = postcard::from_bytes::<C1Removed>(&bytes).unwrap() else {
        panic!("a list");
    };
    let m_seat = GkSeat {
        m: GkMember::Account([1; 16]),
        sk: unhex("4a7d5eaad621eda8").try_into().unwrap(),
        sx: unhex("fcb6d7fc1937f21f").try_into().unwrap(),
    };
    let other = GkSeat {
        m: GkMember::Account([3; 16]),
        sk: [0xc3; 8],
        sx: [0xc4; 8],
    };
    assert_eq!(seats, vec![m_seat, other]);
    assert_eq!(
        postcard::to_allocvec(&C1Removed::List(seats.clone())).unwrap(),
        bytes
    );
    // C1 sorts by encoded bytes; for seats that is list order.
    assert!(in_list_order(&seats));
}

#[test]
fn leaf_encodes_as_c1_leaf() {
    let list_conn: [u8; 32] =
        unhex("7e5454bd7ac08c1c2e678b03fe0fb9491d1ba9cbc924cf7ea68003c1ff0f445e")
            .try_into()
            .unwrap();
    let list_kat: [u8; 32] =
        unhex("3d641aaedf83fb0452e3b04920492ceb243357e9f1fe5ec7dc10107d9ebad9c0")
            .try_into()
            .unwrap();
    let leaf = |b, v, pool, seats, list, via| LeafIn {
        b,
        v,
        pool,
        seats,
        list,
        via,
    };
    // "leaf L0 postcard" … "leaf L4 postcard", from kat.rs `In::leaves`.
    let cases = [
        (
            leaf(1, 16, pool::ACCOUNTS, 62, [0xa0; 32], None),
            "0110003ea0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a000",
        ),
        (
            leaf(200, 17, pool::CONNS, 1, list_conn, None),
            "c8011101017e5454bd7ac08c1c2e678b03fe0fb9491d1ba9cbc924cf7ea68003c1ff0f445e00",
        ),
        (
            leaf(0x0123_4567_89ab_cdef, 3, pool::ACCOUNTS, 2, list_kat, Some(2)),
            "ef9bafcdf8acd191010300023d641aaedf83fb0452e3b04920492ceb243357e9f1fe5ec7dc10107d9ebad9c00102",
        ),
        (
            leaf(1 << 63, (1 << 63) + 1, pool::ACCOUNTS, 61, [0xa3; 32], None),
            "8080808080808080800181808080808080808001003da3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a300",
        ),
        (
            leaf(
                u64::MAX,
                7,
                pool::CONNS,
                62,
                [0xa4; 32],
                Some(0xfedc_ba98_7654_3210),
            ),
            "ffffffffffffffffff0107013ea4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a4a40190e4d0b287d3aeeefe01",
        ),
    ];
    for (i, (leaf, want)) in cases.iter().enumerate() {
        assert_eq!(hex(&postcard::to_allocvec(leaf).unwrap()), *want, "L{i}");
        assert_eq!(
            postcard::from_bytes::<LeafIn>(&unhex(want)).unwrap(),
            *leaf,
            "L{i}"
        );
        leaf.check().unwrap();
    }
}

#[test]
fn names_step_encodes_as_c1_names_step() {
    // F1's step of kat.rs `names_fold` ("names step preimage F1" holds its fields:
    // before = "names_hash H3", time 0x6553f11e, epoch 1, join 2, list = "list digest
    // F1"). The bytes are C1's `postcard::to_allocvec(&NamesStep { .. })` of those
    // fields, printed by a throwaway program linked against voipc-crypto at 0f91a11.
    let step = NamesStepIn {
        before: unhex("1a395c81280c2df332d8ede9a7f2076e85bf5c89f5d3e9f5a4c309958455ed40")
            .try_into()
            .unwrap(),
        time: 0x6553_f11e,
        epoch: 1,
        join: 2,
        list: unhex("6a6876586357d23f72d48db0ca514fc63f405745aaecd2be5afd7da72d2f0c93")
            .try_into()
            .unwrap(),
    };
    let want = C1_NAMES_STEP_F1;
    assert_eq!(hex(&postcard::to_allocvec(&step).unwrap()), want);
    assert_eq!(
        postcard::from_bytes::<NamesStepIn>(&unhex(want)).unwrap(),
        step
    );
}

const C1_NAMES_STEP_F1: &str = "1a395c81280c2df332d8ede9a7f2076e85bf5c89f5d3e9f5a4c309958455ed409ee2cfaa0601026a6876586357d23f72d48db0ca514fc63f405745aaecd2be5afd7da72d2f0c93";

#[test]
fn names_count_reads_c1_added_lists() {
    // "postcard(added) F2", "… H3" and "… empty list" are `Added::List`: drop its
    // variant index (01) for the bare `Vec<AddedSeat>`.
    let f2 = "0102000505050505050505050505050505050555555555555555555555555555555555555555555555555555555555555555555151515151515151525252525252525200ace4cfaa06000707070707070707070707070707070777777777777777777777777777777777777777777777777777777777777777777171717171717171727272727272727201dee4cfaa06";
    assert_eq!(names_added_count(&unhex(&f2[2..])), Ok(2));
    assert_eq!(names_added_count(&unhex("00")), Ok(0));
    let mut big = vec![0x81, 0x02]; // 257
    big.extend(vec![0; 100]);
    assert_eq!(names_added_count(&big), Err(Bad::Count("names list")));
    assert_eq!(names_added_count(&[0x80, 0x02]), Ok(256));
    assert!(matches!(names_added_count(&[]), Err(Bad::Truncated(_))));
    assert!(matches!(
        names_added_count(&[0x80; 3]),
        Err(Bad::Truncated(_))
    ));
    assert!(matches!(names_added_count(&[0xff; 11]), Err(Bad::Value(_))));
    assert_eq!(
        names_added_count(&vec![0; NAMES_ADDED_MAX_BYTES + 1]),
        Err(Bad::TooLarge("names list"))
    );
    let list = NamesListIn {
        time: 1,
        epoch: 1,
        join: 1,
        added: unhex(&f2[2..]),
        removed: vec![],
    };
    list.check().unwrap();
}

#[test]
fn names_count_reads_c1_removed_lists() {
    // "postcard(removed) list" is `Removed::List`: drop its variant index (01) for the
    // bare `Vec<SeatRef>`. A list that removes nobody is empty.
    let removed = unhex(&C1_REMOVED[2..]);
    assert_eq!(names_removed_count(&removed), Ok(2));
    assert_eq!(names_removed_count(&[]), Ok(0));
    assert_eq!(names_removed_count(&[0x80, 0x06]), Ok(MAX_REMOVED));
    let mut big = vec![0x81, 0x06]; // 769
    big.extend(vec![0; 100]);
    assert_eq!(names_removed_count(&big), Err(Bad::Count("names removed")));
    assert!(matches!(
        names_removed_count(&[0x80; 3]),
        Err(Bad::Truncated(_))
    ));
    assert_eq!(
        names_removed_count(&vec![0; NAMES_REMOVED_MAX_BYTES + 1]),
        Err(Bad::TooLarge("names removed"))
    );
    let mut list = NamesListIn {
        time: 1,
        epoch: 3,
        join: 0,
        added: vec![0],
        removed,
    };
    list.check().unwrap();
    list.removed = big;
    assert_eq!(list.check(), Err(Bad::Count("names removed")));
}

#[test]
fn record_order_is_list_order() {
    let mut rng = Rng(11);
    let mut seats: Vec<GkSeat> = (0..200)
        .map(|i| GkSeat {
            m: if i % 3 == 0 {
                GkMember::Conn(rng.next() as u32)
            } else {
                GkMember::Account(rng.bytes())
            },
            sk: rng.bytes(),
            sx: rng.bytes(),
        })
        .collect();
    let mut by_record = seats.clone();
    by_record.sort_by_key(GkSeat::record);
    seats.sort();
    assert_eq!(seats, by_record);
    assert!(in_list_order(&seats));
    assert_eq!(
        &seat(1).record()[..17],
        &GkMember::Account([1; 16]).seat_id()
    );
    assert_eq!(
        hex(&GkMember::Conn(0x0102_0304).seat_id()),
        "0200000000000000000000000001020304"
    );
}

// ── Checks ──

#[test]
fn checks_refuse_wrong_lengths() {
    pair(origin::VAULT_SEAT, 0).check().unwrap();
    pair(origin::DESKTOP, 0).check().unwrap();
    pair(origin::CONNECTION, 5).check().unwrap();
    let mut p = pair(origin::VAULT_SEAT, 0);
    p.kem.pop();
    assert_eq!(p.check(), Err(Bad::Length("pair kem")));
    let mut p = pair(origin::VAULT_SEAT, 0);
    p.dh.push(0);
    assert_eq!(p.check(), Err(Bad::Length("pair dh")));
    let mut p = pair(origin::VAULT_SEAT, 0);
    p.sig.truncate(63);
    assert_eq!(p.check(), Err(Bad::Length("pair sig")));
    assert_eq!(pair(0, 0).check(), Err(Bad::Value("pair origin")));
    assert_eq!(pair(4, 0).check(), Err(Bad::Value("pair origin")));
    assert_eq!(pair(origin::DESKTOP, 1).check(), Err(Bad::Value("pair u")));

    let acct = GkMember::Account([1; 16]);
    pair(origin::VAULT_SEAT, 0).check_for(&acct).unwrap();
    pair(origin::CONNECTION, 7).check_for(&acct).unwrap();
    pair(origin::CONNECTION, 7)
        .check_for(&GkMember::Conn(7))
        .unwrap();
    assert!(pair(origin::CONNECTION, 7)
        .check_for(&GkMember::Conn(8))
        .is_err());
    assert!(pair(origin::DESKTOP, 0)
        .check_for(&GkMember::Conn(0))
        .is_err());

    header(HEADER_MAX_BYTES).check().unwrap();
    assert_eq!(
        header(HEADER_MAX_BYTES + 1).check(),
        Err(Bad::TooLarge("header body"))
    );
    assert_eq!(header(0).check(), Err(Bad::Length("header body")));
    let mut h = header(10);
    h.sig.push(0);
    assert_eq!(h.check(), Err(Bad::Length("header sig")));
    let link = WalkLinkIn {
        header: header(10),
        parent: Some(header(0)),
    };
    assert!(link.check().is_err());

    assert!(ListSeat {
        seat: seat(1),
        dh: vec![5; 32]
    }
    .check()
    .is_err());

    let leaf = LeafIn {
        b: 1,
        v: 1,
        pool: 2,
        seats: 1,
        list: [0; 32],
        via: None,
    };
    assert_eq!(leaf.check(), Err(Bad::Value("leaf pool")));
    assert!(LeafIn {
        pool: 0,
        seats: 63,
        ..leaf
    }
    .check()
    .is_err());

    let path = PathIn {
        index: 0,
        n: 1,
        siblings: vec![],
    };
    path.check().unwrap();
    assert!(PathIn {
        index: 1,
        ..path.clone()
    }
    .check()
    .is_err());
    assert!(PathIn {
        index: 0,
        n: u32::MAX,
        siblings: vec![[0; 32]; PATH_MAX_SIBLINGS + 1],
    }
    .check()
    .is_err());

    let keying = SeatKeying {
        b: 1,
        base_v: 5,
        s: 1,
        from: holder(1),
        welcome: None,
        row: Some(row(1)),
        ratchets: vec![
            RatchetStep {
                e: 2,
                from: 5,
                to: 6,
            },
            RatchetStep {
                e: 3,
                from: 6,
                to: 7,
            },
        ],
    };
    keying.check().unwrap();
    assert_eq!(keying.current_v(), 7);
    let both = SeatKeying {
        welcome: Some(vec![0; SEAT_WELCOME_BYTES]),
        ..keying.clone()
    };
    assert!(both.check().is_err());
    // A memory group's member that holds BK of base_v: the steps alone (plan 2b, 2d).
    let steps_alone = SeatKeying {
        row: None,
        ..keying.clone()
    };
    steps_alone.check().unwrap();
    assert_eq!(steps_alone.current_v(), 7);
    let mut broken_alone = steps_alone.clone();
    broken_alone.ratchets[0].from = 4;
    assert_eq!(broken_alone.check(), Err(Bad::Value("ratchet steps")));
    let nothing = SeatKeying {
        ratchets: vec![],
        ..steps_alone.clone()
    };
    assert_eq!(
        nothing.check(),
        Err(Bad::Value("seat keying: nothing to reach a key"))
    );
    let short = SeatKeying {
        row: Some(vec![0; 59]),
        ..keying.clone()
    };
    assert_eq!(short.check(), Err(Bad::Length("seat row")));
    let welcome_short = SeatKeying {
        welcome: Some(vec![0; SEAT_WELCOME_BYTES - 1]),
        row: None,
        ..keying.clone()
    };
    assert_eq!(welcome_short.check(), Err(Bad::Length("seat welcome")));
    let mut broken = keying.clone();
    broken.ratchets[1].from = 9;
    assert_eq!(broken.check(), Err(Bad::Value("ratchet steps")));

    assert!(SeedWelcomeIn {
        s: 1,
        from: holder(1),
        bytes: vec![0; SEAT_WELCOME_BYTES]
    }
    .check()
    .is_err());

    let sr = SelfRowIn {
        group: "c:g".into(),
        gen: [0; 16],
        seed: 1,
        sk: [0; 8],
        sx: [0; 8],
        kind: self_row::SELF_ROW,
        sealed: row(1),
    };
    sr.check().unwrap();
    assert!(SelfRowIn {
        sealed: vec![0; 61],
        ..sr.clone()
    }
    .check()
    .is_err());
    SelfRowIn {
        kind: self_row::HISTORY_ROW,
        sealed: vec![0; HISTORY_ROW_MAX_BYTES],
        ..sr.clone()
    }
    .check()
    .unwrap();
    assert_eq!(
        SelfRowIn {
            kind: self_row::HISTORY_ROW,
            sealed: vec![0; HISTORY_ROW_MAX_BYTES + 1],
            ..sr.clone()
        }
        .check(),
        Err(Bad::TooLarge("history row"))
    );
    assert!(SelfRowIn {
        kind: self_row::HISTORY_ROW,
        sealed: vec![0; AEAD_OVERHEAD],
        ..sr.clone()
    }
    .check()
    .is_err());
    assert_eq!(
        SelfRowIn {
            kind: 2,
            ..sr.clone()
        }
        .check(),
        Err(Bad::Value("self-row kind"))
    );
    assert!(SelfRowIn {
        group: String::new(),
        ..sr.clone()
    }
    .check()
    .is_err());
    assert!(SelfRowIn {
        group: "c".repeat(MAX_GROUP_BYTES + 1),
        ..sr
    }
    .check()
    .is_err());

    let w = WelcomeOut {
        seat: seat(1),
        b: 1,
        v: 1,
        s: 1,
        bytes: vec![0; SEED_WELCOME_BYTES],
    };
    assert_eq!(w.check(), Err(Bad::Length("welcome")));
    assert!(SealOut {
        b: 1,
        v: 1,
        bytes: vec![0; 61]
    }
    .check()
    .is_err());
    assert!(KrkOut {
        to: holder(1),
        from_kx: [0; 32],
        bytes: vec![0; SEAT_WELCOME_BYTES]
    }
    .check()
    .is_err());
    assert!(KrkIn {
        from: holder(1),
        bytes: vec![0; KRK_WELCOME_BYTES + 1]
    }
    .check()
    .is_err());
    assert!(SeedWelcomeOut {
        seat: seat(1),
        bytes: vec![]
    }
    .check()
    .is_err());

    let chain = GkChainKey {
        owner: [0; 16],
        chain: 1,
        index: 0,
        group: "c:g".into(),
        gen: [0; 16],
        epoch: 1,
        sealed: row(0),
    };
    chain.check().unwrap();
    assert_eq!(
        GkChainKey {
            index: 2,
            ..chain.clone()
        }
        .check(),
        Err(Bad::Value("chain index"))
    );
    assert!(GkChainKey {
        sealed: vec![0; 59],
        ..chain
    }
    .check()
    .is_err());

    Joiner {
        seat: conn_seat(4),
        ik: [0; 32],
        keys: pair(origin::CONNECTION, 4),
        returning: false,
    }
    .check()
    .unwrap();
    assert!(Joiner {
        seat: conn_seat(4),
        ik: [0; 32],
        keys: pair(origin::VAULT_SEAT, 0),
        returning: false,
    }
    .check()
    .is_err());
    assert!(Candidate {
        m: GkMember::Conn(1),
        ik: [0; 32],
        pair: pair(origin::CONNECTION, 2),
    }
    .check()
    .is_err());
    assert!(SeedSeat {
        seat: seat(1),
        ik: [0; 32],
        keys: pair(origin::CONNECTION, 0),
    }
    .check()
    .is_ok());

    check_detail(&"x".repeat(DETAIL_MAX_BYTES)).unwrap();
    assert!(check_detail(&"x".repeat(DETAIL_MAX_BYTES + 1)).is_err());
}

#[test]
fn versions_and_lists_check_their_seats() {
    let v = |make| VersionOut {
        b: 1,
        v: 2,
        pool: pool::ACCOUNTS,
        make,
    };
    v(VersionMake::Ratchet { from_v: 1 }).check().unwrap();
    v(VersionMake::Keep {
        from_v: 1,
        mask: (1 << 62) - 1,
    })
    .check()
    .unwrap();
    assert!(v(VersionMake::Keep {
        from_v: 1,
        mask: 1 << 62
    })
    .check()
    .is_err());
    assert!(v(VersionMake::Keep { from_v: 1, mask: 0 }).check().is_err());
    let seats: Vec<GkSeat> = (1..=62).map(seat).collect();
    v(VersionMake::Seats(seats.clone())).check().unwrap();
    let mut over = seats.clone();
    over.push(seat(63));
    assert_eq!(
        v(VersionMake::Seats(over)).check(),
        Err(Bad::Count("version seats"))
    );
    assert!(v(VersionMake::Seats(vec![])).check().is_err());
    assert!(v(VersionMake::Seats(vec![seat(2), seat(1)]))
        .check()
        .is_err());
    assert!(v(VersionMake::Seats(vec![seat(1), seat(1)]))
        .check()
        .is_err());
    assert!(v(VersionMake::Seats(vec![conn_seat(1)])).check().is_err());
    assert!(VersionOut {
        pool: 2,
        ..v(VersionMake::Ratchet { from_v: 1 })
    }
    .check()
    .is_err());

    let ls = |s| ListSeat {
        seat: s,
        dh: vec![5; DH_PUBLIC_BYTES],
    };
    let list = ListIn {
        b: 1,
        v: 2,
        seats: (1..=62).map(|n| ls(seat(n))).collect(),
    };
    list.check().unwrap();
    let mut over = list.clone();
    over.seats.push(ls(seat(63)));
    assert!(over.check().is_err());
    let mut unsorted = list.clone();
    unsorted.seats.swap(0, 1);
    assert_eq!(unsorted.check(), Err(Bad::Value("list order")));
    assert!(ListIn {
        seats: vec![],
        ..list
    }
    .check()
    .is_err());
}

#[test]
fn keep_masks_name_seats_in_list_order() {
    let list: Vec<GkSeat> = (1..=5).map(seat).collect();
    let mask = keep_mask(&list, |s| s.m == seat(2).m || s.m == seat(4).m).unwrap();
    assert_eq!(mask, 0b01010);
    let kept_seats: Vec<GkSeat> = kept(&list, mask).unwrap().copied().collect();
    assert_eq!(kept_seats, vec![seat(2), seat(4)]);
    assert_eq!(kept(&list, 0b11111).unwrap().count(), 5);
    assert!(kept(&list, 0b100000).is_err());
    assert!(kept(&list, 0).is_err());
    assert!(keep_mask(&list, |_| false).is_err());

    let full: Vec<GkSeat> = (1..=62).map(seat).collect();
    assert_eq!(keep_mask(&full, |_| true).unwrap(), (1 << 62) - 1);
    assert_eq!(kept(&full, (1 << 62) - 1).unwrap().count(), 62);
    assert_eq!(
        kept(&full, 1 << 61).unwrap().copied().collect::<Vec<_>>(),
        vec![seat(62)]
    );
    let over: Vec<GkSeat> = (1..=63).map(seat).collect();
    assert_eq!(keep_mask(&over, |_| true), Err(Bad::Count("keep list")));
    assert!(kept(&over, 1).is_err());
}

#[test]
fn rows_pack_with_their_seeds() {
    let rows = [row(1), row(2), row(3)];
    let packed = RowsOut::pack(
        7,
        8,
        41,
        rows.iter().map(|r| &r[..]).zip([false, true, false]),
    )
    .unwrap();
    assert_eq!(packed.up, 0b010);
    assert_eq!(packed.rows.len(), 3 * ROW_BYTES);
    assert_eq!(packed.count(), 3);
    packed.check_for(3).unwrap();
    assert!(packed.check_for(4).is_err());
    let each: Vec<(Vec<u8>, u32)> = packed
        .each()
        .unwrap()
        .map(|(r, s)| (r.to_vec(), s))
        .collect();
    assert_eq!(each, vec![(row(1), 41), (row(2), 42), (row(3), 41)]);

    let short = [vec![0u8; 59]];
    assert!(RowsOut::pack(1, 1, 1, short.iter().map(|r| (&r[..], false))).is_err());
    let many: Vec<Vec<u8>> = (0..63).map(|_| row(0)).collect();
    assert_eq!(
        RowsOut::pack(1, 1, 1, many.iter().map(|r| (&r[..], false))),
        Err(Bad::Count("rows"))
    );
    assert!(RowsOut::pack(1, 1, 1, std::iter::empty()).is_err());
    let one = [row(0)];
    assert!(RowsOut::pack(1, 1, u32::MAX, one.iter().map(|r| (&r[..], true))).is_err());
    RowsOut::pack(1, 1, u32::MAX, one.iter().map(|r| (&r[..], false))).unwrap();

    let bad = RowsOut {
        b: 1,
        v: 1,
        s: 1,
        up: 0b1000,
        rows: [row(1), row(2), row(3)].concat(),
    };
    assert_eq!(bad.check(), Err(Bad::Value("rows up past the last row")));
    let ragged = RowsOut {
        up: 0,
        rows: vec![0; 61],
        ..bad
    };
    assert_eq!(ragged.check(), Err(Bad::Length("rows")));
    let full = RowsOut {
        b: 1,
        v: 1,
        s: 1,
        up: (1 << 62) - 1,
        rows: vec![0; 62 * ROW_BYTES],
    };
    full.check_for(62).unwrap();
    assert!(full.each().unwrap().all(|(_, s)| s == 2));
}

// ── Keyring stream ──

#[test]
fn keyring_stream_reads_back() {
    let base = vec![0xb0; 1000];
    let d1 = vec![0xd1; 119];
    let d2 = vec![0xd2; AEAD_OVERHEAD];
    let mut stream = Vec::new();
    for e in [&base, &d1, &d2] {
        put_keyring_entry(&mut stream, e).unwrap();
    }
    assert_eq!(&stream[..4], &1000u32.to_be_bytes());
    let read = read_keyring(&stream, 0, 2).unwrap();
    assert_eq!(read, vec![(0, &base[..]), (1, &d1[..]), (2, &d2[..])]);
    // From `have` on, deltas only.
    let mut deltas = Vec::new();
    put_keyring_entry(&mut deltas, &d1).unwrap();
    put_keyring_entry(&mut deltas, &d2).unwrap();
    assert_eq!(
        read_keyring(&deltas, 1, 2).unwrap(),
        vec![(1, &d1[..]), (2, &d2[..])]
    );
    assert!(read_keyring(&[], 3, 2).unwrap().is_empty());
    assert_eq!(read_keyring(&[], 2, 2), Err(Bad::Count("keyring entries")));
    assert_eq!(
        read_keyring(&stream, 0, 1),
        Err(Bad::Count("keyring entries"))
    );
    assert_eq!(
        read_keyring(&stream, 0, 3),
        Err(Bad::Count("keyring entries"))
    );
    assert_eq!(
        read_keyring(&deltas, 5, 4),
        Err(Bad::Count("keyring entries"))
    );
    assert_eq!(
        read_keyring(&stream, u32::MAX - 2, u32::MAX).unwrap().len(),
        3
    );
    assert!(read_keyring(&stream, 0, u32::MAX).is_err());

    let mut one = Vec::new();
    put_keyring_entry(&mut one, &base).unwrap();
    assert_eq!(commit_keyring(&one), Ok(&base[..]));
    assert_eq!(commit_keyring(&stream), Err(Bad::Count("commit keyring")));
    assert_eq!(commit_keyring(&[]), Err(Bad::Count("commit keyring")));
}

#[test]
fn keyring_stream_refuses_hostile_input() {
    let mut good = Vec::new();
    put_keyring_entry(&mut good, &[7; 100]).unwrap();

    // A length past the cap: refused before anything is read or allocated.
    let mut huge = u32::MAX.to_be_bytes().to_vec();
    huge.extend([0; 64]);
    assert_eq!(
        read_keyring(&huge, 0, 0),
        Err(Bad::TooLarge("keyring entry"))
    );
    // A length past what is there.
    let mut cut = 200u32.to_be_bytes().to_vec();
    cut.extend([0; 100]);
    assert_eq!(
        read_keyring(&cut, 0, 0),
        Err(Bad::Truncated("keyring entry"))
    );
    // A partial length after a good entry.
    let mut tail = good.clone();
    tail.extend([0, 0, 1]);
    assert_eq!(
        read_keyring(&tail, 0, 1),
        Err(Bad::Truncated("keyring entry length"))
    );
    // Entries too short to be sealed.
    for n in [0u32, 1, AEAD_OVERHEAD as u32 - 1] {
        let mut short = n.to_be_bytes().to_vec();
        short.extend(vec![0; n as usize]);
        assert_eq!(
            read_keyring(&short, 0, 0),
            Err(Bad::Length("keyring entry"))
        );
    }
    // The stream past its cap.
    assert_eq!(
        keyring_entries(&vec![0; KEYRING_MAX_BYTES + 1]).err(),
        Some(Bad::TooLarge("keyring stream"))
    );
    // Writing past the cap.
    let mut full = Vec::new();
    put_keyring_entry(&mut full, &vec![0; KEYRING_MAX_BYTES - 4]).unwrap();
    assert_eq!(
        put_keyring_entry(&mut full, &[0; 32]),
        Err(Bad::TooLarge("keyring stream"))
    );
    assert_eq!(
        put_keyring_entry(&mut Vec::new(), &[0; 27]),
        Err(Bad::Length("keyring entry"))
    );
    // The iterator stops after its first error.
    let mut entries = keyring_entries(&cut).unwrap();
    assert!(entries.next().unwrap().is_err());
    assert!(entries.next().is_none());

    // Random bytes never panic.
    let mut rng = Rng(3);
    for _ in 0..2000 {
        let len = (rng.next() % 300) as usize;
        let mut bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        if len >= 4 && rng.next().is_multiple_of(2) {
            let n = (rng.next() % 300) as u32;
            bytes[..4].copy_from_slice(&n.to_be_bytes());
        }
        let _ = read_keyring(&bytes, 0, (rng.next() % 4) as u32);
        let _ = commit_keyring(&bytes);
        let _ = names_added_count(&bytes);
        let _ = names_removed_count(&bytes);
    }
}

// ── Parts ──

impl Footprint for &str {
    const FLAT: bool = true;
    fn heap(&self) -> usize {
        0
    }
}

fn whole<K, T>(t: Took<K, T>) -> (K, Vec<T>) {
    match t.part {
        Part::Whole(k, parts) => (k, parts),
        _ => panic!("not whole"),
    }
}

#[test]
fn parts_come_in_order() {
    let mut p: Parts<u64, &str> = Parts::new(Seq::Commit);
    assert_eq!(p.take(5, 0, false, "a", 100).part, Part::Held);
    assert_eq!(p.take(5, 1, false, "b", 100).part, Part::Held);
    assert!(p.held() >= 200);
    let t = p.take(5, 2, true, "c", 100);
    assert_eq!(t.dropped, None);
    assert_eq!(whole(t), (5, vec!["a", "b", "c"]));
    assert_eq!(p.held(), 0);
    // A one-part sequence.
    assert_eq!(whole(p.take(6, 0, true, "x", 10)), (6, vec!["x"]));
}

#[test]
fn a_gap_drops_the_sequence() {
    let mut p: Parts<u64, u8> = Parts::new(Seq::In);
    let _ = p.take(1, 0, false, 0, 10);
    let t = p.take(1, 2, false, 2, 10);
    assert_eq!(t.dropped, Some((1, Lost::Gap)));
    assert_eq!(t.part, Part::NotTaken(NotTaken::Gap));
    assert_eq!(p.held(), 0);
    // The rest of it is ignored, not reported again.
    let t = p.take(1, 3, true, 3, 10);
    assert_eq!(t.dropped, None);
    assert_eq!(t.part, Part::NotTaken(NotTaken::NotStarted));
    // A part repeated is a gap too.
    let _ = p.take(1, 0, false, 0, 10);
    let _ = p.take(1, 1, false, 1, 10);
    let t = p.take(1, 1, false, 1, 10);
    assert_eq!(t.dropped, Some((1, Lost::Gap)));
    // Another sequence without its part 0.
    let _ = p.take(1, 0, false, 0, 10);
    let t = p.take(2, 1, true, 1, 10);
    assert_eq!(t.dropped, Some((1, Lost::Gap)));
    assert_eq!(t.part, Part::NotTaken(NotTaken::Gap));
    // A first part that is not part 0.
    let t = p.take(3, 1, true, 1, 10);
    assert_eq!(t.dropped, None);
    assert_eq!(t.part, Part::NotTaken(NotTaken::NotStarted));
}

#[test]
fn a_new_part_zero_restarts() {
    let mut p: Parts<u64, u8> = Parts::new(Seq::Due);
    let _ = p.take(1, 0, false, 10, 10);
    let _ = p.take(1, 1, false, 11, 10);
    let t = p.take(2, 0, false, 20, 10);
    assert_eq!(t.dropped, Some((1, Lost::Restart)));
    assert_eq!(t.part, Part::Held);
    assert_eq!(whole(p.take(2, 1, true, 21, 10)), (2, vec![20, 21]));
    // The same key restarts too, and a one-part restart is whole at once.
    let _ = p.take(3, 0, false, 30, 10);
    let t = p.take(3, 0, true, 31, 10);
    assert_eq!(t.dropped, Some((3, Lost::Restart)));
    assert_eq!(whole(t), (3, vec![31]));
}

#[test]
fn parts_stay_inside_their_cap() {
    let per = 100 + mem::size_of::<u32>();
    let mut p: Parts<(), u32> = Parts::with_cap(3 * per);
    let _ = p.take((), 0, false, 0, 100);
    let _ = p.take((), 1, false, 1, 100);
    assert_eq!(p.held(), 2 * per);
    let t = p.take((), 2, false, 2, 101);
    assert_eq!(t.dropped, Some(((), Lost::TooLarge)));
    assert_eq!(t.part, Part::NotTaken(NotTaken::TooLarge));
    assert_eq!(p.held(), 0);
    // Right at the cap is taken.
    let _ = p.take((), 0, false, 0, 100);
    let _ = p.take((), 1, false, 1, 100);
    assert_eq!(whole(p.take((), 2, true, 2, 100)).1, vec![0, 1, 2]);
    // A part 0 over the cap alone holds nothing.
    let t = p.take((), 0, false, 0, 3 * per);
    assert_eq!(t.part, Part::NotTaken(NotTaken::TooLarge));
    assert_eq!(p.held(), 0);
    // A frame over the piece cap.
    let mut q: Parts<(), u32> = Parts::new(Seq::Commit);
    let t = q.take((), 0, true, 0, PIECE_MAX_BYTES + 1);
    assert_eq!(t.part, Part::NotTaken(NotTaken::TooLarge));
    let _ = q.take((), 0, false, 0, 10);
    let t = q.take((), 1, true, 1, PIECE_MAX_BYTES + 1);
    assert_eq!(t.dropped, Some(((), Lost::TooLarge)));
    // Tiny parts are charged their size in memory: 12 MB of empty parts is not 0 B.
    let mut r: Parts<(), CommitPiece> = Parts::with_cap(1000 * mem::size_of::<CommitPiece>());
    let mut dropped = None;
    for i in 0..2000u16 {
        let t = r.take((), i, false, CommitPiece::default(), 0);
        if t.dropped.is_some() {
            dropped = Some(i);
            break;
        }
    }
    assert_eq!(dropped, Some(1000));
    assert_eq!(p.clear(), None);
}

#[test]
fn part_numbers_do_not_wrap() {
    let mut p: Parts<(), ()> = Parts::with_cap(usize::MAX);
    for i in 0..u16::MAX {
        assert_eq!(p.take((), i, false, (), 0).part, Part::Held, "part {i}");
    }
    let t = p.take((), u16::MAX, false, (), 0);
    assert_eq!(t.dropped, Some(((), Lost::TooLarge)));
    let mut q: Parts<(), ()> = Parts::with_cap(usize::MAX);
    for i in 0..u16::MAX {
        let _ = q.take((), i, false, (), 0);
    }
    assert_eq!(whole(q.take((), u16::MAX, true, (), 0)).1.len(), 65536);
}

// ── Commits ──

fn commit_msg(
    group: &str,
    due: u64,
    part: usize,
    last: bool,
    piece: &CommitPiece,
) -> ClientMessage {
    ClientMessage::EpochCommit {
        group: group.into(),
        due,
        part: part as u16,
        last,
        piece: piece.clone(),
    }
}

fn frame(group: &str, part: usize, last: bool, piece: &CommitPiece) -> Vec<u8> {
    postcard::to_allocvec(&commit_msg(group, 9, part, last, piece)).unwrap()
}

/// The frame at its largest: `due` at full width.
fn frame_len(group: &str, part: usize, last: bool, piece: &CommitPiece) -> usize {
    encoded_len(&commit_msg(group, u64::MAX, part, last, piece))
}

/// Cuts `whole`, checks every frame against the piece cap, decodes each frame as the
/// relay would and runs it through `Parts` and `join_commit`, and returns the frames'
/// bytes and count. The joined commit holds no more heap than its decoded parts.
fn send_and_take(group: &str, whole: &CommitPiece) -> (usize, usize) {
    let max = PIECE_MAX_BYTES - commit_frame_overhead(group);
    let pieces = cut_commit(whole.clone(), max).unwrap();
    let n = pieces.len();
    let mut parts: Parts<u64, CommitPiece> = Parts::new(Seq::Commit);
    let mut total = 0;
    let mut parts_heap = 0;
    let mut out = None;
    for (i, piece) in pieces.into_iter().enumerate() {
        assert!(encoded_len(&piece) <= max, "piece {i}");
        piece.check_items().unwrap();
        let last = i + 1 == n;
        let bytes = frame_len(group, i, last, &piece);
        assert!(bytes <= PIECE_MAX_BYTES, "frame {i}: {bytes}");
        total += bytes;
        let ClientMessage::EpochCommit {
            group: got_group,
            due,
            part,
            last: got_last,
            piece,
        } = postcard::from_bytes(&frame(group, i, last, &piece)).unwrap()
        else {
            panic!("not EpochCommit");
        };
        assert_eq!((&got_group[..], part, got_last), (group, i as u16, last));
        parts_heap += piece.heap();
        let t = parts.take(due, part, got_last, piece, bytes);
        assert_eq!(t.dropped, None);
        match t.part {
            Part::Held => assert!(!last),
            Part::Whole(due, got) => {
                assert_eq!(due, 9);
                out = Some(join_commit(got).unwrap());
            }
            Part::NotTaken(why) => panic!("part {i}: {why:?}"),
        }
    }
    let out = out.unwrap();
    assert!(
        out.heap() <= parts_heap,
        "joined {} B, parts {parts_heap} B",
        out.heap()
    );
    assert_eq!(&out, whole);
    (total, n)
}

#[test]
fn tiny_items_are_charged_their_decoded_size() {
    // A keyholder's parts of `Ratchet` versions of zeros: 5 B each encoded, 48 B
    // decoded, and every part passes `check_items`.
    let ratchet = VersionOut {
        b: 0,
        v: 0,
        pool: pool::ACCOUNTS,
        make: VersionMake::Ratchet { from_v: 0 },
    };
    assert_eq!(encoded_len(&ratchet), 5);
    let mut piece = CommitPiece {
        versions: vec![ratchet; PIECE_MAX_BYTES / 5],
        ..CommitPiece::default()
    };
    while frame_len("c:g", 1, false, &piece) > PIECE_MAX_BYTES {
        piece.versions.pop();
    }
    piece.versions.shrink_to_fit();
    piece.check_items().unwrap();
    let bytes = frame_len("c:g", 1, false, &piece);
    let decoded = piece.versions.len() * mem::size_of::<VersionOut>();
    assert!(decoded > 8 * bytes, "{decoded} B from {bytes} B");
    let mut parts: Parts<u64, CommitPiece> = Parts::new(Seq::Commit);
    let mut held = 0usize;
    loop {
        let t = parts.take(1, held as u16, false, piece.clone(), bytes);
        match t.part {
            Part::Held => held += 1,
            Part::NotTaken(NotTaken::TooLarge) => break,
            other => panic!("{other:?}"),
        }
        assert!(held * decoded <= COMMIT_MAX_BYTES, "{held} parts held");
    }
    assert!(held * decoded <= COMMIT_MAX_BYTES, "{held} parts held");
    assert_eq!(parts.held(), 0);
    // The same items as drops: 1 B encoded, 8 B decoded.
    let drops = CommitPiece {
        drops: vec![0; 40_000],
        ..CommitPiece::default()
    };
    assert_eq!(drops.heap(), 40_000 * 8);
    let mut q: Parts<u64, CommitPiece> = Parts::with_cap(1_000_000);
    let t = q.take(1, 0, false, drops, 40_010);
    assert_eq!(t.part, Part::Held);
    assert!(q.held() >= 320_000, "{}", q.held());
}

#[test]
fn a_full_rekey_at_100k_fits_the_commit_cap() {
    // A KeyholdersRemove at 100k seats: 1613 buckets × 62 seats, every bucket
    // re-versioned by rows during a seed roll (every row under s + 1), a seal per
    // version, a keyring base of 147 KB (part 10: 91 B a version) and a new KRK to
    // each remaining keyholder. Ids are random u64, so every varint is full width.
    let mut rng = Rng(100_000);
    let group = format!("c:{}", "g".repeat(62));
    let full = (1u64 << 62) - 1;
    let mut whole = CommitPiece {
        header: Some(header(1119)),
        ..CommitPiece::default()
    };
    for _ in 0..1613 {
        let (b, v) = (rng.next() | (1 << 63), rng.next() | (1 << 63));
        whole.versions.push(VersionOut {
            b,
            v,
            pool: pool::ACCOUNTS,
            make: VersionMake::Keep {
                from_v: rng.next() | (1 << 63),
                mask: full,
            },
        });
        let rows: Vec<u8> = (0..62 * ROW_BYTES).map(|_| rng.next() as u8).collect();
        whole.rows.push(RowsOut {
            b,
            v,
            s: 1 << 28,
            up: full,
            rows,
        });
        whole.seals.push(SealOut {
            b,
            v,
            bytes: rng.bytes::<60>().to_vec(),
        });
    }
    assert_eq!(whole.versions.len() * BUCKET_SEATS, 100_006);
    put_keyring_entry(&mut whole.keyring, &vec![0x6b; 1613 * 91]).unwrap();
    for n in 0..7 {
        whole.krk.push(KrkOut {
            to: holder(n),
            from_kx: [0xee; 32],
            bytes: vec![n; KRK_WELCOME_BYTES],
        });
    }
    whole.check_whole().unwrap();
    let (bytes, parts) = send_and_take(&group, &whole);
    eprintln!("full re-key at 100k: {bytes} B in {parts} parts");
    assert!(bytes <= COMMIT_MAX_BYTES, "{bytes}");
    assert!(bytes < 6_600_000, "about 6.4 MB, got {bytes}");
    assert!((110..=125).contains(&parts), "{parts}");
}

#[test]
fn a_join_of_256_cuts_and_joins() {
    let mut rng = Rng(256);
    let mut whole = CommitPiece {
        header: Some(header(256 * 71 + 400)),
        ..CommitPiece::default()
    };
    let seats: Vec<GkSeat> = (0..256)
        .map(|_| GkSeat {
            m: GkMember::Account(rng.bytes()),
            sk: rng.bytes(),
            sx: rng.bytes(),
        })
        .collect();
    let mut sorted = seats.clone();
    sorted.sort();
    for (i, chunk) in sorted.chunks(62).enumerate() {
        let (b, v) = (rng.next(), rng.next());
        whole.versions.push(VersionOut {
            b,
            v,
            pool: pool::ACCOUNTS,
            make: VersionMake::Seats(chunk.to_vec()),
        });
        let rows: Vec<Vec<u8>> = chunk.iter().map(|_| row(i as u8)).collect();
        whole
            .rows
            .push(RowsOut::pack(b, v, 3, rows.iter().map(|r| (&r[..], false))).unwrap());
        whole.seals.push(SealOut {
            b,
            v,
            bytes: row(0xcc),
        });
        for s in chunk {
            whole.welcomes.push(WelcomeOut {
                seat: *s,
                b,
                v,
                s: 3,
                bytes: vec![i as u8; SEAT_WELCOME_BYTES],
            });
        }
    }
    put_keyring_entry(&mut whole.keyring, &[0x6c; 119 + 5 * 91]).unwrap();
    // A gated Join in a stored group, the fattest kind: 256 names in the header and a
    // row beside each welcome (open choice 24). Part 10's 434 KB is the welcomes alone.
    let (bytes, parts) = send_and_take("c:g", &whole);
    eprintln!("Join of 256: {bytes} B in {parts} parts");
    assert!(
        (256 * SEAT_WELCOME_BYTES..520_000).contains(&bytes),
        "{bytes}"
    );
    assert!(parts <= 10, "{parts}");
}

#[test]
fn a_due_of_every_exit_at_100k_fits_its_cap() {
    // An admin revokes access for every member of a non-gated 100k group: only a
    // gated exit batch closes at a count, so one opening due lists every exit.
    let mut rng = Rng(92_000);
    let exits: Vec<ExitIn> = (0..100_000u64)
        .map(|seq| ExitIn {
            seq,
            seat: GkSeat {
                m: GkMember::Account(rng.bytes()),
                sk: rng.bytes(),
                sx: rng.bytes(),
            },
            b: rng.next() | (1 << 63),
        })
        .collect();
    let group = format!("c:{}", "g".repeat(62));
    let frame = |part: u16, last: bool, exits: Vec<ExitIn>| ServerMessage::EpochDue {
        group: group.clone(),
        due: u64::MAX,
        part,
        last,
        piece: Box::new(DuePiece {
            kind: due::EXITS,
            parent: [0xd0; 32],
            deadline_ms: 4000,
            keyring_at: (u32::MAX, u32::MAX),
            exits,
            exits_upto: u64::MAX,
            roll_due: true,
            ..DuePiece::default()
        }),
    };
    // Cut as the relay would: as many exits a part as fit 56 KiB, a 3-byte `exits`
    // length counted.
    let fixed = encoded_len(&frame(u16::MAX, false, vec![])) + 2;
    let mut chunks = vec![Vec::new()];
    let mut used = fixed;
    for e in &exits {
        let n = encoded_len(e);
        if used + n > PIECE_MAX_BYTES {
            chunks.push(Vec::new());
            used = fixed;
        }
        used += n;
        chunks.last_mut().unwrap().push(*e);
    }
    let count = chunks.len();
    let mut parts: Parts<u64, DuePiece> = Parts::new(Seq::Due);
    let (mut wire, mut out) = (0, None);
    for (i, chunk) in chunks.into_iter().enumerate() {
        let last = i + 1 == count;
        let bytes = postcard::to_allocvec(&frame(i as u16, last, chunk)).unwrap();
        let len = bytes.len();
        assert!(len <= PIECE_MAX_BYTES, "frame {i}: {len}");
        wire += len;
        let ServerMessage::EpochDue {
            due,
            part,
            last: got_last,
            piece,
            ..
        } = postcard::from_bytes(&bytes).unwrap()
        else {
            panic!("not EpochDue");
        };
        let t = parts.take(due, part, got_last, *piece, len);
        assert_eq!(t.dropped, None);
        match t.part {
            Part::Held => assert!(!last),
            Part::Whole(_, got) => {
                out = Some(got.into_iter().flat_map(|p| p.exits).collect::<Vec<_>>())
            }
            Part::NotTaken(why) => panic!("part {i} of {count}: {why:?}"),
        }
    }
    eprintln!("due of 100k exits: {wire} B in {count} parts");
    assert!(wire > 4 * 1024 * 1024, "{wire}");
    assert_eq!(out, Some(exits));
}

#[test]
fn commits_refuse_misplaced_headers_and_counts() {
    let mut keyring = Vec::new();
    put_keyring_entry(&mut keyring, &[1; 40]).unwrap();
    let base = CommitPiece {
        header: Some(header(100)),
        keyring: keyring.clone(),
        ..CommitPiece::default()
    };
    join_commit(vec![base.clone()]).unwrap();
    assert!(join_commit(vec![]).is_err());
    let no_header = CommitPiece {
        header: None,
        ..base.clone()
    };
    assert_eq!(
        join_commit(vec![no_header.clone()]),
        Err(Bad::Value("commit header"))
    );
    assert_eq!(
        join_commit(vec![base.clone(), base.clone()]),
        Err(Bad::Value("header after part 0"))
    );
    // The keyring split over two parts is one entry.
    let (a, b) = keyring.split_at(10);
    let p0 = CommitPiece {
        keyring: a.to_vec(),
        ..base.clone()
    };
    let p1 = CommitPiece {
        header: None,
        keyring: b.to_vec(),
        ..CommitPiece::default()
    };
    assert_eq!(join_commit(vec![p0, p1.clone()]).unwrap(), base);
    // No keyring, or two entries.
    assert!(join_commit(vec![CommitPiece {
        keyring: vec![],
        ..base.clone()
    }])
    .is_err());
    let mut two = keyring.clone();
    put_keyring_entry(&mut two, &[2; 40]).unwrap();
    assert!(join_commit(vec![CommitPiece {
        keyring: two,
        ..base.clone()
    }])
    .is_err());
    // Nine KRK welcomes; 257 welcomes.
    let krk = KrkOut {
        to: holder(1),
        from_kx: [0; 32],
        bytes: vec![0; KRK_WELCOME_BYTES],
    };
    assert_eq!(
        join_commit(vec![CommitPiece {
            krk: vec![krk; MAX_KEYHOLDERS + 1],
            ..base.clone()
        }]),
        Err(Bad::Count("commit keyring welcomes"))
    );
    let welcome = WelcomeOut {
        seat: seat(1),
        b: 1,
        v: 1,
        s: 1,
        bytes: vec![0; SEAT_WELCOME_BYTES],
    };
    assert_eq!(
        join_commit(vec![CommitPiece {
            welcomes: vec![welcome; MAX_JOINERS + 1],
            ..base.clone()
        }]),
        Err(Bad::Count("commit welcomes"))
    );
    // An item of a wrong length.
    assert!(join_commit(vec![CommitPiece {
        seals: vec![SealOut {
            b: 1,
            v: 1,
            bytes: vec![0; 59]
        }],
        ..base.clone()
    }])
    .is_err());

    // Cutting: no header, a header that cannot fit, a tiny budget.
    assert!(cut_commit(no_header, 1000).is_err());
    assert_eq!(
        cut_commit(base.clone(), 100),
        Err(Bad::TooLarge("commit header"))
    );
    let pieces = cut_commit(base.clone(), 200).unwrap();
    assert!(pieces.len() > 1);
    assert!(pieces.iter().all(|p| encoded_len(p) <= 200));
    assert_eq!(join_commit(pieces).unwrap(), base);
    let fat = CommitPiece {
        welcomes: vec![WelcomeOut {
            seat: seat(1),
            b: 1,
            v: 1,
            s: 1,
            bytes: vec![0; SEAT_WELCOME_BYTES],
        }],
        ..base.clone()
    };
    assert_eq!(cut_commit(fat, 1000), Err(Bad::TooLarge("commit item")));
}
