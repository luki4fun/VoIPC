use super::*;

/// All `c` is sent before a ping comes back, so all it was sent by then.
async fn drained(c: &mut Client) -> Vec<ServerMessage> {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await.expect("the connection stays") {
            ServerMessage::Pong { timestamp } if timestamp == stamp => return seen,
            m => seen.push(m),
        }
    }
}

/// No `ViewerCountChanged` at all.
const NO_COUNT: [u32; 0] = [];

fn counts(seen: &[ServerMessage]) -> Vec<u32> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::ViewerCountChanged { viewer_count } => Some(*viewer_count),
            _ => None,
        })
        .collect()
}

fn summaries(seen: &[ServerMessage]) -> Vec<(u32, u32)> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::VideoLossSummary { reporters, viewers } => Some((*reporters, *viewers)),
            _ => None,
        })
        .collect()
}

fn relayed(seen: &[ServerMessage]) -> Vec<(UserId, u32, u32)> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::VideoLossReported {
                viewer_user_id,
                frames_dropped,
                frames_received,
            } => Some((*viewer_user_id, *frames_dropped, *frames_received)),
            _ => None,
        })
        .collect()
}

/// Alice shares in a room of her own, which `n` others stand in, none watching yet:
/// Alice, her user id and the others, each past all it was told so far.
async fn a_share(state: &Arc<ServerState>, n: usize) -> (Client, UserId, Vec<Client>) {
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(state, "alice", lo).await;
    alice
        .send(&ClientMessage::CreateChannel {
            name: "room".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let room = channel.channel_id;
    let mut others = Vec::new();
    for i in 0..n {
        let mut c = connect(state, &format!("viewer{i}"), lo).await;
        c.send(&ClientMessage::JoinChannel {
            channel_id: room,
            password: None,
        })
        .await;
        c.expect(
            "UserList",
            |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
        )
        .await;
        others.push(c);
    }
    alice
        .send(&ClientMessage::StartScreenShare {
            source: "portal".into(),
            resolution: 1080,
            codec: VideoCodec::H264,
            same_clock: false,
        })
        .await;
    drained(&mut alice).await;
    for c in &mut others {
        drained(c).await;
    }
    let alice_uid = *state.username_to_session.get("alice").unwrap();
    (alice, alice_uid, others)
}

async fn watch(c: &mut Client, sharer_user_id: UserId) {
    c.send(&ClientMessage::WatchScreenShare {
        sharer_user_id,
        decodes: 0,
    })
    .await;
    c.expect("WatchingScreenShare", |m| {
        matches!(m, ServerMessage::WatchingScreenShare { .. })
    })
    .await;
}

/// `a_share` with all `n` watching, and Alice told of them all.
async fn watched_by(state: &Arc<ServerState>, n: usize) -> (Client, UserId, Vec<Client>) {
    let (mut alice, alice_uid, mut viewers) = a_share(state, n).await;
    for c in &mut viewers {
        watch(c, alice_uid).await;
    }
    drained(&mut alice).await;
    state.share_tick();
    let seen = drained(&mut alice).await;
    assert_eq!(
        counts(&seen),
        [n as u32],
        "told of the last count by the tick"
    );
    (alice, alice_uid, viewers)
}

async fn report_loss(c: &mut Client, sharer_user_id: UserId) {
    c.send(&ClientMessage::VideoLossReport {
        sharer_user_id,
        frames_dropped: 4,
        frames_received: 56,
    })
    .await;
}

#[tokio::test]
async fn five_watches_in_a_second_reach_the_sharer_as_at_most_two_counts() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 5).await;
    for c in &mut viewers {
        watch(c, alice_uid).await;
    }
    let first = counts(&drained(&mut alice).await);
    assert_eq!(
        first,
        [1],
        "the first viewer at once, the rest with the tick"
    );
    state.share_tick();
    let then = counts(&drained(&mut alice).await);
    assert_eq!(then, [5]);
    assert!(first.len() + then.len() <= 2);
    state.share_tick();
    assert_eq!(
        counts(&drained(&mut alice).await),
        NO_COUNT,
        "nothing moved since"
    );
}

/// The app captures only while somebody watches, so the first viewer never waits for the
/// tick. The last one's going does, by a stop or by leaving the room.
#[tokio::test]
async fn the_first_viewer_is_told_at_once_and_the_last_to_go_with_the_tick() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 2).await;
    watch(&mut viewers[0], alice_uid).await;
    assert_eq!(counts(&drained(&mut alice).await), [1]);
    watch(&mut viewers[1], alice_uid).await;
    assert_eq!(
        counts(&drained(&mut alice).await),
        NO_COUNT,
        "2 waits for the tick"
    );

    for c in viewers.iter_mut().rev() {
        c.send(&ClientMessage::StopWatchingScreenShare).await;
        c.expect("StoppedWatchingScreenShare", |m| {
            matches!(m, ServerMessage::StoppedWatchingScreenShare { .. })
        })
        .await;
    }
    assert_eq!(counts(&drained(&mut alice).await), NO_COUNT);
    state.share_tick();
    assert_eq!(counts(&drained(&mut alice).await), [0], "1 was told");
    state.share_tick();
    assert_eq!(counts(&drained(&mut alice).await), NO_COUNT);

    // Through the cleanup of somebody who leaves the room too
    watch(&mut viewers[0], alice_uid).await;
    assert_eq!(counts(&drained(&mut alice).await), [1]);
    viewers[0]
        .send(&ClientMessage::JoinChannel {
            channel_id: 0,
            password: None,
        })
        .await;
    drained(&mut viewers[0]).await;
    assert_eq!(counts(&drained(&mut alice).await), NO_COUNT);
    state.share_tick();
    assert_eq!(counts(&drained(&mut alice).await), [0]);
}

/// Each change to or from nobody starts or stops the sharer's encoder: somebody who watches on
/// and off does it once a second at most, and past a budget is not let watch.
#[tokio::test]
async fn somebody_who_watches_on_and_off_starts_the_sharer_once() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 1).await;
    let viewer = &mut viewers[0];
    let stopped = |m: &ServerMessage| matches!(m, ServerMessage::StoppedWatchingScreenShare { .. });
    for _ in 0..5 {
        watch(viewer, alice_uid).await;
        viewer.send(&ClientMessage::StopWatchingScreenShare).await;
        viewer.expect("StoppedWatchingScreenShare", stopped).await;
    }
    watch(viewer, alice_uid).await;
    let seen = drained(&mut alice).await;
    assert_eq!(counts(&seen), [1]);
    assert_eq!(
        keys_asked(&seen),
        1,
        "its encoder ran on, so the one who came back needs a keyframe"
    );

    let uid = *state.username_to_session.get("viewer0").unwrap();
    state.sessions.get_mut(&uid).unwrap().share_watch_rate =
        voipc_relay_rate::RateLimiter::new(0.0, 0.0);
    viewer.send(&ClientMessage::StopWatchingScreenShare).await;
    viewer.expect("a stop is never refused", stopped).await;
    viewer
        .send(&ClientMessage::WatchScreenShare {
            sharer_user_id: alice_uid,
            decodes: 0,
        })
        .await;
    let m = viewer
        .expect("an answer", |m| {
            matches!(
                m,
                ServerMessage::WatchRefused { .. } | ServerMessage::WatchingScreenShare { .. }
            )
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::WatchRefused { reason, .. } if reason.contains("too fast")),
        "{m:?}"
    );
}

fn keys_asked(seen: &[ServerMessage]) -> usize {
    seen.iter()
        .filter(|m| matches!(m, ServerMessage::KeyframeRequested))
        .count()
}

/// 2.3: a share's first viewer starts its sharer's encoder, whose first frame is a keyframe by
/// rule, so the relay asks for none (it was a second key at every start); a viewer who joins a
/// share already running, or watches it again, is asked one.
#[tokio::test]
async fn a_shares_first_viewer_gets_no_extra_keyframe_asked_a_later_one_does() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 2).await;
    watch(&mut viewers[0], alice_uid).await;
    assert_eq!(
        keys_asked(&drained(&mut alice).await),
        0,
        "the first viewer starts the encoder on a key"
    );
    watch(&mut viewers[1], alice_uid).await;
    assert_eq!(keys_asked(&drained(&mut alice).await), 1, "a running share");
    watch(&mut viewers[0], alice_uid).await;
    assert_eq!(keys_asked(&drained(&mut alice).await), 1, "watched again");
}

/// 4.2: one viewer's asks cost the share one keyframe per gap (`video_link`), however often
/// it asks, and its join's keyframe covers its own ask right after; another viewer's ask is
/// its own. The share's budget is opened wide here, so only the viewers' gaps bound it.
#[tokio::test]
async fn one_viewers_keyframe_asks_cost_the_share_one_keyframe_per_gap() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 2).await;
    state
        .sessions
        .get_mut(&alice_uid)
        .unwrap()
        .keyframe_relay_rate = voipc_relay_rate::RateLimiter::new(100.0, 100.0);
    watch(&mut viewers[0], alice_uid).await;
    watch(&mut viewers[1], alice_uid).await;
    assert_eq!(keys_asked(&drained(&mut alice).await), 1, "viewer1's join");
    let ask = ClientMessage::RequestKeyframe {
        sharer_user_id: alice_uid,
    };
    viewers[1].send(&ask).await;
    drained(&mut viewers[1]).await;
    assert_eq!(
        keys_asked(&drained(&mut alice).await),
        0,
        "the join's keyframe answers the viewer's own ask at its watch start"
    );
    for _ in 0..3 {
        viewers[0].send(&ask).await;
    }
    drained(&mut viewers[0]).await;
    assert_eq!(
        keys_asked(&drained(&mut alice).await),
        1,
        "a viewer that asks three times costs the share one keyframe"
    );
}

fn link_counts(seen: &[ServerMessage]) -> Vec<(u32, u32, u32)> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::ShareLinkSummary {
                viewers,
                dropped,
                behind,
            } => Some((*viewers, *dropped, *behind)),
            _ => None,
        })
        .collect()
}

/// 4.6: with the tick, the sharer hears how many of its viewers the relay dropped frames for
/// in the last second and how many are behind (`video_link`), while there is something to
/// say, and once more when it is over. Counts only, never who.
#[tokio::test]
async fn the_sharer_hears_its_viewers_link_counts_while_there_is_something_to_say() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = a_share(&state, 2).await;
    for c in viewers.iter_mut() {
        watch(c, alice_uid).await;
    }
    drained(&mut alice).await;
    state.share_tick();
    assert_eq!(
        link_counts(&drained(&mut alice).await),
        [],
        "nothing to say"
    );

    let viewer0 = *state.username_to_session.get("viewer0").unwrap();
    let link = state.sessions.get(&viewer0).unwrap().video_link.clone();
    let now = tokio::time::Instant::now();
    let ago = |s| now.checked_sub(Duration::from_secs(s)).unwrap();
    link.dropped(now);
    state.share_tick();
    assert_eq!(link_counts(&drained(&mut alice).await), [(2, 1, 0)]);
    // Behind as well: its path queued and a frame waiting for 2 s
    link.track_deliveries();
    link.saw_rtt(Duration::from_millis(10), now);
    link.saw_rtt(Duration::from_secs(1), now);
    link.admitted(1, 1000, false, ago(2));
    state.share_tick();
    assert_eq!(link_counts(&drained(&mut alice).await), [(2, 1, 1)]);
    // Over: the drop is older than a second and the frame got there
    link.dropped(ago(2));
    link.delivered(1, now, true);
    state.share_tick();
    assert_eq!(
        link_counts(&drained(&mut alice).await),
        [(2, 0, 0)],
        "the all-clear"
    );
    state.share_tick();
    assert_eq!(link_counts(&drained(&mut alice).await), []);
}

#[tokio::test]
async fn past_8_viewers_three_lossy_reports_are_one_summary() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = watched_by(&state, 9).await;
    for c in &mut viewers[..3] {
        report_loss(c, alice_uid).await;
        drained(c).await;
    }
    let seen = drained(&mut alice).await;
    assert_eq!(relayed(&seen), [], "no viewer's own report");
    assert_eq!(summaries(&seen), [], "the summary waits for the tick");

    state.share_tick();
    let seen = drained(&mut alice).await;
    assert_eq!(summaries(&seen), [(3, 9)]);
    assert_eq!(relayed(&seen), []);
    state.share_tick();
    assert_eq!(
        summaries(&drained(&mut alice).await),
        [],
        "one summary for one round of reports"
    );
}

#[tokio::test]
async fn with_8_viewers_each_report_is_relayed_as_before() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = watched_by(&state, 8).await;
    report_loss(&mut viewers[0], alice_uid).await;
    drained(&mut viewers[0]).await;
    let reporter = *state.username_to_session.get("viewer0").unwrap();
    assert_eq!(relayed(&drained(&mut alice).await), [(reporter, 4, 56)]);
    state.share_tick();
    assert_eq!(summaries(&drained(&mut alice).await), []);
}

/// Reporters live beside the fan: a report waits for no change of who is where, and the
/// tick sends its summary while one is held.
#[tokio::test]
async fn a_lossy_report_takes_no_channels_lock() {
    let state = admin_state();
    let (mut alice, alice_uid, mut viewers) = watched_by(&state, 9).await;
    let held = state.channels.write().await;
    report_loss(&mut viewers[0], alice_uid).await;
    tokio::time::timeout(Duration::from_secs(5), drained(&mut viewers[0]))
        .await
        .expect("the report waited for the channels lock");
    state.share_tick();
    let seen = tokio::time::timeout(Duration::from_secs(5), drained(&mut alice))
        .await
        .expect("the sharer's ping waited for the channels lock");
    assert_eq!(summaries(&seen), [(1, 9)]);
    drop(held);
}
