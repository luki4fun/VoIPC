//! A webcam of ours on the session's PipeWire, for tests: it lists what a common USB camera does,
//! MJPEG and raw sizes with several rates each, and sends the one that is negotiated.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pipewire::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;
use spa::pod::serialize::PodSerializer;
use spa::pod::{ChoiceValue, Object, Pod, Value};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Rectangle, SpaTypes};

use super::super::pods;

pub(super) const NAME: &str = "voipc-test-webcam";

/// The camera while it is plugged in; dropping it unplugs it.
pub(super) struct Webcam {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Webcam {
    pub(super) fn plug_in() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let stop = stop.clone();
            move || run(&stop)
        });
        // The session manager takes it in
        std::thread::sleep(Duration::from_millis(500));
        Webcam {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Webcam {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
    }
}

/// One size as the v4l2 source lists it: every rate in one entry.
fn entry(raw: bool, width: u32, height: u32, rates: &[u32]) -> Vec<u8> {
    let rate = |num: &u32| Fraction {
        num: *num,
        denom: 1,
    };
    let subtype = if raw {
        MediaSubtype::Raw
    } else {
        MediaSubtype::Mjpg
    };
    let mut obj = spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, subtype),
    );
    if raw {
        obj.properties.push(spa::pod::property!(
            FormatProperties::VideoFormat,
            Id,
            VideoFormat::YUY2
        ));
    }
    obj.properties.push(spa::pod::property!(
        FormatProperties::VideoSize,
        Rectangle,
        Rectangle { width, height }
    ));
    obj.properties.push(spa::pod::Property::new(
        FormatProperties::VideoFramerate.as_raw(),
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Enum {
                default: rate(&rates[0]),
                alternatives: rates.iter().map(rate).collect(),
            },
        ))),
    ));
    bytes(obj)
}

fn bytes(obj: Object) -> Vec<u8> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .unwrap()
        .0
        .into_inner()
}

/// The memory its pictures go into: the largest raw one fits.
fn buffers() -> Vec<u8> {
    let int = |key, v| spa::pod::Property::new(key, Value::Int(v));
    bytes(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            int(spa::sys::SPA_PARAM_BUFFERS_buffers, 4),
            int(spa::sys::SPA_PARAM_BUFFERS_blocks, 1),
            int(spa::sys::SPA_PARAM_BUFFERS_size, 1280 * 720 * 2),
            int(spa::sys::SPA_PARAM_BUFFERS_stride, 0),
        ],
    })
}

/// A picture's bytes, and its stride.
type Picture = (Vec<u8>, i32);

/// The camera's one picture at this format.
fn picture(f: pods::Format) -> Picture {
    let (w, h) = (f.width as usize, f.height as usize);
    if f.pictures != Some(pods::Pictures::Jpeg) {
        return (vec![0x80; 2 * w * h], 2 * f.width as i32);
    }
    let grey = vec![0x80u8; 4 * w * h];
    let image = turbojpeg::Image {
        pixels: grey.as_slice(),
        width: w,
        pitch: 4 * w,
        height: h,
        format: turbojpeg::PixelFormat::RGBX,
    };
    let jpeg = turbojpeg::compress(image, 80, turbojpeg::Subsamp::Sub2x1).unwrap();
    (jpeg.to_vec(), 0)
}

fn run(stop: &AtomicBool) {
    pipewire::init();
    let mainloop = pipewire::main_loop::MainLoopRc::new(None).unwrap();
    let context = pipewire::context::ContextRc::new(&mainloop, None).unwrap();
    let core = context.connect_rc(None).unwrap();
    let props = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_CLASS => "Video/Source",
        *pipewire::keys::MEDIA_ROLE => "Camera",
        *pipewire::keys::NODE_NAME => NAME,
        *pipewire::keys::NODE_DESCRIPTION => "VoIPC test webcam",
    };
    let stream = pipewire::stream::StreamRc::new(core, NAME, props).unwrap();
    let sends: Rc<Cell<Option<&'static Picture>>> = Rc::default();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .param_changed({
            let sends = sends.clone();
            move |stream, (), id, param| {
                let Some(param) = param.filter(|_| id == spa::param::ParamType::Format.as_raw())
                else {
                    return;
                };
                let format = pods::negotiated(param).expect("one of ours");
                eprintln!("webcam: sends {format:?}");
                sends.set(Some(Box::leak(Box::new(picture(format)))));
                let buffers = buffers();
                stream
                    .update_params(&mut [Pod::from_bytes(&buffers).unwrap()])
                    .unwrap();
            }
        })
        .process(move |stream, ()| {
            let (Some(mut buf), Some((picture, stride))) = (stream.dequeue_buffer(), sends.get())
            else {
                return;
            };
            let data = &mut buf.datas_mut()[0];
            if let Some(to) = data.data() {
                to[..picture.len()].copy_from_slice(picture);
            }
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = *stride;
            *chunk.size_mut() = picture.len() as u32;
        })
        .register()
        .unwrap();
    // Raw is fluid only when small, as on USB 2
    let listed = [
        entry(false, 1280, 720, &[30, 24, 15]),
        entry(false, 640, 360, &[30, 24, 15]),
        entry(true, 1280, 720, &[10, 5]),
        entry(true, 640, 360, &[30, 24, 15]),
    ];
    let mut params: Vec<&Pod> = listed.iter().map(|b| Pod::from_bytes(b).unwrap()).collect();
    stream
        .connect(
            Direction::Output,
            None,
            pipewire::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .unwrap();
    while !stop.load(Ordering::Relaxed) {
        mainloop
            .loop_()
            .iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
    }
}
