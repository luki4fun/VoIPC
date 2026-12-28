use super::*;
use crate::view_queue::Pushed;

/// The frame `n` of the share of 7 as the decode task gets it.
fn to_decode(n: u8, key: bool, gap: bool) -> ToDecode {
    ToDecode {
        sharer: 7,
        data: vec![n],
        key,
        gap,
        watch: 0,
    }
}

/// Whether a control frame is a keyframe request.
fn is_ask(frame: &[u8]) -> bool {
    matches!(
        voipc_protocol::codec::decode_client_msg(&frame[4..]).unwrap(),
        ClientMessage::RequestKeyframe { .. }
    )
}

/// A WebView that gives a watched share back (`view_fallback`) hands the decode task a delta
/// whose chain it never saw: a decoder still holding an earlier watch of the same sharer and
/// codec decoded it against that watch's pictures and showed the mess until the next periodic
/// key, and nobody asked for one (1.17 review F1). The frame now carries a gap, so the decode
/// task holds the picture until a keyframe, and the receiver asks for one at once.
#[test]
fn the_first_frame_back_from_the_webview_breaks_the_decoders_chain_and_asks_for_a_key() {
    let (stamp, received, dropped) = (AtomicU64::new(0), AtomicU32::new(0), AtomicU32::new(0));
    let (watching, ended) = (AtomicU32::new(7), AtomicU32::new(0));
    let (decode_tx, mut decode_rx) = mpsc::channel(8);
    let (tx, mut control) = mpsc::unbounded_channel();
    let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
    let now = std::time::Instant::now();
    let health = crate::network::key_health::KeyHealth::quiet();
    let mut watch = Watched {
        last_good_frame_ms: &stamp,
        video_decode_tx: &decode_tx,
        frames_received: &received,
        frames_dropped: &dropped,
        tcp_tx: &tcp_tx,
        watching_user_id: &watching,
        watches_ended: &ended,
        ended_seen: 0,
        key_health: &health,
        last_keyframe_request: now - std::time::Duration::from_secs(10),
        gap: false,
        to_webview: false,
        window_started: now,
        window_dropped: 0,
        window_received: 0,
        budget: FrameBudget::new(now),
        budget_log: None,
        first_fragment: None,
    };

    // The watch's first frames go to the decode task as they come
    watch.handed(Pushed::Native(vec![1]), true, 7);
    watch.handed(Pushed::Native(vec![2]), false, 7);
    assert_eq!(decode_rx.try_recv().unwrap(), to_decode(1, true, false));
    assert_eq!(decode_rx.try_recv().unwrap(), to_decode(2, false, false));
    // The WebView takes the share (a later watch), then gives it back
    watch.handed(Pushed::Queued, true, 7);
    watch.handed(Pushed::Queued, false, 7);
    watch.handed(Pushed::Native(vec![5]), false, 7);
    assert_eq!(
        decode_rx.try_recv().unwrap(),
        to_decode(5, false, true),
        "the decoder never saw what came before it"
    );
    assert!(
        std::iter::from_fn(|| control.try_recv().ok()).any(|f| is_ask(&f)),
        "a keyframe asked for at once"
    );
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        0,
        "nothing was lost on the way"
    );
    // The frames after it follow it
    watch.handed(Pushed::Native(vec![6]), false, 7);
    assert_eq!(decode_rx.try_recv().unwrap(), to_decode(6, false, false));

    // A keyframe back from the WebView starts the chain itself: no gap, no ask
    watch.handed(Pushed::Queued, false, 7);
    watch.last_keyframe_request = now - std::time::Duration::from_secs(10);
    watch.handed(Pushed::Native(vec![8]), true, 7);
    assert_eq!(decode_rx.try_recv().unwrap(), to_decode(8, true, false));

    // The watch ends: what still waits for the decoder is over, what comes after is not
    watch.handed(Pushed::Native(vec![8]), true, 7);
    let before = decode_rx.try_recv().unwrap();
    assert!(!before.is_over(&ended));
    ended.fetch_add(1, Ordering::SeqCst);
    assert!(before.is_over(&ended));
    assert!(watch.ended());
    watch.handed(Pushed::Native(vec![8]), true, 7);
    assert!(!decode_rx.try_recv().unwrap().is_over(&ended));

    // The keyframe of the share asked for next, before the relay's word that we watch it: it
    // opens its own sharer's decoder, or it was lost with the one before
    watch.handed(Pushed::Native(vec![9]), true, 9);
    assert_eq!(decode_rx.try_recv().unwrap().sharer, 9);
    assert!(
        !std::iter::from_fn(|| control.try_recv().ok()).any(|f| is_ask(&f)),
        "no key asked for on a key"
    );
}

/// The share we watch does not open here (no key for its epoch or its sharer's seat): no
/// keyframe is asked meanwhile. One would not open either, and a viewer asking a second cost
/// the sharer a keyframe a second for everyone who could see the share (ivy, 2026-12-22).
#[test]
fn a_share_whose_frames_do_not_open_is_asked_for_no_keyframe() {
    use crate::network::key_health::{KeyHealth, UNREADABLE_AFTER};
    let (stamp, received, dropped) = (AtomicU64::new(0), AtomicU32::new(0), AtomicU32::new(0));
    let (watching, ended) = (AtomicU32::new(7), AtomicU32::new(0));
    let (decode_tx, _decode_rx) = mpsc::channel(8);
    let (tx, mut control) = mpsc::unbounded_channel();
    let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
    let now = std::time::Instant::now();
    let health = KeyHealth::quiet();
    let mut watch = Watched {
        last_good_frame_ms: &stamp,
        video_decode_tx: &decode_tx,
        frames_received: &received,
        frames_dropped: &dropped,
        tcp_tx: &tcp_tx,
        watching_user_id: &watching,
        watches_ended: &ended,
        ended_seen: 0,
        key_health: &health,
        last_keyframe_request: now - std::time::Duration::from_secs(10),
        gap: false,
        to_webview: false,
        window_started: now,
        window_dropped: 0,
        window_received: 0,
        budget: FrameBudget::new(now),
        budget_log: None,
        first_fragment: None,
    };
    health.failed_at(7, "video: no key", now - UNREADABLE_AFTER);
    health.failed_at(7, "video: no key", now);
    watch.request_keyframe();
    assert!(
        control.try_recv().is_err(),
        "nothing asked of a share that does not open"
    );
    // The time to ask is long past and stays there: the loop must not wake for it at once,
    // again and again (rc.8, NAT-5: a whole processor core)
    assert!(watch.wake_at(now) >= now + KEYFRAME_REASK);
    health.opened(7);
    assert_eq!(
        watch.wake_at(now),
        watch.next_request_at(),
        "its frames open again: asked at once"
    );
    watch.request_keyframe();
    assert!(control.try_recv().is_ok(), "asked once its frames open");
}
