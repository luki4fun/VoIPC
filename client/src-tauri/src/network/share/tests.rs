use super::*;

const ANN: UserId = 7;
const BEN: UserId = 9;

/// A connection's shares, and its control messages on their way to the relay.
struct Rig {
    screen: ShareHandles,
    tcp_tx: ControlTx,
    out: mpsc::UnboundedReceiver<Vec<u8>>,
}

fn rig() -> Rig {
    let (tx, out) = mpsc::unbounded_channel();
    Rig {
        screen: ShareHandles::new(),
        tcp_tx: ControlTx::new(tx, PROTOCOL_VERSION),
        out,
    }
}

impl Rig {
    async fn ask(&self, sharer: UserId) {
        ask_watch(&self.tcp_tx, &self.screen, sharer).await.unwrap();
    }

    async fn confirmed(&self, sharer: UserId) -> bool {
        watch_confirmed(&self.tcp_tx, &self.screen, sharer, VideoCodec::H265).await
    }

    async fn stop(&self) -> bool {
        stop_watch(&self.tcp_tx, &self.screen).await
    }

    fn watched(&self) -> UserId {
        self.screen.watching_user_id.load(Ordering::Relaxed)
    }

    /// The stops the relay was sent since the last look.
    fn stops(&mut self) -> usize {
        std::iter::from_fn(|| self.out.try_recv().ok())
            .filter(|f| {
                matches!(
                    voipc_protocol::codec::decode_client_msg(&f[4..]).unwrap(),
                    ClientMessage::StopWatchingScreenShare
                )
            })
            .count()
    }
}

/// `watch-refused` is only shown: nothing here may have moved with the ask. The id is what the
/// receiver, the decoder and the edge's link go by.
#[tokio::test]
async fn a_refused_watch_leaves_the_share_watched_before_as_it_is() {
    let mut r = rig();
    r.ask(ANN).await;
    assert!(r.confirmed(ANN).await);
    r.screen.video_frames_received.store(40, Ordering::Relaxed);
    r.ask(BEN).await;
    assert_eq!(r.watched(), ANN, "ann's frames still open here");
    assert_eq!(r.screen.video_frames_received.load(Ordering::Relaxed), 40);
    assert!(r.stop().await);
    assert_eq!(r.stops(), 1);
}

#[tokio::test]
async fn a_refused_watch_with_none_before_is_nothing_to_stop() {
    let mut r = rig();
    r.ask(BEN).await;
    assert_eq!(r.watched(), 0);
    assert!(!r.stop().await);
    assert_eq!(
        r.stops(),
        0,
        "a relay before 1.18.0-rc.3 answers it with an error about our own share"
    );
}

#[tokio::test]
async fn a_confirmed_watch_starts_with_its_codec_and_stats_of_its_own() {
    let r = rig();
    r.ask(ANN).await;
    assert!(r.confirmed(ANN).await);
    r.screen.video_frames_received.store(40, Ordering::Relaxed);
    r.ask(BEN).await;
    assert!(r.confirmed(BEN).await);
    assert_eq!(r.watched(), BEN);
    assert_eq!(r.screen.video_frames_received.load(Ordering::Relaxed), 0);
    assert_eq!(
        r.screen.watching_codec.load(Ordering::Relaxed),
        VideoCodec::H265 as u8
    );
}

#[tokio::test]
async fn a_stop_while_the_ask_is_out_stops_that_watch_once_the_relay_confirms_it() {
    let mut r = rig();
    r.ask(BEN).await;
    r.stop().await;
    assert!(!r.confirmed(BEN).await, "nothing starts");
    assert_eq!(r.watched(), 0);
    assert_eq!(r.stops(), 1, "the relay is told");
    // Asked again, it is watched
    r.ask(BEN).await;
    assert!(r.confirmed(BEN).await);
    assert_eq!(r.watched(), BEN);
}

/// Whose frames are taken follows the ask at once, and ends with a refusal, a stop or the share.
#[tokio::test]
async fn what_is_taken_is_the_share_watched_and_the_one_asked_for() {
    let r = rig();
    let ids = WatchedIds::of(&r.screen);
    let taken = || (ids.takes(ANN), ids.takes(BEN));
    assert_eq!(taken(), (false, false));
    assert!(!ids.takes(0), "nobody's id");
    r.ask(ANN).await;
    assert_eq!(taken(), (true, false), "before the relay's word");
    assert!(r.confirmed(ANN).await);
    r.ask(BEN).await;
    assert_eq!(taken(), (true, true));
    ask_over(&r.screen, BEN);
    assert_eq!(taken(), (true, false), "refused");
    // Ann's share ends while we ask for Ben's: his ask stays
    r.ask(BEN).await;
    watch_ended(&r.screen);
    assert_eq!(taken(), (false, true));
    assert!(r.confirmed(BEN).await);
    r.stop().await;
    assert_eq!(taken(), (false, false));
    // Stopped while the ask was still out
    r.ask(BEN).await;
    r.stop().await;
    assert_eq!(taken(), (false, false));
    // One that ended by itself is not taken any more either
    r.ask(ANN).await;
    assert!(r.confirmed(ANN).await);
    watch_ended(&r.screen);
    assert_eq!(taken(), (false, false));
}

/// The pop-out closes itself when its share ends, and a move to another room stops the watch: a
/// stop of what had ended came back as an error, and ended our own share.
#[tokio::test]
async fn a_share_that_ended_by_itself_is_not_stopped_again() {
    let mut r = rig();
    r.ask(ANN).await;
    assert!(r.confirmed(ANN).await);
    // `StoppedWatchingScreenShare`
    assert!(watch_ended(&r.screen));
    assert!(!r.stop().await);
    assert_eq!(r.stops(), 0);
}
