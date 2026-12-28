#[test]
fn an_18_plus_channel_needs_the_users_own_yes() {
    let prefs = serde_json::json!({ "nsfw_ok": ["a.example:9987", "::1:9987"] });
    assert!(nsfw_consented(&prefs, "a.example:9987"));
    assert!(
        nsfw_consented(&prefs, "[::1]:9987"),
        "the same key as the front end's"
    );
    assert!(!nsfw_consented(&prefs, "b.example:9987"));
    assert!(!nsfw_consented(&serde_json::Value::Null, "a.example:9987"));
}
use super::*;
use l4f_audio::spatial::*;
use voipc_game::*;

#[test]
fn only_a_plain_origin_may_be_added() {
    for ok in [
        "http://localhost:8000",
        "https://cfx-nui-voipc",
        "http://resource",
        "https://a.example",
    ] {
        assert!(origin_well_formed(ok), "{ok}");
    }
    for bad in [
        "null",
        "localhost",
        "http://",
        "http://a.example/path",
        "http://a b",
        "http://a.example:",
        "http://a.example:123456",
        "http://a\u{202e}b",
        "http://a.example\nVoIPC: re-enter your password",
    ] {
        assert!(!origin_well_formed(bad), "{bad:?}");
    }
    assert!(!origin_well_formed(&format!("http://{}", "a".repeat(100))));
}

#[test]
fn origins_are_limited_to_game_runtimes_unless_allowed() {
    assert!(origin_allowed("https://cfx-nui-my-voice", &[]));
    assert!(origin_allowed("https://cfx-nui-voice_2", &[]));
    // What alt:V and RAGE:MP actually send: an origin has no path
    assert!(origin_allowed("http://resource", &[]));
    assert!(origin_allowed("http://package", &[]));
    assert!(origin_allowed("http://localhost:3000", &[]));
    assert!(origin_allowed("http://localhost", &[]));
    assert!(origin_allowed("http://127.0.0.1:8080", &[]));
    assert!(
        origin_allowed("http://mta", &[]),
        "MTA:SA's CEF was refused"
    );
    // A page from the internet cannot drive the mix, even from loopback
    assert!(!origin_allowed("https://evil.example", &[]));
    assert!(!origin_allowed("null", &[]));
    // Not even when listed: `null` is every sandboxed and file:// page (S-011)
    assert!(!origin_allowed("null", &["null".to_string()]));
    // Other origins the user listed are allowed
    assert!(origin_allowed(
        "https://evil.example",
        &["https://evil.example".to_string()]
    ));
}

#[test]
fn an_ordinary_host_that_merely_starts_with_localhost_is_refused() {
    // Anyone can register localhost.attacker.example and point it anywhere;
    // the page it serves reaches 127.0.0.1 like any other page.
    for origin in [
        "https://localhost.attacker.example",
        "http://127.0.0.1.attacker.example",
        "http://localhost-evil.example",
        // MTA's origin is a bare host, which makes it exactly the shape a
        // registrable domain can imitate
        "http://mta.attacker.example",
        // A host name may start with cfx-nui- too (H4-01): only a single
        // label is a FiveM runtime
        "https://cfx-nui-x.evil.example",
        "https://cfx-nui-voice.attacker.com:8443",
        "https://cfx-nui-a:443",
        "https://cfx-nui-a/b",
        "https://cfx-nui-",
        "http://cfx-nui-voice",
        "http://resource.evil.example",
        "http://package:80.evil.example",
        "http://resource/voice",
    ] {
        assert!(!origin_allowed(origin, &[]), "{origin} must be refused");
    }
    // An allowed origin is matched exactly too, not as a prefix
    let allowed = vec!["https://my.game".to_string()];
    assert!(origin_allowed("https://my.game", &allowed));
    assert!(!origin_allowed("https://my.game.evil.example", &allowed));
}

#[test]
fn server_match_ignores_a_missing_port() {
    assert!(server_matches("rp.example.com:9987", "rp.example.com:9987"));
    assert!(server_matches("rp.example.com", "rp.example.com:9987"));
    assert!(server_matches("RP.Example.com:9987", "rp.example.com:9987"));
    assert!(!server_matches(
        "rp.example.com:9988",
        "rp.example.com:9987"
    ));
    assert!(!server_matches("other.example.com", "rp.example.com:9987"));
}

#[test]
fn a_hello_picks_the_exact_server_then_the_one_in_voice() {
    let (a, b) = ("rp.example.com:9987", "rp.example.com:9988");
    let open = [a, b, "other.example:9987"];
    let pick = |expected: &str, voice: Option<&str>| pick_server(expected, open.into_iter(), voice);
    // The port settles it whenever the mod names one
    assert_eq!(pick(b, Some(a)), Some(b));
    assert_eq!(pick("RP.Example.com:9987", None), Some(a));
    // Without one, both match: the call wins
    assert_eq!(pick("rp.example.com", Some(b)), Some(b));
    assert_eq!(pick("rp.example.com", Some(a)), Some(a));
    // Nothing open there is the only `wrong_server`
    assert_eq!(pick("nowhere.example", Some(a)), None);
}

#[test]
fn facing_accepts_a_vector_or_a_gta_heading() {
    assert_eq!(facing(Some([0.0, 5.0]), None), [0.0, 1.0]);
    let east = facing(None, Some(270.0));
    assert!((east[0] - 1.0).abs() < 1e-5, "east = {east:?}");
    assert!(east[1].abs() < 1e-5);
    // Garbage falls back to "facing up the screen"
    assert_eq!(facing(Some([0.0, 0.0]), None), [0.0, 1.0]);
    assert_eq!(facing(None, Some(f32::NAN)), [0.0, 1.0]);
}

#[test]
fn hello_and_update_parse_from_the_documented_shapes() {
    let hello: GameMessage = serde_json::from_str(
        r#"{"type":"hello","sdk":1,"game":"fivem","resource":"my-voice",
                "server":"rp.example.com:9987","channel":"Ingame"}"#,
    )
    .unwrap();
    match hello {
        GameMessage::Hello(h) => {
            assert_eq!(h.game, "fivem");
            assert_eq!(h.channel.as_deref(), Some("Ingame"));
        }
        _ => panic!("wrong variant"),
    }

    let update: GameMessage = serde_json::from_str(
        r#"{"type":"update","self":{"pos":[1,2,3],"yaw":90,"underwater":4,"reverb":11},
                "players":[{"id":42,"pos":[4,5,6],"range":8,"muffle":6},
                           {"id":7,"mode":"radio","volume":0.8},
                           {"id":9,"pos":[1,2,3],
                            "layers":[{"mode":"mobile","pan":-0.9},
                                      {"mode":"badvoip","pos":[1,2,4],"range":2.5,
                                       "volume":0.35,"muffle":3,"delay":40}]}]}"#,
    )
    .unwrap();
    match update {
        GameMessage::Update(u) => {
            assert_eq!(u.players.len(), 3);
            assert_eq!(u.players[0].id, 42);
            assert_eq!(u.players[0].spec.muffle, Some(6));
            assert_eq!(u.players[1].spec.mode.as_deref(), Some("radio"));
            // The documented layered player, field for field
            let layers = &u.players[2].layers;
            assert_eq!(layers.len(), 2);
            assert_eq!(layers[0].mode.as_deref(), Some("mobile"));
            assert_eq!(layers[0].pan, Some(-0.9));
            assert_eq!(layers[1].pos, Some([1.0, 2.0, 4.0]));
            assert_eq!(layers[1].delay, Some(40));
            assert_eq!(layers[1].volume, Some(0.35));
            assert!(u.players[0].layers.is_empty(), "layers default to none");
            let own = u.own.expect("self");
            // (underwater, reverb), and the out-of-range reverb is clamped
            assert_eq!(reverb_water_from(&own), (4, MAX_REVERB));
        }
        _ => panic!("wrong variant"),
    }

    assert!(matches!(
        serde_json::from_str::<GameMessage>(r#"{"type":"ping"}"#).unwrap(),
        GameMessage::Ping
    ));
    assert!(serde_json::from_str::<GameMessage>(r#"{"type":"nonsense"}"#).is_err());
}

#[test]
fn the_room_levels_are_clamped_and_default_to_zero() {
    let own = |json: &str| serde_json::from_str::<SelfState>(json).unwrap();
    assert_eq!(reverb_water_from(&own(r#"{"pos":[0,0,0]}"#)), (0, 0));
    assert_eq!(
        reverb_water_from(&own(r#"{"pos":[0,0,0],"underwater":250,"reverb":3}"#)),
        (MAX_UNDERWATER, 3)
    );
    // A negative or fractional level is refused at the serde layer, which
    // is what turns it into the documented error reply
    assert!(serde_json::from_str::<SelfState>(r#"{"pos":[0,0,0],"reverb":-1}"#).is_err());
}

#[test]
fn frames_are_written_with_the_right_length_form() {
    let short = frame_bytes(0x1, &[b'x'; 10]);
    assert_eq!(short[0], 0x81);
    assert_eq!(short[1], 10);

    let medium = frame_bytes(0x1, &[b'x'; 200]);
    assert_eq!(medium[1], 126);
    assert_eq!(u16::from_be_bytes([medium[2], medium[3]]), 200);

    let long = frame_bytes(0x1, &vec![b'x'; 70_000]);
    assert_eq!(long[1], 127);
    assert_eq!(u64::from_be_bytes(long[2..10].try_into().unwrap()), 70_000);
}

/// The framing half of `write_frame`, without a socket.
fn frame_bytes(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    ws::encode_frame(&mut frame, opcode, &[payload], None);
    frame
}

/// A client frame, which unlike a server frame must be masked.
fn masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    ws::encode_frame(
        &mut frame,
        opcode,
        &[payload],
        Some([0xA1, 0xB2, 0xC3, 0xD4]),
    );
    frame
}

const UPGRADE: &str = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n";

#[test]
fn the_handshake_requires_a_websocket_upgrade() {
    let ok = ws::parse_upgrade(UPGRADE).expect("a valid upgrade was refused");
    assert_eq!(ok.key, "dGhlIHNhbXBsZSBub25jZQ==");
    assert!(ok.origin.is_none(), "a native client sends no Origin");

    let without = |header: &str| {
        UPGRADE
            .lines()
            .filter(|l| !l.to_ascii_lowercase().starts_with(header))
            .collect::<Vec<_>>()
            .join("\r\n")
    };
    assert_eq!(
        ws::parse_upgrade(&without("upgrade")),
        Err("400 Bad Request")
    );
    assert_eq!(
        ws::parse_upgrade(&without("sec-websocket-key")),
        Err("400 Bad Request")
    );
    // A version we do not speak gets 426, and the reply names 13
    assert_eq!(
        ws::parse_upgrade(&UPGRADE.replace("Version: 13", "Version: 8")),
        Err("426 Upgrade Required")
    );
    assert_eq!(
        ws::parse_upgrade(&UPGRADE.replace("GET /", "POST /")),
        Err("405 Method Not Allowed")
    );
}

#[test]
fn frames_must_be_masked_and_whole() {
    let frame = masked_frame(0x1, b"{\"type\":\"ping\"}");
    let (parsed, used) = parse_frame(&frame).unwrap().expect("a complete frame");
    assert_eq!(used, frame.len());
    assert!(matches!(parsed, Frame::Text(t) if t == "{\"type\":\"ping\"}"));

    // Incomplete: nothing is consumed, so the caller reads on
    assert!(parse_frame(&frame[..frame.len() - 1]).unwrap().is_none());
    assert!(parse_frame(&[]).unwrap().is_none());

    // RFC 6455: a client frame must be masked
    assert!(
        parse_frame(&frame_bytes(0x1, b"hello")).is_err(),
        "unmasked frame accepted"
    );
    // Fragments are refused rather than half-read
    let mut fragment = masked_frame(0x1, b"x");
    fragment[0] &= 0x7f;
    assert!(parse_frame(&fragment).is_err());
}

#[test]
fn an_oversized_frame_is_refused_before_its_payload_arrives() {
    // A 64-bit length claiming 1 GiB: only the 10-byte header is present
    let mut header = vec![0x81, 0xFF];
    header.extend_from_slice(&(1u64 << 30).to_be_bytes());
    let err = parse_frame(&header).unwrap_err().to_string();
    assert!(err.contains("exceeds"), "{err}");
}

#[test]
fn a_close_frame_ends_the_connection() {
    let (parsed, _) = parse_frame(&masked_frame(0x8, &1000u16.to_be_bytes()))
        .unwrap()
        .unwrap();
    assert!(matches!(parsed, Frame::Close));
}

/// The set of ids a mod placed in its last update.
fn placed(ids: &[u32]) -> std::collections::HashSet<u32> {
    ids.iter().copied().collect()
}

#[test]
fn push_messages_fold_our_own_state() {
    let mut own = Own::default();
    let listed = placed(&[7]);
    // Somebody else: a plain talk message, our own state untouched
    let msg = event_message(
        &SdkEvent::Talk {
            user_id: 7,
            speaking: true,
        },
        Some(42),
        &mut own,
        &listed,
    );
    assert_eq!(
        msg.unwrap(),
        r#"{"speaking":true,"type":"talk","user_id":7}"#
    );
    assert!(!own.speaking);

    // Ourselves: a `self` message carrying every field
    event_message(
        &SdkEvent::Muted {
            user_id: 42,
            muted: true,
        },
        Some(42),
        &mut own,
        &listed,
    );
    let msg = event_message(
        &SdkEvent::Talk {
            user_id: 42,
            speaking: true,
        },
        Some(42),
        &mut own,
        &listed,
    )
    .unwrap();
    assert!(msg.contains(r#""muted":true"#), "{msg}");
    assert!(msg.contains(r#""speaking":true"#), "{msg}");
    assert!(msg.contains(r#""type":"self""#), "{msg}");

    // A socket that never said hello, and events that are not the mod's
    assert!(event_message(
        &SdkEvent::Talk {
            user_id: 7,
            speaking: true
        },
        None,
        &mut own,
        &listed
    )
    .is_none());
    let refusal = SdkEvent::ChannelError {
        server: "voice.example:9987".into(),
        reason: "nope".into(),
    };
    assert!(event_message(&refusal, Some(42), &mut own, &listed).is_none());
}

#[test]
fn a_mod_only_hears_about_the_players_it_placed() {
    // The socket is not a directory of the room: a mod is told when the
    // people it placed speak, and when the user does, and nothing else.
    // Otherwise a resource on any allowed origin can sit in a channel and
    // learn who is in it with the user, and when each of them talks.
    let mut own = Own::default();
    let listed = placed(&[7]);
    let talk = |id: u32, own: &mut Own| {
        event_message(
            &SdkEvent::Talk {
                user_id: id,
                speaking: true,
            },
            Some(42),
            own,
            &listed,
        )
    };
    assert!(
        talk(7, &mut own).is_some(),
        "a placed player must be reported"
    );
    assert!(talk(9, &mut own).is_none(), "an unplaced player leaked");
    // Ours always goes out: it is the user's own state, to the user's game
    assert!(talk(42, &mut own).is_some());
    assert!(
        event_message(
            &SdkEvent::Muted {
                user_id: 9,
                muted: true
            },
            Some(42),
            &mut own,
            &listed
        )
        .is_none(),
        "an unplaced player's mute leaked"
    );

    // And with nothing placed yet, only our own state is pushed
    let empty = placed(&[]);
    assert!(event_message(
        &SdkEvent::Talk {
            user_id: 7,
            speaking: true
        },
        Some(42),
        &mut own,
        &empty
    )
    .is_none());
}

#[test]
fn a_proximity_change_is_pushed_as_a_partial_state() {
    let mut own = Own::default();
    let msg = event_message(
        &SdkEvent::Proximity {
            mode: ProximityMode::Off,
        },
        Some(42),
        &mut own,
        &placed(&[]),
    )
    .expect("a proximity change must reach the mod");
    assert!(msg.contains(r#""type":"state""#), "{msg}");
    assert!(msg.contains(r#""proximity":"off""#), "{msg}");
}

#[test]
fn a_detached_socket_is_handled_by_the_caller_not_the_message() {
    // `serve` clears `hello_user_id` on this one; there is nothing to send
    let mut own = Own::default();
    assert!(
        event_message(&SdkEvent::Detached, Some(42), &mut own, &placed(&[7])).is_none(),
        "Detached must not be forwarded to the mod"
    );
}

#[test]
fn one_origin_owns_the_mix_at_a_time() {
    // Every `cfx-nui-*` page on a FiveM server is a trusted origin, so
    // without this any other script there could take placement off the
    // voice resource — and each takeover clears every placement, so two of
    // them fighting sounds like silence.
    let nobody = Owner::default();
    let fivem = Some("https://cfx-nui-my-voice".to_string());
    let other = Some("https://cfx-nui-some-menu".to_string());
    let held = Owner {
        generation: 7,
        origin: fivem.clone(),
    };

    assert!(
        !owner_conflict(&nobody, 9, &fivem),
        "an idle mix was refused"
    );
    assert!(
        !owner_conflict(&held, 7, &fivem),
        "the owner was refused its own mix"
    );
    // A resource restarting: same origin, newer socket, takes over
    assert!(!owner_conflict(&held, 9, &fivem));
    // Anybody else waits until that socket dies
    assert!(
        owner_conflict(&held, 9, &other),
        "a second origin took the mix"
    );
    assert!(
        owner_conflict(&held, 9, &None),
        "a native client took the mix"
    );
    // Native clients have no Origin to tell apart, so they are one class
    let native = Owner {
        generation: 7,
        origin: None,
    };
    assert!(!owner_conflict(&native, 9, &None));
    assert!(owner_conflict(&native, 9, &fivem));
}

#[test]
fn one_origin_cannot_hold_every_socket() {
    // Every `cfx-nui-*` page is a trusted origin, so a third-party script
    // on the same game server could otherwise open every slot, keep them
    // alive with `ping`, and the voice resource's next restart would be
    // answered 503 for the rest of the session.
    let counts: OriginCounts = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let voice = Some("https://cfx-nui-my-voice".to_string());
    let menu = Some("https://cfx-nui-some-menu".to_string());

    let first = take_origin_slot(&counts, &menu).expect("the first socket was refused");
    let second = take_origin_slot(&counts, &menu).expect("a resource restart was refused");
    assert!(
        take_origin_slot(&counts, &menu).is_none(),
        "one origin held a third socket"
    );
    // …and the game's own resource still gets in
    let theirs = take_origin_slot(&counts, &voice).expect("another origin was refused");

    // A socket ending gives its slot back, whatever ended it
    drop(second);
    let third = take_origin_slot(&counts, &menu).expect("a slot was never released");
    drop(third);
    drop(first);
    drop(theirs);
    // `cfx-nui-<anything>` is an allowed prefix, so the map must not keep a
    // row per name a loop of fresh ones has used
    assert!(
        counts.lock().unwrap().is_empty(),
        "origins with no sockets kept their rows"
    );
}

#[test]
fn a_tapped_radio_key_is_never_left_holding_the_microphone() {
    let t0 = tokio::time::Instant::now();
    let soon = t0 + MIN_UPDATE_GAP / 2;

    // A tap: press and release inside one rate-limit window, which is what
    // a game's per-frame key handling produces at 60 fps. Both are acted
    // on — rate-limiting the release left the microphone open until the
    // 60 second cap, out of a key the player tapped once.
    assert_eq!(transmit_step(true, false, None, t0), TxStep::Act);
    assert_eq!(
        transmit_step(false, true, Some(t0), soon),
        TxStep::Act,
        "a release was dropped: that is a hot mic"
    );

    // A press that soon after a press is still a flood, and still refused
    assert_eq!(
        transmit_step(true, false, Some(t0), soon),
        TxStep::RateLimited
    );
    // …and once the window has passed it goes through
    assert_eq!(
        transmit_step(true, false, Some(t0), t0 + MIN_UPDATE_GAP),
        TxStep::Act
    );

    // Re-sending a press the microphone is already holding is the
    // documented way to keep talking past 60 s: not an edge, but not
    // nothing either — the caller refreshes the deadline on it.
    assert_eq!(transmit_step(true, true, Some(t0), soon), TxStep::Repeat);
    assert_eq!(transmit_step(false, false, Some(t0), soon), TxStep::Repeat);
}

#[test]
fn a_socket_that_lost_the_mix_does_not_let_go_of_the_microphone() {
    // A resource restarting leaves the old socket believing it still holds
    // the key it pressed. Its next event — or its 60 second timer — would
    // release a hold the *new* socket has since taken, cutting a radio
    // transmission mid-sentence; `ptt_sdk` is one flag for the whole app.
    assert!(releases_transmit(7, 7), "the owner could not let go");
    assert!(
        !releases_transmit(9, 7),
        "a replaced socket released the new owner's hold"
    );
    assert!(
        !releases_transmit(0, 7),
        "a socket released a mix nobody owns"
    );
}

#[test]
fn the_players_own_move_wins_over_a_games_hello() {
    // H4-03: the player leaves the game's channel (or voice, or takes the
    // call to another server). The mod is told "say hello again" for the
    // reconnect case and used to send it for this one too, which put the
    // player straight back — microphone open, in VAD.
    assert!(may_move(None, 5), "a socket's first hello may join");
    assert!(may_move(Some(5), 5), "nothing moved since its hello");
    assert!(!may_move(Some(5), 6), "a hello undid the player's own move");
}

#[test]
fn an_unknown_type_is_a_newer_mod_not_a_broken_one() {
    assert_eq!(
        unknown_type(r#"{"type":"whisper","to":7}"#).as_deref(),
        Some("whisper")
    );
    // Known types that fail on their fields, and things that are not
    // messages at all, still count toward the close
    assert_eq!(unknown_type(r#"{"type":"update","players":5}"#), None);
    assert_eq!(unknown_type(r#"{"to":7}"#), None);
    assert_eq!(unknown_type("not json"), None);
    // The name is echoed back, so it is cleaned like any other mod string
    assert_eq!(
        unknown_type("{\"type\":\"a\\u202eb\"}").as_deref(),
        Some("ab")
    );
}

#[test]
fn every_error_carries_a_code() {
    let msg = error("rate_limited", "one hello per second");
    assert_eq!(msg["type"], "error");
    assert_eq!(msg["code"], "rate_limited");
    assert_eq!(msg["reason"], "one hello per second");
}

#[test]
fn beacon_mode_needs_the_players_consent() {
    // The one thing a mod can ask for that leaves the machine.
    assert_eq!(beacon_mode(None, false), Ok(false));
    assert_eq!(beacon_mode(Some("players"), false), Ok(false));
    assert_eq!(beacon_mode(Some("beacon"), true), Ok(true));

    let refused = beacon_mode(Some("beacon"), false).expect_err("beaconing without consent");
    assert!(refused.contains("Settings"), "{refused}");
    // An unknown mode is refused rather than quietly treated as `players`:
    // a mod asking for something this build does not have should hear so.
    assert!(beacon_mode(Some("mirror"), true).is_err());
}

#[test]
fn a_refusal_never_names_the_user() {
    // `wrong_server` is the one reply an origin that has never been near
    // this VoIPC server can provoke. Filling in the connection told any
    // allowed page — every `cfx-nui-*` resource on every FiveM server, any
    // localhost page, any local process — the user's id, name and mute
    // state, and let it find their server by guessing `server` until the
    // answer changed.
    let msg = state_message("wrong_server", None, None);
    for field in [
        "user_id",
        "username",
        "muted",
        "deafened",
        "proximity",
        "channel",
    ] {
        assert!(
            msg.get(field).is_none(),
            "{field} leaked in a refusal: {msg}"
        );
    }
    // What a mod legitimately needs to report the problem stays
    assert_eq!(msg["state"], "wrong_server");
    assert!(msg.get("version").is_some() && msg.get("capabilities").is_some());
}

#[test]
fn a_name_from_a_mod_cannot_paint_the_ui() {
    // `game` and `resource` are attacker strings on their way to a toast
    // and a banner. A newline plus a right-to-left override is how
    // "VoIPC: re-enter your password" gets drawn in VoIPC's own colours.
    assert_eq!(short_name("fivem", "a game"), "fivem");
    assert_eq!(short_name("", "a game"), "a game");
    assert_eq!(short_name("   ", "a game"), "a game");
    assert_eq!(short_name("a\nb\u{202e}c", ""), "abc");
    assert_eq!(short_name(&"x".repeat(200), "").len(), MAX_NAME);
}

/// A player with nothing but a position, ready to be `..`-overridden.
fn player(id: u32) -> PlayerState {
    PlayerState {
        id,
        spec: RenderSpec {
            pos: Some([1.0, 2.0, 3.0]),
            ..RenderSpec::default()
        },
        layers: Vec::new(),
    }
}

fn place(players: Vec<PlayerState>) -> Result<Placements, String> {
    sources_from(
        players,
        &HashMap::new(),
        MIN_GLIDE,
        std::time::Instant::now(),
    )
}

#[test]
fn one_player_may_not_be_listed_twice() {
    // On a game server where players publish their own VoIPC id — the
    // documented trust model — a second entry for somebody else's id is
    // how one player takes over another's voice: last insert wins, so the
    // victim is heard at the claimer's position, or culled outright.
    let err = place(vec![player(7), player(7)]).expect_err("a duplicate id was accepted");
    assert!(err.contains("twice"), "{err}");
    // Two different players are of course fine
    let placed = place(vec![player(7), player(9)]).unwrap();
    assert_eq!(placed.sources.len(), 2);
    assert_eq!(placed.motion.len(), 2);
    // …and a duplicate is caught even when neither has a base render
    let silent = |id| PlayerState {
        spec: RenderSpec {
            mode: Some("off".into()),
            ..RenderSpec::default()
        },
        ..player(id)
    };
    assert!(place(vec![silent(7), silent(7)]).is_err());
}

#[test]
fn a_placement_is_clamped_and_a_nan_is_refused() {
    let one = |spec: RenderSpec| {
        place(vec![PlayerState { spec, ..player(1) }]).map(|p| (p.sources[&1], p.motion.len()))
    };
    let base = RenderSpec {
        pos: Some([0.0; 3]),
        ..RenderSpec::default()
    };

    let (src, glides) = one(base.clone()).unwrap();
    assert_eq!((src.range, src.volume, src.muffle), (DEFAULT_RANGE, 1.0, 0));
    assert_eq!((src.pan, src.delay_frames), (0.0, 0));
    assert!(!src.direct);
    assert_eq!(glides, 1, "a positional player needs a glide");

    // Out of range in every direction, and every one of them clamped
    let (src, _) = one(RenderSpec {
        range: Some(0.0),
        volume: Some(9.0),
        muffle: Some(250),
        pan: Some(-4.0),
        delay: Some(10_000),
        ..base.clone()
    })
    .unwrap();
    assert!(src.range > 0.0, "a zero range divides by zero downstream");
    assert_eq!((src.volume, src.muffle, src.pan), (2.0, MAX_MUFFLE, -1.0));
    assert_eq!(
        src.delay_frames as u32,
        MAX_DELAY_MS / FRAME_MS,
        "an unbounded delay is a request to allocate"
    );

    // A chain implies `direct` on the base, and a direct source gets no glide
    let (src, glides) = one(RenderSpec {
        mode: Some("walkie".into()),
        ..base.clone()
    })
    .unwrap();
    assert!(src.direct && src.fx == Effect::Walkie);
    assert_eq!(glides, 0);
    // An unknown mode stays positional, so a mod written against a later
    // VoIPC keeps working here
    let (src, _) = one(RenderSpec {
        mode: Some("hologram".into()),
        ..base.clone()
    })
    .unwrap();
    assert!(!src.direct && src.fx == Effect::None);

    // NaN would make the gains NaN and, through the ramp, silence that
    // source for good — so it is refused rather than clamped
    assert!(one(RenderSpec {
        pos: Some([f32::NAN, 0.0, 0.0]),
        ..base.clone()
    })
    .is_err());
    // …while a NaN range, volume or pan falls back to the default
    let (src, _) = one(RenderSpec {
        range: Some(f32::NAN),
        volume: Some(f32::INFINITY),
        pan: Some(f32::NAN),
        ..base.clone()
    })
    .unwrap();
    assert_eq!((src.range, src.volume, src.pan), (DEFAULT_RANGE, 1.0, 0.0));
}

#[test]
fn a_layer_is_positional_and_effected_at_the_same_time() {
    // The case no other proximity plugin can express: somebody is on the
    // phone to you *and* standing across the room. Their voice arrives
    // twice — the earpiece in one ear, their real voice where they stand.
    let placed = place(vec![PlayerState {
        spec: RenderSpec {
            pos: Some([10.0, 0.0, 0.0]),
            ..RenderSpec::default()
        },
        layers: vec![
            RenderSpec {
                mode: Some("mobile".into()),
                pan: Some(-0.9),
                ..RenderSpec::default()
            },
            RenderSpec {
                mode: Some("badvoip".into()),
                pos: Some([10.0, 0.0, 1.6]),
                range: Some(2.5),
                volume: Some(0.35),
                ..RenderSpec::default()
            },
        ],
        ..player(7)
    }])
    .unwrap();

    let base = placed.sources[&7];
    assert!(
        !base.direct && base.fx == Effect::None,
        "the base is still a person"
    );
    let layers = &placed.layers[&7];
    assert_eq!(layers.len(), 2);
    // The phone: no position, so direct, and in the left ear
    assert!(layers[0].direct && layers[0].fx == Effect::Mobile && layers[0].pan == -0.9);
    // The earpiece leaking at their head: positional *and* effected, which
    // is the one rule a layer does not share with the base render
    assert!(
        !layers[1].direct,
        "a layer with a position must stay positional"
    );
    assert_eq!(layers[1].fx, Effect::BadVoip);
    assert_eq!((layers[1].range, layers[1].volume), (2.5, 0.35));
    // Only the base glides
    assert_eq!(placed.motion.len(), 1);
    assert_eq!(placed.audible(), [7].into_iter().collect());
}

#[test]
fn a_voice_can_be_heard_only_through_its_layers() {
    // A call partner on the other side of the map has no position in your
    // world at all, so the mod sends no base render for them. `volume: 0`
    // is not the way to say that: in a channel that is not positional the
    // gains never reach `volume`, and they would play at full level.
    let placed = place(vec![PlayerState {
        spec: RenderSpec {
            mode: Some("off".into()),
            ..RenderSpec::default()
        },
        layers: vec![RenderSpec {
            mode: Some("landline".into()),
            ..RenderSpec::default()
        }],
        ..player(7)
    }])
    .unwrap();
    assert!(
        placed.sources.is_empty(),
        "mode:off still placed the speaker"
    );
    assert!(placed.motion.is_empty());
    assert_eq!(placed.layers[&7].len(), 1);
    // Heard, though — the member list must not grey them out
    assert_eq!(placed.audible(), [7].into_iter().collect());
}

#[test]
fn too_many_layers_are_dropped_rather_than_refused() {
    // Refusing the tick would freeze the whole mix, which is much worse
    // than one missing render.
    let placed = place(vec![PlayerState {
        layers: vec![
            RenderSpec {
                mode: Some("radio".into()),
                ..RenderSpec::default()
            };
            9
        ],
        ..player(7)
    }])
    .unwrap();
    assert_eq!(placed.layers[&7].len(), MAX_LAYERS);
}

#[tokio::test]
async fn a_pipelined_first_frame_survives_the_handshake() {
    // A client that writes its upgrade and its first frame in one go used
    // to lose the frame: the handshake read it and threw it away.
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let counts: OriginCounts = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (mut buf, _origin, _slot) = handshake(&mut stream, &[], &counts).await.unwrap();
        let (mut rd, _wr) = stream.into_split();
        read_frame(&mut rd, &mut buf).await.unwrap()
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    let mut request = UPGRADE.as_bytes().to_vec();
    request.extend_from_slice(&masked_frame(0x1, b"{\"type\":\"ping\"}"));
    client.write_all(&request).await.unwrap();

    let frame = server.await.unwrap();
    assert!(
        matches!(frame, Some(Frame::Text(t)) if t == "{\"type\":\"ping\"}"),
        "the pipelined frame was lost"
    );
}

#[tokio::test]
async fn an_unmasked_frame_is_refused() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let counts: OriginCounts = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let (mut buf, _origin, _slot) = handshake(&mut stream, &[], &counts).await.unwrap();
        let (mut rd, _wr) = stream.into_split();
        read_frame(&mut rd, &mut buf).await
    });

    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(UPGRADE.as_bytes()).await.unwrap();
    client.write_all(&frame_bytes(0x1, b"hi")).await.unwrap();
    assert!(
        server.await.unwrap().is_err(),
        "an unmasked frame was accepted"
    );
}

/// A game that stops reading holds its socket's task no longer than `WRITE_TIMEOUT`: the end of a
/// held push-to-talk, the idle limit and the word of a move all wait for that task.
#[tokio::test(start_paused = true)]
async fn a_game_that_reads_nothing_does_not_hold_its_socket_open() {
    let (mut ours, theirs) = tokio::io::duplex(64);
    let started = tokio::time::Instant::now();
    let long = tokio::time::timeout(
        WRITE_TIMEOUT * 4,
        write_frame(&mut ours, ws::OP_TEXT, &[b'x'; 4096]),
    );
    assert!(long.await.expect("it ends by itself").is_err());
    assert_eq!(started.elapsed(), WRITE_TIMEOUT);
    // One that reads gets its frame
    let (mut ours, mut reads) = tokio::io::duplex(64);
    let reader = tokio::spawn(async move {
        let mut all = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut reads, &mut all)
            .await
            .unwrap();
        all.len()
    });
    write_frame(&mut ours, ws::OP_TEXT, &[b'x'; 4096])
        .await
        .unwrap();
    drop(ours);
    assert!(reader.await.unwrap() > 4096);
    drop(theirs);
}
