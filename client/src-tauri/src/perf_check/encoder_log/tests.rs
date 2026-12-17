use super::*;

fn lines(l: &[&str]) -> Vec<String> {
    l.iter().map(|s| s.to_string()).collect()
}

/// What l4f-video said, the encoder, what it passed over, whether the forced one failed.
type Row = (Vec<String>, Option<&'static str>, Vec<Skipped>, bool);

#[test]
fn the_lines_name_the_encoder_that_opened_and_why_the_others_did_not() {
    let skipped = |name: &str, why: &str| Skipped {
        name: name.into(),
        why: why.into(),
    };
    let table: Vec<Row> = vec![
        // NVIDIA: the first one opens
        (
            lines(&["H264 encoder: using NVIDIA NVENC hardware encoder (h264_nvenc)"]),
            Some("h264_nvenc"),
            vec![],
            false,
        ),
        // No NVIDIA: on to Intel's
        (
            lines(&[
                "H264 encoder: h264_nvenc not usable: Cannot load nvcuda.dll",
                "H264 encoder: using Intel Quick Sync hardware encoder (h264_qsv)",
            ]),
            Some("h264_qsv"),
            vec![skipped("h264_nvenc", "Cannot load nvcuda.dll")],
            false,
        ),
        // None in hardware: software, every reason kept
        (
            lines(&[
                "H264 encoder: h264_nvenc not usable: Generic error in an external library",
                "H264 encoder: h264_amf not usable: Failed: no device: a: b",
                "H264 encoder: using libx264 software encoder",
            ]),
            Some("libx264"),
            vec![
                skipped("h264_nvenc", "Generic error in an external library"),
                skipped("h264_amf", "Failed: no device: a: b"),
            ],
            false,
        ),
        // Forced by name and not opened
        (
            lines(&[
                "H264 encoder: h264_vaapi not usable: no render node",
                "H264 encoder: the forced one did not open: libx264 instead",
                "H264 encoder: using libx264 software encoder",
            ]),
            Some("libx264"),
            vec![skipped("h264_vaapi", "no render node")],
            true,
        ),
        (
            lines(&["forced encoder hevc_nvenc is not a H264 encoder: left out"]),
            None,
            vec![],
            true,
        ),
        // Nothing said
        (vec![], None, vec![], false),
    ];
    for (said, encoder, tried, forced_failed) in table {
        let got = opened(&said);
        assert_eq!(
            got,
            Opened {
                encoder: encoder.map(str::to_owned),
                tried,
                forced_failed
            },
            "{said:?}"
        );
    }
}

#[test]
fn a_long_reason_is_cut_and_the_summary_says_it_all_in_one_line() {
    let long = format!("H264 encoder: h264_qsv not usable: {}", "x".repeat(1000));
    let got = opened(&lines(&[
        &long,
        "H264 encoder: using libx264 software encoder",
    ]));
    assert_eq!(got.tried[0].why.len(), MOST_WHY);
    let s = got.summary();
    assert!(s.starts_with("performance check: share encoder libx264; h264_qsv not usable: xxx"));
    assert!(!s.contains('\n'));
}

#[test]
fn the_catch_hears_l4f_video_on_its_own_thread_only() {
    let (answer, caught) = caught(|| {
        tracing::info!(target: "l4f_video::encoder", "H264 encoder: using libx264 software encoder");
        tracing::info!(target: "voipc_client_lib::other", "not ours");
        tracing::debug!(target: "l4f_video::encoder", "too fine");
        7
    });
    assert_eq!(answer, 7);
    assert_eq!(caught, ["H264 encoder: using libx264 software encoder"]);
}
