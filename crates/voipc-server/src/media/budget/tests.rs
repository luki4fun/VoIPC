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
    budget.video = RateLimiter::new(2.0, 0.001);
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
    budget.video = RateLimiter::new(1.0, 0.001);
    assert_eq!(budget.spend(&fragment(2, 0, 1)), Spent::Pass);
}
