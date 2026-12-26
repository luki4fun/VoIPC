//! A share's sound on Linux: what this computer plays, read from the default output's monitor on
//! the session's own PipeWire, for as long as the sharer has it switched on.
//!
//! Not on the portal's connection, which the picture comes through: the portal lets a client see
//! only the node it cast, so a link from the output's monitor is refused, no format ever arrives
//! and the share went out silent (WirePlumber before 0.5.15 and from 0.5.20 on).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire::stream::StreamState;
use tracing::{info, warn};

use super::AudioProcessor;

/// How long PipeWire may take to say in which format the sound comes. It answers in
/// milliseconds when it links the stream at all.
const FORMAT_WAIT: Duration = Duration::from_secs(3);

/// The sound of one capture. Belongs to the thread that runs the capture's PipeWire loop.
pub(super) struct ShareSound {
    context: pipewire::context::ContextRc,
    /// Where the sound is asked for when the session's PipeWire cannot be reached (a sandbox)
    fallback: Option<pipewire::core::CoreRc>,
    processor: Rc<RefCell<AudioProcessor>>,
    open: Option<Open>,
}

/// The stream while the sound is on; dropping it closes it (the listener before its stream).
struct Open {
    _listener: pipewire::stream::StreamListener<Rc<RefCell<AudioProcessor>>>,
    _stream: pipewire::stream::StreamRc,
    since: Instant,
    /// A format came: the stream is linked to an output
    heard: Rc<Cell<bool>>,
    /// What PipeWire said went wrong
    trouble: Rc<RefCell<Option<String>>>,
}

impl ShareSound {
    pub(super) fn new(
        context: pipewire::context::ContextRc,
        fallback: Option<pipewire::core::CoreRc>,
        processor: AudioProcessor,
    ) -> Self {
        Self {
            context,
            fallback,
            processor: Rc::new(RefCell::new(processor)),
            open: None,
        }
    }

    /// One turn of the capture's loop: the stream opened or closed as the sharer has it, and the
    /// sound's clock ticked. Err when the sound is on and does not come: it is closed then.
    pub(super) fn turn(&mut self, now: Instant) -> Result<(), String> {
        let on = self
            .processor
            .borrow()
            .audio_enabled
            .load(std::sync::atomic::Ordering::Relaxed);
        if !on {
            self.close();
            return Ok(());
        }
        if self.open.is_none() {
            self.open = Some(self.start(now)?);
        }
        let failed = self.open.as_ref().and_then(|open| {
            let trouble = open.trouble.borrow();
            not_coming(trouble.as_deref(), open.heard.get(), now - open.since)
        });
        if let Some(why) = failed {
            self.close();
            return Err(why);
        }
        // The monitor runs through silence, so this owes nothing while it is linked; if
        // its link goes, the share's sound keeps its clock (row 5.2)
        self.processor.borrow_mut().tick(now);
        Ok(())
    }

    fn close(&mut self) {
        if self.open.take().is_some() {
            let mut processor = self.processor.borrow_mut();
            processor.encoder = None;
            processor.accumulator.clear();
        }
    }

    fn start(&self, now: Instant) -> Result<Open, String> {
        let core = match (self.context.connect_rc(None), &self.fallback) {
            (Ok(core), _) => core,
            (Err(e), Some(portal)) => {
                warn!(
                    "share sound: the session's PipeWire did not connect ({e}), using the portal's"
                );
                portal.clone()
            }
            (Err(e), None) => return Err(format!("PipeWire: {e}")),
        };
        let props = {
            use pipewire::properties::properties;
            properties! {
                *pipewire::keys::MEDIA_TYPE => "Audio",
                *pipewire::keys::MEDIA_CATEGORY => "Capture",
                *pipewire::keys::MEDIA_ROLE => "Screen",
                "stream.capture.sink" => "true",
            }
        };
        let stream = pipewire::stream::StreamRc::new(core, "voipc-screenshare-audio", props)
            .map_err(|e| format!("Audio StreamRc::new: {e}"))?;
        let heard = Rc::new(Cell::new(false));
        let trouble: Rc<RefCell<Option<String>>> = Rc::default();
        let listener = stream
            .add_local_listener_with_user_data(self.processor.clone())
            .state_changed({
                let trouble = trouble.clone();
                move |_stream, _processor, old, new| {
                    if let StreamState::Error(e) = &new {
                        *trouble.borrow_mut() = Some(e.clone());
                    } else if new == StreamState::Unconnected && old != StreamState::Unconnected {
                        *trouble.borrow_mut() = Some("PipeWire closed the stream".into());
                    }
                }
            })
            .param_changed({
                let (heard, trouble) = (heard.clone(), trouble.clone());
                move |_stream, processor, id, param| {
                    let Some(param) = param else { return };
                    if id != pipewire::spa::param::ParamType::Format.as_raw() {
                        return;
                    }
                    let Some((rate, channels, layout)) = parse_audio_format(param) else {
                        return;
                    };
                    let mut state = processor.borrow_mut();
                    state.sample_rate = rate;
                    state.channels = channels;
                    // The sink's own order (an ALSA 5.1 sink: FL FR RL RR FC LFE)
                    state.weights = super::downmix::side_weights(&layout);
                    let out = state.out_channels;
                    match super::sound_encoder(out) {
                        Ok(encoder) => {
                            state.encoder = Some(encoder);
                            heard.set(true);
                            info!(
                                "PipeWire audio negotiated: {rate}Hz {channels}ch -> Opus {} 48kHz",
                                if out == 2 { "stereo" } else { "mono" }
                            );
                        }
                        Err(e) => *trouble.borrow_mut() = Some(format!("Opus encoder: {e}")),
                    }
                }
            })
            .process(|stream, processor| {
                let Some(mut buf) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(data) = buf.datas_mut().first_mut() else {
                    return;
                };
                let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
                let Some(raw) = data.data() else { return };
                if size == 0 || offset + size > raw.len() {
                    return;
                }
                if let Ok(mut state) = processor.try_borrow_mut() {
                    state.process(&raw[offset..offset + size]);
                }
            })
            .register()
            .map_err(|e| format!("Audio stream listener: {e}"))?;

        let format = build_audio_format_pod()?;
        let format = pipewire::spa::pod::Pod::from_bytes(&format)
            .ok_or("Failed to parse serialized audio format pod")?;
        stream
            .connect(
                pipewire::spa::utils::Direction::Input,
                None,
                pipewire::stream::StreamFlags::AUTOCONNECT
                    | pipewire::stream::StreamFlags::MAP_BUFFERS,
                &mut [format],
            )
            .map_err(|e| format!("Audio stream connect: {e}"))?;
        info!("PipeWire audio stream started (default sink monitor)");
        Ok(Open {
            _listener: listener,
            _stream: stream,
            since: now,
            heard,
            trouble,
        })
    }
}

/// Why the sound does not come, once that is sure: PipeWire said so, or it named no format in
/// `FORMAT_WAIT` (what a refused link looks like from here).
fn not_coming(trouble: Option<&str>, heard: bool, waited: Duration) -> Option<String> {
    if let Some(why) = trouble {
        return Some(why.into());
    }
    (!heard && waited >= FORMAT_WAIT)
        .then(|| "PipeWire linked no output to the share's sound".into())
}

fn build_audio_format_pod() -> Result<Vec<u8>, String> {
    use pipewire::spa;
    use pipewire::spa::pod::serialize::PodSerializer;

    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);

    let obj = pipewire::spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: audio_info.into(),
    };

    Ok(PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("Failed to serialize SPA audio format pod: {e:?}"))?
    .0
    .into_inner())
}

/// The negotiated rate, channel count and the speaker each channel plays on.
fn parse_audio_format(
    param: &pipewire::spa::pod::Pod,
) -> Option<(u32, u32, Vec<super::downmix::Speaker>)> {
    use pipewire::spa::param::audio::AudioInfoRaw;
    use pipewire::spa::param::format_utils;

    let (media_type, media_subtype) = format_utils::parse_format(param).ok()?;

    if media_type != pipewire::spa::param::format::MediaType::Audio
        || media_subtype != pipewire::spa::param::format::MediaSubtype::Raw
    {
        return None;
    }

    let mut audio_info = AudioInfoRaw::new();
    audio_info.parse(param).ok()?;

    let rate = audio_info.rate();
    let channels = audio_info.channels();

    if rate == 0 || channels == 0 {
        return None;
    }
    let layout = audio_info
        .position()
        .iter()
        .take(channels as usize)
        .map(|&p| super::downmix::speaker_of_spa(p))
        .collect();

    Some((rate, channels, layout))
}

#[cfg(test)]
mod tests;
