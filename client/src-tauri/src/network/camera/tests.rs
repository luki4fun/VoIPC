use std::time::{Duration, Instant};

use bytes::BytesMut;
use tokio::sync::mpsc;
use voipc_protocol::codec::{decode_client_msg, try_decode_frame, PROTOCOL_VERSION};

use super::*;
use crate::camera_capture::{stand_in, stand_in_stalling, PictureSlot};
use crate::network::VideoInFlight;

/// Our camera on a connection that carries the call, what it sent the relay and the camera
/// lane, what it told the page.
struct Scene {
    camera: Arc<OwnCamera>,
    sent: mpsc::UnboundedReceiver<Vec<u8>>,
    frames: mpsc::Receiver<Vec<Vec<u8>>>,
    events: Arc<Mutex<Vec<(&'static str, serde_json::Value)>>>,
    pictures: Arc<Mutex<Vec<Option<String>>>>,
    is_voice: Arc<AtomicBool>,
}

fn scene() -> Scene {
    scene_on(PROTOCOL_VERSION)
}

/// The scene on a relay of protocol `proto`.
fn scene_on(proto: u32) -> Scene {
    let (tx, sent) = mpsc::unbounded_channel();
    let (camera_tx, frames) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, _share_rx) = mpsc::channel(512);
    let events: Arc<Mutex<Vec<(&'static str, serde_json::Value)>>> = Arc::default();
    let pictures: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let is_voice = Arc::new(AtomicBool::new(true));
    let mut ring = voipc_crypto::MediaKeyRing::default();
    ring.install(voipc_crypto::MediaKey::new(1, 1, 7, [7u8; 32]), 1);
    let log = events.clone();
    let shown = pictures.clone();
    let camera = OwnCamera::new(
        Arc::new(move |name, data| log.lock().unwrap().push((name, data))),
        ControlTx::new(tx, proto),
        is_voice.clone(),
        Arc::new(AtomicU32::new(1)),
        Sending {
            session_id: 7,
            media_key: Arc::new(Mutex::new(ring)),
            lane: CameraLane {
                tx: camera_tx,
                share_tx,
                share_in_flight: Arc::new(VideoInFlight::default()),
                in_flight: Arc::new(VideoInFlight::default()),
                way: Way::Streams,
            },
            preview: Arc::new(move |url| shown.lock().unwrap().push(url)),
        },
    );
    // Never dropped while the scene lives
    std::mem::forget(_share_rx);
    Scene {
        camera,
        sent,
        frames,
        events,
        pictures,
        is_voice,
    }
}

/// Waits up to `within` for `cond`; whether it came.
fn came_within(within: Duration, cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

impl Scene {
    /// Every message queued for the relay since the last call.
    fn sent(&mut self) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        while let Ok(frame) = self.sent.try_recv() {
            let mut buf = BytesMut::from(&frame[..]);
            let payload = try_decode_frame(&mut buf).unwrap().unwrap();
            out.push(decode_client_msg(&payload).unwrap());
        }
        out
    }

    /// A device opened as the preview's (the stand-in, not the portal); its flag says when it
    /// closed.
    fn open(&self) -> Arc<AtomicBool> {
        let slot = PictureSlot::new();
        let (capture, closed) = stand_in(slot.clone());
        let gen = {
            let mut inner = self.camera.inner();
            inner.gen += 1;
            inner.gen
        };
        self.camera.adopt(gen, capture, slot).unwrap();
        closed
    }

    fn own(&self) -> serde_json::Value {
        self.camera.state()
    }

    /// Whether the device closed and the page was told so (our picture taken down), within a
    /// second: the close runs apart from the caller (cam-b review F1).
    fn closes(&self, closed: &AtomicBool) -> bool {
        came_within(Duration::from_secs(1), || {
            closed.load(Ordering::Relaxed) && self.pictures.lock().unwrap().last() == Some(&None)
        })
    }

    fn last_event(&self, name: &str) -> Option<serde_json::Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(n, _)| *n == name)
            .map(|(_, d)| d.clone())
    }

    /// The camera frames that reached the lane within `wait`, by their first fragment's type.
    async fn frames_within(&mut self, wait: Duration) -> Vec<u8> {
        let mut out = Vec::new();
        let until = Instant::now() + wait;
        while Instant::now() < until {
            match tokio::time::timeout(Duration::from_millis(20), self.frames.recv()).await {
                Ok(Some(frame)) => out.push(frame[0][0]),
                Ok(None) => break,
                Err(_) => {}
            }
        }
        out
    }
}

#[test]
fn a_machine_that_opens_cameras_sends_and_every_one_views() {
    let s = support();
    assert_eq!(s.send, crate::camera_capture::ready().is_ok());
    assert!(s.view, "every app views cameras");
}

#[test]
fn a_machine_whose_camera_cannot_open_views_cameras_but_has_no_button() {
    // A Windows N without Media Foundation: `camera_capture::ready` says no
    assert_eq!(
        support_where(false),
        Support {
            send: false,
            view: true
        }
    );
    assert_eq!(
        support_where(true),
        Support {
            send: true,
            view: true
        }
    );
}

#[test]
fn the_refusal_words_of_a_relay_without_cameras_are_the_pages() {
    let ts = include_str!("../../../../src/lib/camera-rules.ts");
    assert!(ts.contains(&format!(
        "export const NO_CAMERAS_YET = \"{NO_CAMERAS_YET}\";"
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_is_on_only_after_the_preview_and_turn_on() {
    // Privacy rule 1: no device, no start; opening the device (the camera button's one click
    // opens it, then turns it on) tells nobody
    let mut s = scene();
    assert_eq!(
        s.camera.turn_on(),
        Err("Open the camera preview first".to_string())
    );
    assert!(s.sent().is_empty());
    // Before a first picture: the box of the quality picked
    assert_eq!(s.camera.start_size(camera::DEFAULT_TOP), (960, 540));
    let closed = s.open();
    assert_eq!(s.own()["preview"], true);
    assert_eq!(s.own()["on"], false);
    assert!(s.sent().is_empty(), "a preview tells the relay nothing");
    assert!(!closed.load(Ordering::Relaxed));
    let pictured = || s.camera.shared.source.load(Ordering::Relaxed) != 0;
    assert!(came_within(Duration::from_secs(5), pictured));
    s.camera.turn_on().unwrap();
    let sent = s.sent();
    assert!(
        matches!(
            sent.as_slice(),
            [ClientMessage::StartCamera {
                codec: VideoCodec::H264,
                // The stand-in's own, never scaled up
                width: 640,
                height: 360,
                same_clock: false,
            }]
        ),
        "{sent:?}"
    );
    assert_eq!(s.own()["on"], true);
    s.camera.stop(true);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_cannot_go_to_the_relay_leaves_the_camera_off() {
    // EB E3: a relay below protocol 28 lacks StartCamera, which the connection refuses to send
    let mut s = scene_on(27);
    let closed = s.open();
    assert_eq!(s.camera.turn_on(), Err(NO_CAMERAS_YET.to_string()));
    assert_eq!(s.own()["on"], false);
    assert_eq!(
        s.own()["preview"],
        true,
        "the preview stays, to be closed by the person"
    );
    assert!(s.sent().is_empty());
    assert!(!s.camera.shared.on.load(Ordering::Relaxed));
    s.camera.stop(true);
    assert!(s.closes(&closed));
    assert!(s.sent().is_empty(), "never on: no StopCamera either");
}

#[tokio::test(flavor = "multi_thread")]
async fn out_of_voice_no_camera_opens() {
    let s = scene();
    s.is_voice.store(false, Ordering::Relaxed);
    assert_eq!(
        s.camera.open_preview(None, 2).await,
        Err("Join a voice channel first".to_string())
    );
    assert_eq!(s.own()["preview"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_encoded_before_a_viewer_and_a_viewer_gets_a_camera_key_first() {
    let mut s = scene();
    let _closed = s.open();
    s.camera.turn_on().unwrap();
    // On, nobody watching: the device runs for the preview, nothing goes to the relay
    assert!(s.frames_within(Duration::from_millis(300)).await.is_empty());
    assert!(
        s.pictures.lock().unwrap().iter().any(Option::is_some),
        "our preview gets pictures"
    );
    s.camera.on_viewer_count(1);
    let frames = s.frames_within(Duration::from_millis(1500)).await;
    assert_eq!(frames.first(), Some(&0x17), "{frames:?}");
    assert!(frames.iter().all(|&t| t == 0x16 || t == 0x17));
    assert_eq!(s.own()["viewers"], 1);
    // Nobody again: the encode stops
    s.camera.on_viewer_count(0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.frames_within(Duration::from_millis(50)).await;
    assert!(s.frames_within(Duration::from_millis(300)).await.is_empty());
    s.camera.stop(true);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_way_off_closes_the_device() {
    // Privacy rule 3, each path the connection and the relay take: the device's thread has
    // ended when the call returns, and the page is told the preview is gone
    type Way = fn(&OwnCamera);
    let ways: [(&str, Way); 5] = [
        ("turned off", |c| c.stop(true)),
        ("connection ends", |c| c.stop(false)),
        ("refused", |c| {
            c.on_refused("Cameras are off in this channel.".into())
        }),
        ("the relay ended it", |c| c.on_stopped_by_relay()),
        ("preview closed", |c| c.close_preview()),
    ];
    for (name, way) in ways {
        let mut s = scene();
        let closed = s.open();
        if name != "preview closed" {
            s.camera.turn_on().unwrap();
        }
        s.sent();
        way(&s.camera);
        assert_eq!(s.own()["preview"], false, "{name}");
        assert_eq!(s.own()["on"], false, "{name}");
        assert!(
            s.closes(&closed),
            "{name}: device closed, the preview's picture gone"
        );
        let told = s.sent();
        let stop_told = told.iter().any(|m| matches!(m, ClientMessage::StopCamera));
        let should = matches!(name, "turned off");
        assert_eq!(stop_told, should, "{name}: {told:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_gone_to_the_tray_turns_the_camera_off_and_closes_its_device() {
    // cam-b review F2, privacy rule 3: on, or only its preview open
    for turned_on in [true, false] {
        let mut s = scene();
        let closed = s.open();
        if turned_on {
            s.camera.turn_on().unwrap();
        }
        s.sent();
        s.camera.window_gone();
        assert_eq!(s.own()["on"], false);
        assert!(s.closes(&closed), "on {turned_on}: device closed");
        let told = s.sent();
        assert_eq!(
            told.iter().any(|m| matches!(m, ClientMessage::StopCamera)),
            turned_on,
            "the room is told when it was on: {told:?}"
        );
    }
    // Nothing open: nothing said
    let mut s = scene();
    s.camera.window_gone();
    assert!(s.sent().is_empty());
    assert!(s.events.lock().unwrap().is_empty());
}

/// A camera that takes its time (the system asks, a slow device) while its window goes to the
/// tray: what opens then is closed, and nothing is on.
#[tokio::test(flavor = "multi_thread")]
async fn a_camera_still_opening_when_the_window_goes_does_not_come_on() {
    let mut s = scene();
    let (asked_tx, asked) = tokio::sync::oneshot::channel();
    let (go, wait) = tokio::sync::oneshot::channel::<()>();
    let once = Mutex::new(Some((asked_tx, wait)));
    let closed: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::default();
    let camera = s.camera.clone();
    let device = closed.clone();
    let opening = tokio::spawn(async move {
        camera
            .open_with(None, camera::DEFAULT_TOP, |_, _, slot| {
                let (asked, wait) = once.lock().unwrap().take().expect("opened once");
                let device = device.clone();
                async move {
                    let _ = asked.send(());
                    let _ = wait.await;
                    let (capture, closed) = stand_in(slot);
                    *device.lock().unwrap() = Some(closed);
                    Ok(capture)
                }
            })
            .await
    });
    asked.await.unwrap();
    s.camera.window_gone();
    go.send(()).unwrap();
    assert!(opening.await.unwrap().is_err(), "closed meanwhile");
    let closed = closed.lock().unwrap().clone().expect("the device opened");
    assert!(
        came_within(Duration::from_secs(1), || closed.load(Ordering::Relaxed)),
        "its device closed"
    );
    assert!(s.camera.turn_on().is_err());
    assert_eq!(s.own()["on"], false);
    assert!(s.sent().is_empty(), "the room heard of no camera");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_preview_closed_while_on_keeps_the_camera_on() {
    let s = scene();
    let closed = s.open();
    s.camera.turn_on().unwrap();
    s.camera.close_preview();
    assert!(!closed.load(Ordering::Relaxed));
    assert_eq!(s.own()["on"], true);
    s.camera.stop(true);
    assert!(s.closes(&closed));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phones_open_camera_closes_before_the_next_and_the_camera_stays_on() {
    let mut s = scene();
    let closed = s.open();
    s.camera.turn_on().unwrap();
    s.sent();
    s.camera.close_for_the_next().await;
    assert!(
        closed.load(Ordering::Relaxed),
        "the next one's open finds it closed"
    );
    assert_eq!(s.own()["on"], true);
    assert!(s.sent().is_empty(), "the room was told of a switch");
    // The next one opens in its place
    let next = s.open();
    assert_eq!(s.own()["preview"], true);
    assert!(!next.load(Ordering::Relaxed));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_device_starts_at_full_quality_and_is_not_said_to_be_paused() {
    let s = scene();
    s.open();
    s.camera.turn_on().unwrap();
    // The link was too weak for the one that is on
    s.camera.shared.paused.store(true, Ordering::Relaxed);
    assert_eq!(s.own()["paused"], true);
    s.open();
    assert_eq!(s.own()["paused"], false);
    assert_eq!(s.last_event("camera-own").unwrap()["paused"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_whose_next_device_does_not_open_goes_off_and_says_so() {
    let mut s = scene();
    s.open();
    s.camera.turn_on().unwrap();
    s.sent();
    // On a desktop the first one stays open beside the try: it goes on
    let gen = s.camera.inner().gen;
    s.camera.did_not_open(gen);
    assert_eq!(s.own()["on"], true);
    // On a phone nothing is left to show
    s.camera.close_for_the_next().await;
    s.camera.did_not_open(gen - 1);
    assert_eq!(
        s.own()["on"],
        true,
        "an open that was overtaken decides nothing"
    );
    s.camera.did_not_open(gen);
    assert_eq!(s.own()["on"], false);
    assert!(matches!(s.sent()[..], [ClientMessage::StopCamera]));
}

/// Opens `device` at `top` while the scene's devices are stand-ins that open unless they are in
/// `broken`, as (camera, quality). What was asked for, each with whether another was open then.
async fn open_while(
    s: &Scene,
    device: Option<&str>,
    top: usize,
    broken: &[(Option<&str>, usize)],
) -> (Result<(), String>, Vec<(Option<String>, usize, bool)>) {
    let asked = Mutex::new(Vec::new());
    let opened = s
        .camera
        .open_with(device.map(str::to_owned), top, |device, top, slot| {
            let beside = s.camera.inner().device.is_some();
            let refused = broken.contains(&(device.as_deref(), top));
            asked.lock().unwrap().push((device.clone(), top, beside));
            async move {
                match refused {
                    true => Err("no more input formats".to_string()),
                    false => Ok(stand_in(slot).0.opened_as(device, top)),
                }
            }
        })
        .await;
    (opened, asked.into_inner().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_camera_at_another_quality_closes_before_it_opens_again() {
    let mut s = scene();
    for (on, next, beside) in [
        (None, None, false),
        (Some("a"), Some("a"), false),
        // The system's choice may be the one picked
        (None, Some("a"), false),
        (Some("a"), None, false),
        // Another camera opens beside the one that is on, which goes on until then
        (Some("a"), Some("b"), true),
    ] {
        open_while(&s, on, 1, &[]).await.0.unwrap();
        s.camera.turn_on().unwrap();
        s.sent();
        let (opened, asked) = open_while(&s, next, 0, &[]).await;
        assert_eq!(opened, Ok(()));
        assert_eq!(asked, [(next.map(str::to_owned), 0, beside)]);
        assert_eq!(s.own()["on"], true);
        assert!(s.sent().is_empty(), "the room was told of a switch");
        s.camera.stop(true);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_that_does_not_open_at_the_quality_picked_goes_on_at_the_one_before() {
    let mut s = scene();
    open_while(&s, None, 1, &[]).await.0.unwrap();
    s.camera.turn_on().unwrap();
    s.sent();
    let (opened, asked) = open_while(&s, None, 0, &[(None, 0)]).await;
    assert_eq!(opened, Err("no more input formats".to_string()));
    assert_eq!(asked, [(None, 0, false), (None, 1, false)]);
    let was = s.camera.inner().device.as_ref().map(run::Device::opened_as);
    assert_eq!(was, Some((None, 1)));
    assert_eq!(s.own()["on"], true);
    assert!(s.sent().is_empty());
    // Nor at the one before: off, and the room told
    let (opened, _) = open_while(&s, None, 0, &[(None, 0), (None, 1)]).await;
    assert!(opened.is_err());
    assert_eq!(s.own()["on"], false);
    assert!(matches!(s.sent()[..], [ClientMessage::StopCamera]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_opened_after_a_stop_closes_at_once() {
    // The portal asked while the camera was turned off: the late device is not kept
    let s = scene();
    let gen = {
        let mut inner = s.camera.inner();
        inner.gen += 1;
        inner.gen
    };
    s.camera.stop(true);
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    assert_eq!(
        s.camera.adopt(gen, capture, slot),
        Err("The camera was closed meanwhile".to_string())
    );
    assert!(came_within(Duration::from_secs(1), || closed.load(Ordering::Relaxed)));
    assert_eq!(s.own()["preview"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_device_never_holds_the_stop_and_off_is_said_once_it_closed() {
    // cam-b review F1: `stop` runs under `connections` and on the control reader; a camera
    // whose driver takes its time to let go must hold neither
    let mut s = scene();
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in_stalling(slot.clone(), Duration::from_millis(500));
    let gen = {
        let mut inner = s.camera.inner();
        inner.gen += 1;
        inner.gen
    };
    s.camera.adopt(gen, capture, slot).unwrap();
    s.camera.turn_on().unwrap();
    s.sent();
    let started = Instant::now();
    s.camera.stop(true);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "stop returned after {:?}",
        started.elapsed()
    );
    // The room is told at once, the camera is off and its device no longer ours...
    assert!(matches!(s.sent().as_slice(), [ClientMessage::StopCamera]));
    assert_eq!(s.own()["on"], false);
    assert_eq!(s.own()["preview"], false);
    // ...and the page's picture goes only once the device closed
    assert!(!closed.load(Ordering::Relaxed));
    assert_ne!(s.pictures.lock().unwrap().last(), Some(&None));
    assert!(came_within(Duration::from_secs(2), || s
        .pictures
        .lock()
        .unwrap()
        .last()
        == Some(&None)));
    assert!(
        closed.load(Ordering::Relaxed),
        "said only after the device closed"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relay_without_cameras_says_so_and_the_device_closes() {
    let s = scene();
    let closed = s.open();
    s.camera.turn_on().unwrap();
    s.camera.on_refused(NO_CAMERAS_YET.into());
    assert!(s.closes(&closed));
    assert_eq!(
        s.last_event("camera-refused"),
        Some(serde_json::json!({"reason": NO_CAMERAS_YET, "no_cameras": true}))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_connections_camera_is_off_until_clicked_again() {
    // Privacy rule 1: a reconnect is a new connection with a new camera, off and closed
    let s = scene();
    assert_eq!(s.own()["on"], false);
    assert_eq!(s.own()["preview"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn viewer_counts_before_turn_on_and_link_trouble_are_taken_as_the_page_takes_them() {
    let s = scene();
    s.camera.on_viewer_count(3);
    assert_eq!(s.own()["viewers"], 0, "not on: no viewers");
    s.camera.on_link_summary(2, 1, 0, 0);
    assert_eq!(s.camera.shared.signals.last_trouble(), None);
    s.camera.on_link_summary(3, 1, 2, 0);
    let (_, why) = s.camera.shared.signals.last_trouble().expect("trouble");
    assert_eq!(why, "of 3 viewers 2 dropped, 0 behind, 1 reports");
    s.camera.on_keyframe_requested();
    assert!(s.camera.shared.signals.key_asked.load(Ordering::Relaxed));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unplugged_camera_turns_off_and_says_so() {
    let s = scene();
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    let gen = {
        let mut inner = s.camera.inner();
        inner.gen += 1;
        inner.gen
    };
    s.camera.adopt(gen, capture, slot.clone()).unwrap();
    s.camera.turn_on().unwrap();
    assert!(!s.camera.device_dead());
    // The device goes away under us: its capture says why, and the page is told that
    slot.end("The camera went away.".into());
    assert!(s.camera.device_dead());
    s.camera.device_died();
    assert!(s.closes(&closed));
    assert_eq!(s.own()["on"], false);
    assert_eq!(
        s.last_event("camera-error").unwrap()["reason"],
        "The camera went away."
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_that_died_without_a_word_is_said_in_ours() {
    let s = scene();
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    let gen = {
        let mut inner = s.camera.inner();
        inner.gen += 1;
        inner.gen
    };
    s.camera.adopt(gen, capture, slot.clone()).unwrap();
    slot.close();
    s.camera.device_died();
    assert!(s.closes(&closed));
    assert_eq!(s.last_event("camera-error").unwrap()["reason"], DIED);
}

#[test]
fn the_camera_lane_yields_to_the_share_and_to_its_cap() {
    use voipc_share::camera_send::CameraSink;
    let (tx, _rx) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, mut share_rx) = mpsc::channel(4);
    let lane = CameraLane {
        tx,
        share_tx: share_tx.clone(),
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        way: Way::Streams,
    };
    assert!(lane.room(3));
    // The share's fragments wait for their sender: the camera waits
    share_tx.try_send(vec![1]).unwrap();
    assert!(!lane.room(3));
    share_rx.try_recv().unwrap();
    assert!(lane.room(3));
    // Its own frames in flight up to the cap
    let now = Instant::now();
    for _ in 0..3 {
        lane.in_flight.written(now);
    }
    assert!(!lane.room(3));
    assert!(lane.room(8));
    // The share's frames in flight leave it its reserve of the relay's 21 streams
    for _ in 0..14 {
        lane.share_in_flight.written(now);
    }
    assert!(!lane.room(8), "3 + 14 + 1 + 4 > 21");
    // A frame of the share's not delivered a round trip and 50 ms later: the link queues
    let lane2 = CameraLane {
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        ..lane.clone()
    };
    lane2.share_in_flight.saw_rtt(Duration::from_millis(20));
    lane2
        .share_in_flight
        .written(Instant::now() - Duration::from_millis(100));
    assert!(!lane2.room(8));
}

/// A phone's encoder that was late gives two frames with one call, and one that takes a picture's
/// whole time asks for the next before the sender task ran: refused, either stepped the camera
/// down on a good link.
#[test]
fn frames_not_yet_taken_by_the_sender_count_as_on_their_way() {
    use voipc_share::camera_send::CameraSink;
    let (tx, mut rx) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, _share_rx) = mpsc::channel(4);
    let lane = CameraLane {
        tx,
        share_tx,
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        way: Way::Streams,
    };
    assert!(lane.send(vec![vec![1]]));
    assert!(lane.send(vec![vec![2]]));
    assert!(lane.room(3));
    lane.in_flight.written(Instant::now());
    assert!(!lane.room(3), "two in our queue and one on the link");
    rx.try_recv().unwrap();
    assert!(lane.room(3));
}

/// The tunnel's side of a camera lane, and what a test reads of it: its video lane, its probes,
/// where its pings went.
struct TunnelSide {
    way: Tunnel,
    lane_rx: mpsc::Receiver<Vec<u8>>,
    probes: Arc<probe::TunnelProbes>,
    pings: mpsc::Receiver<Vec<u8>>,
}

fn tunnel_side() -> TunnelSide {
    let (lane, lane_rx) = mpsc::channel(16);
    let (pings, pings_rx) = mpsc::channel(16);
    let probes = Arc::new(probe::TunnelProbes::default());
    TunnelSide {
        way: Tunnel {
            lane,
            probes: probes.clone(),
            pings,
            session_id: 7,
        },
        lane_rx,
        probes,
        pings: pings_rx,
    }
}

#[test]
fn on_the_tcp_fallback_a_camera_frame_goes_only_into_an_empty_lane() {
    use voipc_share::camera_send::CameraSink;
    let (tx, mut rx) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, _share_rx) = mpsc::channel(4);
    let TunnelSide {
        way,
        lane_rx: mut tunnel_rx,
        probes: _probes,
        pings: _pings,
    } = tunnel_side();
    let tunnel = way.lane.clone();
    let lane = CameraLane {
        tx,
        share_tx,
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        way: Way::Tunnel(way),
    };
    assert!(lane.room(3));
    tunnel.try_send(vec![0x13]).unwrap();
    assert!(!lane.room(3), "the share's record is still in the lane");
    tunnel_rx.try_recv().unwrap();
    assert!(lane.room(3));
    // Its frame waiting for the sender task: no second one
    assert!(lane.send(vec![vec![0x17]]));
    assert!(!lane.room(3));
    rx.try_recv().unwrap();
    assert!(lane.room(3));
    // Taken a moment later, by a sender task that had not run yet
    let looks = std::cell::Cell::new(0);
    assert!(lane::soon(|| {
        looks.set(looks.get() + 1);
        looks.get() == 3
    }));
    assert!(!lane::soon(|| false));
}

/// A camera and a share at one rate drift into step: at each picture the share's frame was handed
/// to its sender just now. That is no queue (1.18); one its sender does not take is.
#[test]
fn a_share_frame_handed_over_just_now_is_no_queue() {
    use voipc_share::camera_send::CameraSink;
    let (tx, _rx) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, mut share_rx) = mpsc::channel(4);
    let lane = CameraLane {
        tx,
        share_tx: share_tx.clone(),
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        way: Way::Streams,
    };
    // Its sender takes it a millisecond later; a machine too busy for that gets more tries
    let went = (0..20).any(|_| {
        share_tx.try_send(vec![1]).unwrap();
        std::thread::scope(|threads| {
            threads.spawn(|| {
                std::thread::sleep(Duration::from_millis(1));
                share_rx.try_recv().unwrap();
            });
            lane.room(3)
        })
    });
    assert!(went, "a frame just handed over holds no camera frame");
    share_tx.try_send(vec![2]).unwrap();
    assert!(!lane.room(3), "nobody takes it: the camera yields");
}

#[test]
fn on_the_tcp_fallback_a_camera_waits_while_its_ping_shows_the_socket_queued() {
    // cam-b review F3: Windows has no TCP_NOTSENT_LOWAT, so an empty lane said nothing of the
    // kernel's queue; a ping through the socket times it, as the browser's socketWaitMs
    use voipc_protocol::voice::{VoicePacket, VoicePacketType};
    use voipc_share::camera_send::CameraSink;
    let (tx, _rx) = mpsc::channel(FRAMES_QUEUED);
    let (share_tx, _share_rx) = mpsc::channel(4);
    let TunnelSide {
        way,
        lane_rx: _lane_rx,
        probes,
        mut pings,
    } = tunnel_side();
    let lane = CameraLane {
        tx,
        share_tx,
        share_in_flight: Arc::new(VideoInFlight::default()),
        in_flight: Arc::new(VideoInFlight::default()),
        way: Way::Tunnel(way),
    };
    // The first look sends a ping, which times the link's least once answered
    assert!(lane.room(3));
    let ping = VoicePacket::from_bytes(&pings.try_recv().unwrap()).unwrap();
    assert_eq!(ping.packet_type, VoicePacketType::Ping);
    assert_eq!(ping.session_id, 7);
    assert!(probes.answered(ping.sequence, Instant::now()));
    // A ping out longer than that and the margin: video waits in the socket, the camera too
    let late = Instant::now() - Duration::from_millis(200);
    probes.sent(1, late);
    assert!(!lane.room(3));
    // Answered: the queue drained
    assert!(probes.answered(1, Instant::now()));
    assert!(lane.room(3));
}
