use super::*;
use spa::pod::Object;

fn object(bytes: &[u8]) -> Object {
    match PodDeserializer::deserialize_any_from(bytes) {
        Ok((_, Value::Object(obj))) => obj,
        other => panic!("not an object: {:?}", other.map(|(_, v)| v)),
    }
}

fn pod(bytes: &[u8]) -> &Pod {
    Pod::from_bytes(bytes).expect("a pod")
}

fn mode(format: VideoFormat, width: u32, height: u32, fps: u32) -> NodeMode {
    NodeMode {
        layout: Layout::Raw(format),
        width,
        height,
        rate: Fraction { num: fps, denom: 1 },
    }
}

/// A listed entry as a camera node lists it: one layout, size and rate, with what else it adds.
fn entry(subtype: MediaSubtype, format: VideoFormat, extra: Vec<spa::pod::Property>) -> Vec<u8> {
    let mut obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, subtype),
        spa::pod::property!(FormatProperties::VideoFormat, Id, format),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            Rectangle {
                width: 640,
                height: 480
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Fraction,
            Fraction { num: 30, denom: 1 }
        ),
    );
    obj.properties.extend(extra);
    serialize(Value::Object(obj), "test").unwrap()
}

#[test]
fn the_buffers_param_asks_for_memory_our_process_can_map() {
    let obj = object(&buffers().unwrap());
    assert_eq!(obj.type_, SpaTypes::ObjectParamBuffers.as_raw());
    assert_eq!(obj.id, spa::param::ParamType::Buffers.as_raw());
    let [prop] = obj.properties.as_slice() else {
        panic!("one property: {:?}", obj.properties);
    };
    assert_eq!(prop.key, spa::sys::SPA_PARAM_BUFFERS_dataType);
    let Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, flags }))) =
        &prop.value
    else {
        panic!("a choice of flags: {:?}", prop.value);
    };
    assert!(flags.is_empty());
    use spa::buffer::DataType;
    let want = (1 << DataType::DmaBuf.as_raw())
        | (1 << DataType::MemFd.as_raw())
        | (1 << DataType::MemPtr.as_raw());
    assert_eq!(*default, want);
    // The v4l2 source's own mmap is not among them: no other process can map it
    assert_eq!(*default & (1 << DataType::MemId.as_raw()), 0);
}

#[test]
fn the_exact_format_reads_back_as_the_mode_chosen() {
    let m = mode(VideoFormat::YUY2, 640, 360, 30);
    let bytes = exact_format(m).unwrap();
    assert_eq!(listed(pod(&bytes)), Listed::Modes(vec![m]));
    assert_eq!(
        negotiated(pod(&bytes)),
        Some(Format {
            width: 640,
            height: 360,
            pictures: Some(Pictures::Raw(CameraPixels::Yuyv)),
            full_range: false,
        })
    );
    let m = mode(VideoFormat::NV12, 1280, 720, 10);
    assert_eq!(
        listed(pod(&exact_format(m).unwrap())),
        Listed::Modes(vec![m])
    );
}

#[test]
fn a_listed_entry_says_whether_we_read_it() {
    let raw = entry(MediaSubtype::Raw, VideoFormat::YUY2, vec![]);
    assert_eq!(
        listed(pod(&raw)),
        Listed::Modes(vec![mode(VideoFormat::YUY2, 640, 480, 30)])
    );
    // The v4l2 source lists each raw size twice, once with a DMA-BUF modifier: the same mode
    let with_modifier = entry(
        MediaSubtype::Raw,
        VideoFormat::YUY2,
        vec![spa::pod::property!(
            FormatProperties::VideoModifier,
            Long,
            0
        )],
    );
    assert_eq!(
        listed(pod(&with_modifier)),
        Listed::Modes(vec![mode(VideoFormat::YUY2, 640, 480, 30)])
    );
    // Motion JPEG at one size and rate, as a USB camera lists it
    let mjpeg = NodeMode {
        layout: Layout::Jpeg,
        ..mode(VideoFormat::Unknown, 1280, 720, 30)
    };
    let bytes = exact_format(mjpeg).unwrap();
    assert_eq!(listed(pod(&bytes)), Listed::Modes(vec![mjpeg]));
    assert_eq!(
        negotiated(pod(&bytes)),
        Some(Format {
            width: 1280,
            height: 720,
            pictures: Some(Pictures::Jpeg),
            full_range: true,
        })
    );
    // An IR camera's grey: raw, but not a layout we read
    let grey = entry(MediaSubtype::Raw, VideoFormat::GRAY8, vec![]);
    assert_eq!(listed(pod(&grey)), Listed::Other);
    assert_eq!(negotiated(pod(&grey)), None);
    // A range or a choice of layouts: it may suit us, PipeWire picks
    assert_eq!(
        listed(pod(&range_format(voipc_share::camera::LEVELS[2]).unwrap())),
        Listed::Unparsed
    );
}

#[test]
fn a_camera_that_names_several_rates_for_a_size_is_read_at_each() {
    // Most webcams: one entry per size, its rates a list (the first one again as the default)
    let rate = |num| Fraction { num, denom: 1 };
    for layout in [Layout::Jpeg, Layout::Raw(VideoFormat::YUY2)] {
        let at = |num| NodeMode {
            layout,
            ..mode(VideoFormat::YUY2, 1280, 720, num)
        };
        let mut obj = object(&exact_format(at(30)).unwrap());
        let key = FormatProperties::VideoFramerate.as_raw();
        let prop = obj.properties.iter_mut().find(|p| p.key == key).unwrap();
        prop.value = Value::Choice(ChoiceValue::Fraction(Choice(
            spa::utils::ChoiceFlags::empty(),
            ChoiceEnum::Enum {
                default: rate(30),
                alternatives: vec![rate(30), rate(24), rate(5)],
            },
        )));
        let bytes = serialize(Value::Object(obj), "test").unwrap();
        assert_eq!(
            listed(pod(&bytes)),
            Listed::Modes(vec![at(30), at(24), at(5)])
        );
    }
}

#[test]
fn a_full_range_camera_is_read_as_full_range() {
    let bytes = entry(
        MediaSubtype::Raw,
        VideoFormat::NV12,
        vec![spa::pod::property!(
            FormatProperties::VideoColorRange,
            Value::Id(spa::utils::Id(spa::sys::SPA_VIDEO_COLOR_RANGE_0_255))
        )],
    );
    let f = negotiated(pod(&bytes)).unwrap();
    assert_eq!(f.pictures, Some(Pictures::Raw(CameraPixels::Nv12)));
    assert!(f.full_range);
}

#[test]
fn every_layout_we_read_has_its_converter_name() {
    for f in READ {
        assert!(pixels_of(f).is_some(), "{f:?}");
    }
    assert_eq!(pixels_of(VideoFormat::GRAY8), None);
    assert_eq!(pixels_of(VideoFormat::Unknown), None);
}
