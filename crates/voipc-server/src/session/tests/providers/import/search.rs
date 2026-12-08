//! Searching the imported archive.

use super::*;

// ── Searching it ──

#[tokio::test]
async fn search_ignores_case_and_accents_and_wants_every_word() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[
        (100, 7, "Le CAF\u{C9} est ouvert"),
        (101, 7, "the cafe is shut"),
        (102, 7, "ouvert sans cafe\u{301}"),
        (103, 7, "nothing here"),
    ]);
    acked(&mut ann, run, 601, None, 103, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert_eq!(found(&mut bea, id, "caf\u{E9}").await.len(), 3);
    assert_eq!(found(&mut bea, id, "CAFE").await.len(), 3);
    assert_eq!(
        found(&mut bea, id, "OUVERT  cafe").await,
        ["ouvert sans cafe\u{301}", "Le CAF\u{C9} est ouvert"],
        "every word, in any order, newest first"
    );
    assert!(found(&mut bea, id, "cafe absent").await.is_empty());
}

/// A `LIKE` would take both of these as wildcards.
#[tokio::test]
async fn percent_and_underscore_are_plain_characters() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[
        (100, 7, "at 100% here"),
        (101, 7, "at 100 now"),
        (102, 7, "a_b"),
        (103, 7, "axb"),
    ]);
    acked(&mut ann, run, 601, None, 103, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert_eq!(found(&mut bea, id, "100%").await, ["at 100% here"]);
    assert_eq!(found(&mut bea, id, "a_b").await, ["a_b"]);
}

#[tokio::test]
async fn search_finds_the_author_and_the_thread_name() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    threads(&mut ann, run, vec![a_thread(100, 601, "Holiday plans", 1)]).await;
    let rows = vec![
        ImportMessage {
            author_name: "Zo\u{EB}".into(),
            ..a_row(101, 7, "unrelated words")
        },
        a_row(102, 8, "neither"),
    ];
    acked(&mut ann, run, 601, None, 102, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert_eq!(found(&mut bea, id, "zoe").await, ["unrelated words"]);
    let (rows, ..) = searched(&mut bea, id, "holiday", "").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].thread_name, "Holiday plans");
}

/// The flow, then the threads newest first, against what a walk of everything finds.
#[tokio::test]
async fn search_walks_the_flow_then_the_threads_and_misses_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    // Across more than a chunk, in a flow and in three threads, with each hit known
    let (mut want_flow, mut want_threads) = (Vec::new(), Vec::new());
    let mut values = Vec::new();
    for id in 1000..4500i64 {
        let hit = id % 37 == 0;
        if hit {
            want_flow.push(id);
        }
        values.push(format!(
            "(601, 0, {id}, 7, 'dan', '{}', 1)",
            if hit { "needle" } else { "hay" }
        ));
    }
    for thread in [50i64, 60, 70] {
        for id in 5000..5100i64 {
            let id = id + thread * 1000;
            let hit = id % 11 == 0;
            if hit {
                want_threads.push((thread, id));
            }
            values.push(format!(
                "(601, {thread}, {id}, 7, 'dan', '{}', 1)",
                if hit { "needle" } else { "hay" }
            ));
        }
    }
    for chunk in values.chunks(1000) {
        let q = format!(
            "INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, import_id) VALUES {}",
            chunk.join(",")
        );
        sql(&state, &q).await;
    }
    want_flow.reverse();
    want_threads.sort_by_key(|(t, id)| (std::cmp::Reverse(*t), std::cmp::Reverse(*id)));
    let want: Vec<String> = want_flow
        .iter()
        .map(|id| id.to_string())
        .chain(want_threads.iter().map(|(_, id)| id.to_string()))
        .collect();
    assert!(want.len() > 50, "more than one answer holds");

    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let (mut got, mut from, mut stretches, mut scanned) = (Vec::new(), String::new(), 0, 0);
    loop {
        let (rows, next, looked) = searched(&mut bea, id, "needle", &from).await;
        got.extend(rows.into_iter().map(|r| r.id));
        stretches += 1;
        scanned += looked;
        if next.is_empty() {
            break;
        }
        from = next;
        // One a second is what the budget refills at; the pane does the same
        state.sessions.iter_mut().for_each(|mut s| {
            s.archive_search_rate = voipc_relay_rate::RateLimiter::new(10.0, 1.0)
        });
    }
    assert_eq!(got, want);
    assert!(stretches > 1);
    assert!(scanned >= 3500, "it looked at the rows: {scanned}");
}

#[tokio::test]
async fn search_never_finds_a_hidden_or_erased_row_and_an_author_finds_their_own() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[
        (100, 7, "needle hidden"),
        (101, 8, "needle erased"),
        (102, 9, "needle plain"),
    ]);
    acked(&mut ann, run, 601, None, 102, rows).await;
    wish(&state, 7, 0, i64::MAX, false).await;
    wish(&state, 8, 0, i64::MAX, true).await;
    let id = lounge(&state).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    assert_eq!(found(&mut cal, id, "needle").await, ["needle plain"]);
    enter(&mut ann, id).await;
    assert_eq!(
        found(&mut ann, id, "needle").await,
        ["needle plain"],
        "`*` too"
    );
    let mut hid = standing(&state, "hid", 7, id).await;
    let (rows, ..) = searched(&mut hid, id, "needle", "").await;
    let got: Vec<_> = rows
        .iter()
        .map(|r| (r.body.as_str(), r.hidden, r.mine))
        .collect();
    assert_eq!(
        got,
        [
            ("needle plain", false, false),
            ("needle hidden", true, true)
        ]
    );
    let mut era = standing(&state, "era", 8, id).await;
    assert_eq!(
        found(&mut era, id, "needle").await,
        ["needle plain"],
        "even to them"
    );
}

/// Budget injected, so no sleeping: each limit stops it, and carrying on from where it
/// said finds the rest and nothing twice.
#[tokio::test]
async fn search_stops_at_its_budget_and_carries_on() {
    use crate::accounts::db::archive::reading::Viewer;
    use crate::accounts::db::archive::search::{scan, Budget, SearchAt};
    use std::time::{Duration, Instant};
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    seed(&state, 601, 0, 1000, 5000, 7).await;
    seed(&state, 601, 70, 9000, 3, 7).await;
    let words = vec!["row".to_string()];
    let viewer = Viewer {
        ids: vec![],
        star: false,
    };
    let relay = relay_of(&state);
    let later = Instant::now() + Duration::from_secs(600);
    let flow = SearchAt::Flow(i64::MAX);

    // The clock: past it, one chunk and no more
    let budget = Budget {
        hits: 1 << 20,
        bytes: 1 << 30,
        until: Instant::now(),
    };
    let (rows, next, scanned) = scan(relay, 601, &words, &viewer, flow, budget)
        .await
        .unwrap();
    assert_eq!((rows.len(), scanned), (2000, 2000));
    let next = next.expect("not at the end");
    assert_eq!(next, SearchAt::Flow(4000));

    // Hits
    let budget = Budget {
        hits: 3,
        bytes: 1 << 30,
        until: later,
    };
    let (rows, stopped, scanned) = scan(relay, 601, &words, &viewer, next, budget)
        .await
        .unwrap();
    let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["3999", "3998", "3997"]);
    assert_eq!((scanned, stopped), (3, Some(SearchAt::Flow(3997))));

    // Bytes: the row that would not fit is the next stretch's first
    let budget = Budget {
        hits: 1 << 20,
        bytes: 1,
        until: later,
    };
    let (rows, stopped, _) = scan(relay, 601, &words, &viewer, SearchAt::Flow(3997), budget)
        .await
        .unwrap();
    assert_eq!(rows[0].id, "3996");
    assert_eq!(rows.len(), 1, "the first always goes");
    assert_eq!(stopped, Some(SearchAt::Flow(3996)));

    // All of what is left: the flow's end, the thread, the channel's end
    let budget = Budget {
        hits: 1 << 20,
        bytes: 1 << 30,
        until: later,
    };
    let (rows, stopped, _) = scan(relay, 601, &words, &viewer, SearchAt::Flow(3996), budget)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2996 + 3);
    assert_eq!(rows.last().unwrap().id, "9000");
    assert_eq!(rows.last().unwrap().thread, "70");
    assert_eq!(stopped, None);
}

#[tokio::test]
async fn too_many_searches_are_refused_and_two_at_once_is_the_most() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let relay = relay_of(&state);
    {
        let _one = relay.archive_searches.try_acquire().unwrap();
        let _two = relay.archive_searches.try_acquire().unwrap();
        let req = AccountRequest::ArchiveSearch {
            channel_id: id,
            query: "word".into(),
            from: String::new(),
        };
        let r = asks(&mut bea, req).await;
        assert!(refusal_of(&r).contains("busy"), "{r:?}");
    }
    // The control: free again, it answers. Past its budget the same person is told so
    let mut told = 0;
    for _ in 0..12 {
        let req = AccountRequest::ArchiveSearch {
            channel_id: id,
            query: "word".into(),
            from: String::new(),
        };
        if let AccountReply::Error { reason, .. } = asks(&mut bea, req).await {
            assert!(reason.contains("Too many"), "{reason}");
            told += 1;
        }
    }
    assert!((1..12).contains(&told), "{told}");
}

#[tokio::test]
async fn what_cannot_be_searched_for_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let asks_for = |query: String, from: &str| AccountRequest::ArchiveSearch {
        channel_id: id,
        query,
        from: from.into(),
    };
    for query in [
        String::new(),
        "   ".into(),
        "\u{301}".into(),
        "x".repeat(201),
        "a b c d e f g h i".into(),
    ] {
        let r = asks(&mut bea, asks_for(query.clone(), "")).await;
        assert!(refusal_of(&r).contains("eight words"), "{query:?}: {r:?}");
    }
    let r = asks(&mut bea, asks_for("word".into(), "nowhere")).await;
    assert!(refusal_of(&r).contains("stopped"));
    let (rows, next, _) = searched(&mut bea, id, "a b c d e f g h", "").await;
    assert!(rows.is_empty() && next.is_empty());
}

#[tokio::test]
async fn not_standing_in_it_searches_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "needle")]).await;
    let id = lounge(&state).await;
    let (mut bea, _) = register(&state, "bea").await;
    let req = AccountRequest::ArchiveSearch {
        channel_id: id,
        query: "needle".into(),
        from: String::new(),
    };
    assert_eq!(refusal_of(&asks(&mut bea, req).await), JOIN);
}

/// Who opens what, and what they look for, is new knowledge for the relay. Not a line
/// of it reaches a log, at any level, on the way that works or the way that fails.
/// Asked once at connect, so opening a channel sends nothing. A channel with no rows, or
/// one this session does not stand in, is not named.
#[tokio::test]
async fn a_connect_learns_which_of_its_channels_hold_an_archive() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hello")]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let plain = create(&mut bea, "plain", true).await;
    let names = |r: AccountReply| match r {
        AccountReply::ArchiveChannels { channels } => channels,
        other => panic!("{other:?}"),
    };
    let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
    assert_eq!(names(got), [id]);
    assert!(state.channels.read().await[&plain]
        .members
        .contains(state.username_to_session.get("bea").unwrap().value()));
    let (mut cid, _) = register(&state, "cid").await;
    let got = asks(&mut cid, AccountRequest::ArchiveChannels).await;
    assert!(names(got).is_empty(), "not in the channel");
}

/// Everybody online asks as an import ends. A read from before its rows must not answer.
#[tokio::test]
async fn an_imports_end_drops_what_the_list_read() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let names = |r: AccountReply| match r {
        AccountReply::ArchiveChannels { channels } => channels,
        other => panic!("{other:?}"),
    };
    let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
    assert!(names(got).is_empty(), "no rows yet");
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hello")]).await;
    let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
    assert!(names(got).is_empty(), "the read holds for a while");
    end(&mut ann, run).await;
    let got = asks(&mut bea, AccountRequest::ArchiveChannels).await;
    assert_eq!(names(got), [id]);
}

#[tokio::test]
async fn who_reads_and_what_they_search_for_reach_no_log() {
    use std::io::Write;
    use tracing_subscriber::fmt::MakeWriter;
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);
    impl Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Lines;
        fn make_writer(&'a self) -> Lines {
            self.clone()
        }
    }
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(lines.clone())
        .finish();
    let _on = tracing::subscriber::set_default(subscriber);

    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![a_row(100, 7, "plugh the secret word")];
    acked(&mut ann, run, 601, None, 100, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    assert_eq!(reads(&mut bea, id).await.len(), 1);
    assert_eq!(found(&mut bea, id, "plugh").await.len(), 1);
    // Refused for where it starts, and past its budget, which formats the whole request
    for _ in 0..12 {
        let req = AccountRequest::ArchiveSearch {
            channel_id: id,
            query: "xyzzyword".into(),
            from: "nowhere".into(),
        };
        asks(&mut bea, req).await;
    }
    mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
    sql(&state, "DROP TABLE voipc_archive").await;
    let r = asks(&mut bea, fetch_of(id, "")).await;
    assert!(refusal_of(&r).contains("could not be read"), "{r:?}");
    state
        .sessions
        .iter_mut()
        .for_each(|mut s| s.archive_search_rate = voipc_relay_rate::RateLimiter::new(10.0, 1.0));
    let req = AccountRequest::ArchiveSearch {
        channel_id: id,
        query: "xyzzyword".into(),
        from: String::new(),
    };
    let r = asks(&mut bea, req).await;
    assert!(refusal_of(&r).contains("could not be read"), "{r:?}");

    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    for word in [
        "xyzzyword",
        "plugh",
        "ArchiveSearch {",
        "ArchiveFetch {",
        "ArchiveMine {",
        "secret word",
    ] {
        assert!(!text.contains(word), "{word} is in the log: {text}");
    }
    // The control: this is a log that hears things, a failed read among them
    assert!(text.contains("ArchiveFetch"), "{text}");
    tracing::warn!("xyzzyword");
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("xyzzyword"));
}
