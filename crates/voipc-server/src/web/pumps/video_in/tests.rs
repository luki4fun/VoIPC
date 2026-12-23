use super::*;
use crate::video_stream::Stream;

fn share(id: u32) -> Option<(FrameKey, ())> {
    let stream = Stream::share(7);
    Some((FrameKey { stream, id }, ()))
}

fn camera(id: u32) -> Option<(FrameKey, ())> {
    let stream = Stream::camera(7);
    Some((FrameKey { stream, id }, ()))
}

/// Whose turn it is, as (camera, frame id).
fn turns(frames: Vec<(FrameKey, ())>) -> Vec<(bool, u32)> {
    frames
        .into_iter()
        .map(|(frame, ())| (frame.stream.is_camera(), frame.id))
        .collect()
}

#[test]
fn a_share_frame_that_follows_the_last_waits_for_no_stream_before_it() {
    let mut order = Order::default();
    let first = order.came();
    assert_eq!(turns(order.named(first, share(1))), [(false, 1)]);
    let silent = order.came();
    let (second, third) = (order.came(), order.came());
    assert_eq!(turns(order.named(second, share(2))), [(false, 2)]);
    assert_eq!(turns(order.named(third, share(3))), [(false, 3)]);
    assert_eq!(turns(order.named(silent, camera(9))), [(true, 9)]);
}

#[test]
fn a_frame_after_one_still_to_come_waits_for_it() {
    let mut order = Order::default();
    let first = order.came();
    order.named(first, share(1));
    // 2's bytes are late, 3 came whole: 3 first would cost every viewer the rest of 2
    let (second, third) = (order.came(), order.came());
    assert_eq!(turns(order.named(third, share(3))), []);
    assert_eq!(
        turns(order.named(second, share(2))),
        [(false, 2), (false, 3)]
    );
    // One that ended without a word is lost, and holds nothing back
    let (fourth, fifth) = (order.came(), order.came());
    assert_eq!(turns(order.named(fifth, share(5))), []);
    assert_eq!(turns(order.named(fourth, None)), [(false, 5)]);
}

/// A new share's or a restarted camera's ids start over: its frames go as their streams came.
#[test]
fn ids_that_start_over_go_as_their_streams_came() {
    let mut order = Order::default();
    for id in [40, 41, 0, 1] {
        let at = order.came();
        assert_eq!(turns(order.named(at, camera(id))), [(true, id)]);
    }
}
