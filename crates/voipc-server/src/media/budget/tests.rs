use super::*;
use voipc_protocol::video::{ScreenShareAudioPacket, VideoPacket};

fn fragment(id: u32, index: u8, count: u8) -> Vec<u8> {
    VideoPacket::encrypted_fragment(false, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
        .to_bytes()
}

fn sound(sequence: u32) -> Vec<u8> {
    ScreenShareAudioPacket::new_encrypted(7, sequence, 0, 1, 0x5EED, vec![0; 16]).to_bytes()
}

#[test]
fn a_frame_refused_once_is_refused_whole_and_asks_once() {
    // Room for 3 fragments, and no refill to speak of
    let mut budget = ShareBudget::with((3.0, 0.001), (100.0, 120.0));
    let spent: Vec<Spent> = (0..6).map(|i| budget.spend(&fragment(1, i, 6))).collect();
    assert_eq!(
        spent,
        [
            Spent::Pass,
            Spent::Pass,
            Spent::Pass,
            Spent::Refused,
            Spent::Rest,
            Spent::Rest
        ]
    );
    // The budget refilled halfway through the broken frame: its rest still goes nowhere,
    // since no viewer can decode it, and spends nothing
    budget.video.bucket = RateLimiter::new(2.0, 0.001);
    assert_eq!(budget.spend(&fragment(1, 5, 6)), Spent::Rest);
    // The next frame spends as before
    assert_eq!(budget.spend(&fragment(2, 0, 2)), Spent::Pass);
    assert_eq!(budget.spend(&fragment(2, 1, 2)), Spent::Pass);
    assert_eq!(budget.spend(&fragment(3, 0, 1)), Spent::Refused);
}

#[test]
fn a_fragment_past_its_frames_count_is_dropped_unspent() {
    let mut budget = ShareBudget::with((1.0, 0.001), (100.0, 120.0));
    // A sharer that says a frame has one fragment and sends more: no frame has them
    assert_eq!(budget.spend(&fragment(1, 1, 1)), Spent::Malformed);
    assert_eq!(budget.spend(&fragment(1, 200, 1)), Spent::Malformed);
    assert_eq!(budget.spend(&fragment(1, 0, 0)), Spent::Malformed);
    assert_eq!(budget.spend(&fragment(1, 0, 0)[..10]), Spent::Malformed);
    // ... and they spent nothing
    assert_eq!(budget.spend(&fragment(1, 0, 1)), Spent::Pass);
}

#[test]
fn share_sound_spends_from_its_own_bucket() {
    let mut budget = ShareBudget::with((1.0, 0.001), (2.0, 0.001));
    assert_eq!(budget.spend(&fragment(1, 0, 2)), Spent::Pass);
    assert_eq!(budget.spend(&fragment(1, 1, 2)), Spent::Refused);
    // Video at its budget: the sound still goes
    assert_eq!(budget.spend(&sound(1)), Spent::Pass);
    assert_eq!(budget.spend(&sound(2)), Spent::Pass);
    // Sound over its own: dropped, nothing asked; video untouched by it
    assert_eq!(budget.spend(&sound(3)), Spent::Rest);
    budget.video.bucket = RateLimiter::new(1.0, 0.001);
    assert_eq!(budget.spend(&fragment(2, 0, 1)), Spent::Pass);
}

/// 1.17: a camera spends from its own budget by the same frame rule, so a camera at its
/// budget costs its sender's share nothing, and the other way round.
#[test]
fn a_camera_spends_from_its_own_budget_by_the_frame_rule() {
    let camera = |id: u32, index: u8, count: u8| {
        let mut bytes = fragment(id, index, count);
        bytes[0] = 0x16;
        bytes
    };
    let mut share = ShareBudget::with((3.0, 0.001), (100.0, 120.0));
    let mut cam = FrameBudget::new(2.0, 0.001);
    assert_eq!(cam.spend(&camera(1, 0, 3)), Spent::Pass);
    assert_eq!(cam.spend(&camera(1, 1, 3)), Spent::Pass);
    assert_eq!(cam.spend(&camera(1, 2, 3)), Spent::Refused);
    assert_eq!(
        cam.spend(&camera(2, 0, 1)),
        Spent::Refused,
        "its own bucket is empty"
    );
    assert_eq!(cam.spend(&camera(2, 0, 1)), Spent::Rest);
    assert_eq!(cam.spend(&camera(3, 1, 1)), Spent::Malformed);
    // The share's own budget is whole
    for i in 0..3 {
        assert_eq!(share.spend(&fragment(1, i, 3)), Spent::Pass);
    }
    // The camera's default: 100 at once, a keyframe twice over
    let mut cam = FrameBudget::camera();
    let passed = (0..120)
        .filter(|&i| cam.spend(&camera(10 + i / 40, (i % 40) as u8, 40)) == Spent::Pass)
        .count();
    // (a slow run may refill a token or two meanwhile)
    assert!((100..=102).contains(&passed), "{passed}");
}
