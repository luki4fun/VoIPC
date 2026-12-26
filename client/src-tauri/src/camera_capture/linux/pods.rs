//! The SPA pods the Linux camera sends and reads: the format it asks a camera node for (the one
//! mode chosen from the node's own list, or a range when that list could not be read), the
//! Buffers param that asks for memory our process can map, and what a listed or negotiated
//! format says.

use pipewire::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::deserialize::PodDeserializer;
use spa::pod::serialize::PodSerializer;
use spa::pod::{ChoiceValue, Pod, Value};
use spa::utils::{Choice, ChoiceEnum, Fraction, Rectangle, SpaTypes};
use voipc_share::camera_send::CameraPixels;

use super::super::Want;

/// The raw layouts the camera's converter reads, in the order one is preferred when a camera
/// offers a size and rate in several (the 4:2:0 ones convert cheapest).
pub(super) const READ: [VideoFormat; 5] = [
    VideoFormat::NV12,
    VideoFormat::I420,
    VideoFormat::YUY2,
    VideoFormat::BGRx,
    VideoFormat::RGBx,
];

/// The converter's name for a raw layout we read.
pub(super) fn pixels_of(format: VideoFormat) -> Option<CameraPixels> {
    match format {
        VideoFormat::YUY2 => Some(CameraPixels::Yuyv),
        VideoFormat::NV12 => Some(CameraPixels::Nv12),
        VideoFormat::I420 => Some(CameraPixels::I420),
        VideoFormat::BGRx => Some(CameraPixels::Bgrx),
        VideoFormat::RGBx => Some(CameraPixels::Rgbx),
        _ => None,
    }
}

/// How a camera's pictures come: a raw layout we read, or Motion JPEG (`jpeg.rs`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Layout {
    Raw(VideoFormat),
    Jpeg,
}

/// One way a camera node can send: a layout we read, at a size and rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NodeMode {
    pub layout: Layout,
    pub width: u32,
    pub height: u32,
    pub rate: Fraction,
}

impl NodeMode {
    pub(super) fn fps(&self) -> f64 {
        if self.rate.denom == 0 {
            0.0
        } else {
            f64::from(self.rate.num) / f64::from(self.rate.denom)
        }
    }
}

/// What one entry of a node's `EnumFormat` list offers.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Listed {
    /// A layout we read, at one size and each of its rates.
    Modes(Vec<NodeMode>),
    /// Raw video whose layout or size is a choice rather than one value, or whose rate is a range:
    /// it may suit us, so a range is asked and PipeWire picks.
    Unparsed,
    /// Anything else: another raw layout (an IR camera's GREY), or not video.
    Other,
}

/// What one `EnumFormat` entry offers.
pub(super) fn listed(param: &Pod) -> Listed {
    let Ok((media_type, media_subtype)) = spa::param::format_utils::parse_format(param) else {
        return Listed::Other;
    };
    if media_type != MediaType::Video {
        return Listed::Other;
    }
    let jpeg = media_subtype == MediaSubtype::Mjpg;
    if !jpeg && media_subtype != MediaSubtype::Raw {
        return Listed::Other;
    }
    // Reads a JPEG entry's size and rate too: they are the same properties
    let mut info = VideoInfoRaw::new();
    if info.parse(param).is_err() {
        return if jpeg {
            Listed::Other
        } else {
            Listed::Unparsed
        };
    }
    let (format, size, rate) = (info.format(), info.size(), info.framerate());
    // A choice is skipped by the parse and reads as nothing
    let rates = match rate.denom {
        0 => rates(param),
        _ => vec![rate],
    };
    let one = size.width > 0 && size.height > 0 && !rates.is_empty();
    let layout = match (jpeg, one) {
        // An odd size, which no camera is known to send, would decode to planes padded to even
        (true, true) if size.width % 2 == 0 && size.height % 2 == 0 => Layout::Jpeg,
        (true, true) => return Listed::Other,
        (true, false) => return Listed::Other,
        (false, true) if format != VideoFormat::Unknown => Layout::Raw(format),
        (false, _) => return Listed::Unparsed,
    };
    if matches!(layout, Layout::Raw(f) if pixels_of(f).is_none()) {
        return Listed::Other;
    }
    let mode = |rate| NodeMode {
        layout,
        width: size.width,
        height: size.height,
        rate,
    };
    Listed::Modes(rates.into_iter().map(mode).collect())
}

/// The rates of an entry that names several for its size, as the v4l2 source does for most
/// webcams; none for a range of them.
fn rates(param: &Pod) -> Vec<Fraction> {
    let Ok((_, Value::Object(entry))) = PodDeserializer::deserialize_any_from(param.as_bytes())
    else {
        return Vec::new();
    };
    let key = FormatProperties::VideoFramerate.as_raw();
    match entry.properties.into_iter().find(|p| p.key == key) {
        Some(spa::pod::Property {
            value:
                Value::Choice(ChoiceValue::Fraction(Choice(_, ChoiceEnum::Enum { alternatives, .. }))),
            ..
        }) => alternatives.into_iter().filter(|r| r.denom > 0).collect(),
        _ => Vec::new(),
    }
}

/// What the stream negotiated.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Format {
    pub width: u32,
    pub height: u32,
    pub pictures: Option<Pictures>,
    pub full_range: bool,
}

/// What the stream's buffers hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pictures {
    Raw(CameraPixels),
    Jpeg,
}

/// The negotiated format, when it is video in a layout we read.
pub(super) fn negotiated(param: &Pod) -> Option<Format> {
    let (media_type, media_subtype) = spa::param::format_utils::parse_format(param).ok()?;
    let jpeg = media_subtype == MediaSubtype::Mjpg;
    if media_type != MediaType::Video || !(jpeg || media_subtype == MediaSubtype::Raw) {
        return None;
    }
    let mut info = VideoInfoRaw::new();
    info.parse(param).ok()?;
    let size = info.size();
    Some(Format {
        width: size.width,
        height: size.height,
        pictures: Some(if jpeg {
            Pictures::Jpeg
        } else {
            Pictures::Raw(pixels_of(info.format())?)
        }),
        full_range: jpeg || info.color_range() == spa::sys::SPA_VIDEO_COLOR_RANGE_0_255,
    })
}

/// The format asked of a camera whose mode was chosen from its own list: exactly that layout,
/// size and rate.
pub(super) fn exact_format(mode: NodeMode) -> Result<Vec<u8>, String> {
    let subtype = match mode.layout {
        Layout::Raw(_) => MediaSubtype::Raw,
        Layout::Jpeg => MediaSubtype::Mjpg,
    };
    let mut obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, subtype),
    );
    if let Layout::Raw(format) = mode.layout {
        obj.properties.push(spa::pod::property!(
            FormatProperties::VideoFormat,
            Id,
            format
        ));
    }
    obj.properties.extend([
        spa::pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            Rectangle {
                width: mode.width,
                height: mode.height
            }
        ),
        spa::pod::property!(FormatProperties::VideoFramerate, Fraction, mode.rate),
    ]);
    serialize(Value::Object(obj), "format")
}

/// The formats asked of a camera whose list could not be read: the raw layouts we read, at the
/// size and rate `want`ed by preference, PipeWire choosing within the range.
pub(super) fn range_format(want: Want) -> Result<Vec<u8>, String> {
    let obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::YUY2,
            VideoFormat::YUY2,
            VideoFormat::NV12,
            VideoFormat::I420,
            VideoFormat::BGRx,
            VideoFormat::RGBx
        ),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: want.width,
                height: want.height
            },
            Rectangle {
                width: 2,
                height: 2
            },
            Rectangle {
                width: 1920,
                height: 1080
            }
        ),
        spa::pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction {
                num: want.fps,
                denom: 1
            },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 60, denom: 1 }
        ),
    );
    serialize(Value::Object(obj), "format")
}

/// The memory a camera's buffers may come in: one our process can map (a DMA-BUF or a memfd),
/// or pointers into the shared pool. A camera node names none itself (the v4l2 source does
/// not), so without this the link falls to the node's own mmap, which another process cannot
/// use, and fails (`use input buffers: -22`).
pub(super) fn buffers() -> Result<Vec<u8>, String> {
    use spa::buffer::DataType;
    use spa::pod::{ChoiceValue, Object, Property, PropertyFlags};
    use spa::utils::{Choice, ChoiceEnum, ChoiceFlags};
    let types = data_types(&[DataType::DmaBuf, DataType::MemFd, DataType::MemPtr]);
    // Built by hand: the `property!` macro has no arm for a Choice of Flags of Int
    let obj = Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![Property {
            key: spa::sys::SPA_PARAM_BUFFERS_dataType,
            flags: PropertyFlags::empty(),
            value: Value::Choice(ChoiceValue::Int(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Flags {
                    default: types,
                    flags: vec![],
                },
            ))),
        }],
    };
    serialize(Value::Object(obj), "buffers")
}

/// The bit mask of `types`, as a Buffers param's `dataType` holds it.
pub(super) fn data_types(types: &[spa::buffer::DataType]) -> i32 {
    types.iter().fold(0, |mask, t| mask | (1 << t.as_raw()))
}

fn serialize(value: Value, what: &str) -> Result<Vec<u8>, String> {
    Ok(
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &value)
            .map_err(|e| format!("PipeWire {what}: {e:?}"))?
            .0
            .into_inner(),
    )
}

#[cfg(test)]
mod tests;
