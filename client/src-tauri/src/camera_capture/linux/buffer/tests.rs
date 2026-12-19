use super::*;

fn block(data: &[u8], offset: usize, stride: usize, size: usize) -> Block<'_> {
    Block {
        data: Some(data),
        offset,
        stride,
        size,
        corrupted: false,
    }
}

/// A plane of `rows` rows, `stride` apart, each row `row` bytes of `fill` then padding of 0xEE.
fn plane(row: usize, rows: usize, stride: usize, fill: u8) -> Vec<u8> {
    let mut p = Vec::new();
    for _ in 0..rows {
        p.extend(std::iter::repeat_n(fill, row));
        p.extend(std::iter::repeat_n(0xEE, stride - row));
    }
    p
}

#[test]
fn a_yuyv_buffer_is_packed_past_its_stride() {
    // 6x2 YUYV: 12 bytes a row, 16 apart
    let data = plane(12, 2, 16, 7);
    let out = pack(&[block(&data, 0, 16, data.len())], CameraPixels::Yuyv, 6, 2).unwrap();
    assert_eq!(out, vec![7; 24]);
    // No stride given: rows are tight
    let tight = vec![7; 24];
    assert_eq!(
        pack(&[block(&tight, 0, 0, 0)], CameraPixels::Yuyv, 6, 2).unwrap(),
        tight
    );
}

#[test]
fn an_nv12_buffer_in_one_block_keeps_its_stride_for_the_chroma() {
    // 4x4 NV12, stride 8: luma 4 rows, then the interleaved chroma 2 rows at the same stride
    let mut data = plane(4, 4, 8, 1);
    data.extend(plane(4, 2, 8, 2));
    let out = pack(&[block(&data, 0, 8, data.len())], CameraPixels::Nv12, 4, 4).unwrap();
    let mut want = vec![1; 16];
    want.extend(vec![2; 8]);
    assert_eq!(out, want);
}

#[test]
fn an_i420_buffer_in_one_block_halves_the_stride_for_its_chroma() {
    // 4x4 I420 behind 16 bytes of header, stride 8: chroma planes at stride 4
    let mut data = vec![0xAA; 16];
    data.extend(plane(4, 4, 8, 1));
    data.extend(plane(2, 2, 4, 2));
    data.extend(plane(2, 2, 4, 3));
    let out = pack(
        &[block(&data, 16, 8, data.len() - 16)],
        CameraPixels::I420,
        4,
        4,
    )
    .unwrap();
    let mut want = vec![1; 16];
    want.extend(vec![2; 4]);
    want.extend(vec![3; 4]);
    assert_eq!(out, want);
}

#[test]
fn planes_in_blocks_of_their_own_are_packed_in_order() {
    let y = plane(4, 4, 6, 1);
    let uv = plane(4, 2, 6, 2);
    let out = pack(
        &[block(&y, 0, 6, y.len()), block(&uv, 0, 6, uv.len())],
        CameraPixels::Nv12,
        4,
        4,
    )
    .unwrap();
    let mut want = vec![1; 16];
    want.extend(vec![2; 8]);
    assert_eq!(out, want);
}

#[test]
fn a_damaged_short_or_unmapped_buffer_is_dropped_by_why() {
    let data = vec![7; 24];
    let mut damaged = block(&data, 0, 12, 24);
    damaged.corrupted = true;
    assert_eq!(
        pack(&[damaged], CameraPixels::Yuyv, 6, 2),
        Err(Dropped::Corrupted)
    );
    // The chunk says 12 bytes: half a picture, though the memory holds more
    assert_eq!(
        pack(&[block(&data, 0, 12, 12)], CameraPixels::Yuyv, 6, 2),
        Err(Dropped::Short)
    );
    assert_eq!(
        pack(&[block(&data[..20], 0, 12, 0)], CameraPixels::Yuyv, 6, 2),
        Err(Dropped::Short)
    );
    let unmapped = Block {
        data: None,
        offset: 0,
        stride: 12,
        size: 24,
        corrupted: false,
    };
    assert_eq!(
        pack(&[unmapped], CameraPixels::Yuyv, 6, 2),
        Err(Dropped::Unmapped)
    );
    assert_eq!(pack(&[], CameraPixels::Yuyv, 6, 2), Err(Dropped::Unmapped));
}

#[test]
fn drops_are_said_once_per_reason_and_counted() {
    let mut d = Drops::default();
    assert!(!d.any());
    assert!(d.count(Dropped::Corrupted));
    assert!(!d.count(Dropped::Corrupted));
    assert!(d.count(Dropped::Short));
    assert!(d.any());
    assert_eq!(
        d,
        Drops {
            unmapped: 0,
            corrupted: 2,
            short: 1
        }
    );
}
