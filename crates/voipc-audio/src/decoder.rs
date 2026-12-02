use std::ptr::{self, NonNull};

use anyhow::Result;
use audiopus::error::try_map_opus_error;
use audiopus::ffi;
use audiopus::packet::Packet;
use audiopus::{Channels, ErrorCode, MutSignals, SampleRate};
use voipc_protocol::voice::OPUS_FRAME_SIZE;

/// The decoder's complexity (`OPUS_SET_COMPLEXITY`), a choice of how lost
/// frames are concealed. Nothing else about decoding depends on it.
///
/// - 0, libopus' default: the classic concealment, which extrapolates the
///   last frame and fades it out.
/// - 5 to 10: deep PLC as well (libopus 1.5 and newer, built in here: see
///   [`crate::libopus`]): a small neural network that goes on talking
///   through a loss, for up to about 100 ms. It costs CPU only while frames
///   are being concealed. 6 and up would add LACE/NoLACE, which this build
///   leaves out; FA-3 measured them taking 0.03 PESQ off clean speech.
///
/// It stays 0 for now. T3.1 (1.15.0) measured 5 on the voice bench, paired
/// over three seed sets: on bursty loss it wins clearly (dropouts down by a
/// fifth to a half, PESQ up 0.02 to 0.13), on clean links it costs at most
/// 0.006 PESQ, but on the Wi-Fi jitter profile one seed set lost 0.15 PESQ
/// and the loss profiles gained a loud click here and there where speech
/// resumes after a concealment. Turn it on together with the jitter work
/// (T1) and DRED (T3.3), once that transition has been listened to.
///
/// One exception comes from libopus itself, kept on purpose: once a decoder
/// has rebuilt a frame from DRED, it conceals SILK's band with the neural PLC
/// at any complexity (silk/PLC.c: `enable_deep_plc || fec_fill_pos != 0`),
/// until the next DRED rebuild or a reset, so for the rest of that lane's
/// life. Review F3 (1.15.0) measured resetting it, paired over three seed
/// sets with DRED on: at every drained end and rebuffer it cost 0.012 PESQ
/// and 31 ms of dropouts a minute on a link with stalls and bursts (bench net
/// `wifige5`, "--" on 3 of 13 rows), and 10 s after the last rebuild still
/// 0.002 on one that calms down after 20 s (`wificalm`), "++" nowhere. The
/// neural PLC there conceals the stalls better than the classic one.
pub const DECODER_COMPLEXITY: i32 = 0;

/// libopus' DRED decoding (1.5 and newer, built in here: see
/// [`crate::libopus`]), which audiopus does not bind. Declared as opus.h has
/// them; the pinned static libopus provides them.
mod dred_ffi {
    use std::os::raw::c_int;

    /// The neural decoder that turns a packet's DRED data into features.
    #[repr(C)]
    pub struct OpusDREDDecoder {
        _opaque: [u8; 0],
    }
    /// The features of one packet's DRED data.
    #[repr(C)]
    pub struct OpusDRED {
        _opaque: [u8; 0],
    }

    extern "C" {
        pub fn opus_dred_decoder_create(error: *mut c_int) -> *mut OpusDREDDecoder;
        pub fn opus_dred_decoder_destroy(dec: *mut OpusDREDDecoder);
        pub fn opus_dred_alloc(error: *mut c_int) -> *mut OpusDRED;
        pub fn opus_dred_free(dred: *mut OpusDRED);
        pub fn opus_dred_parse(
            dred_dec: *mut OpusDREDDecoder,
            dred: *mut OpusDRED,
            data: *const u8,
            len: i32,
            max_dred_samples: i32,
            sampling_rate: i32,
            dred_end: *mut c_int,
            defer_processing: c_int,
        ) -> c_int;
        pub fn opus_decoder_dred_decode_float(
            st: *mut super::ffi::OpusDecoder,
            dred: *const OpusDRED,
            dred_offset: i32,
            pcm: *mut f32,
            frame_size: i32,
        ) -> c_int;
    }
}

/// One lane's DRED state: made on the first lost frame that looks for it
/// (most lanes never lose a packet), then kept.
struct Dred {
    dec: NonNull<dred_ffi::OpusDREDDecoder>,
    data: NonNull<dred_ffi::OpusDRED>,
    /// `data` holds a parse whose reach is this many samples (0: none).
    reach: i32,
}

impl Dred {
    fn new() -> Result<Self> {
        let mut code = ffi::OPUS_OK;
        // SAFETY: `code` outlives the call; a null return is handled below.
        let dec = NonNull::new(unsafe { dred_ffi::opus_dred_decoder_create(&mut code) });
        let Some(dec) = dec.filter(|_| code == ffi::OPUS_OK) else {
            if let Some(dec) = dec {
                // SAFETY: created just above and not used anywhere else
                unsafe { dred_ffi::opus_dred_decoder_destroy(dec.as_ptr()) };
            }
            return Err(audiopus::Error::from(ErrorCode::from(code)).into());
        };
        // SAFETY: as above
        let data = NonNull::new(unsafe { dred_ffi::opus_dred_alloc(&mut code) });
        let Some(data) = data.filter(|_| code == ffi::OPUS_OK) else {
            // SAFETY: created above, not used anywhere else; `data` likewise
            unsafe {
                dred_ffi::opus_dred_decoder_destroy(dec.as_ptr());
                if let Some(data) = data {
                    dred_ffi::opus_dred_free(data.as_ptr());
                }
            }
            return Err(audiopus::Error::from(ErrorCode::from(code)).into());
        };
        Ok(Self {
            dec,
            data,
            reach: 0,
        })
    }
}

impl Drop for Dred {
    fn drop(&mut self) {
        // SAFETY: made by opus_dred_alloc / opus_dred_decoder_create and
        // freed only here
        unsafe {
            dred_ffi::opus_dred_free(self.data.as_ptr());
            dred_ffi::opus_dred_decoder_destroy(self.dec.as_ptr());
        }
    }
}

/// Wraps the Opus decoder. One decoder instance per remote user.
///
/// It holds libopus' decoder itself rather than audiopus' wrapper, which has
/// no way to set the decoder's complexity and none for DRED. The calls are
/// the ones audiopus 0.3 makes, with the same checks and errors.
pub struct Decoder {
    st: NonNull<ffi::OpusDecoder>,
    dred: Option<Dred>,
}

// SAFETY: an OpusDecoder (and the DRED decoder and data beside it) is plain
// heap state with no tie to the thread that made it, and every use goes
// through `&mut self`, so moving it is sound (as audiopus' own decoder
// declares).
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self> {
        Self::with_complexity(DECODER_COMPLEXITY)
    }

    /// A decoder with another complexity than [`DECODER_COMPLEXITY`].
    pub fn with_complexity(complexity: i32) -> Result<Self> {
        let mut code = ffi::OPUS_OK;
        // SAFETY: 48 kHz mono is a valid configuration; `code` outlives the call.
        let st = unsafe {
            ffi::opus_decoder_create(SampleRate::Hz48000 as i32, Channels::Mono as i32, &mut code)
        };
        let st = match NonNull::new(st) {
            Some(st) if code == ffi::OPUS_OK => st,
            Some(st) => {
                // SAFETY: created just above and not used anywhere else
                unsafe { ffi::opus_decoder_destroy(st.as_ptr()) };
                return Err(audiopus::Error::from(ErrorCode::from(code)).into());
            }
            None => return Err(audiopus::Error::from(ErrorCode::from(code)).into()),
        };
        let decoder = Self { st, dred: None };
        if complexity != 0 {
            // SAFETY: a live decoder; OPUS_SET_COMPLEXITY takes one opus_int32.
            try_map_opus_error(unsafe {
                ffi::opus_decoder_ctl(
                    decoder.st.as_ptr(),
                    ffi::OPUS_SET_COMPLEXITY_REQUEST,
                    complexity as ffi::opus_int32,
                )
            })?;
        }
        Ok(decoder)
    }

    fn decode_inner(&mut self, opus_data: Option<&[u8]>, fec: bool) -> Result<Vec<f32>> {
        let mut output = vec![0.0f32; OPUS_FRAME_SIZE];
        let packet = opus_data.map(Packet::try_from).transpose()?;
        let (data, len) = match &packet {
            Some(p) => (p.as_ptr(), p.i32_len()),
            None => (ptr::null(), 0),
        };
        let samples = {
            let mut signals = MutSignals::try_from(&mut output)?;
            // SAFETY: a live decoder; `data` is `len` readable bytes or null
            // with 0 (a loss); `signals` has room for the frame size passed
            // (mono, so one sample per frame position).
            try_map_opus_error(unsafe {
                ffi::opus_decode_float(
                    self.st.as_ptr(),
                    data,
                    len,
                    signals.as_mut_ptr(),
                    signals.i32_len(),
                    fec as i32,
                )
            })?
        };
        output.truncate(samples as usize);
        Ok(output)
    }

    /// Decode an Opus packet into PCM f32 samples.
    ///
    /// Returns exactly `OPUS_FRAME_SIZE` (960) samples.
    pub fn decode(&mut self, opus_data: &[u8]) -> Result<Vec<f32>> {
        self.decode_inner(Some(opus_data), false)
    }

    /// Recover a lost frame from the in-band FEC data carried by the
    /// packet that follows it. Falls back to PLC quality if the packet
    /// carries no FEC. The packet must still be decoded normally afterwards
    /// for its own frame.
    pub fn decode_fec(&mut self, next_opus_data: &[u8]) -> Result<Vec<f32>> {
        self.decode_inner(Some(next_opus_data), true)
    }

    /// Decode a lost packet (packet loss concealment).
    ///
    /// Opus will generate comfort noise / interpolation.
    pub fn decode_lost(&mut self) -> Result<Vec<f32>> {
        self.decode_inner(None, false)
    }

    /// Read the DRED (deep redundancy) a packet carries, as far as
    /// `want` samples (48 kHz) before the packet's own audio. Returns how far
    /// back what it read reaches, in samples (at least `want` when the packet
    /// carries that much): 0 when the packet carries none (a sender without
    /// DRED, the browser's, or libopus before 1.5). Its features are kept
    /// for [`Decoder::decode_dred`] until the next parse.
    ///
    /// This runs DRED's neural decoder (the expensive half), so it is meant
    /// once per packet a run of lost frames is rebuilt from.
    pub fn dred_parse(&mut self, packet: &[u8], want: i32) -> Result<i32> {
        // libopus reads whole 40 ms blocks from DRED's start, which sits a
        // little behind the packet's: asking for exactly `want` can end
        // short of it, two frames more never does
        let max_samples = want.saturating_add(2 * OPUS_FRAME_SIZE as i32);
        if self.dred.is_none() {
            self.dred = Some(Dred::new()?);
        }
        let dred = self.dred.as_mut().expect("made above");
        dred.reach = 0;
        let len = i32::try_from(packet.len())?;
        let mut end = 0;
        // SAFETY: live DRED decoder and data; `packet` is `len` readable
        // bytes; `end` outlives the call. Processing is not deferred.
        let reach = try_map_opus_error(unsafe {
            dred_ffi::opus_dred_parse(
                dred.dec.as_ptr(),
                dred.data.as_ptr(),
                packet.as_ptr(),
                len,
                max_samples,
                SampleRate::Hz48000 as i32,
                &mut end,
                0,
            )
        })?;
        dred.reach = reach.max(0);
        Ok(dred.reach)
    }

    /// Rebuild the frame that starts `offset` samples before the start of
    /// the packet last given to [`Decoder::dred_parse`] (the frame just before
    /// it: `OPUS_FRAME_SIZE`; the one before that: twice that) from that
    /// packet's DRED.
    /// `offset` must be within the reach the parse returned. The decoder
    /// goes on from the rebuilt frame as from a concealed one.
    pub fn decode_dred(&mut self, offset: i32) -> Result<Vec<f32>> {
        let reach = self.dred.as_ref().map_or(0, |d| d.reach);
        if offset <= 0 || offset > reach {
            anyhow::bail!("no DRED reaches {offset} samples back (reach {reach})");
        }
        let dred = self.dred.as_ref().expect("reach > 0");
        let mut output = vec![0.0f32; OPUS_FRAME_SIZE];
        // SAFETY: a live decoder and a DRED parsed into `dred.data`; `output`
        // has room for the OPUS_FRAME_SIZE samples asked for (mono).
        let samples = try_map_opus_error(unsafe {
            dred_ffi::opus_decoder_dred_decode_float(
                self.st.as_ptr(),
                dred.data.as_ptr(),
                offset,
                output.as_mut_ptr(),
                OPUS_FRAME_SIZE as i32,
            )
        })?;
        output.truncate(samples as usize);
        Ok(output)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create and destroyed only here
        unsafe { ffi::opus_decoder_destroy(self.st.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{Encoder, Protection};

    /// A voice whose pitch glides between 80 and 160 Hz, with a syllable
    /// envelope: what a concealment cannot simply extrapolate over 60 ms.
    fn talk(frames: usize) -> Vec<Vec<f32>> {
        let mut t = 0usize;
        (0..frames)
            .map(|_| {
                (0..OPUS_FRAME_SIZE)
                    .map(|_| {
                        t += 1;
                        let s = t as f32 / 48_000.0;
                        let phase = std::f32::consts::TAU
                            * (120.0 * s
                                - 40.0 / (std::f32::consts::TAU * 1.5)
                                    * (std::f32::consts::TAU * 1.5 * s).cos());
                        let env = 0.55 + 0.45 * (std::f32::consts::TAU * 3.0 * s).sin();
                        0.25 * env
                            * (phase.sin() + 0.5 * (2.0 * phase).sin() + 0.3 * (3.0 * phase).sin())
                    })
                    .collect()
            })
            .collect()
    }

    fn snr_db(reference: &[f32], got: &[f32]) -> f64 {
        let (mut sig, mut err) = (0.0f64, 0.0f64);
        for (r, g) in reference.iter().zip(got) {
            sig += (*r as f64).powi(2);
            err += (*r as f64 - *g as f64).powi(2);
        }
        10.0 * (sig / err.max(1e-12)).log10()
    }

    /// A run of three lost frames: the first packet after it rebuilds the
    /// two older ones from its DRED (and the newest from its in-band FEC),
    /// far closer to what was sent than the concealment's guess.
    #[test]
    fn dred_rebuilds_a_run_of_lost_frames() {
        let mut enc = Encoder::new().unwrap();
        enc.set_protection(Protection::Dred).unwrap();
        let packets: Vec<_> = talk(80).iter().map(|f| enc.encode(f).unwrap()).collect();
        // DRED's reach varies from packet to packet (in a constant-size
        // packet it gets what the main codec leaves): the run ends where the
        // packet after it reaches all the way back
        let mut probe = Decoder::new().unwrap();
        let after = (40..80)
            .find(|&i| probe.dred_parse(&packets[i], 3 * 960).unwrap() >= 3 * 960)
            .expect("a packet whose DRED reaches 60 ms back");
        let lost = after - 3..after;
        let mut all = Decoder::new().unwrap();
        let mut dred = Decoder::new().unwrap();
        let mut plc = Decoder::new().unwrap();
        let (mut want, mut got_dred, mut got_plc) = (Vec::new(), Vec::new(), Vec::new());
        for (i, p) in packets.iter().enumerate() {
            let full = all.decode(p).unwrap();
            if lost.contains(&i) {
                want.extend_from_slice(&full);
                let back = (after - i) as i32;
                if back >= 2 {
                    if i == lost.start {
                        let reach = dred.dred_parse(&packets[after], back * 960).unwrap();
                        assert!(reach >= back * 960, "reach {reach}");
                    }
                    got_dred.extend(dred.decode_dred(back * 960).unwrap());
                } else {
                    got_dred.extend(dred.decode_fec(&packets[after]).unwrap());
                }
                got_plc.extend(plc.decode_lost().unwrap());
                continue;
            }
            dred.decode(p).unwrap();
            plc.decode(p).unwrap();
        }
        // Lined up with the full decode: same codec delay on every path
        let (d, c) = (snr_db(&want, &got_dred), snr_db(&want, &got_plc));
        assert!(d > c + 3.0, "DRED {d:.1} dB against concealment {c:.1} dB");
    }

    /// The default step carries no DRED: nothing to parse, nothing to rebuild.
    #[test]
    fn a_packet_without_dred_reaches_nowhere() {
        let mut enc = Encoder::new().unwrap();
        let packets: Vec<_> = talk(10).iter().map(|f| enc.encode(f).unwrap()).collect();
        let mut dec = Decoder::new().unwrap();
        assert_eq!(dec.dred_parse(&packets[9], 4 * 960).unwrap(), 0);
        assert!(dec.decode_dred(960).is_err());
    }
}
