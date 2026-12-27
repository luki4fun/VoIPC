use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

#[test]
fn a_share_sound_that_gets_no_format_is_said_after_three_seconds() {
    let s = Duration::from_secs;
    assert_eq!(not_coming(None, false, s(0)), None, "just asked");
    assert_eq!(not_coming(None, false, s(2)), None, "still waiting");
    // What the portal's connection does: the link is refused and nothing is ever said
    assert!(not_coming(None, false, s(3)).is_some());
    assert_eq!(not_coming(None, true, s(3600)), None, "it plays");
    // PipeWire's own word counts at once, also in the middle of a share
    assert_eq!(
        not_coming(Some("gone"), false, s(0)).as_deref(),
        Some("gone")
    );
    assert_eq!(
        not_coming(Some("gone"), true, s(60)).as_deref(),
        Some("gone")
    );
}

fn processor(audio_enabled: &Arc<AtomicBool>) -> AudioProcessor {
    let now = Instant::now();
    AudioProcessor {
        encoder: None,
        accumulator: Vec::new(),
        sequence: 0,
        session_id: 1,
        start_time: now,
        audio_tx: tokio::sync::mpsc::channel(8).0,
        active: Arc::new(AtomicBool::new(true)),
        audio_enabled: audio_enabled.clone(),
        packet_count: Arc::default(),
        sample_rate: 0,
        channels: 0,
        media_key: Arc::default(),
        channel_id: Arc::new(AtomicU32::new(1)),
        resampler: None,
        side_buf: Default::default(),
        out_channels: 2,
        silence: super::super::SilenceFill::new(now),
        viewers: Arc::new(AtomicU32::new(1)),
        weights: Vec::new(),
        sound_loss_ms: Arc::default(),
        last_sent: None,
        filled_at: now,
    }
}

/// On this machine's own PipeWire: the default output's monitor opens, names its format and
/// hands over samples, closes when the sharer switches the sound off and opens again. It plays
/// nothing. `cargo test -p voipc-client the_default_outputs_monitor -- --ignored --nocapture`
#[test]
#[ignore = "needs a session PipeWire with an output"]
fn the_default_outputs_monitor_hands_over_its_sound() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    pipewire::init();
    let mainloop = pipewire::main_loop::MainLoopRc::new(None).unwrap();
    let context = pipewire::context::ContextRc::new(&mainloop, None).unwrap();
    let on = Arc::new(AtomicBool::new(false));
    let mut sound = ShareSound::new(context, None, processor(&on));
    let run = |sound: &mut ShareSound, for_: Duration| -> Result<(), String> {
        let until = Instant::now() + for_;
        while Instant::now() < until {
            mainloop
                .loop_()
                .iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(5)));
            sound.turn(Instant::now())?;
        }
        Ok(())
    };
    run(&mut sound, Duration::from_millis(200)).unwrap();
    assert!(sound.open.is_none(), "off: nothing is opened");
    for _ in 0..2 {
        on.store(true, Ordering::Relaxed);
        run(&mut sound, Duration::from_secs(4)).unwrap();
        let state = sound.processor.borrow();
        assert_eq!(state.sample_rate, 48_000);
        assert!(state.channels > 0 && state.encoder.is_some());
        assert!(
            state.silence.heard.elapsed() < Duration::from_millis(500),
            "samples keep coming"
        );
        drop(state);
        on.store(false, Ordering::Relaxed);
        run(&mut sound, Duration::from_millis(100)).unwrap();
        assert!(sound.open.is_none());
    }
}
