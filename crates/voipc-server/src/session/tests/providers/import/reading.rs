//! Reading a channel's imported archive: who may, in pages that fit.

use super::*;

// ── Reading what came from Discord ──

#[tokio::test]
async fn a_member_standing_in_the_channel_reads_its_archive() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    const SNOWFLAKE: u64 = 1_454_987_148_113_234_751;
    let row = ImportMessage {
        reply_to: Some(SNOWFLAKE - 1),
        pinned: true,
        reactions: vec![ImportReaction {
            emoji: ":wave:".into(),
            count: 3,
        }],
        attachments: vec![ImportAttachment {
            id: 9,
            name: "secret-plans.pdf".into(),
            bytes: 1,
            mime: "application/pdf".into(),
        }],
        ..a_row(SNOWFLAKE, 7, "hello **there**")
    };
    acked(&mut ann, run, 601, None, SNOWFLAKE, vec![row]).await;
    let id = lounge(&state).await;

    let (mut bea, _) = register(&state, "bea").await;
    let r = asks(&mut bea, fetch_of(id, "")).await;
    assert_eq!(refusal_of(&r), JOIN, "not standing in it reads nothing");
    enter(&mut bea, id).await;
    let (rows, next) = page(&mut bea, id, "").await;
    assert_eq!(next, "", "nothing older");
    assert_eq!(
        rows,
        [ArchiveRow {
            id: SNOWFLAKE.to_string(),
            author: "dan".into(),
            author_id: String::new(),
            at_ms: discord::snowflake_ms(SNOWFLAKE as i64) as u64,
            body: "hello **there**".into(),
            thread: String::new(),
            reply_to: (SNOWFLAKE - 1).to_string(),
            reactions: vec![ArchiveReaction {
                emoji: ":wave:".into(),
                count: 3
            }],
            pinned: true,
            thread_name: String::new(),
            replies: 0,
            mine: false,
            hidden: false,
        }]
    );
    // A Discord id is for `*`, and only `*`
    enter(&mut ann, id).await;
    let (rows, _) = page(&mut ann, id, "").await;
    assert_eq!(rows[0].author_id, "7");
    // A page from below it is empty, and a bad id is no page
    assert!(page(&mut bea, id, &SNOWFLAKE.to_string())
        .await
        .0
        .is_empty());
    let r = asks(&mut bea, fetch_of(id, "not a number")).await;
    assert!(refusal_of(&r).contains("Discord id"));
}

#[tokio::test]
async fn an_unknown_channel_and_a_gated_one_answer_alike() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let staff = ImportChannel {
        see: ImportGate::Closed,
        ..a_channel(602, "staff")
    };
    assert!(channels(&mut ann, run, vec![staff]).await.is_empty());
    acked(&mut ann, run, 602, None, 100, vec![a_row(100, 7, "ours")]).await;
    let gated = live(&state, 602).await.unwrap().0;
    let (mut bea, _) = register(&state, "bea").await;
    let a = refusal_of(&asks(&mut bea, fetch_of(gated, "")).await);
    let b = refusal_of(&asks(&mut bea, fetch_of(9_999, "")).await);
    assert_eq!(a, JOIN);
    assert_eq!(a, b);
    // The control: `*` stands in it and reads
    enter(&mut ann, gated).await;
    assert_eq!(reads(&mut ann, gated).await, ["ours"]);
}

#[tokio::test]
async fn a_guest_gets_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    let id = lounge(&state).await;
    let mut gus = connect(&state, "gus#0001", LO).await;
    enter(&mut gus, id).await;
    gus.send(&ClientMessage::Account(fetch_of(id, ""))).await;
    let got = gus.expect("the refusal", |m| reply(m).is_some()).await;
    let ServerMessage::Account(r) = got else {
        unreachable!()
    };
    assert!(refusal_of(&r).contains("Sign in"), "{r:?}");
}

#[tokio::test]
async fn an_anonymous_channel_serves_no_archive() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 8, id).await;
    assert_eq!(reads(&mut bea, id).await, ["hi"]);
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .anonymous = true;
    assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
}

/// Reading must not hang on `voipc_members`: that list is opt-in and stops at `kept_seats`.
#[tokio::test]
async fn a_member_past_the_seats_reads_too() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    let id = lounge(&state).await;
    let q = "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < 5000)
                 INSERT INTO acct_users (id, username, display_name, status, created_at)
                 SELECT randomblob(16), 'x' || i, 'x', 'active', 1 FROM s";
    sql(&state, q).await;
    sql(
        &state,
        "INSERT INTO voipc_members (conv, account, joined_at)
                 SELECT 'c:dc-601', id, 0 FROM acct_users WHERE display_name = 'x'",
    )
    .await;
    let mut bea = standing(&state, "bea", 8, id).await;
    // The control: the list is full, and she is not on it
    bea.send(&ClientMessage::Account(AccountRequest::LogJoin {
        conv: "c:dc-601".into(),
    }))
    .await;
    let said = bea.expect("the refusal", |m| reply(m).is_some()).await;
    assert!(
        matches!(said, ServerMessage::Account(AccountReply::Error { .. })),
        "{said:?}"
    );
    assert_eq!(reads(&mut bea, id).await, ["hi"]);
}

#[tokio::test]
async fn losing_the_gate_ends_reading_at_once() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    group(&state, "crew", None, &[]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 8, id).await;
    assert_eq!(reads(&mut bea, id).await, ["hi"]);
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let r = op(
        &mut ann,
        AdminOp::GateSet {
            channel_id: id,
            gate,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
}

/// A stale `members` entry is not what decides: the gate is asked as well.
#[tokio::test]
async fn a_gate_is_checked_even_when_present() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 8, id).await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .gate
        .groups = strings(&["crew"]);
    assert_eq!(refusal_of(&asks(&mut bea, fetch_of(id, "")).await), JOIN);
}

#[tokio::test]
async fn reading_works_in_a_channel_hiding_its_members_and_with_cloud_off() {
    let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| c.accounts.cloud = false).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let step = AdminOp::ImportBegin {
        guild_id: GUILD.into(),
        options: ImportOptions {
            messages: false,
            acknowledged: false,
            ..all_on()
        },
        backup_taken: false,
    };
    let r = op(&mut ann, step, Some(code(&secret))).await;
    let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = r else {
        panic!("{r:?}")
    };
    begun(&mut ann).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    // Rows already there keep being served
    seed(&state, 601, 0, 100, 1, 7).await;
    let id = lounge(&state).await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .hide_members = true;
    let mut bea = standing(&state, "bea", 8, id).await;
    assert_eq!(reads(&mut bea, id).await, ["row 0"]);
}

#[tokio::test]
async fn a_channel_with_no_dc_key_answers_empty_without_a_read() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = filing(&state).await;
    let id = lounge(&state).await;
    let (mut bea, _) = register(&state, "bea").await;
    let plain = create(&mut bea, "plain", true).await;
    enter(&mut ann, plain).await;
    enter(&mut ann, id).await;
    sql(&state, "DROP TABLE voipc_archive").await;
    let (rows, next) = page(&mut ann, plain, "").await;
    assert!(rows.is_empty() && next.is_empty());
    // The control: the channel that has one does read, and the answer says so
    let r = asks(&mut ann, fetch_of(id, "")).await;
    assert!(refusal_of(&r).contains("could not be read"), "{r:?}");
}

/// Every reply fits the frame it travels in, or it would not be sent at all, and
/// nothing goes missing between them. The control: those rows in one reply do not fit.
#[tokio::test]
async fn pages_fit_a_frame_and_lose_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = filing(&state).await;
    let wide = "\u{FC}".repeat(64);
    let reactions: Vec<ImportReaction> = (0..20)
        .map(|i| ImportReaction {
            emoji: format!("{i:02}{}", "\u{1F389}".repeat(62)),
            count: u32::MAX,
        })
        .collect();
    let reactions = serde_json::to_string(&reactions).unwrap();
    let q = format!(
        "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < 100)
                 INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, reply_to, reactions, thread_name, replies, pinned, import_id)
                 SELECT 601, 0, 1000 + i, 7, '{wide}', replace(hex(zeroblob(8192)), '00', '\u{FC}'), 5, '{reactions}', '{wide}{wide}', 2147483647, TRUE, 1 FROM s"
    );
    sql(&state, &q).await;
    let id = lounge(&state).await;
    enter(&mut ann, id).await;

    let (mut seen, mut before, mut pages) = (Vec::new(), String::new(), Vec::new());
    loop {
        // A release build asks faster than the relay's limit on one connection
        tokio::time::sleep(Duration::from_millis(25)).await;
        let reply = asks(&mut ann, fetch_of(id, &before)).await;
        let frame = ServerMessage::Account(reply.clone());
        voipc_protocol::codec::encode_server_msg(&frame).expect("fits");
        let AccountReply::ArchivePage { rows, next, .. } = reply else {
            panic!("{reply:?}")
        };
        assert!(!rows.is_empty());
        seen.extend(rows.iter().map(|r| r.id.parse::<i64>().unwrap()));
        pages.push(rows);
        if next.is_empty() {
            break;
        }
        before = next;
    }
    let want: Vec<i64> = (1000..1100).rev().collect();
    assert_eq!(seen, want, "all of them, once, newest first");
    assert!(pages.len() >= 25, "worst rows: {} pages", pages.len());

    let all: Vec<ArchiveRow> = pages.into_iter().flatten().collect();
    let frame = ServerMessage::Account(AccountReply::ArchivePage {
        channel_id: id,
        thread: String::new(),
        before: String::new(),
        pinned: false,
        rows: all,
        next: String::new(),
    });
    assert!(
        voipc_protocol::codec::encode_server_msg(&frame).is_err(),
        "the rows are big enough for this to test something"
    );
}

#[tokio::test]
async fn a_page_of_erased_rows_still_moves_on() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    seed(&state, 601, 0, 100, 5, 8).await;
    seed(&state, 601, 0, 1000, 250, 7).await;
    wish(&state, 7, 0, i64::MAX, true).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let (rows, next) = page(&mut bea, id, "").await;
    assert!(rows.is_empty());
    assert_ne!(next, "", "a page of nothing still goes on");
    let (rows, next) = page(&mut bea, id, &next).await;
    assert_eq!(rows.len(), 5, "and gets to what is left");
    assert_eq!(next, "");
}

#[tokio::test]
async fn pins_cross_threads_and_a_thread_reads_by_its_id() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    threads(&mut ann, run, vec![a_thread(100, 601, "Talk", 2)]).await;
    let flow = vec![ImportMessage {
        pinned: true,
        ..a_row(100, 7, "starts it")
    }];
    acked(&mut ann, run, 601, None, 100, flow).await;
    let replies = vec![
        a_row(101, 8, "plain reply"),
        ImportMessage {
            pinned: true,
            ..a_row(102, 8, "pinned reply")
        },
    ];
    acked(&mut ann, run, 601, Some(100), 102, replies).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;

    let (rows, _) = page(&mut bea, id, "").await;
    assert_eq!(rows.len(), 1, "a thread's rows are not in the flow");
    assert_eq!(rows[0].thread_name, "Talk");
    assert_eq!((rows[0].replies, rows[0].thread.as_str()), (2, ""));

    let of = |thread: &str, pinned: bool| AccountRequest::ArchiveFetch {
        channel_id: id,
        thread: thread.into(),
        before: String::new(),
        pinned,
    };
    let AccountReply::ArchivePage { rows, .. } = asks(&mut bea, of("100", false)).await else {
        panic!()
    };
    let got: Vec<_> = rows
        .iter()
        .map(|r| (r.body.as_str(), r.thread.as_str()))
        .collect();
    assert_eq!(got, [("pinned reply", "100"), ("plain reply", "100")]);
    let AccountReply::ArchivePage { rows, .. } = asks(&mut bea, of("", true)).await else {
        panic!()
    };
    let got: Vec<_> = rows.iter().map(|r| r.body.as_str()).collect();
    assert_eq!(got, ["pinned reply", "starts it"]);
}
