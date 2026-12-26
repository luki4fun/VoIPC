// Mixer worklet: the playback half of the voice pipeline, a port of the native
// voice mixer (client/src-tauri/src/network.rs voice_mixer_task) and the
// per-source jitter buffer (l4f-audio/src/jitter.rs).
//
// The main thread posts each Opus packet with its sequence number; this
// worklet keeps one JitterBuffer per source and decodes each packet the moment
// it plays, in order, with the wasm Opus decoder (crates/voipc-opus-wasm). A
// lost frame is rebuilt from the next packet's in-band FEC or concealed, as
// the native mixer does (H3-05). Until that decoder is ready, or where it
// cannot run, the main thread decodes with WebCodecs and posts PCM instead,
// and a lost frame is 20 ms of silence, faded so its edges do not click.
// It pulls one 20 ms frame per source on the audio clock, sums them with
// per-user gain, limits, and honors deafen.

// @ts-nocheck — AudioWorkletGlobalScope (currentTime, registerProcessor,
// AudioWorkletProcessor) is not in the DOM lib, and this file only became
// visible to tsc when audio.ts started importing its pure functions. The DSP
// here is covered by client/src/lib/audio-fx.test.ts and the jitter buffer by
// client/src/lib/jitter-buffer.test.ts instead.

// Importable off the audio thread — the sender chain in audio.ts and the Node
// tests both pull the pure functions out of this file, so there is exactly one
// JS copy of the DSP. These three globals only exist inside an
// AudioWorkletGlobalScope, and `??=` never assigns when we really are in one.
globalThis.AudioWorkletProcessor ??= class {};
globalThis.registerProcessor ??= () => {};
globalThis.currentTime ??= 0;

const FRAME = 960;
export const LOST = Symbol("lost");
/** The largest Opus packet the decoder takes (voipc-opus-wasm MAX_PACKET). */
const OPUS_MAX_PACKET = 1275;
/** voipc-opus-wasm `opus_decode` modes. */
const OPUS_PACKET = 0;
const OPUS_FEC = 1;
const OPUS_CONCEAL = 2;
/**
 * The loudest a decoded sample gets, twice full scale. Our senders hold what they encode to full
 * scale, and Opus overshoots that to about twice at most on real sound, so a real voice is left
 * alone. A packet somebody made by hand can say a million times more, and the limiter then turns
 * the whole call down for it (l4f-audio `decoder::MAX_SAMPLE`).
 */
const MAX_SAMPLE = 2;

/** Keep a decoded frame within MAX_SAMPLE; what is no number is silence. */
function bound(pcm) {
  for (let i = 0; i < pcm.length; i++) {
    const s = pcm[i];
    if (!Number.isFinite(s)) pcm[i] = 0;
    else if (s > MAX_SAMPLE) pcm[i] = MAX_SAMPLE;
    else if (s < -MAX_SAMPLE) pcm[i] = -MAX_SAMPLE;
  }
  return pcm;
}

// ── The effect chain, mirrored from l4f-audio/src/mixer.rs ──────
//
// Same constants, same order, same state names. The Rust suite and the Node
// suite assert the same golden vector, so the two cannot drift apart unnoticed.

/** One-pole high-pass coefficient: exp(-2π·300/48000). */
const FX_HP_R = 0.96149;
/** One-pole low-pass coefficient: 1 - exp(-2π·3400/48000). */
export const FX_LP_A = 0.35922;
const RADIO_DRIVE = 2.5;
const RADIO_HISS = 0.03;
const SQUELCH_SAMPLES = 480;
const SQUELCH_GAIN = 0.25;
/** Frames (20 ms) with nothing to play before a radio counts as finished. */
const FX_IDLE_FRAMES = 10;

/** Effect ids, matching the Rust `Effect` discriminants exactly. 0/1/2 are
 *  pinned: they are stored in configs and in an atomic on the desktop side. */
export const FX_NONE = 0;
export const FX_PHONE = 1;
export const FX_RADIO = 2;

/** The shape every preset starts from: nothing switched on. */
const PLAIN = {
  id: "none", label: "No effect", family: "colour",
  hpR: FX_HP_R, lpA: FX_LP_A, drive: 0, noise: 0, crackle: 0,
  squelch: false, crushHold: 0, crushStep: 0, ringK: 0, gain: 1,
};

/**
 * Every chain, indexed by effect id minus one — the same thirteen rows, in the
 * same order, with the same numbers as `PRESETS` in
 * l4f-audio/src/mixer.rs. The Rust suite and the Node suite assert the
 * same golden vector for all of them, which is what stops the two drifting.
 */
export const PRESETS = [
  { ...PLAIN, id: "phone", label: "Phone (legacy)", family: "phone" },
  { ...PLAIN, id: "radio", label: "Radio", family: "radio",
    drive: RADIO_DRIVE, noise: RADIO_HISS, squelch: true },
  { ...PLAIN, id: "cb", label: "CB radio", family: "radio",
    hpR: 0.948987, lpA: 0.297724, drive: 4.0, noise: 0.03, squelch: true, gain: 0.8 },
  { ...PLAIN, id: "walkie", label: "Walkie-talkie", family: "radio",
    hpR: 0.942796, lpA: 0.288471, drive: 3.0, noise: 0.022, squelch: true },
  { ...PLAIN, id: "aviation", label: "Aviation radio", family: "radio",
    hpR: 0.955219, lpA: 0.279096, drive: 2.0, noise: 0.045, squelch: true, gain: 1.25 },
  { ...PLAIN, id: "police", label: "Police radio", family: "radio",
    hpR: 0.948987, lpA: 0.324768, drive: 3.5, noise: 0.018, squelch: true,
    crushHold: 3, crushStep: 1 / 128, gain: 0.85 },
  { ...PLAIN, id: "landline", label: "Landline", family: "phone",
    drive: 0.8, noise: 0.004, gain: 2.3 },
  { ...PLAIN, id: "mobile", label: "Mobile", family: "phone",
    hpR: 0.967805, lpA: 0.375772, drive: 1.2, noise: 0.006,
    crushHold: 3, crushStep: 1 / 128, gain: 1.55 },
  { ...PLAIN, id: "badvoip", label: "Bad VoIP", family: "phone",
    hpR: 0.97416, lpA: 0.391902, drive: 1.5, noise: 0.01,
    crushHold: 6, crushStep: 1 / 48, gain: 1.2 },
  { ...PLAIN, id: "intercom", label: "Intercom", family: "phone",
    hpR: 0.955219, lpA: 0.342216, drive: 2.0, noise: 0.012, gain: 1.15 },
  { ...PLAIN, id: "megaphone", label: "Megaphone", family: "colour",
    hpR: 0.936646, lpA: 0.324768, drive: 6.0, gain: 0.65 },
  { ...PLAIN, id: "gramophone", label: "Gramophone", family: "colour",
    hpR: 0.97416, lpA: 0.324768, drive: 1.5, noise: 0.012, crackle: 0.05,
    crushHold: 2, crushStep: 1 / 160, gain: 1.2 },
  { ...PLAIN, id: "robot", label: "Robot", family: "colour",
    hpR: 0.97416, drive: 1.5, ringK: 0.007854, gain: 1.7 },
];

/** The parameters for an effect id, or null for no effect at all. */
export function preset(fx) {
  return fx > 0 && fx <= PRESETS.length ? PRESETS[fx - 1] : null;
}

/** The effect id a name refers to; anything unknown renders plainly. */
export function effectFromId(id) {
  const i = PRESETS.findIndex((p) => p.id === id);
  return i < 0 ? FX_NONE : i + 1;
}

/** Cutoff (Hz) → one-pole coefficient at 48 kHz (mixer.rs `one_pole_a`). */
export function onePoleA(fc) {
  return 1 - Math.exp((-2 * Math.PI * fc) / 48000);
}

const UW_FC_MIN = 230;
/** Solved backwards from the two-pole response for an even step at 1 kHz --
 *  see the note on UW_FC in l4f-audio/src/mixer.rs. */
const UW_FC = [0, 1688, 1103, 828, 657, 537, 446, 374, 317, 269, UW_FC_MIN];
const UW_CUT_DB = 6;
const UW_CUT_CURVE = 2.0;
const REVERB_COMB = [1215, 1390, 1548, 1695];
const REVERB_ALLPASS = [605, 480];
const REVERB_DAMP_FC = 4000;
const REVERB_FB_MIN = 0.7;
const REVERB_FB_SPAN = 0.22;
/** Normalised by the comb bank's own broadband power gain — see the note in
 *  l4f-audio/src/mixer.rs on why a flat 0.015 was 35 dB too quiet. */
const REVERB_NORM = 0.7;
const reverbIn = (fb) => REVERB_NORM * Math.sqrt((1 - fb * fb) / 4);
const REVERB_WET_MAX = 0.47;
const REVERB_WET_CURVE = 1.35;
/** How much the dry path is trimmed, so a room full of talkers keeps headroom.
 *  Exported because it is the only handle a cross-language test has on it: the
 *  trim scales the wet send and the dry path alike, so it cancels out of every
 *  wet-to-dry ratio. Mirrors `dry_trim` in l4f-audio/src/mixer.rs. */
export const dryTrim = (reverb) => {
  const r = Math.min(Math.max(reverb, 0), MAX_ROOM) / MAX_ROOM;
  const wet = REVERB_WET_MAX * r ** REVERB_WET_CURVE;
  return Math.sqrt(1 - wet * wet);
};
const REVERB_TAIL_FRAMES = 150;
const MAX_ROOM = 10;

/** Everything one source's effect chain carries between frames. */
export function newFxState() {
  return {
    lowpass: 0,
    lowpass2: 0,
    hp: [0, 0, 0, 0],
    noise: 0x2545f491,
    burst: 0,
    talking: false,
    idle: 0,
    crushHold: 0,
    crushI: 0,
    // The oscillator starts on the unit circle, not at the origin
    ringU: 1,
    ringV: 0,
    level: 0,
  };
}

/** Uniform noise in [-1, 1), from a 32-bit xorshift (mixer.rs `white`). */
export function white(st) {
  let x = st.noise;
  x ^= (x << 13) >>> 0;
  x >>>= 0;
  x ^= x >>> 17;
  x ^= (x << 5) >>> 0;
  x >>>= 0;
  st.noise = x;
  return (x >>> 8) * (2 / (1 << 24)) - 1;
}

/**
 * One sample through the chain (mixer.rs `fx_sample`). `a` is the first
 * low-pass coefficient: the muffle filter, or the band-limit for an effect.
 *
 * Every filter state advances even when the effect is off, so switching one on
 * mid-stream cannot pop.
 */
export function fxSample(st, x, a, p) {
  // Chain order is load-bearing and must not be shuffled:
  //   drive -> noise -> crackle -> ring -> squelch -> HP x2 -> crush -> LP1 -> LP2
  // Every stage sits behind its own guard so a preset that asks for none of them
  // does not touch the noise generator: one stray call shifts the xorshift
  // stream and breaks the golden vector for every preset at once.
  if (p) {
    if (p.drive > 0) {
      const d = x * p.drive;
      x = d / (1 + Math.abs(d));
    }
    if (p.noise > 0) x += p.noise * white(st);
    if (p.crackle > 0) {
      const w = white(st);
      if (Math.abs(w) > 0.995) x += p.crackle * w * 8;
    }
    if (p.ringK > 0) {
      // Magic-circle oscillator: a sine without calling Math.sin per sample
      st.ringU -= p.ringK * st.ringV;
      st.ringV += p.ringK * st.ringU;
      x *= st.ringV;
    }
  }
  if (st.burst > 0) {
    const env = st.burst / SQUELCH_SAMPLES;
    st.burst -= 1;
    x += SQUELCH_GAIN * env * white(st);
  }
  const hpR = p ? p.hpR : FX_HP_R;
  const h1 = hpR * (st.hp[1] + x - st.hp[0]);
  st.hp[0] = x;
  st.hp[1] = h1;
  const h2 = hpR * (st.hp[3] + h1 - st.hp[2]);
  st.hp[2] = h1;
  st.hp[3] = h2;

  let input = p ? h2 : x;
  // Bit-crush between the high-passes and the band-limit: after the low-pass
  // its images would land above 3.4 kHz with nothing left to filter them.
  if (p) {
    if (p.crushHold > 1) {
      if (st.crushI === 0) {
        st.crushHold = input;
        st.crushI = p.crushHold;
      }
      st.crushI -= 1;
      input = st.crushHold;
    }
    if (p.crushStep > 0) input = Math.round(input / p.crushStep) * p.crushStep;
  }
  st.lowpass += a * (input - st.lowpass);
  const first = a >= 1 ? input : st.lowpass;
  const lpA = p ? p.lpA : FX_LP_A;
  st.lowpass2 += lpA * (first - st.lowpass2);
  return p ? st.lowpass2 : first;
}

/**
 * Nothing to play for this source (mixer.rs `mix_source_stop`). Counts the
 * pause and, once it is long enough — or the sender said so — closes a radio
 * transmission with a squelch burst. Returns how many samples it owes.
 */
export function fxStop(st, fx, ended) {
  if (st.talking) {
    st.idle = Math.min(st.idle + 1, 255);
    if (ended || st.idle >= FX_IDLE_FRAMES) {
      st.talking = false;
      st.idle = 0;
      if (preset(fx)?.squelch) st.burst = SQUELCH_SAMPLES;
    }
  }
  // Nothing played, so the meter reads nothing: otherwise every strip freezes
  // at its last value the moment the room goes quiet.
  st.level = 0;
  return st.burst;
}

/** Open the squelch on the first frame of a transmission (mixer.rs:190-194). */
export function fxStart(st, fx) {
  if (preset(fx)?.squelch && !st.talking) st.burst = SQUELCH_SAMPLES;
  st.talking = fx !== FX_NONE;
  st.idle = 0;
}

/**
 * One lane's reverb and water: two scalable effects, 0-10 each, exactly like
 * muffle. Every lane has its own — one person's voice coming in, or our own
 * microphone going out. Port of `ReverbWaterState` / `apply_reverb_water`.
 */
export class ReverbWater {
  constructor() {
    this.comb = REVERB_COMB.map((n) => new Float32Array(n));
    this.combI = [0, 0, 0, 0];
    this.damp = [0, 0, 0, 0];
    this.allpass = REVERB_ALLPASS.map((n) => new Float32Array(n));
    this.apI = [0, 0];
    this.uw = [0, 0, 0, 0];
    this.gain = 1;
    this.wet = 0;
    this.primed = false;
    this.tail = 0;
    // Whether anything has been written into the delay lines. A lane with
    // nothing switched on is the common case and there is one of these per
    // talker, so the bypass path must not wipe 22 kB per lane per frame.
    this.dirty = false;
    // Whether the comb bank has been fed since it was last wiped. Separate
    // from `dirty`, because a lane that is only underwater keeps filtering
    // while its bank sits idle.
    this.bankLive = false;
  }

  /** Forget the comb bank, which is where a reverb tail lives. */
  clearBank() {
    for (const c of this.comb) c.fill(0);
    for (const a of this.allpass) a.fill(0);
    this.combI = [0, 0, 0, 0];
    this.apI = [0, 0];
    this.damp = [0, 0, 0, 0];
    this.tail = 0;
    this.bankLive = false;
  }

  clear() {
    this.clearBank();
    this.uw = [0, 0, 0, 0];
    this.dirty = false;
  }

  /**
   * In place over one frame of separate left/right buffers. `hadInput` says
   * whether any source was mixed this frame; the return value is "something is
   * still audible", because a tail outlives the voice that caused it.
   */
  /**
   * Over a mono buffer: a lane before it is panned, or our own microphone on
   * its way out. Mirrors `apply_reverb_water_mono` in
   * l4f-audio/src/mixer.rs, and the Rust suite asserts the two paths
   * agree sample for sample.
   */
  applyMono(buf, underwater, reverb, hadInput) {
    return this.apply(buf, buf, underwater, reverb, hadInput);
  }

  apply(left, right, underwater, reverb, hadInput) {
    const u = Math.min(Math.max(underwater, 0), MAX_ROOM) / MAX_ROOM;
    const r = Math.min(Math.max(reverb, 0), MAX_ROOM) / MAX_ROOM;
    const level = Math.min(Math.max(Math.round(underwater), 0), MAX_ROOM);
    const a = level === 0 ? 1 : onePoleA(UW_FC[level]);
    const wetT = REVERB_WET_MAX * r ** REVERB_WET_CURVE;
    const gainT = 10 ** ((-UW_CUT_DB * u ** UW_CUT_CURVE) / 20) * dryTrim(reverb);

    if (a >= 1 && wetT === 0 && this.gain === 1 && this.wet === 0 && this.tail === 0) {
      if (this.dirty) this.clear();
      return false;
    }
    if (!this.primed) {
      this.gain = gainT;
      this.wet = wetT;
      this.primed = true;
    }

    const n = Math.min(left.length, right.length);
    const fb = REVERB_FB_MIN + REVERB_FB_SPAN * r;
    const revIn = reverbIn(fb);
    const dampA = onePoleA(REVERB_DAMP_FC);
    const stepGain = (gainT - this.gain) / n;
    const stepWet = (wetT - this.wet) / n;
    let gain = this.gain;
    let wet = this.wet;
    // The send this frame starts at, so a wet path ramping down to zero still
    // counts while it is audible.
    const wasWet = this.wet;
    // With no wet path and nothing still ringing, the bank's output is
    // multiplied by zero: skip it rather than feed it. Mirrors `run_reverb` in
    // l4f-audio/src/mixer.rs.
    const runReverb = wetT > 0 || wasWet > 0 || this.tail > 0;
    if (!runReverb && this.bankLive) this.clearBank();

    for (let i = 0; i < n; i++) {
      const lIn = left[i];
      const rIn = right[i];
      this.uw[0] += a * (lIn - this.uw[0]);
      this.uw[1] += a * (this.uw[0] - this.uw[1]);
      this.uw[2] += a * (rIn - this.uw[2]);
      this.uw[3] += a * (this.uw[2] - this.uw[3]);
      const l = (a >= 1 ? lIn : this.uw[1]) * gain;
      const rr = (a >= 1 ? rIn : this.uw[3]) * gain;

      let w = 0;
      if (runReverb) {
        const mono = 0.5 * (l + rr) * revIn;
        for (let k = 0; k < 4; k++) {
          const buf = this.comb[k];
          const y = buf[this.combI[k]];
          this.damp[k] += dampA * (y - this.damp[k]);
          buf[this.combI[k]] = mono + this.damp[k] * fb;
          this.combI[k] = (this.combI[k] + 1) % buf.length;
          w += y;
        }
        for (let k = 0; k < 2; k++) {
          const buf = this.allpass[k];
          const b = buf[this.apI[k]];
          buf[this.apI[k]] = w + b * 0.5;
          this.apI[k] = (this.apI[k] + 1) % buf.length;
          w = b - w;
        }
      }

      left[i] = l + w * wet;
      right[i] = rr + w * wet;
      gain += stepGain;
      wet += stepWet;
    }

    this.gain = gainT;
    this.wet = wetT;
    this.dirty = true;
    this.bankLive = this.bankLive || runReverb;
    // Input counts as *reverb* input only while there is a wet path to put it
    // into, or a lane somebody once put reverb on would re-arm its tail on
    // every frame and never go quiet again.
    this.tail =
      hadInput && (wetT > 0 || wasWet > 0) ? REVERB_TAIL_FRAMES : Math.max(0, this.tail - 1);
    // "Still audible" is the tail alone, never the settings: a lane with the
    // reverb turned up is *configured* to ring, but a bank fed nothing for
    // REVERB_TAIL_FRAMES has nothing left in it. Zero the lines on the way
    // out, so the next voice starts in an empty room — though not while audio
    // is still flowing through the water, where wiping the filters mid-stream
    // would be a click on every frame. Mirrors `reverb_water`.
    if (this.tail === 0 && (!hadInput || (wetT === 0 && a >= 1))) this.clear();
    return this.tail > 0;
  }
}

/**
 * Our own microphone's lane, in place: effect, then muffle, then reverb and
 * water — the same four controls, in the same order, that an incoming lane is
 * rendered with. Port of `SourceChain::render_mono`.
 *
 * Runs on every captured frame whether or not we are transmitting, so the
 * filters and the reverb tail stay warm through a pause — frozen state steps
 * and clicks on the first frame after the gate re-opens. With nothing switched
 * on the whole thing is a bit-exact bypass, so running it always costs nothing.
 * `onAir` false also closes the transmission, so the next one opens a fresh
 * squelch.
 *
 * `room` is this lane's own delay lines, or null where there is nowhere to keep
 * them. The makeup gain lands after the room, exactly as it does on the way in,
 * where it rides the pan's ramp.
 *
 * @param {Float32Array} pcm
 * @param {number} fx
 * @param {ReturnType<typeof newFxState>} st
 * @param {boolean} onAir
 * @param {number} [muffleA]
 * @param {ReverbWater | null} [room]
 * @param {number} [water]
 * @param {number} [reverb]
 */
export function applySenderFx(pcm, fx, st, onAir, muffleA = 1, room = null, water = 0, reverb = 0) {
  if (!onAir) {
    fxStop(st, fx, true);
    st.burst = 0; // nowhere to render a closing burst; the listener renders it
  } else {
    fxStart(st, fx);
  }
  // The band-limit is the first stage for an effect, exactly as the mixer
  // clamps it — with a bypass here the chain would be one pole short of the
  // desktop's.
  const p = preset(fx);
  const a = Math.min(p ? p.lpA : 1, muffleA);
  const makeup = p ? p.gain : 1;
  for (let i = 0; i < pcm.length; i++) pcm[i] = fxSample(st, pcm[i], a, p);
  if (room) room.applyMono(pcm, water, reverb, true);
  for (let i = 0; i < pcm.length; i++) {
    const s = pcm[i] * makeup;
    pcm[i] = s > 1 ? 1 : s < -1 ? -1 : s;
  }
}

// jitter.rs constants (time in seconds on the audio clock)
const MAX_PLC_RUN = 50;
const MAX_LATE_DISCARDS = 25;
/**
 * Frames of concealment played while waiting for a packet that has not
 * arrived yet. A network hiccup shorter than this is stretched over rather
 * than cut: the stream keeps playing, the late packet is still played when it
 * lands, and the cushion is permanently deeper by the size of the hiccup.
 * Beyond it the pause is treated as the speaker having stopped.
 */
const MAX_STALL_PLC = 3;
/**
 * Frames above the target a stream may hold standing before one is shed.
 * Bursty senders and clocked pulls swing the depth by a frame or two on their
 * own; only a surplus beyond that is latency nobody asked for.
 */
const SHED_MARGIN = 2;
/** Consecutive pops (50 = 1 s) the surplus must stand before a frame is shed. */
export const SHED_AFTER = 50;
const MIN_TARGET_DELAY = 2;
const MAX_TARGET_DELAY = 8;
const MAX_BUFFER_CAP = 32;
const DECAY_QUIET = 10;
const GROW_COOLDOWN = 1;
/**
 * The target a lane is held at while it loses packets: one frame of look-ahead
 * over the floor, so the packet behind a lost one is there in time to carry its
 * FEC (jitter.rs LOSS_DEPTH; the browser has no DRED, so it stays here).
 */
export const LOSS_DEPTH = 3;
/** How far back a voice sequence still counts as before another (voice_mix.rs SEQ_WINDOW). */
const SEQ_WINDOW = 1000;
/** `a` is `b` or after it, by less than SEQ_WINDOW (wrap-safe). */
const atOrAfter = (a, b) => ((a - b) >>> 0) < SEQ_WINDOW;

// network.rs: sources with no packets for this long are dropped
const SOURCE_IDLE_PRUNE = 60;
// How often the played/lost counters are reported (in pulled frames; 25 = 500 ms)
const STATS_INTERVAL_FRAMES = 25;
/** Meters refresh every 3 frames (60 ms): fast enough to follow speech. */
const LEVEL_INTERVAL_FRAMES = 3;
/** Samples a lane fades over where it stops or starts mid-waveform (2 ms). */
const FADE = 96;

const wrapSub = (a, b) => (a - b) >>> 0;
const wrapAdd1 = (a) => (a + 1) >>> 0;

/** Sum of squares: which of two frames is the louder. */
function energy(pcm) {
  let e = 0;
  for (let i = 0; i < pcm.length; i++) e += pcm[i] * pcm[i];
  return e;
}

/** Samples over which a shed frame fades into the one kept (mixer.rs SHED_XFADE). */
const SHED_XFADE = 120;

/** Fade `from` into the start of `into`: a shed is a cut, and a cut clicks (H3-10). */
function crossfadeInto(from, into) {
  const n = Math.min(SHED_XFADE, from.length, into.length);
  for (let i = 0; i < n; i++) {
    const w = i / n;
    into[i] = from[i] * (1 - w) + into[i] * w;
  }
}

/**
 * `crossfadeInto` for a share's stereo frames (interleaved left, right; row 5.3): both sides of
 * a pair take one weight, over SHED_XFADE pairs (mixer.rs `crossfade_frames`).
 */
function crossfadeFrames(from, into) {
  const n = Math.min(SHED_XFADE, from.length >> 1, into.length >> 1);
  for (let i = 0; i < n; i++) {
    const w = i / n;
    into[2 * i] = from[2 * i] * (1 - w) + into[2 * i] * w;
    into[2 * i + 1] = from[2 * i + 1] * (1 - w) + into[2 * i + 1] * w;
  }
}

/** A frame of a share's stereo sound: FRAME interleaved pairs (the wasm stereo slot's output). */
function isStereo(pcm) {
  return pcm.length === 2 * FRAME;
}

/** The output limiter's ceiling, release and hold: mixer.rs `Limiter` (H3-09). */
const LIMIT_CEILING = 0.977;
const LIMIT_RELEASE = 0.999583;
const LIMIT_HOLD = 480;

/**
 * Port of jitter.rs `JitterBuffer`. An entry is an Opus packet (Uint8Array),
 * decoded when it is popped, or PCM (Float32Array) the main thread decoded.
 */
/** How many of the last sequences played from a packet a buffer remembers (jitter.rs). */
const PLAYED_MEMORY = 8;

export class JitterBuffer {
  constructor(targetDelay) {
    /** Sorted by sequence ascending (like the BTreeMap): [{seq, pcm}] */
    this.entries = [];
    this.nextSeq = null;
    this.targetDelay = targetDelay;
    this.buffering = true;
    this.maxBuffer = Math.min(targetDelay * 4, MAX_BUFFER_CAP);
    this.lateDiscards = 0;
    this.lastChange = null;
    /** Consecutive concealment frames played while the buffer sat empty. */
    this.plcRun = 0;
    /** Fewest frames waiting when a packet arrived this phrase (null: none yet). */
    this.minDepth = null;
    /** Consecutive pops that left more than the shed margin over the target. */
    this.deepPops = 0;
    /** The target losses grow it to and hold it at (jitter.rs loss_depth). */
    this.lossDepth = LOSS_DEPTH;
    /**
     * The last sequences played from a packet (a ring, jitter.rs `played`): one arriving again
     * is a copy (a share's sound repeats each packet one frame later while loss is reported,
     * row 5.4) or a duplicate, never lateness.
     */
    this.played = new Array(PLAYED_MEMORY).fill(null);
    this.playedAt = 0;
    /** Copies and duplicates of played frames dropped (jitter.rs `late_copies`). */
    this.lateCopies = 0;
    /**
     * Concealed frames owed to a running stream whose target grew: its depth
     * follows, up to lossDepth (above it the target only sets the next
     * re-buffer, as natively), so a late packet costs at most that one frame.
     */
    this.owe = 0;
    /**
     * A lost frame can be concealed (the wasm decoder is there). Without it
     * (WebCodecs mode) LOST plays as silence, so nothing is owed then: an owed
     * frame would be a second hole right after the late one.
     */
    this.conceals = true;
    /** The last pop was such a frame (conceal it, never from the next packet's FEC). */
    this.stretched = false;
    /** When a running stream last looked at decaying (null: not yet). */
    this.decayCheck = null;
  }

  noteTrouble() {
    const before = this.targetDelay;
    if (!(this.lastChange !== null && currentTime - this.lastChange < GROW_COOLDOWN)) {
      this.targetDelay = Math.min(this.targetDelay + 1, MAX_TARGET_DELAY);
    }
    this.lastChange = currentTime;
    this.maxBuffer = Math.min(this.targetDelay * 4, MAX_BUFFER_CAP);
    return this.targetDelay > before;
  }

  /**
   * A lost packet whose successor came too late to carry its FEC in time (a stall
   * frame, then the gap): one frame of look-ahead closes that. Grow to lossDepth
   * and hold there while losses go on; never above it on losses alone (jitter.rs
   * note_loss_stall).
   */
  noteLossStall() {
    // No frame owed: the stall frame in front of the FEC already deepened it
    if (this.targetDelay < this.lossDepth) {
      this.noteTrouble();
    } else if (this.targetDelay === this.lossDepth) {
      this.lastChange = currentTime;
    }
  }

  /** The depth rule for loss (jitter.rs set_loss_depth): the hook a DRED rule would set. */
  setLossDepth(frames) {
    this.lossDepth = Math.min(Math.max(frames, MIN_TARGET_DELAY), MAX_TARGET_DELAY);
  }

  /** The talker's phrase ended: what waits for a full cushion plays now (jitter.rs end_buffering). */
  endBuffering() {
    if (this.buffering && this.entries.length > 0) {
      this.buffering = false;
      this.nextSeq = this.entries[0].seq;
    }
  }

  /**
   * The shed margin: two frames (bursty links swing by that much on their own),
   * one once the link has been quiet for DECAY_QUIET, so latency a stall or a
   * burst added comes back down on a calm link too (B2-F4).
   */
  shedMargin() {
    const quiet = this.lastChange === null || currentTime - this.lastChange >= DECAY_QUIET;
    return quiet ? 1 : SHED_MARGIN;
  }

  /**
   * On (re-)entering buffering: shrink the delay after a quiet period, and only
   * when the phrase just ended had a frame to spare at every arrival. A phrase
   * whose cushion ran dry would just grow it back; bursty senders and receivers
   * do that to a two-frame cushion early in most phrases. Measured at arrival
   * because every tail drains to zero.
   */
  maybeDecay() {
    const spare = this.minDepth !== null && this.minDepth >= 1;
    this.minDepth = null;
    if (
      spare &&
      this.targetDelay > MIN_TARGET_DELAY &&
      (this.lastChange === null || currentTime - this.lastChange >= DECAY_QUIET)
    ) {
      this.targetDelay -= 1;
      this.lastChange = currentTime;
      this.maxBuffer = Math.min(this.targetDelay * 4, MAX_BUFFER_CAP);
    }
  }

  push(seq, pcm) {
    if (this.nextSeq !== null) {
      const distance = wrapSub(this.nextSeq, seq);
      if (distance > 0 && distance < 1000) {
        if (this.played.includes(seq)) {
          // Its frame already played from a packet: a copy, not lateness
          this.lateCopies += 1;
          return;
        }
        this.lateDiscards += 1;
        if (this.lateDiscards >= MAX_LATE_DISCARDS) {
          // Sustained lateness = sender restarted its counter. Resync.
          this.lateDiscards = 0;
          this.nextSeq = null;
          this.buffering = true;
        } else {
          // Late: the cushion was too shallow. A running stream also gets the
          // frame its new target owes it, or the target only rises on paper
          // until the next re-buffer (B2-F2): on a continuous stream that is
          // never, and late frames go on being concealed. Only up to the loss
          // depth (one frame of look-ahead, the native rule's bound): a link
          // that keeps coming late past that pays latency for little (FA-1
          // H7; browser jitter profile: +54..+93 ms uncapped, +11..+24 capped).
          if (
            distance <= MAX_PLC_RUN &&
            this.noteTrouble() &&
            !this.buffering &&
            this.conceals &&
            this.targetDelay <= this.lossDepth
          ) {
            this.owe = Math.min(this.owe + 1, 2);
          }
          return;
        }
      } else {
        this.lateDiscards = 0;
      }
    }
    if (!this.buffering) this.minDepth = Math.min(this.minDepth ?? Infinity, this.entries.length);

    // Sorted insert; a duplicate sequence replaces the stored frame
    let i = this.entries.length;
    while (i > 0 && this.entries[i - 1].seq > seq) i--;
    if (i > 0 && this.entries[i - 1].seq === seq) {
      this.entries[i - 1].pcm = pcm;
    } else {
      this.entries.splice(i, 0, { seq, pcm });
    }

    // Fast-forward past dropped frames instead of playing a run of silence.
    // Re-buffering after a stall (nextSeq still names the frame that stalled),
    // a burst is the backlog arriving at once: keep its newest target + 1, not
    // 4 x target behind live speech. A fresh start keeps its first frames.
    const cap =
      this.buffering && this.nextSeq !== null
        ? Math.min(this.targetDelay + 1, this.maxBuffer)
        : this.maxBuffer;
    while (this.entries.length > cap) {
      this.entries.shift();
      // Buffering starts from the oldest kept anyway; moving nextSeq here would
      // read a reordered packet of the same burst as lateness
      if (!this.buffering) this.nextSeq = this.entries.length ? this.entries[0].seq : null;
    }
  }

  /** Float32Array when the next frame is available, LOST for a gap, null while buffering/idle. */
  pop() {
    this.stretched = false;
    if (this.buffering) {
      if (this.entries.length >= this.targetDelay) {
        this.buffering = false;
        this.owe = 0;
        this.nextSeq = this.entries[0].seq;
      } else {
        return null;
      }
    }
    const next = this.nextSeq;
    if (next === null) return null;
    this.decayRunning();
    if (!this.conceals) this.owe = 0;
    if (this.owe > 0 && this.entries.length > 0) {
      // The depth follows a target that grew: one concealed frame, nextSeq kept
      this.owe--;
      this.stretched = true;
      return LOST;
    }

    const idx = this.entries.findIndex((e) => e.seq === next);
    if (idx >= 0) {
      if (this.plcRun > 0) {
        // It arrived, just late: the cushion was too shallow for this link,
        // so the next burst starts one frame deeper.
        this.noteTrouble();
        this.plcRun = 0;
      }
      const [e] = this.entries.splice(idx, 1);
      this.nextSeq = wrapAdd1(next);
      this.played[this.playedAt] = next;
      this.playedAt = (this.playedAt + 1) % PLAYED_MEMORY;
      this.deepPops =
        this.entries.length > this.targetDelay + this.shedMargin() ? this.deepPops + 1 : 0;
      return e.pcm;
    }
    if (this.entries.length > 0) {
      if (this.plcRun > 0) this.noteLossStall();
      this.plcRun = 0;
      const smallest = this.entries[0].seq;
      if (wrapSub(smallest, next) > MAX_PLC_RUN) {
        // Discontinuity too large to conceal: skip to the buffered data
        this.nextSeq = smallest;
        return LOST;
      }
      this.nextSeq = wrapAdd1(next);
      return LOST;
    }
    if (this.plcRun < MAX_STALL_PLC) {
      // The packet is not here *yet*. Conceal this frame and keep nextSeq
      // where it is, so a hiccup shorter than MAX_STALL_PLC is stretched over
      // instead of played as a hole with hard edges — and the late packet is
      // still played when it lands.
      // The caller conceals it: Opus PLC, or silence without the wasm decoder.
      this.plcRun++;
      return LOST;
    }
    // Long enough that the speaker has stopped, not stalled. Re-arm buffering
    // so playback resumes with a full jitter cushion instead of repeated
    // micro-drops; nextSeq is kept so stale stragglers are still discarded.
    // This is the end of a phrase just like an end-of-transmission, and
    // streams that never send one (screen audio, always-on voice) only ever
    // end here, so the delay decays here too (see maybeDecay).
    // Mirrors l4f-audio/src/jitter.rs.
    this.plcRun = 0;
    this.buffering = true;
    this.maybeDecay();
    return null;
  }

  /**
   * A running stream's decay (the phrase-end one never comes to a talker who never
   * stops): once per DECAY_QUIET, the target steps down as maybeDecay would. The
   * depth follows it through the quiet shed margin.
   */
  decayRunning() {
    if (this.decayCheck === null) this.decayCheck = currentTime;
    if (currentTime - this.decayCheck < DECAY_QUIET) return;
    this.decayCheck = currentTime;
    this.maybeDecay();
  }

  /** The entry for the frame after a lost one, if it is here (jitter.rs peek_next). */
  peekNext() {
    const n = this.nextSeq;
    if (n === null) return null;
    const e = this.entries.find((x) => x.seq === n);
    return e ? e.pcm : null;
  }

  /**
   * Whether a standing surplus asks the caller to play one frame fewer; true
   * at most once per SHED_AFTER pops. A continuous stream never reaches
   * reset(), so latency added by a burst or a bridged stall would otherwise
   * stay for good.
   */
  takeSurplus() {
    if (this.deepPops < SHED_AFTER) return false;
    this.deepPops = 0;
    return true;
  }

  /** EndOfTransmission: clear, keeping the learned delay. */
  reset() {
    this.entries.length = 0;
    this.nextSeq = null;
    this.buffering = true;
    this.lateDiscards = 0;
    this.plcRun = 0;
    this.deepPops = 0;
    this.owe = 0;
    this.maybeDecay();
  }

  get isEmpty() {
    return this.entries.length === 0;
  }
}

class MixerProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    /** source key -> { jitter, eotReceived, lastActivity } */
    this.sources = new Map();
    /** user id -> gain (absent = 1.0) */
    this.userVolumes = new Map();
    /** A share's sound's own volume (row 5.7), never its sharer's voice volume. */
    this.shareVolume = 1;
    /** source key -> [gainL, gainR, lowpass coefficient] from the spatial mixer */
    this.spatial = new Map();
    /**
     * user id -> one lane's controls, as the listener set them:
     * [effect id, muffle coefficient, reverb, water].
     */
    this.userFx = new Map();
    /**
     * A game saying the listener is standing somewhere: while one drives, it
     * overrides every incoming lane's own reverb and water. Null otherwise.
     */
    this.sdkRoom = null;
    this.deafened = false;
    this.mixL = new Float32Array(FRAME);
    this.mixR = new Float32Array(FRAME);
    /** One lane's mono frame, between its effect and the pan. */
    this.laneScratch = new Float32Array(FRAME);
    this.mixPos = FRAME; // nothing buffered yet
    this.framesPlayed = 0;
    this.framesLost = 0;
    /** The voice lanes' counts (countVoice): [frames, concealed, network-lost] for the
     *  connection bars, then [FEC-rebuilt, stall] for the call's stats panel. */
    this.voiceCounts = [0, 0, 0, 0, 0];
    /** A watched share's sound's counts (countShare): [frames, concealed, network-lost]. */
    this.shareCounts = [0, 0, 0];
    /** The deepest voice lane's target when the stats were last sent, in frames. */
    this.lastJitter = 0;
    // The output limiter's envelope and hold (see the end of `mix`)
    this.limitEnv = 0;
    this.limitHold = 0;
    this.lastReported = [0, 0];
    this.pullsSinceReport = 0;
    this.levelFrames = 0;
    /** The voice bench's tap (`bench-tap`), null unless a self-test switched it on. */
    this.tap = null;
    /**
     * Whether `bench-tap` is obeyed at all: only when the node was built with
     * `processorOptions.benchTap`, which only selftest-bench.ts sets (it exists only in a
     * VOIPC_SELFTEST build). The app's own node (audio.ts) passes no processorOptions, so in
     * a release bundle the tap can never switch on and no audio leaves this worklet by it.
     */
    this.tapAllowed = options?.processorOptions?.benchTap === true;
    this.port.onmessage = (e) => this.onMessage(e.data);
  }

  // ── Voice bench tap (self-test only) ───────────────────────────────────
  // Nothing in the app sends `bench-tap`: only selftest.ts's bench mode (?selftest=1&bench=1,
  // a VOIPC_SELFTEST build) does, and the worklet obeys it only on a node built with
  // `processorOptions.benchTap` (`tapAllowed`), which only that bench mode passes. Off, the
  // cost is one null check per frame and per quantum.

  /** On: copy what this worklet outputs (after the limiter, before the master gain) to the
   *  main thread in 1 s chunks, with frame counters. Off: send the rest, marked done. */
  benchTap(on) {
    if (on && !this.tap) {
      this.tap = {
        buf: new Float32Array(sampleRate), pos: 0, frame: 0, wall: 0,
        // decoded: packets played; fec: lost frames rebuilt from the next packet's FEC;
        // plc: concealed; stallPlc: of fec+plc, frames bridged with the buffer empty (late or
        // lost head); silentLost: lost with nothing to conceal with; gaps: a playing lane
        // went silent (a phrase end, or a stall past the bridge); eotEnds: of those, ends of
        // transmission; sheds: surplus frames dropped
        decoded: 0, fec: 0, plc: 0, stallPlc: 0, silentLost: 0, gaps: 0, eotEnds: 0, sheds: 0,
        maxTarget: 0, chunkTarget: 0, depthSum: 0, depthN: 0,
      };
    } else if (!on && this.tap) {
      this.tapFlush(true);
      this.tap = null;
    }
  }

  tapCount(src, popped, r, fecNext, drained) {
    const t = this.tap;
    if (popped === LOST) {
      if (src.jitter.isEmpty) t.stallPlc++;
      if (r === null || r === LOST) t.silentLost++;
      else if (fecNext) t.fec++;
      else t.plc++;
    } else if (popped === null) {
      if (!src.gap) {
        t.gaps++;
        if (drained) t.eotEnds++;
      }
    } else {
      t.decoded++;
    }
    const target = src.jitter.targetDelay;
    if (target > t.maxTarget) t.maxTarget = target;
    if (target > t.chunkTarget) t.chunkTarget = target;
    t.depthSum += src.jitter.entries.length;
    t.depthN++;
  }

  tapOut(left, right) {
    const t = this.tap;
    for (let i = 0; i < left.length; i++) {
      if (t.pos === 0) {
        t.frame = currentFrame + i;
        t.wall = Date.now();
      }
      t.buf[t.pos++] = right ? 0.5 * (left[i] + right[i]) : left[i];
      if (t.pos === t.buf.length) this.tapFlush(false);
    }
  }

  tapFlush(done) {
    const t = this.tap;
    const pcm = t.buf.slice(0, t.pos);
    const counters = {
      decoded: t.decoded, fec: t.fec, plc: t.plc, stallPlc: t.stallPlc, silentLost: t.silentLost,
      gaps: t.gaps, eotEnds: t.eotEnds, sheds: t.sheds, maxTarget: t.maxTarget,
      played: this.framesPlayed, lost: this.framesLost,
    };
    this.port.postMessage(
      {
        type: "bench-tap", frame: t.frame, wall: t.wall, sampleRate, pcm, counters, done,
        target: t.chunkTarget, depth: t.depthN ? t.depthSum / t.depthN : 0,
      },
      [pcm.buffer],
    );
    t.pos = 0;
    t.chunkTarget = 0;
    t.depthSum = 0;
    t.depthN = 0;
  }

  onMessage(m) {
    switch (m.type) {
      case "frame":
      case "packet": {
        let src = this.sources.get(m.source);
        if (!src) {
          src = {
            jitter: new JitterBuffer(2),
            eotReceived: false,
            lastActivity: 0,
            // Where this source's gains were left last frame
            gainL: 1,
            gainR: 1,
            // First frame jumps to its target instead of ramping down from
            // unity, or a muted or distant speaker bursts at full volume
            primed: false,
            // Where its filters, hiss and squelch were left (SourceMixState)
            fx: newFxState(),
            // This lane's own reverb and water, with its own delay lines
            room: new ReverbWater(),
            // The lane's last output sample (and its right side's, for a stereo share), and
            // whether nothing played last frame: where a fade out starts, and whether a fade
            // in is owed
            last: 0,
            lastR: 0,
            gap: true,
            // This voice's slot in the wasm decoder (0: none yet)
            opus: 0,
            // Where the talker's next phrase starts, from the last end of
            // transmission that said so, and the newest sequence pushed
            // (voice_mix.rs Lane: the ordering of ends and voice)
            phraseEnd: null,
            newest: null,
            // The pending end said where the next phrase starts: only then
            // is what waits for a cushion known to be its own phrase's
            eotSequenced: false,
          };
          src.jitter.conceals = !!this.opusWasm;
          // A screen share's sound (high bit): its own decoder, in stereo
          src.share = (m.source & 0x80000000) !== 0;
          this.sources.set(m.source, src);
        }
        src.lastActivity = currentTime;
        const seq = m.sequence >>> 0;
        // A packet older than the last end is that phrase's own: it plays with
        // it while the drain is pending, and is dropped once it has drained
        // rather than left to play in front of the next phrase
        if (src.phraseEnd !== null && src.phraseEnd !== seq && atOrAfter(src.phraseEnd, seq)) {
          if (!src.eotReceived) break;
        } else {
          src.eotReceived = false;
        }
        if (src.newest === null || atOrAfter(seq, src.newest) || !atOrAfter(src.newest, seq)) {
          src.newest = seq;
        }
        src.jitter.push(seq, m.type === "packet" ? m.opus : m.pcm);
        // A share's sound carries its sender time (row 5.6): kept by sequence, reported as played
        if (m.ts !== undefined && (m.source & 0x80000000) !== 0) {
          src.ts ??= new Map();
          src.ts.set(seq, m.ts);
          if (src.ts.size > 64) src.ts.delete(src.ts.keys().next().value);
        }
        break;
      }
      case "eot": {
        // Reset happens once the buffered tail has drained (see pullFrame). A
        // sequenced end is taken once: a repeat, or a copy older than voice
        // already here, must not cut the next phrase (voice_mix.rs
        // end_of_transmission_at). 0 is a sender that did not say.
        const src = this.sources.get(m.source);
        if (!src) break;
        const seq = (m.sequence ?? 0) >>> 0;
        if (seq !== 0) {
          if (src.phraseEnd === seq || (src.newest !== null && atOrAfter(src.newest, seq))) break;
          src.phraseEnd = seq;
        }
        src.eotReceived = true;
        src.eotSequenced = seq !== 0;
        break;
      }
      case "share-volume":
        this.shareVolume = m.gain;
        break;
      case "user-volume":
        if (m.gain === 1) this.userVolumes.delete(m.userId);
        else this.userVolumes.set(m.userId, m.gain);
        break;
      // One incoming lane: an effect, a muffle coefficient, and its own reverb
      // and water — the same four controls our own microphone has. Ignored
      // while a game drives the mix; the main thread simply stops sending.
      case "user-fx":
        if (m.fx === FX_NONE && m.lpA >= 1 && !m.reverb && !m.water) {
          this.userFx.delete(m.userId);
        } else {
          this.userFx.set(m.userId, [m.fx, m.lpA, m.reverb | 0, m.water | 0]);
        }
        break;
      // A game placing the listener somewhere: while it drives, every incoming
      // lane is rendered through this instead of its own.
      case "sdk-room":
        this.sdkRoom = m.on ? [m.water | 0, m.reverb | 0] : null;
        break;
      // Bulk spatial update: [[sourceKey, gainL, gainR, lowpassCoefficient], …]
      // for every placed source. Keys absent from the list render flat.
      case "spatial":
        this.spatial.clear();
        for (const [key, l, r, lpA] of m.gains) this.spatial.set(key, [l, r, lpA]);
        break;
      case "spatial-clear":
        this.spatial.clear();
        break;
      case "deafen":
        this.deafened = !!m.value;
        break;
      // The Opus decoder's bytes, fetched on the main thread
      case "opus":
        WebAssembly.instantiate(m.bytes, {}).then(
          ({ instance }) => {
            this.opusWasm = instance.exports;
            this.port.postMessage({ type: "opus-ready" });
          },
          (e) => this.port.postMessage({ type: "opus-failed", error: String(e) }),
        );
        break;
      case "clear":
        this.dropSources();
        this.spatial.clear();
        break;
      // The voice bench (self-test only): see benchTap
      case "bench-tap":
        if (this.tapAllowed) this.benchTap(!!m.on);
        break;
      case "reset":
        this.dropSources();
        this.userVolumes.clear();
        this.userFx.clear();
        this.spatial.clear();
        this.framesPlayed = 0;
        this.framesLost = 0;
        this.voiceCounts = [0, 0, 0, 0, 0];
        this.shareCounts = [0, 0, 0];
        this.lastReported = [0, 0];
        this.lastJitter = 0;
        break;
    }
  }

  /**
   * A popped entry as PCM: a packet decoded now; a lost frame rebuilt from
   * the next packet's FEC, or concealed (network.rs `decode`). LOST stays LOST
   * when there is no decoder; a packet the decoder refuses is concealed.
   */
  decoded(src, r) {
    if (r instanceof Uint8Array) {
      return this.opusDecode(src, r, OPUS_PACKET) ?? this.opusDecode(src, null, OPUS_CONCEAL) ?? LOST;
    }
    if (r === LOST && this.opusWasm) {
      // A stretch frame's next packet is the frame itself, not a lost one's FEC
      const next = src.jitter.stretched ? null : src.jitter.peekNext();
      return (
        (next instanceof Uint8Array ? this.opusDecode(src, next, OPUS_FEC) : null) ??
        this.opusDecode(src, null, OPUS_CONCEAL) ??
        LOST
      );
    }
    // The page decoded this one (WebCodecs), which bounds nothing either
    return r instanceof Float32Array ? bound(r) : r;
  }

  /**
   * The connection bars' counts (1.15.0), as network.rs `VoiceQuality`: every frame a voice lane
   * plays; of those the `concealed` ones (heard as a repair: Opus PLC or silence, not rebuilt
   * from the next packet's FEC), and the ones whose packet the network lost, rebuilt or not.
   * `popLost`: the jitter buffer gave this frame as lost. Called right after the frame was
   * decoded (decoding reads the buffer, never moves it), so a later packet waiting there means
   * the network lost this one, not that it is still on its way. A frame the buffer adds while
   * its depth follows a grown target (`stretched`, the 1.15.0 depth rule; absent in a buffer
   * without it) is a repair, not a lost packet. Screen-share audio is not the call.
   * For the stats panel (T5.1), a lost frame is also either rebuilt (the next packet's FEC)
   * or concealed, and of the concealed ones a stall is one with nothing buffered behind it
   * (the tap's `stallPlc`). Counts only: nothing here changes what plays.
   */
  countVoice(src, isScreenAudio, popLost, concealed) {
    if (isScreenAudio) return this.countShare(src, popLost, concealed);
    const c = this.voiceCounts;
    c[0]++;
    if (concealed) c[1]++;
    if (popLost && !src.jitter.isEmpty && src.jitter.stretched !== true) c[2]++;
    if (popLost && !concealed) c[3]++;
    if (popLost && concealed && src.jitter.isEmpty) c[4]++;
  }

  /**
   * A watched share's sound, counted as countVoice counts a voice but on its own (row 6.1, as
   * network.rs `ShareSoundCounts`): every frame it plays, the concealed ones, and the ones whose
   * packet the network lost. The share's stats show them.
   */
  countShare(src, popLost, concealed) {
    const c = this.shareCounts;
    c[0]++;
    if (concealed) c[1]++;
    if (popLost && !src.jitter.isEmpty && src.jitter.stretched !== true) c[2]++;
  }

  /** The deepest jitter buffer target of the voice lanes, in frames (the stats panel). */
  voiceJitter() {
    let deepest = 0;
    for (const [key, src] of this.sources) {
      if ((key & 0x80000000) === 0 && src.jitter.targetDelay > deepest) deepest = src.jitter.targetDelay;
    }
    return deepest;
  }

  /** One frame from the wasm decoder, or null. A trap ends the decoder for good. */
  opusDecode(src, bytes, mode) {
    const w = this.opusWasm;
    if (!w) return null;
    try {
      if (!src.opus) {
        // A share's sound decodes in stereo (row 5.3); a mono packet plays on both sides
        const stereo = src.share && w.opus_new_stereo;
        src.opus = stereo ? w.opus_new_stereo() : w.opus_new();
        if (!src.opus) return null;
        src.channels = stereo ? 2 : 1;
      }
      // A packet over the limit is refused, never cut into a different one
      // (S-050): the frame is lost, and concealment covers it
      if (bytes && bytes.length > OPUS_MAX_PACKET) return null;
      const len = bytes ? bytes.length : 0;
      if (len > 0) {
        new Uint8Array(w.memory.buffer, w.opus_input(src.opus), len).set(bytes.subarray(0, len));
      }
      if (w.opus_decode(src.opus, len, mode) !== FRAME) return null;
      src.opusMode = mode; // what made the last frame: the bars count an FEC rebuild as heard
      return bound(new Float32Array(w.memory.buffer, w.opus_output(src.opus), FRAME * src.channels).slice());
    } catch (e) {
      // A panic in the decoder is a trap, and its memory is not to be trusted
      // after one: every voice falls back to the silence path.
      this.opusWasm = null;
      this.port.postMessage({ type: "opus-failed", error: String(e) });
      return null;
    }
  }

  freeOpus(src) {
    if (src.opus && this.opusWasm) {
      try {
        this.opusWasm.opus_free(src.opus);
      } catch {
        this.opusWasm = null;
      }
    }
    src.opus = 0;
  }

  dropSources() {
    for (const src of this.sources.values()) this.freeOpus(src);
    this.sources.clear();
  }

  /**
   * One frame of a share's stereo sound (row 5.3: FRAME interleaved pairs) into the mix: its left
   * side to the left times `targetL`, its right to the right times `targetR`, ramped across the
   * frame, so a placement pans the pair as a balance and never folds it to mono. A share has no
   * effect, room or muffle (l4f-audio `SourceChain::render_stereo`). After a gap it fades in pair
   * by pair; its last pair is where a fade out starts.
   */
  renderStereo(src, r, targetL, targetR) {
    const stepL = (targetL - src.gainL) / FRAME;
    const stepR = (targetR - src.gainR) / FRAME;
    let gl = src.gainL;
    let gr = src.gainR;
    const fadeIn = src.gap;
    let sum = 0;
    for (let i = 0; i < FRAME; i++) {
      const w = fadeIn && i < FADE ? i / FADE : 1;
      const l = r[2 * i] * w;
      const rr = r[2 * i + 1] * w;
      sum += 0.5 * (l * l + rr * rr);
      this.mixL[i] += l * gl;
      this.mixR[i] += rr * gr;
      gl += stepL;
      gr += stepR;
    }
    src.gap = false;
    src.last = r[2 * FRAME - 2];
    src.lastR = r[2 * FRAME - 1];
    src.stereoLast = true;
    src.fx.level = Math.sqrt(sum / FRAME);
    src.gainL = targetL;
    src.gainR = targetR;
  }

  /** Pull one 20 ms frame from every source and mix into this.mixL/mixR. */
  pullFrame() {
    this.mixL.fill(0);
    this.mixR.fill(0);
    for (const [key, src] of this.sources) {
      if (currentTime - src.lastActivity >= SOURCE_IDLE_PRUNE) {
        this.freeOpus(src);
        this.sources.delete(key);
        continue;
      }
      // Screen-share audio is never a radio, exactly as on the desktop
      const isScreenAudio = (key & 0x80000000) !== 0;
      const chosen = isScreenAudio ? undefined : this.userFx.get(key);
      const fx = chosen ? chosen[0] : FX_NONE;
      const fxp = preset(fx);
      // A game puts every lane where it says the listener is; otherwise each
      // lane carries its own. [water, reverb].
      const room =
        this.sdkRoom && !isScreenAudio
          ? this.sdkRoom
          : [chosen ? chosen[3] : 0, chosen ? chosen[2] : 0];
      // Nothing to play: a radio closes its squelch, at once on an
      // end-of-transmission and after a pause otherwise. Without this a
      // browser radio would squelch open once and never close.
      // Nothing follows a sequenced end: what waits for a full cushion plays
      // now. An unsequenced one (a 1.14 desktop talker) can land after the
      // next phrase's first packet, which must keep its cushion.
      if (src.eotReceived && src.eotSequenced) src.jitter.endBuffering();
      src.jitter.conceals = !!this.opusWasm;
      const drained = src.eotReceived && src.jitter.isEmpty;
      if (drained) {
        src.jitter.reset();
        src.eotReceived = false;
      }
      const popped = drained ? null : src.jitter.pop();
      const concealed = popped === LOST;
      const fecNext =
        this.tap !== null && concealed && !src.jitter.stretched && src.jitter.peekNext() instanceof Uint8Array;
      let r = this.decoded(src, popped);
      if (this.tap) this.tapCount(src, popped, r, fecNext, drained);
      if (r === null || r === LOST) {
        src.shed = null; // nothing it could fade into follows
        if (r === LOST) {
          this.framesLost++; // silence: no wasm decoder to conceal with
          this.countVoice(src, isScreenAudio, concealed, true);
        }
        const wasPlaying = !src.gap;
        src.gap = true;
        // A lost packet is not a pause: the speaker is still talking, we simply
        // did not receive that frame. Counting it as idle closed a radio's
        // squelch a fifth of a second into a loss burst and opened it again on
        // the next packet that arrived, so a listener heard two bursts in the
        // middle of a sentence that a desktop listener hears whole.
        const owed = r === LOST ? src.fx.burst : fxStop(src.fx, fx, drained);
        if (r === LOST) src.fx.level = 0;
        if (this.deafened) {
          src.fx.burst = 0; // deafened drops the burst rather than owing it
          src.fx.level = 0;
          continue;
        }
        // The lane stops mid-waveform; a step to zero is a click. A stereo share's two sides
        // each decay from their own last sample.
        if (wasPlaying && (src.last !== 0 || src.lastR !== 0)) {
          const lastR = src.stereoLast ? src.lastR : src.last;
          for (let i = 0; i < FADE; i++) {
            const g = 1 - (i + 1) / FADE;
            this.mixL[i] += src.last * g * src.gainL;
            this.mixR[i] += lastR * g * src.gainR;
          }
        }
        // A reverb tail outlives the voice that caused it, so the lane's room
        // keeps running here even with nothing left to play — the *tail*, never
        // the settings. A lane sitting at reverb 6 with nobody talking has an
        // empty bank, and asking the settings ran four combs and a 27 kB wipe
        // per lane per frame for as long as the source lived. Same rule as
        // `SourceChain::stop` in l4f-audio/src/mixer.rs.
        if (owed > 0 || src.room.tail > 0) {
          const tail = this.laneScratch;
          tail.fill(0);
          for (let i = 0; i < Math.min(owed, FRAME); i++) {
            tail[i] = fxSample(src.fx, 0, fxp ? fxp.lpA : FX_LP_A, fxp);
          }
          src.room.applyMono(tail, room[0], room[1], owed > 0);
          for (let i = 0; i < FRAME; i++) {
            this.mixL[i] += tail[i] * src.gainL;
            this.mixR[i] += tail[i] * src.gainR;
          }
        }
        src.fx.level = 0;
        continue;
      }
      if (concealed) this.framesLost++;
      else this.framesPlayed++;
      this.countVoice(src, isScreenAudio, concealed, concealed && src.opusMode !== OPUS_FEC);
      if (isScreenAudio && !concealed && src.ts) {
        // Row 5.6: which sender time this share's sound plays now (its graph time), every
        // fifth frame: the page holds the share's picture to it
        const seq = src.jitter.played[(src.jitter.playedAt + PLAYED_MEMORY - 1) % PLAYED_MEMORY];
        const ts = src.ts.get(seq);
        src.tsReported = (src.tsReported ?? 0) + 1;
        if (ts !== undefined && src.tsReported % 5 === 1) {
          this.port.postMessage({ type: "share-playing", source: key, ts, at: currentTime });
        }
      }
      if (src.shed) {
        if (isStereo(src.shed) === isStereo(r)) (isStereo(r) ? crossfadeFrames : crossfadeInto)(src.shed, r);
        src.shed = null;
      }
      // A cushion that stayed deep for a second: play the louder of this frame
      // and the next, so the one skipped is the one least missed (jitter.rs
      // take_surplus). Faded from the frame that would have played, as the
      // desktop mixer does: at once, or at the start of the frame after.
      if (src.jitter.takeSurplus()) {
        if (this.tap) this.tap.sheds++;
        // Decoded even when dropped, so the Opus state runs on
        const popNext = src.jitter.pop();
        const next = this.decoded(src, popNext);
        if (popNext === LOST) this.framesLost++;
        if (next === LOST) {
          // nothing to compare with
        } else if (next) {
          if (popNext !== LOST) this.framesPlayed++;
          if (energy(next) > energy(r)) {
            if (isStereo(r) === isStereo(next)) (isStereo(r) ? crossfadeFrames : crossfadeInto)(r, next);
            r = next;
          } else {
            src.shed = next;
          }
        }
      }
      if (this.deafened) {
        src.gap = true;
        continue; // popped so the buffer keeps flowing
      }
      // Screen-audio sources (high bit set) play at the share sound's own volume (row 5.7)
      const gain = isScreenAudio ? this.shareVolume : (this.userVolumes.get(key) ?? 1);
      // Spatial placement, if any: [gainL, gainR, lowpass coefficient].
      // Gains ramp across the frame — a step would click.
      const placement = this.spatial.get(key);
      const targetL0 = gain * (placement ? placement[0] : 1);
      const targetR0 = gain * (placement ? placement[1] : 1);
      // The listener's own muffle is the filter only, never a level cut, and
      // a radio is never muffled on top of its own band-limit.
      let lpA = Math.min(placement ? placement[2] : 1, chosen ? chosen[1] : 1);
      if (fxp) lpA = Math.min(lpA, fxp.lpA);
      // The makeup rides the same ramp as everything else, so switching preset
      // mid-sentence changes the voice without stepping the level.
      const makeup = fxp ? fxp.gain : 1;
      const targetL = targetL0 * makeup;
      const targetR = targetR0 * makeup;
      if (!src.primed) {
        src.gainL = targetL;
        src.gainR = targetR;
        src.primed = true;
      }
      if (isStereo(r)) {
        this.renderStereo(src, r, targetL, targetR);
        continue;
      }
      const n = Math.min(r.length, FRAME);
      fxStart(src.fx, fx);
      const stepL = (targetL - src.gainL) / n;
      const stepR = (targetR - src.gainR) / n;
      let gl = src.gainL;
      let gr = src.gainR;
      // Effect, then this lane's room, then the pan: a radio in a cave is a
      // radio, in a cave.
      const lane = this.laneScratch.subarray(0, n);
      for (let i = 0; i < n; i++) lane[i] = fxSample(src.fx, r[i], lpA, fxp);
      src.room.applyMono(lane, room[0], room[1], true);
      // Starting after silence: the first sample is wherever the waveform is.
      if (src.gap) {
        for (let i = 0; i < Math.min(FADE, n); i++) lane[i] *= i / FADE;
      }
      src.gap = false;
      src.last = lane[n - 1];
      src.stereoLast = false;
      let sum = 0;
      for (let i = 0; i < n; i++) {
        const s = lane[i];
        sum += s * s;
        this.mixL[i] += s * gl;
        this.mixR[i] += s * gr;
        gl += stepL;
        gr += stepR;
      }
      // Pre-fader, but after the makeup: a loud preset must not read quiet
      src.fx.level = Math.sqrt(sum / n) * makeup;
      src.gainL = targetL;
      src.gainR = targetR;
    }
    // A limiter, not a clamp, and on quiet frames too so its release
    // carries on between bursts (mixer.rs `Limiter`).
    for (let i = 0; i < FRAME; i++) {
      const l = this.mixL[i];
      const r = this.mixR[i];
      const peak = Math.max(Math.abs(l), Math.abs(r));
      if (peak >= this.limitEnv) {
        this.limitEnv = peak;
        this.limitHold = LIMIT_HOLD;
      } else if (this.limitHold > 0) {
        this.limitHold--;
      } else {
        this.limitEnv = peak + LIMIT_RELEASE * (this.limitEnv - peak);
      }
      const g = this.limitEnv > LIMIT_CEILING ? LIMIT_CEILING / this.limitEnv : 1;
      this.mixL[i] = l * g;
      this.mixR[i] = r * g;
    }
    // Meters get their own cadence: the packet counters below are happy at
    // 500 ms, a meter at 500 ms looks broken.
    if (++this.levelFrames >= LEVEL_INTERVAL_FRAMES) {
      this.levelFrames = 0;
      const levels = [];
      for (const [key, src] of this.sources) {
        if ((key & 0x80000000) === 0) levels.push([key, src.fx.level]);
      }
      this.port.postMessage({ type: "levels", levels });
    }
    if (++this.pullsSinceReport >= STATS_INTERVAL_FRAMES) {
      this.pullsSinceReport = 0;
      const jitter = this.voiceJitter();
      if (
        this.lastReported[0] !== this.framesPlayed ||
        this.lastReported[1] !== this.framesLost ||
        this.lastJitter !== jitter
      ) {
        this.lastReported = [this.framesPlayed, this.framesLost];
        this.lastJitter = jitter;
        const [voiceFrames, voiceConcealed, voiceNetLost, voiceFec, voiceStall] = this.voiceCounts;
        const [shareFrames, shareConcealed, shareNetLost] = this.shareCounts;
        this.port.postMessage({
          type: "stats", played: this.framesPlayed, lost: this.framesLost, voiceFrames, voiceConcealed, voiceNetLost,
          voiceFec, voiceStall, jitter, shareFrames, shareConcealed, shareNetLost,
        });
      }
    }
  }

  process(_inputs, outputs) {
    const out = outputs[0];
    if (!out || out.length === 0) return true;
    const left = out[0];
    const right = out.length > 1 ? out[1] : null;
    let o = 0;
    while (o < left.length) {
      if (this.mixPos >= FRAME) {
        this.pullFrame();
        this.mixPos = 0;
      }
      const take = Math.min(FRAME - this.mixPos, left.length - o);
      if (right) {
        left.set(this.mixL.subarray(this.mixPos, this.mixPos + take), o);
        right.set(this.mixR.subarray(this.mixPos, this.mixPos + take), o);
      } else {
        // Mono destination: the downmix, so a placed voice is still audible
        for (let i = 0; i < take; i++) {
          left[o + i] = 0.5 * (this.mixL[this.mixPos + i] + this.mixR[this.mixPos + i]);
        }
      }
      this.mixPos += take;
      o += take;
    }
    // Any further channels (surround) get the downmix
    for (let c = 2; c < out.length; c++) {
      for (let i = 0; i < left.length; i++) out[c][i] = 0.5 * (left[i] + right[i]);
    }
    if (this.tap) this.tapOut(left, right);
    return true;
  }
}

registerProcessor("voipc-mixer", MixerProcessor);
