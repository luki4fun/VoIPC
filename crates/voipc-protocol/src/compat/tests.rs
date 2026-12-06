use super::*;
use crate::codec::{encode_server_msg, try_decode_frame};
use crate::messages::AdminOp;
use bytes::BytesMut;
use serde_json::Value;
use serde_reflection::{Tracer, TracerConfig};
use std::collections::BTreeSet;

fn golden(v: u32) -> Value {
    let path = format!("{}/tests/golden/v{v}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A format with every named type spelled out, so that two versions
/// compare by what goes over the wire, not by type names.
fn expand(reg: &Value, f: &Value) -> Value {
    match f {
        Value::Object(m) if m.len() == 1 && m.contains_key("TYPENAME") => {
            expand(reg, &reg[m["TYPENAME"].as_str().unwrap()])
        }
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, v)| (k.clone(), expand(reg, v))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(|v| expand(reg, v)).collect()),
        other => other.clone(),
    }
}

/// The guard: every message whose layout at an older protocol differs
/// from today's is in `RESHAPED`, and nothing else is.
#[test]
fn reshaped_names_every_changed_message() {
    let now = golden(PROTOCOL_VERSION);
    let mut found = BTreeSet::new();
    for v in OLDEST_RELAY_PROTOCOL..PROTOCOL_VERSION {
        let old = golden(v);
        for (side, name) in [
            (Side::Client, "ClientMessage"),
            (Side::Server, "ServerMessage"),
        ] {
            for (i, variant) in old[name]["ENUM"].as_object().unwrap() {
                if expand(&old, variant) != expand(&now, &now[name]["ENUM"][i]) {
                    found.insert((v, side, i.parse::<u32>().unwrap()));
                }
            }
        }
    }
    let spans = RESHAPED_SPANS
        .iter()
        .flat_map(|&(from, to, s, i, _)| (from..=to).map(move |v| (v, s, i)));
    let listed: BTreeSet<_> = RESHAPED
        .iter()
        .map(|&(v, s, i, _)| (v, s, i))
        .chain(spans)
        .collect();
    assert_eq!(
        found, listed,
        "a message changed layout: add its row to RESHAPED and handle it"
    );
}

/// The counts match what each golden file recorded.
#[test]
fn message_counts_match_the_golden_files() {
    for v in OLDEST_RELAY_PROTOCOL..PROTOCOL_VERSION {
        let n = golden(v)["ClientMessage"]["ENUM"]
            .as_object()
            .unwrap()
            .len() as u32;
        assert_eq!(client_messages(v), n, "protocol {v}");
    }
}

/// Each old shape, traced, is what its golden file recorded.
#[test]
fn old_shapes_match_the_golden_files() {
    fn traced<'de, T: Deserialize<'de>>() -> Value {
        let mut tracer = Tracer::new(TracerConfig::default());
        // An enum inside RelayAccounts, traced through all its variants first, and those
        // inside a channel and a share
        tracer.trace_simple_type::<Registration>().unwrap();
        tracer.trace_simple_type::<ProximityMode>().unwrap();
        tracer.trace_simple_type::<Codec27>().unwrap();
        tracer.trace_simple_type::<T>().unwrap();
        serde_json::to_value(tracer.registry().unwrap()).unwrap()
    }
    let variant = |v: u32, path: &[&str]| {
        let g = golden(v);
        let mut f = &g;
        for p in path {
            f = &f[*p];
        }
        expand(&g, f)
    };
    let shape = |reg: Value, name: &str| expand(&reg, &reg[name]);
    let cases = [
        (
            traced::<Reset12>(),
            "Reset",
            variant(12, &["AuthContinue", "ENUM", "6", "Reset"]),
        ),
        (
            traced::<Authenticated12>(),
            "Authenticated",
            variant(12, &["ServerMessage", "ENUM", "0", "Authenticated"]),
        ),
        (
            traced::<Authenticated13>(),
            "Authenticated",
            variant(13, &["ServerMessage", "ENUM", "0", "Authenticated"]),
        ),
        (
            traced::<Authenticated14>(),
            "Authenticated",
            variant(14, &["ServerMessage", "ENUM", "0", "Authenticated"]),
        ),
        (
            traced::<EmoteAdd14>(),
            "EmoteAdd",
            variant(14, &["ClientMessage", "ENUM", "45", "EmoteAdd"]),
        ),
        (
            traced::<EmoteList14>(),
            "EmoteList",
            variant(14, &["ServerMessage", "ENUM", "56", "EmoteList"]),
        ),
        (
            traced::<EmoteTicket14>(),
            "EmoteTicket",
            variant(14, &["ServerMessage", "ENUM", "57", "EmoteTicket"]),
        ),
        (
            traced::<AdminLoad25>(),
            "AdminLoad",
            variant(25, &["ServerMessage", "ENUM", "90", "AdminLoad"]),
        ),
    ];
    let cases = cases
        .into_iter()
        .chain((OLDEST_RELAY_PROTOCOL..25).flat_map(|v| {
            [
                (
                    traced::<Direct24>(),
                    "EncryptedDirectChatMessage",
                    variant(
                        v,
                        &["ServerMessage", "ENUM", "32", "EncryptedDirectChatMessage"],
                    ),
                ),
                (
                    traced::<Poke24>(),
                    "PokeReceived",
                    variant(v, &["ServerMessage", "ENUM", "36", "PokeReceived"]),
                ),
            ]
        }))
        .chain((OLDEST_RELAY_PROTOCOL..16).flat_map(|v| {
            [
                (
                    traced::<UserJoined15>(),
                    "UserJoined",
                    variant(v, &["ServerMessage", "ENUM", "3", "UserJoined"]),
                ),
                (
                    traced::<UserList15>(),
                    "UserList",
                    variant(v, &["ServerMessage", "ENUM", "5", "UserList"]),
                ),
                (
                    traced::<ChannelUsers15>(),
                    "ChannelUsers",
                    variant(v, &["ServerMessage", "ENUM", "18", "ChannelUsers"]),
                ),
            ]
        }));
    let cases = cases.chain((OLDEST_RELAY_PROTOCOL..28).flat_map(|v| {
        let client = |i: &str, name: &str| variant(v, &["ClientMessage", "ENUM", i, name]);
        let server = |i: &str, name: &str| variant(v, &["ServerMessage", "ENUM", i, name]);
        let mut at = vec![
            (
                traced::<SetChannelOptions27>(),
                "SetChannelOptions",
                client("12", "SetChannelOptions"),
            ),
            (
                traced::<StartScreenShare27>(),
                "StartScreenShare",
                client("19", "StartScreenShare"),
            ),
            (
                traced::<WatchScreenShare27>(),
                "WatchScreenShare",
                client("21", "WatchScreenShare"),
            ),
            (
                traced::<ChannelList27>(),
                "ChannelList",
                server("2", "ChannelList"),
            ),
            (
                traced::<ChannelCreated27>(),
                "ChannelCreated",
                server("13", "ChannelCreated"),
            ),
            (
                traced::<ChannelUpdated27>(),
                "ChannelUpdated",
                server("16", "ChannelUpdated"),
            ),
            (
                traced::<WatchingScreenShare27>(),
                "WatchingScreenShare",
                server("24", "WatchingScreenShare"),
            ),
        ];
        if v >= 21 {
            at.push((
                traced::<ChannelListMore27>(),
                "ChannelListMore",
                server("84", "ChannelListMore"),
            ));
        }
        at
    }));
    for (reg, name, want) in cases {
        assert_eq!(shape(reg, name), want, "{name}");
    }
    // EmoteRemove at 14 is one name, which the encoder writes bare
    assert_eq!(
        variant(14, &["ClientMessage", "ENUM", "46", "EmoteRemove"]),
        serde_json::json!({ "STRUCT": [{ "name": "STR" }] })
    );
}

/// `ServerMessage::AdminLoad` at 25 as the golden file has it, around the report. The
/// decode arm reads `LoadReport25` alone: one field's variant has that field's bytes.
#[derive(Serialize, Deserialize)]
#[serde(rename = "AdminLoad")]
struct AdminLoad25 {
    report: LoadReport25,
}

#[test]
fn the_load_view_of_a_relay_at_25_has_no_edges_or_groups() {
    let report = LoadReport25 {
        online: 3,
        max_users: 10,
        in_rooms: 2,
        lobby: 1,
        live_lobby: 500,
        shares: vec![ShareLoad25 {
            channel_id: 4,
            sharer: "ann".into(),
            viewers: 2,
            cap: 32,
            kbps: 7500,
        }],
        video_kbps: 15_000,
        video_budget_kbps: 1_000_000,
        rss_mib: 60,
        cpu_secs: 9,
        udp_dropped: 1,
        last_minute: vec!["a".into()],
        warnings: vec!["w".into()],
    };
    let payload = postcard::to_allocvec(&(ADMIN_LOAD, AdminLoad25 { report })).unwrap();
    let ServerMessage::AdminLoad { report } = decode_server_msg_from(&payload, 25).unwrap() else {
        panic!("not AdminLoad");
    };
    assert!(report.edges.is_empty());
    assert!(report.groups.is_empty());
    assert_eq!((report.online, report.udp_dropped), (3, 1));
    assert_eq!(report.warnings, ["w"]);
    assert_eq!(
        report.shares,
        [ShareLoad {
            channel_id: 4,
            sharer: "ann".into(),
            viewers: 2,
            cap: 32,
            kbps: 7500,
            on_edges: 0,
        }]
    );
    // Today's comes through as it is
    let edge = EdgeLoad {
        name: "e1".into(),
        online: true,
        ..Default::default()
    };
    let msg = ServerMessage::AdminLoad {
        report: LoadReport {
            edges: vec![edge.clone()],
            ..Default::default()
        },
    };
    let bytes = encode_server_msg(&msg).unwrap();
    let ServerMessage::AdminLoad { report } =
        decode_server_msg_from(&bytes[4..], PROTOCOL_VERSION).unwrap()
    else {
        panic!("not AdminLoad");
    };
    assert_eq!(report.edges, [edge]);
}

/// The payloads of the frames, each checked to be exactly one frame.
fn frames(framed: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    framed
        .into_iter()
        .map(|f| {
            let mut buf = BytesMut::from(&f[..]);
            let payload = try_decode_frame(&mut buf).unwrap().unwrap();
            assert!(buf.is_empty());
            payload
        })
        .collect()
}

fn emote(name: &str) -> Emote {
    Emote {
        name: name.into(),
        hash: [7; 32],
        sticker: true,
        pack: "p".into(),
        len: 900,
        w: 64,
        h: 32,
    }
}

#[test]
fn today_passes_through() {
    let msg = ClientMessage::EmoteRemove {
        names: vec!["a".into()],
    };
    assert_eq!(
        encode_client_msg_for(&msg, PROTOCOL_VERSION).unwrap(),
        vec![encode_client_msg(&msg).unwrap()]
    );
    let msg = ServerMessage::EmoteTicket {
        hash: [1; 32],
        name: "n".into(),
        ticket: "t".into(),
    };
    let bytes = encode_server_msg(&msg).unwrap();
    assert!(matches!(
        decode_server_msg_from(&bytes[4..], PROTOCOL_VERSION).unwrap(),
        ServerMessage::EmoteTicket { name, .. } if name == "n"
    ));
}

#[test]
fn unchanged_messages_keep_their_bytes() {
    let msg = ClientMessage::JoinChannel {
        channel_id: 3,
        password: None,
    };
    for v in OLDEST_RELAY_PROTOCOL..PROTOCOL_VERSION {
        assert_eq!(
            encode_client_msg_for(&msg, v).unwrap(),
            vec![encode_client_msg(&msg).unwrap()]
        );
    }
    let msg = ServerMessage::ChannelList { channels: vec![] };
    let bytes = encode_server_msg(&msg).unwrap();
    assert!(matches!(
        decode_server_msg_from(&bytes[4..], 12).unwrap(),
        ServerMessage::ChannelList { .. }
    ));
}

fn restrict() -> ClientMessage {
    ClientMessage::AdminRestrict {
        user_id: 1,
        voice: true,
        text: false,
        duration_secs: 60,
        reason: String::new(),
    }
}

#[test]
fn what_an_older_relay_never_heard_of_is_refused() {
    let cases = [
        (ClientMessage::FileCancel { hash: [0; 32] }, 12),
        (ClientMessage::EmoteStickers { on: true }, 13),
        (ClientMessage::EmoteAdd { emote: emote("ab") }, 13),
        (
            ClientMessage::EmoteMove {
                names: vec![],
                pack: None,
                sticker: None,
            },
            14,
        ),
        (
            ClientMessage::Account(AccountRequest::RecoveryKeyNew {
                secret: vec![],
                recovery_slot: vec![],
                reset_key: vec![],
                totp: None,
                recovery_code: None,
            }),
            12,
        ),
        (
            ClientMessage::Account(AccountRequest::Admin {
                op: AdminOp::Groups,
                code: None,
            }),
            15,
        ),
        (
            ClientMessage::Authenticate {
                username: String::new(),
                protocol_version: 16,
                app_version: String::new(),
                identity_key: None,
                prekey_bundle: None,
                account: Some(AccountStart::Providers),
            },
            16,
        ),
        (
            ClientMessage::Authenticate {
                username: String::new(),
                protocol_version: 17,
                app_version: String::new(),
                identity_key: None,
                prekey_bundle: None,
                account: Some(AccountStart::ProviderResumeInvited {
                    ticket: vec![],
                    invite: String::new(),
                }),
            },
            17,
        ),
        (
            ClientMessage::AuthContinue(AuthContinue::ProviderProof { signature: vec![] }),
            16,
        ),
        (ClientMessage::Account(AccountRequest::ProviderList), 16),
        (
            ClientMessage::Account(AccountRequest::PairDecline { pair: 1 }),
            16,
        ),
        (
            ClientMessage::Account(AccountRequest::Admin {
                op: AdminOp::ModLog { before: 0 },
                code: None,
            }),
            18,
        ),
        (
            ClientMessage::Account(AccountRequest::Admin {
                op: AdminOp::ModNote {
                    channel_id: 1,
                    target: String::new(),
                    message: String::new(),
                    on: true,
                },
                code: None,
            }),
            18,
        ),
        (
            ClientMessage::Account(AccountRequest::Admin {
                op: AdminOp::RemovePosts {
                    name: "dan".into(),
                    window_secs: 3600,
                },
                code: None,
            }),
            18,
        ),
        (restrict(), 18),
        (ClientMessage::ReportTakersGet, 18),
        (
            ClientMessage::AdminBansPage {
                search: String::new(),
                offset: 0,
            },
            19,
        ),
        (
            ClientMessage::EdgeFailed {
                sharer_user_id: 1,
                placement: 2,
            },
            25,
        ),
    ];
    for (msg, v) in cases {
        assert!(
            matches!(encode_client_msg_for(&msg, v), Err(ProtocolError::NotOnThisRelay(p)) if p == v),
            "{msg:?} at {v}"
        );
    }
    // ... and the same messages are fine where they exist
    assert!(encode_client_msg_for(&ClientMessage::FileCancel { hash: [0; 32] }, 13).is_ok());
    assert!(encode_client_msg_for(&ClientMessage::EmoteStickers { on: true }, 14).is_ok());
    assert!(encode_client_msg_for(
        &ClientMessage::Account(AccountRequest::Admin {
            op: AdminOp::ModLog { before: 0 },
            code: None,
        }),
        PROTOCOL_VERSION,
    )
    .is_ok());
    assert!(encode_client_msg_for(
        &ClientMessage::Account(AccountRequest::Admin {
            op: AdminOp::RemovePosts {
                name: "dan".into(),
                window_secs: 0,
            },
            code: None,
        }),
        PROTOCOL_VERSION,
    )
    .is_ok());
    assert_eq!(
        encode_client_msg_for(&restrict(), PROTOCOL_VERSION).unwrap(),
        vec![encode_client_msg(&restrict()).unwrap()]
    );
}

/// One of everything the move added, in the order of the enums.
fn the_moves_requests() -> Vec<AccountRequest> {
    let ops = [
        AdminOp::ImportFacts,
        AdminOp::ImportBegin {
            guild_id: "1".into(),
            options: ImportOptions {
                channels: true,
                roles: true,
                permissions: true,
                members: true,
                bans: true,
                emotes: true,
                messages: true,
                threads: true,
                pins: true,
                reactions: true,
                anonymise: true,
                acknowledged: true,
            },
            backup_taken: false,
        },
        AdminOp::ImportCategories {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportChannels {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportEmote {
            run: 1,
            dc_id: 1,
            name: "ab".into(),
        },
        AdminOp::ImportThreads {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportMessages {
            run: 1,
            channel: 1,
            thread: None,
            high: 1,
            rows: vec![],
        },
        AdminOp::ImportCursors { after: 0 },
        AdminOp::ImportEnd {
            run: 1,
            report: String::new(),
        },
        AdminOp::ImportReport { run: 1 },
        AdminOp::ImportUndoPreview { run: 1 },
        AdminOp::ImportRoles {
            run: 1,
            roles: vec![],
        },
        AdminOp::ImportMembers {
            run: 1,
            members: vec![],
        },
        AdminOp::ImportBans {
            run: 1,
            bans: vec![],
        },
        AdminOp::MoveAccounts {
            search: String::new(),
            offset: 0,
            filter: MoveFilter::All,
        },
        AdminOp::MoveStatus,
        AdminOp::PowerWaiting { offset: 0 },
        AdminOp::PowerAnswer {
            id: [0; 16],
            group: String::new(),
            grant: false,
        },
        AdminOp::MoveExclude {
            dc_id: "1".into(),
            on: true,
            erase: false,
        },
        AdminOp::MoveExcluded {
            after: String::new(),
        },
        AdminOp::ImportUndo { run: 1 },
        AdminOp::ArchiveDelete {
            target: ArchiveTarget::Author { id: "1".into() },
        },
        AdminOp::ArchiveWishes { after: None },
    ];
    ops.into_iter()
        .map(|op| AccountRequest::Admin { op, code: None })
        .chain([
            AccountRequest::ArchiveFetch {
                channel_id: 1,
                thread: String::new(),
                before: String::new(),
                pinned: false,
            },
            AccountRequest::ArchiveSearch {
                channel_id: 1,
                query: "a".into(),
                from: String::new(),
            },
            AccountRequest::ArchiveMine {
                action: ArchiveAction::Count,
                scope: ArchiveScope::Everything,
            },
        ])
        .collect()
}

/// The arm that names them is the only thing between them and a relay that reads
/// another step at that index, or none: `Account` is a message every relay knows.
#[test]
fn the_move_is_refused_below_20_and_goes_at_20() {
    for req in the_moves_requests() {
        let msg = ClientMessage::Account(req);
        for v in OLDEST_RELAY_PROTOCOL..20 {
            assert!(
                matches!(encode_client_msg_for(&msg, v), Err(ProtocolError::NotOnThisRelay(p)) if p == v),
                "{msg:?} at {v}"
            );
        }
        assert_eq!(
            encode_client_msg_for(&msg, 20).unwrap(),
            vec![encode_client_msg(&msg).unwrap()]
        );
    }
    // Moderation's are not touched by the arm: fine at 19
    assert!(encode_client_msg_for(
        &ClientMessage::Account(AccountRequest::Admin {
            op: AdminOp::ModLog { before: 0 },
            code: None,
        }),
        19,
    )
    .is_ok());
}

/// The live path's frames, and what an older relay does with them: it never hears of
/// them, and an app knows at the frame it would have sent. `Account` is a message every
/// relay knows, so its one request needs an arm of its own.
#[test]
fn an_older_relay_never_hears_of_the_live_path() {
    let frames = [
        ClientMessage::JoinTextChannels {
            channels: vec![1],
            quiet: vec![],
        },
        ClientMessage::KeyCheck {
            channel_id: 1,
            restart: true,
        },
        ClientMessage::OpenSessions {
            channel_id: 1,
            targets: vec![2],
        },
        ClientMessage::SessionHello {
            to: 2,
            message_type: 3,
            ciphertext: vec![0],
        },
        ClientMessage::DistributeSenderKeys {
            channel_id: 1,
            keys: vec![(2, 2, vec![0])],
        },
        ClientMessage::KeyWanted {
            channel_id: 1,
            from: 2,
            reset: false,
        },
        ClientMessage::RequestChannelPage {
            channel_id: 1,
            after: 0,
        },
        ClientMessage::SetQuiet {
            channels: vec![1],
            quiet: true,
        },
        ClientMessage::RenewSessionKeys {
            signed_prekey_id: 2,
            signed_prekey: vec![0],
            signed_prekey_signature: vec![0],
            kyber_prekey_id: 2,
            kyber_prekey: vec![0],
            kyber_prekey_signature: vec![0],
        },
        ClientMessage::Account(AccountRequest::ArchiveChannels),
    ];
    for msg in frames {
        for v in OLDEST_RELAY_PROTOCOL..21 {
            assert!(
                matches!(encode_client_msg_for(&msg, v), Err(ProtocolError::NotOnThisRelay(p)) if p == v),
                "{msg:?} at {v}"
            );
        }
        assert_eq!(
            encode_client_msg_for(&msg, 21).unwrap(),
            vec![encode_client_msg(&msg).unwrap()]
        );
    }
    // Today's frames for the same acts still go there
    assert!(encode_client_msg_for(
        &ClientMessage::JoinChannel {
            channel_id: 1,
            password: None,
        },
        20,
    )
    .is_ok());
}

/// The kept path's frames: a channel writer on an older relay stays on `EpochPut`.
#[test]
fn an_older_relay_never_hears_of_the_kept_path() {
    let conv = || "c:0".to_string();
    let frames = [
        AccountRequest::LogJoinMany {
            convs: vec![conv()],
        },
        AccountRequest::ChainPut {
            conv: conv(),
            epoch: 1 << 12,
            self_wrap: Some(vec![0; 60]),
            step: None,
            link: None,
            wraps: vec![],
            buckets: vec![],
            seals: vec![],
            last: true,
        },
        AccountRequest::LogMemberIds {
            conv: conv(),
            after: None,
        },
        AccountRequest::ChainFetch {
            conv: conv(),
            after: -500,
        },
        AccountRequest::WrapsPage {
            conv: conv(),
            asks: vec![],
        },
        AccountRequest::OwnChains {
            conv: conv(),
            before: None,
        },
        AccountRequest::OwnBuckets {
            conv: conv(),
            after: None,
        },
        AccountRequest::BucketLists {
            conv: conv(),
            wanted: vec![],
        },
        AccountRequest::OwnChainRows {
            conv: conv(),
            chain: 1,
            after: None,
        },
        AccountRequest::VaultPage {
            k: "pins.0".to_string(),
        },
    ];
    for req in frames {
        let msg = ClientMessage::Account(req);
        for v in OLDEST_RELAY_PROTOCOL..21 {
            assert!(
                matches!(encode_client_msg_for(&msg, v), Err(ProtocolError::NotOnThisRelay(p)) if p == v),
                "{msg:?} at {v}"
            );
        }
        assert_eq!(
            encode_client_msg_for(&msg, 21).unwrap(),
            vec![encode_client_msg(&msg).unwrap()]
        );
    }
    // What stays for them: the epoch path, and direct conversations everywhere
    assert!(encode_client_msg_for(
        &ClientMessage::Account(AccountRequest::EpochPut {
            conv: conv(),
            epoch: 1,
            wraps: vec![],
        }),
        20,
    )
    .is_ok());
}

/// A step added later and left out of that list fails here, not on someone's relay.
#[test]
fn the_list_of_the_moves_requests_is_whole() {
    // The index of what a request carries: the outer one, or the op's inside `Admin`
    let (mut ops, mut requests) = (BTreeSet::new(), BTreeSet::new());
    for req in the_moves_requests() {
        let bytes = postcard::to_allocvec(&req).unwrap();
        let (outer, rest) = postcard::take_from_bytes::<u32>(&bytes).unwrap();
        if matches!(req, AccountRequest::Admin { .. }) {
            ops.insert(postcard::take_from_bytes::<u32>(rest).unwrap().0);
        } else {
            requests.insert(outer);
        }
    }
    let added = |name: &str| -> BTreeSet<u32> {
        let was = golden(19)[name]["ENUM"].as_object().unwrap().len() as u32;
        let now = golden(20)[name]["ENUM"].as_object().unwrap().len() as u32;
        (was..now).collect()
    };
    assert_eq!(ops, added("AdminOp"));
    assert_eq!(requests, added("AccountRequest"));
    assert_eq!((ops.len(), requests.len()), (23, 3));
}

#[test]
fn rosters_from_an_older_relay_come_without_badges() {
    let old = UserInfo15 {
        user_id: 7,
        username: "ann".into(),
        channel_id: 2,
        is_muted: true,
        is_deafened: false,
        is_screen_sharing: false,
        is_admin: false,
        shares_history: true,
        account: Some([5; 16]),
        is_moderator: true,
    };
    let bytes = postcard::to_allocvec(&(USER_JOINED, UserJoined15 { user: old })).unwrap();
    for v in OLDEST_RELAY_PROTOCOL..16 {
        let ServerMessage::UserJoined { user } = decode_server_msg_from(&bytes, v).unwrap() else {
            panic!("UserJoined at {v}");
        };
        assert_eq!(
            (
                user.username.as_str(),
                user.account,
                user.is_moderator,
                user.badges.len()
            ),
            ("ann", Some([5; 16]), true, 0)
        );
    }
    let list = postcard::to_allocvec(&(
        USER_LIST,
        UserList15 {
            channel_id: 2,
            users: vec![],
        },
    ))
    .unwrap();
    assert!(matches!(
        decode_server_msg_from(&list, 15).unwrap(),
        ServerMessage::UserList { channel_id: 2, .. }
    ));
}

/// The arms above are for the protocols before badges, and only those. As
/// `_` they turned on the first relay of the protocol before today's: all of
/// a 1.7 relay's rosters failed to decode once this app spoke 17.
#[test]
fn rosters_with_badges_decode_at_every_protocol_that_has_them() {
    let user = UserInfo {
        user_id: 7,
        username: "ann".into(),
        channel_id: 2,
        is_muted: false,
        is_deafened: false,
        is_screen_sharing: false,
        is_admin: false,
        shares_history: false,
        account: Some([5; 16]),
        is_moderator: false,
        badges: vec!["crew".into()],
    };
    let messages = [
        ServerMessage::UserJoined { user: user.clone() },
        ServerMessage::UserList {
            channel_id: 2,
            users: vec![user.clone()],
        },
        ServerMessage::ChannelUsers {
            channel_id: 2,
            users: vec![user],
        },
    ];
    for v in 16..=PROTOCOL_VERSION {
        for msg in &messages {
            let bytes = postcard::to_allocvec(msg).unwrap();
            let back = decode_server_msg_from(&bytes, v).unwrap();
            let users = match back {
                ServerMessage::UserJoined { user } => vec![user],
                ServerMessage::UserList { users, .. }
                | ServerMessage::ChannelUsers { users, .. } => users,
                other => panic!("{other:?} at {v}"),
            };
            assert_eq!(users[0].badges, ["crew"], "at {v}");
        }
    }
}

#[test]
fn reset_at_12_drops_the_key_signature() {
    let msg = ClientMessage::AuthContinue(AuthContinue::Reset {
        signature: vec![1, 2],
        key_signature: vec![9; 64],
        auth_secret: vec![3],
        pass_slot: vec![4],
        totp: Some("123456".into()),
        recovery_code: None,
    });
    let f = frames(encode_client_msg_for(&msg, 12).unwrap());
    let (outer, rest) = postcard::take_from_bytes::<u32>(&f[0]).unwrap();
    let (inner, rest) = postcard::take_from_bytes::<u32>(rest).unwrap();
    let reset: Reset12 = postcard::from_bytes(rest).unwrap();
    assert_eq!((outer, inner), (AUTH_CONTINUE, AUTH_CONTINUE_RESET));
    assert_eq!(
        (
            reset.signature,
            reset.auth_secret,
            reset.pass_slot,
            reset.totp
        ),
        (vec![1, 2], vec![3], vec![4], Some("123456".into()))
    );
    // Today's encoding of the same message starts with the same indices
    let now = encode_client_msg(&msg).unwrap();
    assert_eq!(
        &now[4..6],
        &[AUTH_CONTINUE as u8, AUTH_CONTINUE_RESET as u8]
    );
    // A 13 relay gets it as it is
    assert_eq!(encode_client_msg_for(&msg, 13).unwrap(), vec![now]);
}

#[test]
fn emotes_at_14() {
    let f =
        frames(encode_client_msg_for(&ClientMessage::EmoteAdd { emote: emote("ab") }, 14).unwrap());
    let (index, rest) = postcard::take_from_bytes::<u32>(&f[0]).unwrap();
    let add: EmoteAdd14 = postcard::from_bytes(rest).unwrap();
    assert_eq!(
        (index, add.emote.name.as_str(), add.len, add.emote.sticker),
        (EMOTE_ADD, "ab", 900, true)
    );

    let names = vec!["a1".to_string(), "b2".to_string(), "c3".to_string()];
    let f = frames(
        encode_client_msg_for(
            &ClientMessage::EmoteRemove {
                names: names.clone(),
            },
            14,
        )
        .unwrap(),
    );
    let got: Vec<String> = f
        .iter()
        .map(|p| {
            let (index, rest) = postcard::take_from_bytes::<u32>(p).unwrap();
            assert_eq!(index, EMOTE_REMOVE);
            postcard::from_bytes(rest).unwrap()
        })
        .collect();
    assert_eq!(got, names);

    let list = postcard::to_allocvec(&(
        EMOTE_LIST,
        EmoteList14 {
            stickers: true,
            emotes: vec![Emote14::from(&emote("cd"))],
        },
    ))
    .unwrap();
    match decode_server_msg_from(&list, 14).unwrap() {
        ServerMessage::EmoteList { stickers, emotes } => {
            assert!(stickers);
            let e = &emotes[0];
            assert_eq!(
                (e.name.as_str(), e.len, e.w, e.h, e.pack.as_str()),
                ("cd", 0, 0, 0, "p")
            );
        }
        other => panic!("{other:?}"),
    }
    let ticket = postcard::to_allocvec(&(
        EMOTE_TICKET,
        EmoteTicket14 {
            hash: [5; 32],
            ticket: "t".into(),
        },
    ))
    .unwrap();
    match decode_server_msg_from(&ticket, 14).unwrap() {
        ServerMessage::EmoteTicket { hash, name, ticket } => {
            assert_eq!((hash, name.as_str(), ticket.as_str()), ([5; 32], "", "t"))
        }
        other => panic!("{other:?}"),
    }
}

/// A relay before 23 says one `by` for the whole row: the app reads it so, and a row
/// without one as the wait's, ending with the row (W3-17).
#[test]
fn restrictions_from_a_relay_before_23() {
    let row = |by: &str, voice: bool, text: bool, direct: bool| Restriction22 {
        user_id: 7,
        voice,
        text,
        direct,
        expires_in_secs: Some(600),
        by: by.into(),
        reason: String::new(),
    };
    let frame = postcard::to_allocvec(&(
        RESTRICTIONS,
        Restrictions22 {
            list: vec![row("mod", true, false, false), row("", true, true, true)],
        },
    ))
    .unwrap();
    for v in 19..=22 {
        let ServerMessage::Restrictions { list } = decode_server_msg_from(&frame, v).unwrap()
        else {
            panic!("not Restrictions")
        };
        assert_eq!(
            (list[0].by_voice, list[0].by_text, list[0].wait_in_secs),
            (true, false, None),
            "protocol {v}"
        );
        assert_eq!(
            (list[1].by_voice, list[1].by_text, list[1].wait_in_secs),
            (false, false, Some(600))
        );
    }
}

/// A relay before 24 never hears `DeviceForget`: it would not know the request.
#[test]
fn a_device_forget_goes_only_to_a_relay_at_24() {
    let msg = ClientMessage::Account(AccountRequest::DeviceForget {
        device_id: vec![7; 16],
    });
    for v in OLDEST_RELAY_PROTOCOL..24 {
        assert!(
            matches!(
                encode_client_msg_for(&msg, v),
                Err(ProtocolError::NotOnThisRelay(_))
            ),
            "protocol {v}"
        );
    }
    for v in 24..=PROTOCOL_VERSION {
        assert!(encode_client_msg_for(&msg, v).is_ok(), "protocol {v}");
    }
}

#[test]
fn the_group_key_goes_only_to_a_relay_at_26() {
    let msgs = [
        ClientMessage::EpochFetch {
            group: "c:1".into(),
            have: None,
            at: vec![],
            seat: None,
        },
        ClientMessage::KeyholdReplace {
            old: [1; 8],
            pair: crate::gk::EndorsedPair {
                origin: crate::gk::origin::DESKTOP,
                u: 0,
                kem: vec![],
                dh: vec![],
                n: 1,
                made: 0,
                sig: vec![],
            },
        },
        ClientMessage::Account(AccountRequest::SeatKeysPublish {
            kem: vec![],
            dh: vec![],
            n: 1,
            made: 0,
            sig: vec![],
        }),
        ClientMessage::Account(AccountRequest::RowMakers {
            group: "c:1".into(),
            gen: [0; 16],
            sk: [0; 8],
            sx: [0; 8],
            after: None,
        }),
        ClientMessage::Account(AccountRequest::KeptKemPublish {
            kem: vec![],
            sig: vec![],
        }),
    ];
    for msg in &msgs {
        for v in OLDEST_RELAY_PROTOCOL..26 {
            assert!(
                matches!(
                    encode_client_msg_for(msg, v),
                    Err(ProtocolError::NotOnThisRelay(_))
                ),
                "{msg:?} at {v}"
            );
        }
        assert!(encode_client_msg_for(msg, 26).is_ok(), "{msg:?}");
    }
}

#[test]
fn a_bound_proof_reaches_an_older_relay_only_where_it_means_the_same() {
    use crate::types::VaultBlob;
    let bound = ClientMessage::AuthContinue(AuthContinue::DeviceSigBound {
        signature: vec![1, 2, 3],
        bind: vec![9; 64],
        web: false,
    });
    let plain = ClientMessage::AuthContinue(AuthContinue::DeviceSig {
        signature: vec![1, 2, 3],
    });
    // Bound proofs came with 22
    const BOUND: u32 = 22;
    for v in OLDEST_RELAY_PROTOCOL..BOUND {
        assert_eq!(
            frames(encode_client_msg_for(&bound, v).unwrap()),
            frames(encode_client_msg_for(&plain, v).unwrap()),
            "protocol {v}"
        );
    }
    for v in BOUND..=PROTOCOL_VERSION {
        assert_ne!(
            frames(encode_client_msg_for(&bound, v).unwrap()),
            frames(encode_client_msg_for(&plain, v).unwrap()),
            "protocol {v}"
        );
    }
    let refused = [
        ClientMessage::AuthContinue(AuthContinue::ResetBound {
            signature: vec![],
            key_signature: vec![],
            login_key: vec![],
            pass_slot: vec![],
            totp: None,
            recovery_code: None,
            web: false,
        }),
        ClientMessage::AuthContinue(AuthContinue::ProviderProofBound {
            signature: vec![],
            web: false,
        }),
        ClientMessage::AuthContinue(AuthContinue::KeySig {
            signature: vec![],
            web: true,
        }),
        ClientMessage::AuthContinue(AuthContinue::RegisterKey {
            login_key: vec![],
            altcha: String::new(),
            ts: String::new(),
            vault: Vec::<VaultBlob>::new(),
        }),
        ClientMessage::Account(AccountRequest::KeyChallenge),
        ClientMessage::Account(AccountRequest::KeyStepUp {
            challenge: String::new(),
            signature: vec![],
            totp: None,
            recovery_code: None,
            web: false,
        }),
        ClientMessage::Account(AccountRequest::LoginKeySet {
            login_key: vec![],
            identity_sig: vec![],
            pass_slot: None,
            web: false,
        }),
    ];
    for msg in &refused {
        for v in OLDEST_RELAY_PROTOCOL..BOUND {
            assert!(
                matches!(
                    encode_client_msg_for(msg, v),
                    Err(ProtocolError::NotOnThisRelay(p)) if p == v
                ),
                "{msg:?} at {v}"
            );
        }
        for v in BOUND..=PROTOCOL_VERSION {
            assert!(encode_client_msg_for(msg, v).is_ok(), "{msg:?} at {v}");
        }
    }
}

#[test]
fn authenticated_from_each_older_relay() {
    let base = |v: u32| -> Vec<u8> {
        match v {
            12 => postcard::to_allocvec(&(
                AUTHENTICATED,
                Authenticated12 {
                    user_id: 4,
                    session_id: 5,
                    accounts: None,
                    account: None,
                },
            )),
            13 => postcard::to_allocvec(&(
                AUTHENTICATED,
                Authenticated13 {
                    user_id: 4,
                    session_id: 5,
                    accounts: None,
                    account: None,
                    files: Some(FileLimits13 { max_bytes: 77 }),
                },
            )),
            _ => postcard::to_allocvec(&(
                AUTHENTICATED,
                Authenticated14 {
                    user_id: 4,
                    session_id: 5,
                    accounts: None,
                    account: None,
                    files: Some(FileLimits {
                        max_bytes: 77,
                        animation_side: 512,
                        animation_mb: 64,
                    }),
                    emotes: Some(EmoteAccess14 {
                        token: Secret("tok".into()),
                        max_emote_bytes: 1,
                        max_sticker_bytes: 2,
                    }),
                },
            )),
        }
        .unwrap()
    };
    // 15's Authenticated is today's
    for v in OLDEST_RELAY_PROTOCOL..15 {
        let ServerMessage::Authenticated {
            user_id,
            session_id,
            files,
            emotes,
            ..
        } = decode_server_msg_from(&base(v), v).unwrap()
        else {
            panic!("protocol {v}");
        };
        assert_eq!((user_id, session_id), (4, 5));
        match v {
            12 => assert!(files.is_none() && emotes.is_none()),
            13 => {
                let f = files.unwrap();
                assert_eq!(
                    (f.max_bytes, f.animation_side, f.animation_mb),
                    (77, ANIMATION_SIDE_DEFAULT, ANIMATION_MB_DEFAULT)
                );
                assert!(emotes.is_none());
            }
            _ => {
                assert_eq!(files.unwrap().animation_side, 512);
                let e = emotes.unwrap();
                assert_eq!(
                    (
                        e.token.0.as_str(),
                        e.max_sticker_bytes,
                        e.max_total_bytes,
                        e.max_items
                    ),
                    ("tok", 2, 32 << 20, 400)
                );
            }
        }
    }
}

fn a_channel() -> ChannelInfo {
    ChannelInfo {
        channel_id: 4,
        name: "room".into(),
        screen_share: false,
        nsfw: true,
        log: "c:x".into(),
        cameras: true,
        ..Default::default()
    }
}

/// A relay before 28 lays a channel out without `cameras`: the app reads every field it
/// did send, and no camera there (it carries none).
#[test]
fn channels_from_a_relay_before_28_allow_no_camera() {
    let old = ChannelInfo27 {
        channel_id: 4,
        name: "room".into(),
        description: "d".into(),
        max_users: 9,
        user_count: 2,
        has_password: true,
        created_by: Some(3),
        proximity: ProximityMode::TwoD,
        hidden: false,
        anonymous: true,
        screen_share: false,
        hide_members: false,
        text: false,
        auto_join: false,
        message_ttl_secs: 60,
        routed: false,
        announce: false,
        slow_mode_secs: 5,
        nsfw: true,
        log: "c:x".into(),
    };
    let one = |payload: Vec<u8>, v: u32| decode_server_msg_from(&payload, v).unwrap();
    let check = |c: &ChannelInfo| {
        assert_eq!((c.channel_id, c.name.as_str(), c.max_users), (4, "room", 9));
        assert_eq!((c.created_by, c.proximity), (Some(3), ProximityMode::TwoD));
        assert!(c.has_password && c.anonymous && c.nsfw && !c.screen_share);
        assert_eq!(
            (c.message_ttl_secs, c.slow_mode_secs, c.log.as_str()),
            (60, 5, "c:x")
        );
        assert!(!c.cameras);
    };
    for v in OLDEST_RELAY_PROTOCOL..28 {
        let bytes = postcard::to_allocvec(&(CHANNEL_LIST, vec![&old])).unwrap();
        let ServerMessage::ChannelList { channels } = one(bytes, v) else {
            panic!("protocol {v}");
        };
        check(&channels[0]);
        for index in [CHANNEL_CREATED, CHANNEL_UPDATED] {
            let bytes = postcard::to_allocvec(&(index, &old)).unwrap();
            match one(bytes, v) {
                ServerMessage::ChannelCreated { channel }
                | ServerMessage::ChannelUpdated { channel } => check(&channel),
                other => panic!("protocol {v}: {other:?}"),
            }
        }
        let bytes = postcard::to_allocvec(&(CHANNEL_LIST_MORE, vec![&old], true)).unwrap();
        let ServerMessage::ChannelListMore { channels, more } = one(bytes, v) else {
            panic!("protocol {v}");
        };
        assert!(more);
        check(&channels[0]);
    }
    // Today's comes through as it is
    let bytes = encode_server_msg(&ServerMessage::ChannelUpdated {
        channel: a_channel(),
    })
    .unwrap();
    let ServerMessage::ChannelUpdated { channel } =
        decode_server_msg_from(&bytes[4..], PROTOCOL_VERSION).unwrap()
    else {
        panic!("not ChannelUpdated");
    };
    assert!(channel.cameras && channel.nsfw && !channel.screen_share);
}

/// Toward a relay before 28 the share goes in the old shape: no same-clock marker, no
/// word of what the viewer decodes, and never AV1, which that relay could not pass on.
#[test]
fn a_share_toward_a_relay_before_28_has_no_marker_no_codec_set_and_no_av1() {
    let start = |codec, same_clock| ClientMessage::StartScreenShare {
        source: "screen:0".into(),
        resolution: 1080,
        codec,
        same_clock,
    };
    let watch = ClientMessage::WatchScreenShare {
        sharer_user_id: 7,
        decodes: VideoCodec::Av1.bit() | VideoCodec::H264.bit(),
    };
    for v in OLDEST_RELAY_PROTOCOL..28 {
        let sent = frames(encode_client_msg_for(&start(VideoCodec::Vp9, true), v).unwrap());
        assert_eq!(
            sent,
            [postcard::to_allocvec(&(START_SCREEN_SHARE, "screen:0", 1080u16, 3u32)).unwrap()],
            "protocol {v}"
        );
        assert!(
            matches!(
                encode_client_msg_for(&start(VideoCodec::Av1, true), v),
                Err(ProtocolError::NotOnThisRelay(p)) if p == v
            ),
            "protocol {v}"
        );
        assert_eq!(
            frames(encode_client_msg_for(&watch, v).unwrap()),
            [postcard::to_allocvec(&(WATCH_SCREEN_SHARE, 7u32)).unwrap()],
            "protocol {v}"
        );
        // What it says back has no marker: a viewer there holds nothing
        let bytes = postcard::to_allocvec(&(WATCHING_SCREEN_SHARE, 7u32, 1u32)).unwrap();
        assert!(matches!(
            decode_server_msg_from(&bytes, v).unwrap(),
            ServerMessage::WatchingScreenShare {
                sharer_user_id: 7,
                codec: VideoCodec::H265,
                same_clock: false
            }
        ));
    }
    for msg in [start(VideoCodec::Av1, true), watch] {
        assert_eq!(
            encode_client_msg_for(&msg, PROTOCOL_VERSION).unwrap(),
            vec![encode_client_msg(&msg).unwrap()]
        );
    }
}

/// A relay before 28 never hears of a camera: its messages, and the channel option.
#[test]
fn a_camera_goes_only_to_a_relay_at_28() {
    let msgs = [
        ClientMessage::StartCamera {
            codec: VideoCodec::H264,
            width: 640,
            height: 360,
            same_clock: true,
        },
        ClientMessage::StopCamera,
        ClientMessage::WatchCameras {
            user_ids: vec![3],
            decodes: 1,
        },
        ClientMessage::RequestCameraKeyframe { user_id: 3 },
        ClientMessage::CameraLossReport {
            user_id: 3,
            frames_dropped: 1,
            frames_received: 9,
        },
        ClientMessage::SetChannelOptions {
            channel_id: 4,
            options: ChannelOptions {
                cameras: Some(false),
                ..Default::default()
            },
        },
    ];
    for msg in &msgs {
        for v in OLDEST_RELAY_PROTOCOL..28 {
            assert!(
                matches!(
                    encode_client_msg_for(msg, v),
                    Err(ProtocolError::NotOnThisRelay(p)) if p == v
                ),
                "{msg:?} at {v}"
            );
        }
        assert_eq!(
            encode_client_msg_for(msg, PROTOCOL_VERSION).unwrap(),
            vec![encode_client_msg(msg).unwrap()]
        );
    }
    // The other options still go, in the old shape
    let options = ClientMessage::SetChannelOptions {
        channel_id: 4,
        options: ChannelOptions {
            nsfw: Some(true),
            slow_mode_secs: Some(30),
            ..Default::default()
        },
    };
    let mut want = postcard::to_allocvec(&(SET_CHANNEL_OPTIONS, 4u32)).unwrap();
    // hidden..announce none, slow mode 30, nsfw true
    want.extend([0, 0, 0, 0, 0, 0, 0, 1, 30, 1, 1]);
    for v in OLDEST_RELAY_PROTOCOL..28 {
        assert_eq!(
            frames(encode_client_msg_for(&options, v).unwrap()),
            [want.clone()],
            "protocol {v}"
        );
    }
}
