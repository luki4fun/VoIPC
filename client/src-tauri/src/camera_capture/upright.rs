//! A phone camera's picture made upright: how far it is turned for the way the phone is held, and
//! the turn itself, from the device's planes to the tight I420 the camera's frame path takes.

use super::Facing;

/// One plane of a picture as the device hands it: `row` bytes from one row to the next, `pixel`
/// from one sample to the next (2 where U and V share their rows).
#[derive(Clone, Copy)]
pub(crate) struct Plane<'a> {
    pub data: &'a [u8],
    pub row: usize,
    pub pixel: usize,
}

/// How far clockwise, in degrees, a camera's picture is turned to stand upright on the screen:
/// `sensor`, how its sensor sits in the phone (`ACAMERA_SENSOR_ORIENTATION`), and `screen`, how
/// far the screen is turned from the phone's natural way (Android's display rotation), which the
/// front camera sees the other way round, and one that is plugged in (`facing` None) not at all.
pub(crate) fn turn(sensor: i32, facing: Option<Facing>, screen: i32) -> i32 {
    let turn = match facing {
        Some(Facing::User) => sensor + screen,
        Some(Facing::Environment) => sensor - screen,
        None => sensor,
    };
    (turn.rem_euclid(360) + 45) / 90 % 4 * 90
}

/// The `width` x `height` picture in `planes` (Y, U, V at half size) turned clockwise by `turn`:
/// tight I420, its width and its height. None when a plane is too short for it.
pub(crate) fn upright(
    planes: [Plane; 3],
    width: usize,
    height: usize,
    turn: i32,
) -> Option<(Vec<u8>, usize, usize)> {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let mut out = Vec::with_capacity(width * height + 2 * cw * ch);
    for (plane, (w, h)) in planes
        .into_iter()
        .zip([(width, height), (cw, ch), (cw, ch)])
    {
        turned(plane, w, h, turn, &mut out)?;
    }
    Some(match turn {
        90 | 270 => (out, height, width),
        _ => (out, width, height),
    })
}

/// One plane of `w` x `h` samples, turned, onto `out`.
fn turned(plane: Plane, w: usize, h: usize, turn: i32, out: &mut Vec<u8>) -> Option<()> {
    let Plane { data, row, pixel } = plane;
    if w == 0 || h == 0 || row * (h - 1) + pixel * (w - 1) >= data.len() {
        return None;
    }
    // For each row out: the sample it starts at, and how far on (or back) the next one is
    let (rows, samples) = if turn % 180 == 0 { (h, w) } else { (w, h) };
    for r in 0..rows {
        let (start, step, back) = match turn {
            90 => ((h - 1) * row + r * pixel, row, true),
            180 => ((h - 1 - r) * row + (w - 1) * pixel, pixel, true),
            270 => ((w - 1 - r) * pixel, row, false),
            _ => (r * row, pixel, false),
        };
        if back {
            out.extend((0..samples).map(|s| data[start - s * step]));
        } else if step == 1 {
            out.extend_from_slice(&data[start..start + samples]);
        } else {
            out.extend((0..samples).map(|s| data[start + s * step]));
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4x2 luma 1..=8, rows 6 apart; chroma 2x1, U and V sharing their row (NV12).
    fn picture(turn: i32) -> (Vec<u8>, usize, usize) {
        let luma = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8];
        let uv = [21, 31, 22, 32];
        let y = Plane {
            data: &luma,
            row: 6,
            pixel: 1,
        };
        let u = Plane {
            data: &uv,
            row: 6,
            pixel: 2,
        };
        let v = Plane {
            data: &uv[1..],
            row: 6,
            pixel: 2,
        };
        upright([y, u, v], 4, 2, turn).unwrap()
    }

    #[test]
    fn a_picture_is_turned_clockwise_and_packed_tight() {
        assert_eq!(
            picture(0),
            (vec![1, 2, 3, 4, 5, 6, 7, 8, 21, 22, 31, 32], 4, 2)
        );
        // 1 2 3 4     5 1
        // 5 6 7 8 ->  6 2 ...: the left edge comes on top
        assert_eq!(
            picture(90),
            (vec![5, 1, 6, 2, 7, 3, 8, 4, 21, 22, 31, 32], 2, 4)
        );
        assert_eq!(
            picture(180),
            (vec![8, 7, 6, 5, 4, 3, 2, 1, 22, 21, 32, 31], 4, 2)
        );
        assert_eq!(
            picture(270),
            (vec![4, 8, 3, 7, 2, 6, 1, 5, 22, 21, 32, 31], 2, 4)
        );
    }

    #[test]
    fn a_plane_too_short_for_its_picture_is_refused_not_read_past() {
        let short = Plane {
            data: &[0; 7],
            row: 4,
            pixel: 1,
        };
        let fits = Plane {
            data: &[0; 8],
            row: 4,
            pixel: 1,
        };
        for turn in [0, 90, 180, 270] {
            assert!(upright([short, fits, fits], 4, 2, turn).is_none());
            assert!(upright([fits, fits, fits], 4, 2, turn).is_some());
        }
    }

    #[test]
    fn each_camera_stands_upright_however_the_phone_is_held() {
        // Android's own rule (its display rotation counts the screen's turn against the clock):
        // a usual phone, its back sensor at 90 and its front one at 270
        let (front, back) = (Some(Facing::User), Some(Facing::Environment));
        let held = [0, 90, 180, 270];
        assert_eq!(held.map(|screen| turn(90, back, screen)), [90, 0, 270, 180]);
        assert_eq!(
            held.map(|screen| turn(270, front, screen)),
            [270, 0, 90, 180]
        );
        // A tablet whose sensors sit as its screen does
        assert_eq!(turn(0, front, 0), 0);
        // One that is plugged in stands still as the phone is turned
        assert_eq!(held.map(|screen| turn(0, None, screen)), [0; 4]);
        // Never anything but a quarter turn
        assert_eq!(turn(-90, back, 0), 270);
        assert_eq!(turn(89, back, 0), 90);
    }
}
