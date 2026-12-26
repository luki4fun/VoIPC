use super::*;
use std::path::Path;

fn store(dir: &Path) -> EmoteStore {
    EmoteStore::open(&EmotesConfig {
        enabled: true,
        max_emote_kb: 1,
        max_sticker_kb: 2,
        max_total_mb: 1,
        dir: dir.to_string_lossy().into_owned(),
    })
    .unwrap()
}

fn emote(name: &str, body: &[u8]) -> Emote {
    Emote {
        name: name.into(),
        hash: Sha256::digest(body).into(),
        sticker: false,
        pack: String::new(),
        len: body.len() as u32,
        w: 0,
        h: 0,
    }
}

/// `e`, said to be `len` bytes.
fn sized(e: Emote, len: u32) -> Emote {
    Emote { len, ..e }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake but shaped like one";

fn temp() -> PathBuf {
    let d = std::env::temp_dir().join(format!("voipc-emotes-{}", hex(&rand::random::<[u8; 8]>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn names(s: &EmoteStore) -> Vec<String> {
    s.lock().emotes.iter().map(|e| e.name.clone()).collect()
}

#[test]
fn an_upload_needs_its_ticket_its_size_its_hash_and_a_picture() {
    let dir = temp();
    let s = store(&dir);
    let now = Instant::now();
    let e = emote("pog", PNG);
    let Ok(Added::Ticket(t)) = s.add(7, e.clone(), now) else {
        panic!()
    };
    assert_eq!(s.store("guess", e.hash, PNG), Err((401, "no such upload")));
    let Ok(Added::Ticket(t2)) = s.add(7, emote("pog2", PNG), now) else {
        panic!()
    };
    assert_eq!(
        s.store(&t2, e.hash, &PNG[1..]),
        Err((400, "the file is not the size it was said to be"))
    );
    let Ok(Added::Ticket(t3)) = s.add(7, emote("pog3", PNG), now) else {
        panic!()
    };
    let mut other = PNG.to_vec();
    other[20] ^= 1;
    assert_eq!(
        s.store(&t3, e.hash, &other),
        Err((422, "the file is not the one its hash names"))
    );
    let text = b"<svg onload=alert(1)>....";
    let Ok(Added::Ticket(t4)) = s.add(7, emote("svg", text), now) else {
        panic!()
    };
    assert_eq!(
        s.store(&t4, emote("svg", text).hash, text),
        Err((415, "not a PNG, GIF, WebP or JPEG"))
    );
    assert_eq!(s.store(&t, e.hash, PNG), Ok(()));
    assert_eq!(
        s.store(&t, e.hash, PNG),
        Err((401, "no such upload")),
        "a ticket is spent"
    );
    assert_eq!(s.lock().reserved, 0, "every ticket gave its bytes back");
    let ServerMessage::EmoteList { emotes, .. } = s.list() else {
        panic!()
    };
    assert_eq!(emotes, [e]);
}

#[test]
fn the_same_add_again_gets_its_open_ticket_and_a_shape_is_held_to_its_box() {
    let dir = temp();
    let s = store(&dir);
    let now = Instant::now();
    let e = Emote {
        w: 4000,
        h: 64,
        ..emote("pog", PNG)
    };
    let Ok(Added::Ticket(t)) = s.add(7, e.clone(), now) else {
        panic!()
    };
    assert_eq!(
        s.add(7, e.clone(), now + Duration::from_secs(30)),
        Ok(Added::Ticket(t.clone())),
        "an answer that came too late: the add again"
    );
    assert!(
        s.add(8, e.clone(), now).unwrap_err().contains("taken"),
        "another connection's is taken"
    );
    assert_eq!(s.lock().reserved, PNG.len() as u64, "reserved once");
    s.store(&t, e.hash, PNG).unwrap();
    let kept = s.lock().emotes[0].clone();
    assert_eq!(
        (kept.w, kept.h),
        (EMOTE_BOX, 2),
        "one factor for both sides"
    );
}

#[test]
fn names_caps_and_a_rename_without_an_upload() {
    let dir = temp();
    let s = store(&dir);
    let now = Instant::now();
    assert!(s.add(1, emote("Bad", PNG), now).is_err());
    assert!(s
        .add(
            1,
            Emote {
                pack: "two\nlines".into(),
                ..emote("ok", PNG)
            },
            now
        )
        .is_err());
    assert!(s
        .add(1, sized(emote("big", PNG), 1025), now)
        .unwrap_err()
        .contains("1 KiB"));
    assert!(
        s.add(
            1,
            Emote {
                sticker: true,
                ..sized(emote("big", PNG), 1025)
            },
            now
        )
        .is_ok(),
        "a sticker may be bigger"
    );
    let e = emote("pog", PNG);
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), now) else {
        panic!()
    };
    assert!(
        s.add(1, emote("pog", b"x"), now)
            .unwrap_err()
            .contains("taken"),
        "a name being uploaded is taken"
    );
    s.store(&t, e.hash, PNG).unwrap();
    assert_eq!(s.add(1, emote("pog_renamed", PNG), now), Ok(Added::Listed));
    assert!(s
        .rename("pog_renamed", "pog")
        .unwrap_err()
        .contains("taken"));
    assert!(s.rename("nope", "fresh").is_err());
    assert!(s.rename("pog_renamed", "Bad").is_err());
    s.rename("pog_renamed", "pog_new").unwrap();
    s.rename("pog_new", "pog_renamed").unwrap();
    assert!(s.remove(&["pog".into()]).is_empty());
    assert!(
        s.lock().files.contains_key(&e.hash),
        "the file stays: another emote names it"
    );
    assert_eq!(
        s.remove(&["pog_renamed".into(), "nope".into()]),
        ["nope"],
        "what it does not have is said"
    );
    let inner = s.lock();
    assert!(inner.files.is_empty());
    assert_eq!(inner.gone, [e.hash], "deleted with the next manifest");
}

#[test]
fn a_move_is_all_or_nothing_and_a_sticker_too_big_for_an_emote_stays() {
    let dir = temp();
    let s = store(&dir);
    let now = Instant::now();
    let small = emote("small", PNG);
    let big_body = [PNG, &[0u8; 1100][..]].concat();
    let big = Emote {
        sticker: true,
        ..emote("big", &big_body)
    };
    for (e, body) in [(&small, PNG), (&big, &big_body[..])] {
        let Ok(Added::Ticket(t)) = s.add(1, e.clone(), now) else {
            panic!()
        };
        s.store(&t, e.hash, body).unwrap();
    }
    let both = ["small".to_string(), "big".to_string()];
    assert!(s
        .moved(&both, Some("Cats"), Some(false))
        .unwrap_err()
        .contains(":big: is too big"));
    assert!(
        s.lock().emotes.iter().all(|e| e.pack.is_empty()),
        "none moved"
    );
    assert!(s
        .moved(&["small".into(), "gone".into()], Some("Cats"), None)
        .unwrap_err()
        .contains(":gone:"));
    assert!(s.moved(&both, Some("bad\npack"), None).is_err());
    s.moved(&both, Some("Cats"), Some(true)).unwrap();
    assert!(s
        .lock()
        .emotes
        .iter()
        .all(|e| e.pack == "Cats" && e.sticker));
    assert_eq!(names(&s), both, "in their places");
}

#[test]
fn tickets_run_out_and_go_with_their_session_and_the_total_is_kept() {
    let dir = temp();
    let s = store(&dir);
    let now = Instant::now();
    // 1 MiB in all, 2 KiB stickers: reserving counts
    for i in 0..512 {
        let r = s.add(
            9,
            Emote {
                sticker: true,
                ..sized(emote(&format!("s{i}"), &[i as u8]), 2048)
            },
            now,
        );
        if i < TICKETS_PER_SESSION {
            assert!(r.is_ok(), "{i}");
        } else {
            assert!(r.unwrap_err().contains("too many uploads"));
            break;
        }
    }
    let open = |s: &EmoteStore| {
        let inner = s.lock();
        (inner.tickets.len(), inner.reserved)
    };
    s.forget(9);
    assert_eq!(open(&s), (0, 0));
    let Ok(Added::Ticket(_)) = s.add(3, sized(emote("late", PNG), 10), now) else {
        panic!()
    };
    s.lock().sweep(now + TICKET_LIFETIME);
    assert_eq!(open(&s), (0, 0));
}

#[tokio::test]
async fn what_was_kept_comes_back_after_a_restart_and_nothing_else_does() {
    let dir = temp();
    let s = Arc::new(store(&dir));
    let e = Emote {
        w: 100,
        h: 50,
        ..emote("pog", PNG)
    };
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), Instant::now()) else {
        panic!()
    };
    s.store(&t, e.hash, PNG).unwrap();
    s.set_stickers(true);
    s.write_file(e.hash, Bytes::from_static(PNG)).await;
    s.write_manifest().await;
    std::fs::write(dir.join(hex(&[7; 32])), b"orphan").unwrap();
    std::fs::write(dir.join("keep-me.txt"), b"not ours").unwrap();
    let again = store(&dir);
    let ServerMessage::EmoteList { stickers, emotes } = again.list() else {
        panic!()
    };
    assert!(stickers);
    assert_eq!(emotes, std::slice::from_ref(&e), "its size and shape too");
    assert!(!dir.join(hex(&[7; 32])).exists(), "an orphan file goes");
    assert!(dir.join("keep-me.txt").exists(), "what is not ours stays");
    // Removed: its file goes once the manifest says so
    assert!(s.remove(&["pog".into()]).is_empty());
    assert!(dir.join(hex(&e.hash)).exists());
    s.write_manifest().await;
    assert!(!dir.join(hex(&e.hash)).exists());
    // A damaged file drops its emote
    std::fs::write(dir.join(hex(&e.hash)), b"changed").unwrap();
    let ServerMessage::EmoteList { emotes, .. } = store(&dir).list() else {
        panic!()
    };
    assert!(emotes.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_answered_upload_survives_a_shutdown_right_after_it() {
    // The shutdown comes before `changed`'s moment: without `flush` the
    // manifest would not name the file, and the next start would delete
    // it as an orphan (`open`)
    let dir = temp();
    let s = Arc::new(store(&dir));
    let e = emote("pog", PNG);
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), Instant::now()) else {
        panic!()
    };
    s.store(&t, e.hash, PNG).unwrap();
    s.write_file(e.hash, Bytes::from_static(PNG)).await;
    s.flush().await;
    let ServerMessage::EmoteList { emotes, .. } = store(&dir).list() else {
        panic!()
    };
    assert_eq!(emotes, [e]);
    assert!(dir.join(hex(&emotes[0].hash)).exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_kind_changed_keeps_its_shape_in_the_new_box() {
    let dir = temp();
    let s = store(&dir);
    let e = Emote {
        sticker: true,
        w: 320,
        h: 160,
        ..emote("wide", PNG)
    };
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), Instant::now()) else {
        panic!()
    };
    s.store(&t, e.hash, PNG).unwrap();
    s.moved(&["wide".into()], None, Some(false)).unwrap();
    let kept = s.lock().emotes[0].clone();
    assert_eq!((kept.w, kept.h), (EMOTE_BOX, EMOTE_BOX / 2));
    let shapeless = boxed(Emote {
        w: 0,
        h: 4000,
        ..emote("tall", PNG)
    });
    assert_eq!(
        (shapeless.w, shapeless.h),
        (0, EMOTE_BOX),
        "no shape stays none"
    );
}

#[test]
fn only_a_member_downloads_and_only_with_a_ticket_uploads() {
    let dir = temp();
    let s = store(&dir);
    let e = emote("pog", PNG);
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), Instant::now()) else {
        panic!()
    };
    s.store(&t, e.hash, PNG).unwrap();
    let access = s.access(5);
    assert_eq!(
        format!("{access:?}").matches(&access.token.0).count(),
        0,
        "the token is never in a log"
    );
    assert_eq!((access.max_total_bytes, access.max_items), (1 << 20, 400));
    let mut state = ServerState::for_tests();
    state.emotes = Some(Arc::new(s));
    let path = format!("/e/v1/{}", hex(&e.hash));
    let status = |p: Prepared| match p {
        Prepared::Reply(r) => r.status,
        Prepared::EmotePut(_) => 100,
        _ => 0,
    };
    assert_eq!(status(prepare(&state, "GET", &path, None)), 401);
    assert_eq!(
        status(prepare(&state, "GET", &path, Some("Bearer nope"))),
        401
    );
    let bearer = format!("Bearer {}", access.token.0);
    let Prepared::Reply(ok) = prepare(&state, "GET", &path, Some(&bearer)) else {
        panic!()
    };
    assert_eq!((ok.status, &ok.body[..]), (200, PNG));
    assert!(ok
        .headers
        .iter()
        .any(|(k, v)| *k == "cache-control" && v.contains("immutable")));
    assert_eq!(
        status(prepare(
            &state,
            "GET",
            &format!("/e/v1/{}", hex(&[1; 32])),
            Some(&bearer)
        )),
        404
    );
    assert_eq!(
        status(prepare(&state, "PUT", &path, Some(&bearer))),
        401,
        "a member's token uploads nothing"
    );
    assert_eq!(status(prepare(&state, "DELETE", &path, Some(&bearer))), 405);
    assert_eq!(
        status(prepare(
            &state,
            "GET",
            "/e/v1/../../etc/passwd",
            Some(&bearer)
        )),
        404
    );
    state.emotes.as_ref().unwrap().forget(5);
    assert_eq!(
        status(prepare(&state, "GET", &path, Some(&bearer))),
        401,
        "a bearer goes with its connection"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_member_fetching_in_a_loop_is_told_to_wait() {
    let dir = temp();
    let s = store(&dir);
    let e = emote("pog", PNG);
    let Ok(Added::Ticket(t)) = s.add(1, e.clone(), Instant::now()) else {
        panic!()
    };
    s.store(&t, e.hash, PNG).unwrap();
    let access = s.access(5);
    let mut state = ServerState::for_tests();
    state.emotes = Some(Arc::new(s));
    let (path, bearer) = (
        format!("/e/v1/{}", hex(&e.hash)),
        format!("Bearer {}", access.token.0),
    );
    // 2 MiB + 2 KiB of budget: about 70 000 fetches of this small file
    let mut fetched = 0u64;
    loop {
        let Prepared::Reply(r) = prepare(&state, "GET", &path, Some(&bearer)) else {
            panic!()
        };
        if r.status == 429 {
            break;
        }
        assert_eq!(r.status, 200);
        fetched += PNG.len() as u64;
        assert!(fetched < 3 << 20, "never stopped");
    }
    assert!(fetched >= 2 << 20, "every file twice is fine");
    let _ = std::fs::remove_dir_all(&dir);
}

/// REL-7: an emote that is only in memory is gone with the next restart, so its uploader is
/// told, and the list does not show it. The picture, or the list that names it: either.
#[tokio::test]
async fn an_upload_the_disk_did_not_take_is_refused() {
    for in_the_way in ["the picture", "the list"] {
        let dir = temp();
        let s = store(&dir);
        let kept = emote("kept", b"\x89PNG\r\n\x1a\nanother");
        let Ok(Added::Ticket(t)) = s.add(1, kept.clone(), Instant::now()) else {
            panic!()
        };
        let mut state = ServerState::for_tests();
        state.emotes = Some(Arc::new(s));
        let state = Arc::new(state);
        let put = |ticket: String, e: &Emote, body: &'static [u8]| {
            let upload = Upload {
                len: body.len(),
                ticket,
                hash: e.hash,
            };
            let state = state.clone();
            async move { finish_put(&state, upload, Bytes::from_static(body)).await }
        };
        let r = put(t, &kept, b"\x89PNG\r\n\x1a\nanother").await;
        assert_eq!(r.status, 201);

        // A folder where the file belongs: no rename gets past it, for root either
        let e = emote("pog", PNG);
        let blocked = match in_the_way {
            "the picture" => dir.join(hex(&e.hash)),
            _ => {
                let _ = std::fs::remove_file(dir.join(MANIFEST));
                dir.join(MANIFEST)
            }
        };
        std::fs::create_dir(&blocked).unwrap();
        let store = state.emotes.clone().unwrap();
        let Ok(Added::Ticket(t)) = store.add(1, e.clone(), Instant::now()) else {
            panic!()
        };
        let r = put(t, &e, PNG).await;
        assert_eq!(r.status, 507, "{in_the_way}");
        assert_eq!(names(&store), ["kept"], "{in_the_way}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
