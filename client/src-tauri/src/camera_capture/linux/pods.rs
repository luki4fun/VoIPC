//! The SPA pods the Linux camera sends and reads: the format it asks a camera node for (the one
//! mode chosen from the node's own list, or a range when that list could not be read), the
//! Buffers param that asks for memory our process can map, and what a listed or negotiated
//! format says.

use pipewire::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::serialize::PodSerializer;
use spa::pod::{Pod, Value};
use spa::utils::{Fraction, Rectangle, SpaTypes};
use voipc_share::camera_send::CameraPixels;

use super::super::{WANT_FPS, WANT_HEIGHT, WANT_WIDTH};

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

/// One way a camera node can send: a raw layout we read, at a size and rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RawMode {
    pub format: VideoFormat,
    pub width: u32,
    pub height: u32,
    pub rate: Fraction,
}

impl RawMode {
    pub(super) fn fps(&self) -> f64 {
        if self.rate.denom == 0 {
            0.0
        } else {
            f64::from(self.rate.num) / f64::from(self.rate.denom)
        }
    }
}

/// What one entry of a node's `EnumFormat` list offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Listed {
    /// A raw layout we read, at one size and rate.
    Raw(RawMode),
    /// Motion JPEG, which the Linux capture does not decode (yet).
    Mjpeg,
    /// Raw video whose layout, size or rate is a choice (a range or a step) rather than one
    /// value: it may suit us, so a range is asked and PipeWire picks.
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
    if media_subtype == MediaSubtype::Mjpg {
        return Listed::Mjpeg;
    }
    if media_subtype != MediaSubtype::Raw {
        return Listed::Other;
    }
    let mut info = VideoInfoRaw::new();
    if info.parse(param).is_err() {
        return Listed::Unparsed;
    }
    let (format, size, rate) = (info.format(), info.size(), info.framerate());
    // A choice is skipped by the parse and reads as nothing
    if format == VideoFormat::Unknown || size.width == 0 || size.height == 0 || rate.denom == 0 {
        return Listed::Unparsed;
    }
    if pixels_of(format).is_none() {
        return Listed::Other;
    }
    Listed::Raw(RawMode {
        format,
        width: size.width,
        height: size.height,
        rate,
    })
}

/// What the stream negotiated.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Format {
    pub width: u32,
    pub height: u32,
    pub pixels: Option<CameraPixels>,
    pub full_range: bool,
}

/// The negotiated format, when it is raw video in a layout we read.
pub(super) fn negotiated(param: &Pod) -> Option<Format> {
    let (media_type, media_subtype) = spa::param::format_utils::parse_format(param).ok()?;
    if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
        return None;
    }
    let mut info = VideoInfoRaw::new();
    info.parse(param).ok()?;
    let size = info.size();
    Some(Format {
        width: size.width,
        height: size.height,
        pixels: Some(pixels_of(info.format())?),
        full_range: info.color_range() == spa::sys::SPA_VIDEO_COLOR_RANGE_0_255,
    })
}

/// The format asked of a camera whose mode was chosen from its own list: exactly that layout,
/// size and rate.
pub(super) fn exact_format(mode: RawMode) -> Result<Vec<u8>, String> {
    let obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(FormatProperties::VideoFormat, Id, mode.format),
        spa::pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            Rectangle {
                width: mode.width,
                height: mode.height
            }
        ),
        spa::pod::property!(FormatProperties::VideoFramerate, Fraction, mode.rate),
    );
    serialize(Value::Object(obj), "format")
}

/// The formats asked of a camera whose list could not be read: the raw layouts we read, at the
/// top rung's size and rate by preference, PipeWire choosing within the range.
pub(super) fn range_format() -> Result<Vec<u8>, String> {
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
                width: WANT_WIDTH,
                height: WANT_HEIGHT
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
                num: WANT_FPS,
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
