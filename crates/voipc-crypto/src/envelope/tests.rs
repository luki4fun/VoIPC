use super::*;

/// H2-04: an envelope from a newer VoIPC never shows as raw JSON, and
/// what it asks for (a `kind`) is never done.
#[test]
fn an_envelope_from_a_newer_voipc_is_a_placeholder() {
    let later = br#"{"v":3,"id":"abc","text":"hi","kind":"edit","target":"x"}"#;
    assert_eq!(
        open_envelope(later),
        Message {
            id: Some("abc".into()),
            text: NEWER_MESSAGE.into(),
            ttl_secs: None,
            purge_before: None,
            extras: Extras::default(),
        }
    );
    let tomb = open_envelope(&purge_envelope("t1", 1_700_000_000_000));
    assert_eq!(
        (tomb.purge_before, tomb.text.as_str()),
        (Some(1_700_000_000_000), PURGED)
    );
    let bad = br#"{"v":2,"id":"t2","kind":"purge","text":"x"}"#;
    assert_eq!(
        open_envelope(bad).purge_before,
        None,
        "a tombstone without its moment is not one"
    );
    let no_text = br#"{"v":9,"id":"abc","reaction":"+1"}"#;
    assert_eq!(open_envelope(no_text).text, NEWER_MESSAGE);
    assert_eq!(
        open_envelope(&envelope("i", "plain", None)).text,
        "plain",
        "today's still read"
    );
    assert!(open_history_payload(1, br#"{"v":4,"channel":1,"messages":[]}"#).is_err());
}

/// A hand-off never reaches `open_envelope`, where it would be a line of JSON on
/// screen. The control: everything an ordinary message can be stays one.
#[test]
fn a_marked_direct_message_shows_no_line_and_keeps_no_copy() {
    assert_eq!(
        open_sealed(&sealed_ask(7)),
        Some(Sealed::Ask { channel_id: 7 })
    );
    let messages = serde_json::json!([{ "id": "a", "text": "hi" }]);
    match open_sealed(&sealed_answer(7, &messages)) {
        Some(Sealed::Answer {
            channel_id: 7,
            messages,
        }) => assert_eq!(messages.len(), 1),
        other => panic!("{other:?}"),
    }
    for unreadable in [
        br#"{"handoff":"ask"}"#.as_slice(),
        br#"{"handoff":"ask","v":99,"channel":7}"#,
        br#"{"handoff":"ask","v":3,"channel":-1}"#,
        br#"{"handoff":"ask","v":3,"channel":99999999999}"#,
        br#"{"handoff":"answer","v":3,"channel":7}"#,
        br#"{"handoff":"answer","v":3,"channel":7,"messages":{}}"#,
        br#"{"handoff":"what","v":3,"channel":7}"#,
        br#"{"handoff":7,"v":3,"channel":7}"#,
    ] {
        assert_eq!(open_sealed(unreadable), Some(Sealed::Unreadable));
    }
    for ordinary in [
        envelope("id", "hello", None),
        envelope("id", r#"{"handoff":"ask","v":3,"channel":7}"#, None),
        b"plain text".to_vec(),
        b"{\"text\":\"not ours\"}".to_vec(),
        b"[1,2]".to_vec(),
    ] {
        assert_eq!(open_sealed(&ordinary), None);
    }
}

#[test]
fn an_envelope_carries_its_id_and_survives_a_sender_that_sends_none() {
    let m = open_envelope(&envelope("abc", "hello", None));
    assert_eq!(m.id.as_deref(), Some("abc"));
    assert_eq!(m.text, "hello");
    assert_eq!(m.ttl_secs, None);
    let m = open_envelope(b"plain text from before v9");
    assert_eq!(m.id, None);
    assert_eq!(m.text, "plain text from before v9");
    assert_eq!(m.ttl_secs, None);
}

#[test]
fn a_reply_and_its_thread_travel_as_ids_that_an_old_reader_ignores() {
    let extras = Extras {
        reply: Some("r1".into()),
        thread: Some("t1".into()),
        ..Extras::default()
    };
    let packed = envelope_with("m1", "agreed", Some(60), &extras);
    let m = open_envelope(&packed);
    assert_eq!((m.text.as_str(), m.ttl_secs), ("agreed", Some(60)));
    assert_eq!(m.extras, extras);

    // What 1.0 and 1.1 do with it: their reader takes `id`, `text` and
    // `ttl` and looks for a `kind`; there is none, so the text shows.
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&packed).unwrap();
    assert_eq!(map["v"], 2, "still the version an old reader accepts");
    assert!(
        !map.contains_key("kind"),
        "a kind would turn it into a placeholder"
    );

    // Empty ids are no ids, and a claimed one is cut down where it enters
    let none = open_envelope(&envelope_with("m2", "hi", None, &Extras::default()));
    assert_eq!(none.extras, Extras::default());
    let empty = br#"{"v":2,"id":"m3","text":"hi","reply":"","thread":7}"#;
    assert_eq!(open_envelope(empty).extras, Extras::default());
    let huge = format!(
        r#"{{"v":2,"id":"m4","text":"hi","reply":"{}"}}"#,
        "a".repeat(60_000)
    );
    assert_eq!(
        open_envelope(huge.as_bytes()).extras.reply.unwrap().len(),
        MAX_MESSAGE_ID
    );
    // A newer kind still never carries what it points at into the archive
    let later = br#"{"v":3,"id":"m5","text":"hi","reply":"r1"}"#;
    assert_eq!(open_envelope(later).extras, Extras::default());
}

fn a_file() -> FileRef {
    FileRef {
        hash: "a".repeat(64),
        key: "b".repeat(64),
        size: 1234,
        z: true,
        name: "notes.txt".into(),
        mime: Some("text/plain".into()),
        w: None,
        h: None,
        dur: None,
        px: None,
    }
}

#[test]
fn a_file_travels_with_its_caption_and_without_a_kind() {
    let mut file = a_file();
    file.w = Some(640);
    file.h = Some(480);
    file.px = Some("A".repeat(1024));
    let extras = Extras {
        file: Some(file.clone()),
        ..Extras::default()
    };
    let packed = envelope_with("f1", "a caption", Some(60), &extras);
    let m = open_envelope(&packed);
    assert_eq!((m.text.as_str(), m.extras.file), ("a caption", Some(file)));
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&packed).unwrap();
    assert!(
        !map.contains_key("kind"),
        "every 1.3 reader knows the field"
    );
    assert!(
        !format!("{:?}", a_file()).contains(&"b".repeat(64)),
        "no key in logs"
    );
}

#[test]
fn a_files_claims_are_bounded_where_they_enter() {
    let with = |file: serde_json::Value| {
        let packed = serde_json::json!({ "v": 2, "id": "x", "text": "", "file": file });
        open_envelope(packed.to_string().as_bytes()).extras.file
    };
    let good = serde_json::to_value(a_file()).unwrap();
    // The blob's part is FileMeta's or there is no file
    for (k, bad) in [
        ("hash", serde_json::json!("A".repeat(64))),
        ("key", serde_json::json!("b")),
        ("size", serde_json::json!(64 * 1024 * 1024 + 1)),
        ("z", serde_json::json!(1)),
    ] {
        let mut f = good.clone();
        f[k] = bad;
        assert_eq!(with(f), None, "{k}");
    }
    // The rest is cut or dropped, and the file stays
    let mut f = good.clone();
    f["name"] = serde_json::json!(format!("\u{202e}gpj.exe\n{}", "x".repeat(300)));
    f["mime"] = serde_json::json!("text/html; charset=x");
    f["w"] = serde_json::json!(16_385);
    f["h"] = serde_json::json!(0);
    f["dur"] = serde_json::json!(-1);
    f["px"] = serde_json::json!("A".repeat(1023));
    let got = with(f).unwrap();
    assert_eq!(got.name.chars().count(), MAX_FILE_NAME);
    assert!(got.name.starts_with("gpj.exex"));
    assert_eq!(
        (got.mime, got.w, got.h, got.dur, got.px),
        (None, None, None, None, None)
    );
    let mut f = good.clone();
    f["name"] = serde_json::json!(" \u{7} ");
    f["mime"] = serde_json::json!("Image/PNG");
    assert_eq!(
        with(f).map(|f| (f.name, f.mime)),
        Some(("file".into(), Some("image/png".into())))
    );
}

fn with_event(event: ChatEvent) -> Extras {
    Extras {
        event: Some(event),
        ..Extras::default()
    }
}

/// Edit, delete, react and pin are kinds every 1.3 reader acts on, each
/// carrying the conversation's timer and nothing a message carries.
#[test]
fn an_event_travels_as_its_kind_with_the_conversations_timer() {
    let react = ChatEvent::React {
        target: "m1".into(),
        emoji: "👍🏽".into(),
        on: true,
    };
    for (event, text) in [
        (
            ChatEvent::Edit {
                target: "m1".into(),
            },
            "fixed typo",
        ),
        (
            ChatEvent::Delete {
                target: "m1".into(),
            },
            "",
        ),
        (react.clone(), ""),
        (
            ChatEvent::Pin {
                target: "m1".into(),
                on: false,
            },
            "",
        ),
        (
            ChatEvent::Hide {
                target: "m1".into(),
                on: true,
            },
            "",
        ),
    ] {
        let kind = event.kind();
        // A sender's extras beside the event never ride along
        let mut extras = with_event(event.clone());
        extras.reply = Some("r1".into());
        extras.fwd = Some(Forwarded {
            name: "ann".into(),
            at: 5,
            report: None,
        });
        let packed = envelope_with("e1", "fixed typo", Some(60), &extras);
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&packed).unwrap();
        assert_eq!(
            (map["kind"].as_str(), map["v"].as_u64()),
            (Some(kind), Some(2))
        );
        assert!(
            !map.contains_key("reply") && !map.contains_key("fwd"),
            "{kind}"
        );
        let m = open_envelope(&packed);
        assert_eq!(m.id.as_deref(), Some("e1"));
        assert_eq!(m.text, text, "{kind}: only an edit has a text");
        assert_eq!(m.ttl_secs, Some(60), "{kind}: the conversation's timer");
        assert_eq!(m.extras, with_event(event), "{kind}");
    }
}

#[test]
fn an_events_claims_are_bounded_where_they_enter() {
    let open = |v: serde_json::Value| open_envelope(v.to_string().as_bytes());
    let ok = |v: serde_json::Value| open(v).extras.event;
    // The target is cut like any id, and needed
    let long =
        ok(serde_json::json!({"v":2,"id":"e","kind":"delete","target":"a".repeat(500),"text":""}));
    assert_eq!(long.unwrap().target().len(), MAX_MESSAGE_ID);
    // Anything missing or out of bounds is not half done: a placeholder
    for bad in [
        serde_json::json!({"v":2,"id":"e","kind":"delete","text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"delete","target":"","text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"edit","target":"m"}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"👍","text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"","on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"x".repeat(33),"on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"a b","on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"\u{202e}x","on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"\n","on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"pin","target":"m","on":"yes","text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"pin","target":7,"on":true,"text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"hide","target":"m","text":""}),
        serde_json::json!({"v":2,"id":"e","kind":"hide","target":"m","on":"yes","text":""}),
    ] {
        let m = open(bad.clone());
        assert_eq!(
            (m.text.as_str(), m.extras.event),
            (NEWER_MESSAGE, None),
            "{bad}"
        );
    }
    // 32 bytes is the most: one emoji with its modifiers fits
    let family = "👩🏽‍👩🏽‍👧🏽"; // 31 bytes
    assert!(family.len() <= MAX_EMOJI_BYTES);
    assert!(ok(serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":family,"on":true,"text":""})).is_some());
    // A react's text is not shown, whatever it says
    let m = open(
        serde_json::json!({"v":2,"id":"e","kind":"react","target":"m","emoji":"🔥","on":false,"text":"spam"}),
    );
    assert_eq!(m.text, "");
    // Nor a hide's: it carries no text, whatever a sender put there
    let m = open(
        serde_json::json!({"v":2,"id":"e","kind":"hide","target":"m","on":false,"text":"spam"}),
    );
    assert_eq!(m.text, "");
    assert_eq!(
        m.extras.event,
        Some(ChatEvent::Hide {
            target: "m".into(),
            on: false
        })
    );
    // The front end's own shape is the same keys
    let mine = serde_json::json!({"kind":"pin","target":"m","on":true});
    assert_eq!(
        ChatEvent::checked(mine.as_object().unwrap()),
        Some(ChatEvent::Pin {
            target: "m".into(),
            on: true
        })
    );
    assert_eq!(
        serde_json::to_value(ChatEvent::checked(mine.as_object().unwrap()).unwrap()).unwrap(),
        mine,
        "what a reader gets back is what was sent"
    );
}

#[test]
fn a_forwarded_message_carries_its_label_bounded() {
    let fwd = Forwarded {
        name: "ann#0001".into(),
        at: 1_700_000_000_000,
        report: None,
    };
    let extras = Extras {
        fwd: Some(fwd.clone()),
        file: Some(a_file()),
        ..Extras::default()
    };
    let m = open_envelope(&envelope_with("f1", "look", None, &extras));
    assert_eq!((m.extras.fwd, m.extras.file), (Some(fwd), Some(a_file())));
    let with = |fwd: serde_json::Value| {
        let packed = serde_json::json!({ "v": 2, "id": "x", "text": "t", "fwd": fwd });
        open_envelope(packed.to_string().as_bytes()).extras.fwd
    };
    let cut =
        with(serde_json::json!({"name": format!("\u{202e}{}", "n".repeat(100)), "at": 1})).unwrap();
    assert_eq!(cut.name.chars().count(), MAX_FWD_NAME);
    assert_eq!(
        with(serde_json::json!({"name": " ", "at": 1}))
            .unwrap()
            .name,
        "someone"
    );
    assert_eq!(
        with(serde_json::json!({"name": "a", "at": 1u64 << 53})),
        None
    );
    assert_eq!(with(serde_json::json!({"name": "a", "at": -1})), None);
    assert_eq!(with(serde_json::json!({"at": 1})), None);
    assert_eq!(with(serde_json::json!("ann")), None);
    // The message stays, without its label
    assert_eq!(
        open_envelope(br#"{"v":2,"id":"x","text":"t","fwd":7}"#).text,
        "t"
    );
}

#[test]
fn a_report_mark_round_trips_and_is_bounded() {
    let report = ReportMark {
        channel: "lobby-chat".into(),
        id: Some("m1".into()),
        why: "spam".into(),
        by: None,
    };
    let fwd = Forwarded {
        name: "dan".into(),
        at: 7,
        report: Some(report.clone()),
    };
    let extras = Extras {
        fwd: Some(fwd.clone()),
        ..Extras::default()
    };
    let m = open_envelope(&envelope_with("f1", "look", None, &extras));
    assert_eq!(m.extras.fwd, Some(fwd));

    let with = |r: serde_json::Value| {
        let packed = serde_json::json!({
            "v": 2, "id": "x", "text": "t", "fwd": { "name": "dan", "at": 1, "report": r },
        });
        open_envelope(packed.to_string().as_bytes())
            .extras
            .fwd
            .and_then(|f| f.report)
    };
    let cut = with(serde_json::json!({
        "channel": format!("\u{202e}{}", "c".repeat(100)),
        "id": "i".repeat(100),
        "why": format!("line\none {}", "w".repeat(400)),
        "by": format!("\u{202e}{}", "b".repeat(100)),
    }))
    .unwrap();
    assert_eq!(cut.channel, "c".repeat(MAX_FWD_NAME));
    assert_eq!(cut.id.unwrap().chars().count(), MAX_MESSAGE_ID);
    assert_eq!(cut.why.chars().count(), MAX_REPORT_WHY);
    assert!(!cut.why.contains('\n'), "plain text on one line");
    assert_eq!(cut.by.unwrap(), "b".repeat(MAX_FWD_NAME));
    // A direct message has no channel, and nothing here has to be there
    assert_eq!(
        with(serde_json::json!({"channel": "", "why": "", "by": " "})),
        Some(ReportMark {
            channel: String::new(),
            id: None,
            why: String::new(),
            by: None,
        })
    );
}

#[test]
fn a_forward_without_a_report_keeps_its_bytes() {
    let extras = Extras {
        fwd: Some(Forwarded {
            name: "dan".into(),
            at: 7,
            report: None,
        }),
        ..Extras::default()
    };
    let packed = envelope_with("f1", "look", None, &extras);
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&packed).unwrap();
    assert_eq!(map["fwd"], serde_json::json!({"name": "dan", "at": 7}));
}

#[test]
fn a_malformed_report_mark_leaves_a_plain_forward() {
    for bad in [
        serde_json::json!("spam"),
        serde_json::json!(7),
        serde_json::json!(null),
        serde_json::json!({"why": "no channel"}),
        serde_json::json!({"channel": "no reason"}),
        serde_json::json!({"channel": 1, "why": "x"}),
        serde_json::json!({"channel": "c", "why": 1}),
    ] {
        let packed = serde_json::json!({
            "v": 2, "id": "x", "text": "t", "fwd": { "name": "dan", "at": 1, "report": bad },
        });
        let m = open_envelope(packed.to_string().as_bytes());
        assert_eq!(m.text, "t");
        assert_eq!(
            m.extras.fwd,
            Some(Forwarded {
                name: "dan".into(),
                at: 1,
                report: None,
            }),
            "{bad}"
        );
    }
}

#[test]
fn a_destruction_timer_travels_inside_the_envelope() {
    let m = open_envelope(&envelope("abc", "gone in an hour", Some(3600)));
    assert_eq!(m.ttl_secs, Some(3600));
    // A timer of zero is no timer, not a message that dies on arrival.
    assert_eq!(
        open_envelope(&envelope("abc", "hi", Some(0))).ttl_secs,
        None
    );
    // One longer than we will keep is cut down where it enters, rather than
    // being written into somebody's archive as a date in the year 40000.
    let far = open_envelope(&envelope("abc", "hi", Some(u32::MAX)));
    assert_eq!(far.ttl_secs, Some(MAX_MESSAGE_TTL_SECS));
    // The same bound on a claim we did not write ourselves.
    let forged = br#"{"v":2,"id":"x","text":"hi","ttl":999999999999}"#;
    assert_eq!(open_envelope(forged).ttl_secs, Some(MAX_MESSAGE_TTL_SECS));
    // A v1 envelope has no timer and still reads.
    let v1 = br#"{"v":1,"id":"x","text":"old"}"#;
    assert_eq!(open_envelope(v1).text, "old");
    assert_eq!(open_envelope(v1).ttl_secs, None);
}

#[test]
fn an_absurd_message_id_is_cut_down_before_it_reaches_the_archive() {
    let huge = "a".repeat(60_000);
    let m = open_envelope(&envelope(&huge, "hi", None));
    assert_eq!(m.id.unwrap().len(), MAX_MESSAGE_ID);
}

#[test]
fn history_relabelled_to_another_channel_is_refused() {
    let messages = serde_json::json!([{ "content": "secret" }]);
    let packed = history_payload(7, &messages);
    assert_eq!(open_history_payload(7, &packed).unwrap().len(), 1);
    assert!(
        open_history_payload(8, &packed).is_err(),
        "the server naming a different channel must not be believed"
    );
}

#[test]
fn a_malformed_history_payload_is_an_error_not_a_panic() {
    assert!(open_history_payload(1, b"not json").is_err());
    assert!(open_history_payload(1, br#"{"channel":1}"#).is_err());
    assert!(open_history_payload(1, br#"{"channel":1,"messages":5}"#).is_err());
}
