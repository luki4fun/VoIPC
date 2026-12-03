// Web audio pipeline. Capture: microphone -> GainNode (input gain) -> capture
// worklet (20 ms frames + level) -> VAD -> WebCodecs Opus encoder -> encrypted
// voice datagrams. Playback: voice / screen-audio datagrams -> one WebCodecs
// Opus decoder per source -> mixer worklet (jitter buffer + mix) -> master
// gain -> speakers.
//
// Port of the voice parts of client/src-tauri/src/network.rs
// (spawn_capture_encode_task, voice_mixer_task, udp_receiver_task) and the
// voice commands in client/src-tauri/src/commands.rs. Every event name and
// payload matches what the Rust backend emits.

import { emit } from "./events";
import { wasm } from "./wasm";
import type { AudioApi, CallStats, SessionContext } from "./types";
import { uplinkPercent } from "./uplink";
import { callStatsOf, playbackUnderruns, type VoiceCounts } from "./call-stats";
import { ContextWatch, inputComesBack, outputChange } from "./audio-lifecycle";
import {
  DEFAULT_RANGE,
  FLAT,
  MAX_LEVEL,
  MAX_MUFFLE,
  defaultListener,
  defaultSource,
  gains as spatialGains,
  muffleLpA,
  testSource,
  testVoiceFrame,
  type Gains,
  type Listener,
  type ProximityMode,
  type Source as SpatialSource,
} from "../../lib/spatial";
// One copy of the effect chain, shared with the mixer worklet. Importing it
// here runs its module body on the main thread, which is what the three
// `globalThis ??=` lines at the top of that file exist for.
import {
  FX_NONE,
  ReverbWater,
  applySenderFx,
  effectFromId,
  newFxState,
  preset,
} from "./worklets/mixer-worklet.js";

/** One scalable effect's level, rounded and clamped to its scale. */
const clamp10 = (v: number, max: number) => Math.min(Math.max(Math.round(v), 0), max);

const SAMPLE_RATE = 48_000;
const FRAME_US = 20_000;
/** The loss the voice encoder's in-band FEC is tuned for, percent (native: encoder.rs
 *  FEC_EXPECTED_LOSS_PERC, chosen on libopus 1.6.1 by the voice bench). */
const FEC_EXPECTED_LOSS_PERC = 5;

/**
 * The worklet's Opus decoder (crates/voipc-opus-wasm), fetched once here: a
 * worklet cannot fetch. The bytes go to the worklet, which compiles them —
 * Chromium will not hand a compiled `WebAssembly.Module` to an AudioWorklet
 * (the port fires `messageerror`). `null` when it cannot be had; WebCodecs
 * then decodes as before.
 */
let opusBytes: Promise<ArrayBuffer | null> | null = null;
function fetchOpus(): Promise<ArrayBuffer | null> {
  opusBytes ??= fetch(new URL("../../lib/wasm/voipc_opus.wasm", import.meta.url))
    .then((r) => (r.ok ? r.arrayBuffer() : Promise.reject(new Error(`HTTP ${r.status}`))))
    .catch((e) => {
      console.warn("no wasm Opus decoder for the worklet, using WebCodecs:", e);
      return null;
    });
  return opusBytes;
}
/** Set on the mixer key of screen-share audio sources (network.rs SCREEN_AUDIO_FLAG). */
const SCREEN_AUDIO_FLAG = 0x8000_0000;
/** Decoders with no packets for this long are dropped (mirrors the mixer). */
const SOURCE_IDLE_PRUNE_MS = 60_000;
const SPEAKING_TIMEOUT_MS = 500;
const SPEAKING_SWEEP_MS = 300;
/**
 * Copies of every end of transmission and the gap between them: one copy is a single point of loss,
 * and back-to-back copies are lost together (network.rs `EOT_COPIES`).
 */
const EOT_COPIES = 3;
const EOT_REPEAT_MS = 20;
/** How far back a voice sequence still counts as before another (voice_mix.rs `SEQ_WINDOW`). */
const SEQ_WINDOW = 1000;
/** `a` is `b` or after it, by less than SEQ_WINDOW (wrap-safe). */
const atOrAfter = (a: number, b: number) => ((a - b) >>> 0) < SEQ_WINDOW;
/** "Waiting for media key" warning after this long without a key. */
const KEY_MISSING_WARN_MS = 2_000;
/** vad.rs: 300 ms hold / 20 ms frames. */
const VAD_HOLD_FRAMES = 15;
const CAPTURE_RESTART_MS = 1_000;
const MIC_TEST_EMIT_MS = 45;
/**
 * Mixer key of the settings panel's spatial test: above any session id and
 * clear of SCREEN_AUDIO_FLAG, so it collides with no real source.
 */
const SPATIAL_TEST_KEY = 0x7fff_fffe;
/** Mixer key of the mic test's self-monitoring, one below the spatial test. */
const SIDETONE_KEY = 0x7fff_fffd;
/** Frames kept queued ahead of the worklet (its jitter buffer wants 2 to start). */
const SPATIAL_TEST_LEAD = 3;
const SPATIAL_TEST_TICK_MS = 20;
/** How long the output test spends in each ear (commands.rs OUTPUT_TEST_SIDE). */
const OUTPUT_TEST_SIDE_MS = 1_200;

/** How often we look at our position while syncing it (network.rs beacon). */
const POSITION_TICK_MS = 100;
/** Re-announce even an unmoved position this often, so late joiners converge. */
const POSITION_KEEPALIVE_MS = 1_000;

type VoiceMode = "ptt" | "vad" | "always_on";

/** The settings panel's spatial test while it runs (app_state.rs SpatialTest). */
interface SpatialTest {
  mode: ProximityMode;
  /** Wall clock the orbit started: what the gains and the panel's label use. */
  startedMs: number;
  /** Audio clock at the same moment: what frame scheduling uses. */
  startedAt: number;
  sample: number;
  sequence: number;
  posted: number;
  timer: ReturnType<typeof setInterval>;
}
type AudioDeviceInfo = { name: string; is_default: boolean };

interface CaptureFrame {
  /** Transferred from the worklet, so always backed by a plain ArrayBuffer. */
  pcm: Float32Array<ArrayBuffer>;
  levelDb: number;
  /** The graph time (AudioContext clock, s) of the frame's first sample. */
  t?: number;
}

// Push-to-talk keeps the microphone open between presses (1.15, as the
// desktop's network.rs) and sends by when each sample reached the graph:
// - a release counts from the graph's clock when it comes in: every sample
//   before it was already in the graph, so captured before the release;
// - a press counts from the clock plus the input's latency (the samples
//   still on their way from the device were captured before the press) and a
//   margin. The reported latency is taken only above a cautious floor: what
//   a browser reports can leave out the source node's FIFO and the graph's
//   buffering (Chromium's getSettings().latency is the capture buffer's 10 ms),
//   and samples from before the press must never go out (1.15.0 review F3).
//   A warm press then loses at most about 60 ms of onset.
const PTT_PRESS_MARGIN_S = 0.01;
const PTT_DEFAULT_LATENCY_S = 0.05;
/** What Chromium's own processing (its echo canceller, its noise suppressor)
 *  still spreads from before the press, then a fade in; and a fade out. */
const PTT_SETTLE_S = 0.005;
const PTT_RAMP_S = 0.005;

/** One remote audio stream: its decoder and the sequences awaiting output. */
interface Source {
  decoder: AudioDecoder;
  /** Sequence numbers of chunks submitted to the decoder, in order. */
  pending: number[];
  /** An EOT that arrived while frames were still decoding: posted after them. */
  eotAfter: boolean;
  /** Where that EOT said the next phrase starts (0: not said). */
  eotSequence: number;
  lastActivity: number;
}

/** A finite number in [lo, hi], or `fallback` (commands.rs does the same). */
function finite(v: number | undefined, fallback: number, lo: number, hi: number): number {
  const n = v == null || !Number.isFinite(v) ? fallback : v;
  return Math.min(Math.max(n, lo), hi);
}

function describeError(e: unknown): string {
  if (e instanceof DOMException) {
    if (e.name === "NotAllowedError") return "Microphone access denied";
    if (e.name === "NotFoundError") return "No microphone found";
    if (e.name === "NotReadableError") return "Microphone is in use by another application";
  }
  return e instanceof Error ? e.message : String(e);
}

/** The microphone chosen by name is not listed (dive 6 F8). */
/**
 * Move a gain to `value` over about 10 ms instead of stepping it (1.15 T2.6,
 * op F8): setting `.value` is an instant step since Chrome dropped
 * AudioParam dezippering, and a slider moved during speech clicked (a drag
 * buzzed). The time constant reaches 99 % in about 46 ms.
 */
export function rampGain(param: AudioParam, value: number, now: number): void {
  param.cancelScheduledValues(now);
  param.setValueAtTime(param.value, now);
  param.setTargetAtTime(value, now, 0.01);
}

class DeviceGone extends Error {}

function fallbackDeviceName(kind: MediaDeviceKind, index: number): string {
  return `${kind === "audioinput" ? "Microphone" : "Speaker"} ${index + 1}`;
}

/** Microphone -> gain -> capture worklet, delivering 20 ms mono frames. */
class Capture {
  onended: (() => void) | null = null;

  private constructor(
    private readonly stream: MediaStream,
    private readonly source: MediaStreamAudioSourceNode,
    private readonly gainNode: GainNode,
    private readonly node: AudioWorkletNode,
    /** Whether closing may stop the stream's tracks (false: it is borrowed). */
    private readonly ownsStream = true,
  ) {}

  static async open(
    ac: AudioContext,
    deviceId: string | undefined,
    noiseSuppression: boolean,
    gain: number,
    onFrame: (f: CaptureFrame) => void,
  ): Promise<Capture> {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        deviceId: deviceId ? { exact: deviceId } : undefined,
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression,
        autoGainControl: true,
      },
    });
    const source = ac.createMediaStreamSource(stream);
    const gainNode = ac.createGain();
    gainNode.gain.value = gain;
    const node = new AudioWorkletNode(ac, "voipc-capture", {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      channelCount: 1,
      channelCountMode: "explicit",
    });
    source.connect(gainNode);
    gainNode.connect(node);
    // The worklet outputs silence; connecting it makes the graph pull it.
    node.connect(ac.destination);
    node.port.onmessage = (e: MessageEvent<CaptureFrame>) => onFrame(e.data);
    const cap = new Capture(stream, source, gainNode, node);
    for (const t of stream.getAudioTracks()) t.onended = () => cap.onended?.();
    return cap;
  }

  /** The input's latency in seconds, as the browser reports it (null: it does not). */
  latencyS(): number | null {
    const track = this.stream.getAudioTracks()[0] as any;
    const stats = track?.stats?.latency; // ms, Chromium 120+
    if (typeof stats === "number" && stats >= 0 && stats < 1000) return stats / 1000;
    const set = track?.getSettings?.().latency; // s
    return typeof set === "number" && set >= 0 && set < 1 ? set : null;
  }

  /**
   * Same 20 ms frames, but from a stream we already have: the desktop audio
   * getDisplayMedia handed us while sharing. The stream belongs to the caller,
   * so `close()` leaves its tracks running.
   */
  static fromStream(
    ac: AudioContext,
    stream: MediaStream,
    onFrame: (f: CaptureFrame) => void,
  ): Capture {
    const source = ac.createMediaStreamSource(stream);
    const gainNode = ac.createGain();
    const node = new AudioWorkletNode(ac, "voipc-capture", {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      channelCount: 1,
      channelCountMode: "explicit",
    });
    source.connect(gainNode);
    gainNode.connect(node);
    node.connect(ac.destination);
    node.port.onmessage = (e: MessageEvent<CaptureFrame>) => onFrame(e.data);
    const cap = new Capture(stream, source, gainNode, node, false);
    for (const t of stream.getAudioTracks()) t.onended = () => cap.onended?.();
    return cap;
  }

  setGain(gain: number): void {
    rampGain(this.gainNode.gain, gain, this.gainNode.context.currentTime);
  }

  setNoiseSuppression(on: boolean): void {
    for (const t of this.stream.getAudioTracks()) {
      t.applyConstraints({ noiseSuppression: on }).catch(() => {});
    }
  }

  close(): void {
    this.onended = null;
    this.node.port.onmessage = null;
    this.source.disconnect();
    this.gainNode.disconnect();
    this.node.disconnect();
    for (const t of this.stream.getTracks()) {
      t.onended = null;
      if (this.ownsStream) t.stop();
    }
  }
}

export class AudioEngine implements AudioApi {
  private ctx: SessionContext | null = null;

  // Persisted settings (applySettings / setters)
  private _muted = false;
  private _deafened = false;
  private volume = 1;
  private inputGain = 1;
  private noiseSuppression = true;
  private voiceMode: VoiceMode = "ptt";
  private vadThresholdDb = -40;
  private inputDevice: string | null = null;
  private outputDevice: string | null = null;

  // Audio graph (created lazily; resumed from user-gesture paths)
  private audioContext: AudioContext | null = null;
  private graphReady: Promise<void> | null = null;
  private mixer: AudioWorkletNode | null = null;
  private masterGain: GainNode | null = null;
  private gestureArmed = false;
  /** Resumes a stopped context, or asks for a click (1.15 T5.2; audio-lifecycle.ts). */
  private ctxWatch: ContextWatch | null = null;
  /** The chosen output last said to be missing (one note per loss). */
  private saidMissingOutput: string | null = null;
  private devicesWatched = false;

  // Transmit
  /** The microphone is open for voice (push-to-talk: from the first press until mute,
   *  deafen, a mode's own stop or leave; it stays open between presses). */
  private transmitting = false;
  /** Push-to-talk: the key is down. */
  private pttHeld = false;
  /** Push-to-talk: graph times the current press sends from and to (null: none / not yet). */
  private pttOpenAt: number | null = null;
  private pttCloseAt: number | null = null;
  /**
   * Bumped by every start, stop and device switch of the voice capture (and
   * `micTestGen` of the mic test). Opening a device takes a while, and a stop
   * and a new start in that time used to let two opens land: the later one
   * overwrote the earlier, which stayed live with nothing able to close it.
   * An open whose generation has moved on closes itself instead.
   */
  private captureGen = 0;
  private micTestGen = 0;
  private capture: Capture | null = null;
  /** `capture` opened on the microphone chosen by name, not on the default (dive 6 F8). */
  private captureChosen = false;
  /** The chosen microphone last said to be missing, so a press does not say it again. */
  private saidMissing: string | null = null;
  /**
   * Set from a leave (or a seat the relay gave unasked, which is left) until the relay's
   * answer: the microphone shuts at once and stays shut (dive 6 F10). The answer is `detach`
   * (the lobby) or `onChannelChanged` (a seat somewhere new); `attach` starts over.
   */
  private leaving = false;

  /** A leave of ours is out and the relay has not answered it yet (`closeForLeave`). */
  get leavePending(): boolean {
    return this.leaving;
  }
  private captureRestartTimer: ReturnType<typeof setTimeout> | null = null;
  private encoder: AudioEncoder | null = null;
  /** Ask the voice encoder for a constant bitrate; off only once a browser refused it. */
  private voiceCbr = true;
  private encodeTimestampUs = 0;
  private vadSilentCount = VAD_HOLD_FRAMES + 1;
  private vadActive = false;
  /** Whether the last captured frame went on air: an edge ends the phrase. */
  private wasOnAir = false;
  private levelDb = -96;
  private keyMissingSince: number | null = null;
  private keyMissingEmitted = false;
  /** A browser without an Opus decoder is reported once, not per packet. */
  private noDecoderEmitted = false;

  // Mic test
  private micTestActive = false;
  private sidetoneSequence = 0;
  /** Latest per-source RMS from the worklet, for the mixer's meters. */
  private sourceLevels: [number, number][] = [];
  private micTest: Capture | null = null;
  /** The output test, while it runs: its source, its panner, and its timer. */
  private outputTest: {
    source: AudioBufferSourceNode;
    panner: StereoPannerNode;
    timer: ReturnType<typeof setInterval>;
    left: boolean;
  } | null = null;
  /** Set while the graph is coming up for the output test (start is async). */
  private outputTestStarting = false;
  private lastMicLevelEmit = 0;

  // Playback
  private sources = new Map<number, Source>();
  private userVolumes = new Map<number, number>();
  /**
   * user id -> one incoming lane, as the listener set it:
   * [effect id, muffle coefficient, muffle level, reverb, water].
   * The muffle level is kept so a strip can show what was picked; the worklet
   * only ever needs the coefficient.
   */
  private userFx = new Map<number, [number, number, number, number, number]>();
  /**
   * Our own microphone's lane: the same four controls an incoming one has, and
   * the state its filters and delay lines carry between frames.
   */
  private senderFx = FX_NONE;
  private senderFxState = newFxState();
  private senderRoom = new ReverbWater();
  private senderMuffleA = 1;
  private senderMuffle = 0;
  private senderReverb = 0;
  private senderWater = 0;
  /**
   * The mic test's own filters and delay lines, so it never fights the live
   * chain. Both halves: sharing `senderFxState` meant two capture streams
   * advancing one set of filters in alternation, which is a discontinuity in
   * every transmitted frame — and the squelch bookkeeping of one closing the
   * other's transmission.
   */
  private sidetoneFxState = newFxState();
  private sidetoneRoom = new ReverbWater();
  private framesPlayed = 0;
  private framesLost = 0;
  /** The voice lanes' [frames, concealed, network-lost] for the connection bars, then
   *  [FEC-rebuilt, stall] for the stats panel. */
  private voiceCounts: VoiceCounts = [0, 0, 0, 0, 0];
  /** The deepest voice lane's jitter target, in frames (the stats panel). */
  private voiceJitter = 0;
  /** The relay's last [listeners, lossy listeners] of our voice (the stats panel). */
  private voiceListeners: [number, number] | null = null;
  /** The relay's last count of our voice lost on its way there (VoiceLossSummary,
   *  protocol 27), per thousand, and when it came (performance.now(); null: never). */
  private uplinkPermille = 0;
  private uplinkAt: number | null = null;
  /** The mixer worklet decodes Opus itself: packets go to it undecoded. */
  private opusInWorklet = false;
  private screenAudioRecv = 0;
  private screenAudioSent = 0;
  /** Desktop-audio capture while sharing our screen (share.ts drives it). */
  private screenCapture: Capture | null = null;
  private screenEncoder: AudioEncoder | null = null;
  /** Set while the audio graph is coming up for a share (start is async). */
  private screenAudioStarting = false;
  /** An encoder that failed is not rebuilt every 20 ms; reported once instead. */
  private screenEncoderFailed = false;
  private screenEncodeTimestampUs = 0;
  /** session_id -> last voice packet time (edge-triggered speaking indicator). */
  private speaking = new Map<number, number>();
  /**
   * session_id -> the newest voice sequence heard and the last end of transmission taken: a repeated
   * or stale copy of an end is not news (the worklet's lane keeps the same rule for the audio).
   */
  private eotOrder = new Map<number, { newest: number | null; end: number | null }>();
  /** Voice frames numbered so far: an end's repeats stop once this moves (a new phrase began). */
  private voiceNumbered = 0;
  private sweepTimer: ReturnType<typeof setInterval> | null = null;

  // Proximity chat. Mirrors SpatialState in client/src-tauri/src/app_state.rs:
  // positions are local, only "sync my position" puts ours on the wire.
  private proximity: ProximityMode = "off";
  private spatialEnabled = true;
  private screenAudioSpatial = true;
  private positionSync = false;
  private listener: Listener = defaultListener();
  private positions = new Map<number, SpatialSource>();
  private positionSequence = 0;
  private beaconTimer: ReturnType<typeof setInterval> | null = null;
  /** Our position moved since the last beacon. */
  private positionDirty = false;
  private positionSentAt = 0;
  private spatialTest: SpatialTest | null = null;

  get muted(): boolean {
    return this._muted;
  }

  get deafened(): boolean {
    return this._deafened;
  }

  // ── Session lifecycle ────────────────────────────────────────────────

  attach(ctx: SessionContext): void {
    this.ctx = ctx;
    this.leaving = false;
    // Each call says once that the chosen microphone is missing (review R3)
    this.saidMissing = null;
    this.framesPlayed = 0;
    this.framesLost = 0;
    this.voiceCounts = [0, 0, 0, 0, 0];
    this.voiceJitter = 0;
    this.voiceListeners = null;
    this.uplinkAt = null;
    this.screenAudioRecv = 0;
    this.screenAudioSent = 0;
    this.keyMissingSince = null;
    this.keyMissingEmitted = false;
    this.noDecoderEmitted = false;
    this.userVolumes.clear();
    // Per-user effects die with the connection: a user id is a session id,
    // and the next one hands it to somebody else. The room is the listener's
    // and survives, like the spatial preferences.
    this.userFx.clear();
    this.clearPositions();
    this.positionSync = false;
    this.proximity = "off";
    this.mixer?.port.postMessage({ type: "reset" });
    if (!this.sweepTimer) {
      this.sweepTimer = setInterval(() => this.sweep(), SPEAKING_SWEEP_MS);
    }
    if (!this.beaconTimer) {
      this.beaconTimer = setInterval(() => this.sendPositionBeacon(), POSITION_TICK_MS);
    }
    this.ensureGraph().catch((e) => {
      emit("audio-device-error", { error: describeError(e) });
    });
  }

  detach(): void {
    this.ctx = null;
    // Out of the call: no banner
    this.ctxWatch?.check();
    this.leaving = false;
    this.transmitting = false;
    this.pttHeld = false;
    this.pttOpenAt = null;
    this.pttCloseAt = null;
    this.stopCapture();
    this.stopScreenAudio();
    this.dropSources();
    this.mixer?.port.postMessage({ type: "clear" });
    this.speaking.clear();
    this.eotOrder.clear();
    this.clearPositions();
    this.positionSync = false;
    this.proximity = "off";
    if (this.sweepTimer) {
      clearInterval(this.sweepTimer);
      this.sweepTimer = null;
    }
    if (this.beaconTimer) {
      clearInterval(this.beaconTimer);
      this.beaconTimer = null;
    }
  }

  /**
   * A channel switch. `proximity` is the new channel's mode; leaving a
   * proximity channel drops every placement, so a stale layout can never
   * leak into the next channel.
   */
  onChannelChanged(proximity: ProximityMode = "off"): void {
    this.leaving = false;
    this.dropSources();
    this.mixer?.port.postMessage({ type: "clear" });
    this.positionSync = false;
    this.clearPositions();
    this.setProximityMode(proximity);
  }

  /**
   * The current channel's proximity mode changed (an admin or the creator
   * switched it). Turning it off drops every placement.
   */
  setProximityMode(proximity: ProximityMode): void {
    if (proximity === this.proximity) return;
    this.proximity = proximity;
    if (proximity === "off") {
      this.positionSync = false;
      this.clearPositions();
    }
    this.pushSpatialGains();
    // Same payload shape as network.rs, channel included
    const c = this.ctx;
    c?.emit("proximity-mode", { channel_id: c.channelId, mode: proximity });
  }

  // ── Incoming media ───────────────────────────────────────────────────

  onVoicePacket(bytes: Uint8Array): void {
    const c = this.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return; // never feed undecryptable audio anywhere
    let info;
    try {
      info = wasm().decryptVoicePacket(c.mediaKeys, c.channelId, bytes);
    } catch (e) {
      console.warn("voice decryption failed:", e);
      return;
    }
    this.feedSource(info.session_id, info.sequence, info.opus);
    const order = this.eotOrder.get(info.session_id);
    const seq = info.sequence >>> 0;
    if (!order) this.eotOrder.set(info.session_id, { newest: seq, end: null });
    else if (order.newest === null || atOrAfter(seq, order.newest) || !atOrAfter(order.newest, seq)) {
      order.newest = seq;
    }
    // Edge-triggered: only the first packet of a burst emits speaking:true;
    // the sweep and the EOT branch emit speaking:false and clear the entry.
    if (!this.speaking.has(info.session_id)) {
      c.emit("user-speaking", { user_id: info.session_id, speaking: true });
    }
    this.speaking.set(info.session_id, performance.now());
  }

  onEotPacket(bytes: Uint8Array): void {
    let info;
    try {
      info = wasm().parseVoiceHeader(bytes);
    } catch {
      return;
    }
    // Senders repeat it and say where the next phrase starts: a copy of the
    // end already taken, or one older than voice already heard, is not news
    // (a late copy would blink a talker who already went on).
    const sequence = info.sequence >>> 0;
    if (sequence !== 0) {
      const order = this.eotOrder.get(info.session_id) ?? { newest: null, end: null };
      if (order.end === sequence || (order.newest !== null && atOrAfter(order.newest, sequence))) return;
      order.end = sequence;
      this.eotOrder.set(info.session_id, order);
    }
    // The mixer resets the jitter buffer once the buffered tail drained. Frames
    // still in the decoder come out after this packet, and the worklet reads
    // any frame as "talking again": post it behind them, or it is cancelled.
    const src = this.sources.get(info.session_id);
    if (src && src.pending.length > 0) {
      src.eotAfter = true;
      src.eotSequence = sequence;
    } else this.mixer?.port.postMessage({ type: "eot", source: info.session_id, sequence });
    this.speaking.delete(info.session_id);
    this.ctx?.emit("user-speaking", { user_id: info.session_id, speaking: false });
  }

  onScreenAudioPacket(bytes: Uint8Array): void {
    const c = this.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return;
    let info;
    try {
      info = wasm().parseScreenAudioPacket(c.mediaKeys, c.channelId, bytes);
    } catch (e) {
      console.warn("screen audio decryption failed:", e);
      return;
    }
    this.feedSource((info.session_id | SCREEN_AUDIO_FLAG) >>> 0, info.sequence, info.opus);
    this.screenAudioRecv++;
  }

  private feedSource(key: number, sequence: number, opus: Uint8Array): void {
    // The worklet decodes it when it plays, in order, with FEC and PLC (H3-05)
    if (this.opusInWorklet && this.mixer) {
      const packet = opus.slice();
      this.mixer.port.postMessage({ type: "packet", source: key, sequence, opus: packet }, [packet.buffer]);
      return;
    }
    if (typeof AudioDecoder === "undefined") {
      // Silence would look like everyone else being quiet: say why, once.
      if (!this.noDecoderEmitted) {
        this.noDecoderEmitted = true;
        emit("audio-device-error", {
          error: "This browser has no WebCodecs audio decoder (needs Chrome/Edge 94+, Firefox 130+ or Safari 17+)",
        });
      }
      return;
    }
    let src = this.sources.get(key);
    if (!src) {
      src = this.createSource(key);
      this.sources.set(key, src);
    }
    src.lastActivity = performance.now();
    if (src.decoder.state !== "configured") return;
    // bernd: packets are decoded on arrival, so a reordered packet reaches
    // the Opus decoder out of order (the jitter buffer reorders the PCM).
    src.pending.push(sequence);
    src.eotAfter = false; // new audio cancels the EOT, the worklet's own rule
    try {
      src.decoder.decode(
        new EncodedAudioChunk({ type: "key", timestamp: sequence * FRAME_US, data: opus }),
      );
    } catch (e) {
      src.pending.pop();
      console.warn(`Opus decode submit failed for source ${key.toString(16)}:`, e);
    }
  }

  private createSource(key: number): Source {
    const src: Source = {
      decoder: null as unknown as AudioDecoder,
      pending: [],
      eotAfter: false,
      eotSequence: 0,
      lastActivity: 0,
    };
    src.decoder = new AudioDecoder({
      output: (data) => {
        const sequence = src.pending.shift();
        if (sequence === undefined || !this.mixer) {
          data.close();
          return;
        }
        const pcm = new Float32Array(data.numberOfFrames);
        const opts: AudioDataCopyToOptions = { planeIndex: 0 };
        if (data.format !== "f32" && data.format !== "f32-planar") opts.format = "f32-planar";
        try {
          data.copyTo(pcm, opts);
        } finally {
          data.close();
        }
        this.mixer.port.postMessage({ type: "frame", source: key, sequence, pcm }, [pcm.buffer]);
        if (src.eotAfter && src.pending.length === 0) {
          src.eotAfter = false;
          this.mixer.port.postMessage({ type: "eot", source: key, sequence: src.eotSequence });
        }
      },
      error: (e) => {
        console.warn(`Opus decode error from source ${key.toString(16)}: ${e.message}`);
        // The decoder is closed now; the next packet creates a fresh one
        this.sources.delete(key);
      },
    });
    src.decoder.configure({ codec: "opus", sampleRate: SAMPLE_RATE, numberOfChannels: 1 });
    return src;
  }

  private dropSources(): void {
    for (const src of this.sources.values()) {
      try {
        src.decoder.close();
      } catch {
        // already closed
      }
    }
    this.sources.clear();
  }

  /** 300 ms sweep: speaking timeouts (network.rs) and idle decoder pruning. */
  private sweep(): void {
    const now = performance.now();
    for (const [userId, t] of this.speaking) {
      if (now - t > SPEAKING_TIMEOUT_MS) {
        this.speaking.delete(userId);
        this.ctx?.emit("user-speaking", { user_id: userId, speaking: false });
      }
    }
    for (const [key, src] of this.sources) {
      if (now - src.lastActivity >= SOURCE_IDLE_PRUNE_MS) {
        this.sources.delete(key);
        try {
          src.decoder.close();
        } catch {
          // already closed
        }
      }
    }
  }

  // ── Audio graph ──────────────────────────────────────────────────────

  /** Creates the AudioContext, loads the worklets and builds the mixer once. */
  private async ensureGraph(): Promise<AudioContext> {
    if (!this.audioContext) {
      const fresh = new AudioContext({ sampleRate: SAMPLE_RATE });
      this.audioContext = fresh;
      // A call's sound that stops (another app, a Bluetooth reconnect, a phone
      // browser in the background) is started again, or the page asks for the
      // click the browser waits for
      this.ctxWatch = new ContextWatch(
        fresh,
        () => this.ctx !== null,
        (blocked) => emit("audio-context-blocked", { blocked }),
        () => this.armResumeOnGesture(fresh),
      );
      this.watchDevices();
    }
    const ac = this.audioContext;
    if (!this.graphReady) {
      this.graphReady = (async () => {
        await ac.audioWorklet.addModule(new URL("./worklets/capture-worklet.js", import.meta.url));
        await ac.audioWorklet.addModule(new URL("./worklets/mixer-worklet.js", import.meta.url));
        const master = ac.createGain();
        master.gain.value = this.volume;
        master.connect(ac.destination);
        const mixer = new AudioWorkletNode(ac, "voipc-mixer", {
          numberOfInputs: 0,
          numberOfOutputs: 1,
          // Stereo: proximity chat places voices left/right. A non-spatial
          // channel writes the same samples to both, as before.
          outputChannelCount: [2],
        });
        mixer.port.onmessage = (
          e: MessageEvent<{
            type: string;
            played: number;
            lost: number;
            voiceFrames: number;
            voiceConcealed: number;
            voiceNetLost: number;
            voiceFec?: number;
            voiceStall?: number;
            jitter?: number;
            levels: [number, number][];
          }>,
        ) => {
          if (e.data?.type === "stats") {
            this.framesPlayed = e.data.played;
            this.framesLost = e.data.lost;
            this.voiceCounts = [
              e.data.voiceFrames,
              e.data.voiceConcealed,
              e.data.voiceNetLost,
              e.data.voiceFec ?? 0,
              e.data.voiceStall ?? 0,
            ];
            this.voiceJitter = e.data.jitter ?? 0;
          } else if (e.data?.type === "levels") {
            this.sourceLevels = e.data.levels;
          } else if (e.data?.type === "opus-ready") {
            this.opusInWorklet = this.mixer === mixer;
          } else if (e.data?.type === "opus-failed") {
            // WebCodecs again, which plays a lost frame as silence
            console.warn("the worklet's Opus decoder failed:", (e.data as { error?: string }).error);
            this.opusInWorklet = false;
          }
        };
        mixer.connect(master);
        // A new worklet decodes nothing until its own decoder is ready
        this.opusInWorklet = false;
        void fetchOpus().then((bytes) => {
          if (bytes) mixer.port.postMessage({ type: "opus", bytes });
        });
        mixer.port.postMessage({ type: "deafen", value: this._deafened });
        for (const [userId, gain] of this.userVolumes) {
          mixer.port.postMessage({ type: "user-volume", userId, gain });
        }
        // A rebuilt graph (reconnect, output-device change) starts a fresh
        // worklet at its defaults, so everything local has to be replayed
        for (const [userId, [fx, lpA, , reverb, water]] of this.userFx) {
          mixer.port.postMessage({ type: "user-fx", userId, fx, lpA, reverb, water });
        }
        this.mixer = mixer;
        this.pushSpatialGains(mixer);
        this.masterGain = master;
        await this.applyOutputDevice();
      })().catch((e) => {
        this.graphReady = null;
        throw e;
      });
    }
    await this.graphReady;
    // Autoplay policy: only succeeds from a user gesture; never block on it
    if (ac.state !== "running") {
      ac.resume().catch(() => {});
      this.armResumeOnGesture(ac);
      // In a call: the banner, if the browser still waits for a click
      this.ctxWatch?.check();
    }
    return ac;
  }

  /** attach() runs when the server confirms a join, not on a click: resume on the first gesture. */
  private armResumeOnGesture(ac: AudioContext): void {
    if (this.gestureArmed) return;
    this.gestureArmed = true;
    const handler = () => {
      window.removeEventListener("pointerdown", handler, true);
      window.removeEventListener("keydown", handler, true);
      this.gestureArmed = false;
      ac.resume().catch(() => {});
      // Still stopped after this one (an interruption that is not about
      // gestures): the watch arms the next
      if (this.audioContext === ac) this.ctxWatch?.check();
    };
    window.addEventListener("pointerdown", handler, true);
    window.addEventListener("keydown", handler, true);
  }

  private async findDeviceId(kind: MediaDeviceKind, name: string | null): Promise<string | undefined> {
    if (!name || !navigator.mediaDevices?.enumerateDevices) return undefined;
    const list = (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === kind);
    const idx = list.findIndex((d, i) => (d.label || fallbackDeviceName(kind, i)) === name);
    return idx >= 0 ? list[idx].deviceId : undefined;
  }

  /** navigator.mediaDevices' devicechange, once per page (1.15 T5.2, op F13/P8). */
  private watchDevices(): void {
    const media = navigator.mediaDevices;
    if (this.devicesWatched || typeof media?.addEventListener !== "function") return;
    this.devicesWatched = true;
    media.addEventListener("devicechange", () => {
      this.onDeviceChange().catch((e) => console.warn("device change:", e));
    });
  }

  /**
   * A device came or went. The chosen output that is gone gives way to the
   * default, said once; back, it is the sink again. A voice capture that
   * opened on the default because the chosen microphone was missing moves to
   * it when it is back. A capture on the chosen microphone that goes is the
   * track's `ended` (onCaptureEnded), which never falls back to the default.
   */
  private async onDeviceChange(): Promise<void> {
    const media = navigator.mediaDevices;
    if (!this.audioContext || typeof media?.enumerateDevices !== "function") return;
    const list = await media.enumerateDevices();
    const out = this.outputDevice;
    const change = outputChange(list, out, this.saidMissingOutput);
    if (change === "gone" && out) {
      this.saidMissingOutput = out;
      emit("audio-device-error", { error: `${out} is not connected: using the default speaker`, retrying: false });
    } else if (change === "back") {
      this.saidMissingOutput = null;
      emit("audio-device-restored");
    }
    // Re-resolved every time: the default itself may have changed
    if (this.mixer) await this.applyOutputDevice();
    if (inputComesBack(list, this.inputDevice, this.transmitting && this.capture !== null, this.captureChosen)) {
      // The same reopen as choosing it in Settings: only while transmitting
      await this.setInputDevice(this.inputDevice as string);
    }
  }

  private async applyOutputDevice(): Promise<void> {
    const ac = this.audioContext as (AudioContext & { setSinkId?: (id: string) => Promise<void> }) | null;
    // AudioContext.setSinkId is Chromium-only; elsewhere the default output is used
    if (!ac || typeof ac.setSinkId !== "function") return;
    const id = await this.findDeviceId("audiooutput", this.outputDevice);
    try {
      await ac.setSinkId(id === undefined || id === "default" ? "" : id);
    } catch (e) {
      console.warn("setSinkId failed:", e);
    }
  }

  private async openCapture(ac: AudioContext, onFrame: (f: CaptureFrame) => void): Promise<Capture> {
    const deviceId = await this.findDeviceId("audioinput", this.inputDevice);
    return this.openDevice(ac, deviceId, onFrame);
  }

  /**
   * The voice capture, on the microphone chosen in Settings (by name). One that is not listed
   * (unplugged, switched off, a name from another machine) gives way to the system's default
   * only where `orDefault`, and then it is said; else the open fails with `DeviceGone`. The
   * user picked a device, and is not to be heard through another without a word (dive 6 F8).
   * `chosen`: it opened on the chosen one.
   */
  private async openVoiceCapture(ac: AudioContext, orDefault: boolean): Promise<{ cap: Capture; chosen: boolean }> {
    const name = this.inputDevice;
    const media = navigator.mediaDevices;
    let deviceId = await this.findDeviceId("audioinput", name);
    if (name && deviceId === undefined && typeof media?.getUserMedia === "function") {
      // Labels show only after a grant (Firefox keeps none between visits), and a name is not
      // found without them: ask the way the device list does (`listDevices`), then look again
      const all = (await media.enumerateDevices()).filter((d) => d.kind === "audioinput");
      if (all.length > 0 && all.every((d) => !d.label)) {
        try {
          const probe = await media.getUserMedia({ audio: true });
          deviceId = await this.findDeviceId("audioinput", name);
          for (const t of probe.getTracks()) t.stop();
        } catch {
          // refused: the open below says so
        }
      }
    }
    const chosen = deviceId !== undefined;
    if (chosen) this.saidMissing = null;
    else if (name && typeof media?.enumerateDevices === "function") {
      if (!orDefault) throw new DeviceGone(`${name} is not connected`);
      if (this.saidMissing !== name) {
        this.saidMissing = name;
        emit("audio-device-error", { error: `${name} is not connected: using the default microphone`, retrying: false });
      }
    }
    const cap = await this.openDevice(ac, deviceId, (f) => this.onCaptureFrame(f));
    return { cap, chosen };
  }

  /** The browser's open of one input (undefined: the default), on its own so a Node test can
   *  stand in for it (d6-mic.test.ts). */
  private openDevice(ac: AudioContext, deviceId: string | undefined, onFrame: (f: CaptureFrame) => void): Promise<Capture> {
    return Capture.open(ac, deviceId, this.noiseSuppression, this.inputGain, onFrame);
  }

  // ── Transmit ─────────────────────────────────────────────────────────

  async startTransmit(): Promise<void> {
    const c = this.ctx;
    if (!c) throw new Error("Not in a voice channel");
    if (this.leaving) throw new Error("Leaving the voice channel");
    if (this.transmitting) {
      // Push-to-talk between presses: the open microphone sends from here on
      if (this.voiceMode === "ptt" && !this.pttHeld && this.capture) {
        const latency = Math.max(this.capture.latencyS() ?? 0, PTT_DEFAULT_LATENCY_S);
        this.pttOpenAt = this.graphNow() + latency + PTT_PRESS_MARGIN_S;
        this.pttCloseAt = null;
        this.pttHeld = true;
      }
      return;
    }
    if (c.channelId === 0) throw new Error("Join a voice channel first");
    if (this._muted) return;
    this.transmitting = true;
    // A microphone opened for this press: all it captures is after the press
    this.pttHeld = true;
    this.pttOpenAt = -Infinity;
    this.pttCloseAt = null;
    const gen = ++this.captureGen;
    try {
      const ac = await this.ensureGraph();
      if (typeof AudioEncoder === "undefined") {
        throw new Error(
          "This browser has no WebCodecs audio encoder (needs Chrome/Edge 94+, Firefox 130+ or Safari 17+)",
        );
      }
      const { cap, chosen } = await this.openVoiceCapture(ac, true);
      if (!this.transmitting || gen !== this.captureGen) {
        cap.close(); // released, or started again, while the device was opening
        return;
      }
      cap.onended = () => this.onCaptureEnded();
      this.capture = cap;
      this.captureChosen = chosen;
    } catch (e) {
      if (gen !== this.captureGen) return; // a later start owns the capture now
      // Like the native capture task: report and give up this transmission,
      // as this start's error, so nothing shows "Talking" (D1-05)
      this.transmitting = false;
      this.stopCapture();
      emit("audio-device-error", { error: describeError(e), retrying: false });
      throw e;
    }
  }

  /** The user leaves voice: the microphone shuts now, not at the relay's answer (dive 6 F10). */
  async closeForLeave(): Promise<void> {
    this.leaving = true;
    await this.stopTransmit();
  }

  /** Never fails: without a voice session nothing is transmitting (detach stopped it). */
  async stopTransmit(): Promise<void> {
    const c = this.ctx;
    if (!c || !this.transmitting) return;
    if (this.keepMicOpen() && this.capture) {
      // Push-to-talk keeps the microphone (and its encoder) for the next press:
      // what reached the graph before now still goes out, then the end
      // (onCaptureFrame); nothing after it
      if (this.pttHeld) this.pttCloseAt = this.graphNow();
      this.pttHeld = false;
      return;
    }
    this.closeMic(c);
  }

  /** Push-to-talk keeps the microphone open between presses, unless muted, deafened, leaving
   *  or lent to the mic test (owner decision for 1.15: "muted" means "microphone off"). */
  private keepMicOpen(): boolean {
    return this.voiceMode === "ptt" && !this._muted && !this._deafened && !this.leaving && !this.micTestActive;
  }

  /** The graph's clock now: every sample before it has reached the capture worklet. */
  private graphNow(): number {
    return this.audioContext?.currentTime ?? 0;
  }

  /** Close the voice microphone and its encoder, and end the phrase. */
  private closeMic(c: SessionContext): void {
    this.transmitting = false;
    this.pttHeld = false;
    this.pttOpenAt = null;
    this.pttCloseAt = null;
    this.captureGen++;
    this.stopCapture();
    // Tell the others we stopped talking (clears their speaking indicator)
    this.sendEot(c);
  }

  /**
   * Push-to-talk's gate on one frame, in place: a sample goes out only if it reached the graph
   * after the press (its latency and margin, then the settle and a fade in) and before the
   * release (with a fade out). Returns whether any did.
   */
  private pttGate(pcm: Float32Array, t: number): boolean {
    const open = this.pttOpenAt;
    const close = this.pttCloseAt;
    if (open === null) {
      pcm.fill(0);
      return false;
    }
    let any = false;
    for (let i = 0; i < pcm.length; i++) {
      const at = t + i / SAMPLE_RATE;
      let g = Math.min(1, (at - open - PTT_SETTLE_S) / PTT_RAMP_S);
      if (close !== null) g = Math.min(g, (close - at) / PTT_RAMP_S);
      if (g > 0) {
        pcm[i] *= g;
        any = true;
      } else {
        pcm[i] = 0;
      }
    }
    // The release's last sample is out: this press is done
    if (close !== null && t + pcm.length / SAMPLE_RATE >= close) {
      this.pttOpenAt = null;
      this.pttCloseAt = null;
    }
    return any;
  }

  /**
   * The end of a phrase, carrying the sequence the next one starts at, sent EOT_COPIES times
   * EOT_REPEAT_MS apart. A repeat is dropped once a new phrase has been numbered: an old end must
   * never follow new voice. Mirrors network.rs `end_of_transmission`.
   */
  private sendEot(c: SessionContext): void {
    const packet = wasm().buildEotPacket(c.sessionId, c.nextVoiceSequence());
    c.sendDatagram(packet);
    const numbered = this.voiceNumbered;
    for (let k = 1; k < EOT_COPIES; k++) {
      setTimeout(() => {
        if (this.ctx === c && this.voiceNumbered === numbered) c.sendDatagram(packet.slice());
      }, k * EOT_REPEAT_MS);
    }
  }

  private stopCapture(): void {
    if (this.captureRestartTimer) {
      clearTimeout(this.captureRestartTimer);
      this.captureRestartTimer = null;
    }
    this.capture?.close();
    this.capture = null;
    // stopTransmit sends its own EOT; a pending VAD one must not double it
    this.wasOnAir = false;
    if (this.encoder) {
      try {
        this.encoder.close();
      } catch {
        // already closed
      }
      this.encoder = null;
    }
  }

  /**
   * The device went away (unplugged): report and retry every second.
   *
   * The retry belongs to the transmission it was armed in: a stop or a new start moves
   * `captureGen`, and an open that lands after that closes itself, as a start's does, instead
   * of taking the place of the capture that start opened (dive 6 F9). A capture that was on
   * the chosen microphone comes back on that one only, or on another the user chooses
   * meanwhile, never on the default (dive 6 F8): unplugging it is a way to stop talking.
   */
  private onCaptureEnded(): void {
    if (!this.transmitting) return;
    console.warn("capture device error — attempting recovery");
    emit("audio-device-error", { error: "capture device error", retrying: true });
    this.capture?.close();
    this.capture = null;
    const gen = this.captureGen;
    const orDefault = !this.captureChosen;
    let saidGone = false;
    const retry = async () => {
      this.captureRestartTimer = null;
      if (!this.transmitting || gen !== this.captureGen || !this.audioContext) return;
      try {
        const { cap, chosen } = await this.openVoiceCapture(this.audioContext, orDefault);
        if (!this.transmitting || gen !== this.captureGen) {
          cap.close();
          return;
        }
        cap.onended = () => this.onCaptureEnded();
        this.capture = cap;
        this.captureChosen = chosen;
        emit("audio-device-restored");
      } catch (e) {
        // Stopped, or started again with a capture of its own, while this one tried
        if (!this.transmitting || gen !== this.captureGen) return;
        if (e instanceof DeviceGone && !saidGone) {
          saidGone = true;
          emit("audio-device-error", {
            error: `${e.message}: the microphone stays off until it is back, or until you choose another in Settings`,
            retrying: true,
          });
        }
        console.warn("capture restart failed (retrying):", e);
        this.captureRestartTimer = setTimeout(retry, CAPTURE_RESTART_MS);
      }
    };
    this.captureRestartTimer = setTimeout(retry, CAPTURE_RESTART_MS);
  }

  private ensureEncoder(): AudioEncoder {
    if (this.encoder && this.encoder.state === "configured") return this.encoder;
    const cbr = this.voiceCbr;
    const enc = new AudioEncoder({
      output: (chunk) => this.onEncodedChunk(chunk),
      error: (e) => {
        // The encoder is closed now; the next frame configures a new one
        console.warn("Opus encode error:", e.message);
        if (this.encoder === enc) this.encoder = null;
        // A browser that knows the option but cannot keep a constant bitrate:
        // its voice goes out in variable sizes rather than not at all
        if (cbr && e.name === "NotSupportedError") this.voiceCbr = false;
      },
    });
    enc.configure({
      codec: "opus",
      sampleRate: SAMPLE_RATE,
      numberOfChannels: 1,
      bitrate: 48_000,
      // Every packet the same length, speech or pause, as the desktop's
      // (encoder.rs): a packet's size must not tell the relay, or anyone on
      // the path, what is said. Chromium and Firefox keep it (120-byte
      // packets); a browser without the option ignores it.
      ...(cbr ? { bitrateMode: "constant" as const } : {}),
      opus: {
        application: "voip",
        frameDuration: FRAME_US,
        useinbandfec: true,
        packetlossperc: FEC_EXPECTED_LOSS_PERC,
        // Chrome never emits the 1-byte DTX packets, so with DTX the stream
        // had real-time holes and no gap in its sequence numbers, which a
        // listener's stall bridge counts as lateness. Native senders do send
        // theirs, so this makes both streams equally continuous.
        usedtx: false,
      } as OpusEncoderConfig, // `application` is missing from the TS DOM lib
    });
    this.encoder = enc;
    this.encodeTimestampUs = 0;
    return enc;
  }

  /** One 20 ms frame from the capture worklet (VAD, gating, encode). */
  private onCaptureFrame({ pcm, levelDb, t }: CaptureFrame): void {
    this.levelDb = levelDb;
    // vad.rs: RMS gate with a 300 ms hold
    if (levelDb >= this.vadThresholdDb) {
      this.vadSilentCount = 0;
      this.vadActive = true;
    } else if (++this.vadSilentCount > VAD_HOLD_FRAMES) {
      this.vadActive = false;
    }
    // Push-to-talk by capture time, before the own-voice effect below, so its
    // reverb never holds what was said before a press. A worklet without
    // frame times (none ships) keeps 1.14's rule: the key's state now.
    const pressed = this.voiceMode === "ptt" && typeof t === "number" ? this.pttGate(pcm, t) : this.pttHeld;
    // Own-voice effect, on every frame whether or not we are transmitting:
    // the filters have to keep advancing through a pause, or the first frame
    // after the gate re-opens steps their state and clicks. It runs after the
    // VAD above on purpose — a radio's hiss would hold that gate open.
    const onAir =
      this.transmitting &&
      (this.voiceMode === "vad" ? this.vadActive : this.voiceMode === "ptt" ? pressed : true) &&
      !this._muted;
    // Unconditional: the filters and the reverb tail have to keep advancing
    // through silence, or the first frame after a pause steps them and clicks.
    // With nothing switched on the chain is a bit-exact bypass.
    applySenderFx(
      pcm,
      this.senderFx,
      this.senderFxState,
      onAir,
      this.senderMuffleA,
      this.senderRoom,
      this.senderWater,
      this.senderReverb,
    );
    if (this.wasOnAir && !onAir) {
      // Say the phrase ended, exactly as releasing push-to-talk does. A
      // voice-activated sender otherwise just stops, and a pause is then
      // indistinguishable from a network stall: every receiver conceals its
      // way into the silence before its jitter buffer re-arms, and a radio's
      // squelch waits out the full idle timeout instead of closing on the end.
      // Mirrors spawn_capture_encode_task in client/src-tauri/src/network.rs.
      // Sent once the encoder has emitted what it still holds, or the last
      // voice packet goes out after the EOT and cancels it on every receiver.
      const c = this.ctx;
      const enc = this.encoder;
      const send = () => {
        if (this.ctx === c && c && !this.wasOnAir) this.sendEot(c);
      };
      if (enc && enc.state === "configured") enc.flush().then(send, () => {});
      else send();
    }
    this.wasOnAir = onAir;
    if (!onAir) return;

    const enc = this.ensureEncoder();
    const data = new AudioData({
      format: "f32",
      sampleRate: SAMPLE_RATE,
      numberOfFrames: pcm.length,
      numberOfChannels: 1,
      timestamp: this.encodeTimestampUs,
      data: pcm,
    });
    this.encodeTimestampUs += FRAME_US;
    try {
      enc.encode(data);
    } catch (e) {
      console.warn("Opus encode failed:", e);
    } finally {
      data.close();
    }
  }

  private onEncodedChunk(chunk: EncodedAudioChunk): void {
    const c = this.ctx;
    if (!c || !this.transmitting || this._muted) return;
    // The sequence lives on the connection and never restarts within a
    // session: a restart would reuse AES-GCM nonces under the channel key.
    const sequence = c.nextVoiceSequence();
    this.voiceNumbered++;
    if (!c.mediaKeys.hasChannel(c.channelId)) {
      // Never fall back to plaintext: drop the frame while the channel's
      // media key is on its way, and warn the UI once if it drags on.
      const now = performance.now();
      if (this.keyMissingSince === null) this.keyMissingSince = now;
      if (!this.keyMissingEmitted && now - this.keyMissingSince > KEY_MISSING_WARN_MS) {
        this.keyMissingEmitted = true;
        console.warn("no media key for 2s — voice frames are being dropped");
        c.emit("media-key-missing");
      }
      return;
    }
    this.keyMissingSince = null;
    this.keyMissingEmitted = false;
    const opus = new Uint8Array(chunk.byteLength);
    chunk.copyTo(opus);
    try {
      c.sendDatagram(wasm().buildVoicePacket(c.mediaKeys, c.sessionId, sequence, opus));
    } catch (e) {
      // Skip the frame (the sequence is consumed; receivers see a gap)
      console.warn(`voice encryption failed (seq ${sequence}):`, e);
    }
  }

  // ── Mute / deafen / settings ─────────────────────────────────────────

  // One flag across every server, voice or not: commands.ts tells each of them.
  async toggleMute(): Promise<boolean> {
    this._muted = !this._muted;
    // Push-to-talk: muted is the microphone off, its tracks stopped, even under a held key
    if (this._muted && this.voiceMode === "ptt" && this.ctx && this.transmitting) this.closeMic(this.ctx);
    return this._muted;
  }

  async toggleDeafen(): Promise<boolean> {
    this._deafened = !this._deafened;
    this.mixer?.port.postMessage({ type: "deafen", value: this._deafened });
    // Push-to-talk: deafened closes the microphone between presses (a held press keeps it
    // until its release, which then closes it)
    if (this._deafened && this.voiceMode === "ptt" && this.ctx && this.transmitting && !this.pttHeld) {
      this.closeMic(this.ctx);
    }
    return this._deafened;
  }

  async toggleNoiseSuppression(): Promise<boolean> {
    this.noiseSuppression = !this.noiseSuppression;
    this.capture?.setNoiseSuppression(this.noiseSuppression);
    this.micTest?.setNoiseSuppression(this.noiseSuppression);
    return this.noiseSuppression;
  }

  setInputGain(gain: number): void {
    this.inputGain = Math.min(Math.max(gain, 0), 4);
    this.capture?.setGain(this.inputGain);
    this.micTest?.setGain(this.inputGain);
  }

  setVolume(volume: number): void {
    this.volume = Math.min(Math.max(volume, 0), 1);
    if (this.masterGain) rampGain(this.masterGain.gain, this.volume, this.masterGain.context.currentTime);
  }

  setUserVolume(userId: number, volume: number): void {
    const gain = Math.min(Math.max(volume, 0), 2);
    if (gain === 1) this.userVolumes.delete(userId);
    else this.userVolumes.set(userId, gain);
    this.mixer?.port.postMessage({ type: "user-volume", userId, gain });
  }

  getUserVolume(userId: number): number {
    return this.userVolumes.get(userId) ?? 1;
  }

  // ── Effects the listener chose ───────────────────────────────────────

  /** One incoming lane: an effect, plus muffle, reverb and water, each 0-10. */
  setUserFx(userId: number, effect: string, muffle: number, reverb: number, water: number): void {
    const fx = effectFromId(effect);
    const level = clamp10(muffle, MAX_MUFFLE);
    const rv = clamp10(reverb, MAX_LEVEL);
    const wt = clamp10(water, MAX_LEVEL);
    const lpA = muffleLpA(level);
    if (fx === FX_NONE && level === 0 && rv === 0 && wt === 0) this.userFx.delete(userId);
    else this.userFx.set(userId, [fx, lpA, level, rv, wt]);
    this.mixer?.port.postMessage({ type: "user-fx", userId, fx, lpA, reverb: rv, water: wt });
  }

  /** Every source's level, keyed by user id, for the mixer's meters. */
  getSourceLevels(): Record<number, number> {
    return Object.fromEntries(this.sourceLevels);
  }

  getUserFx(userId: number): [string, number, number, number] {
    const entry = this.userFx.get(userId);
    if (!entry) return ["none", 0, 0, 0];
    return [preset(entry[0])?.id ?? "none", entry[2], entry[3], entry[4]];
  }

  /**
   * Our own microphone's lane. The same four controls, in the same order, as
   * an incoming one — and everyone hears all of it, because it is rendered
   * into the voice before Opus.
   */
  setMicFx(effect: string, muffle: number, reverb: number, water: number): void {
    this.senderFx = effectFromId(effect);
    this.senderMuffle = clamp10(muffle, MAX_MUFFLE);
    this.senderMuffleA = muffleLpA(this.senderMuffle);
    this.senderReverb = clamp10(reverb, MAX_LEVEL);
    this.senderWater = clamp10(water, MAX_LEVEL);
  }

  // ── Proximity chat ───────────────────────────────────────────────────

  /** Place another user, or remove their placement when `pos` is null. */
  setUserPosition(
    userId: number,
    pos: [number, number, number] | null,
    opts?: { range?: number; volume?: number; muffle?: number; direct?: boolean },
  ): void {
    if (!pos) {
      this.positions.delete(userId);
    } else {
      // A NaN would make every gain NaN and, through the worklet's filter
      // state, silence that source for good (commands.rs rejects it too)
      if (!pos.every(Number.isFinite)) return;
      this.positions.set(userId, {
        pos,
        range: finite(opts?.range, DEFAULT_RANGE, 0.01, Number.MAX_VALUE),
        volume: finite(opts?.volume, 1, 0, 2),
        muffle: Math.min(Math.max(opts?.muffle ?? 0, 0), MAX_MUFFLE),
        direct: opts?.direct ?? false,
      });
    }
    this.pushSpatialGains();
  }

  /** Move ourselves, and share the position when syncing is on. */
  setOwnPosition(pos: [number, number, number], fwd?: [number, number]): void {
    if (!pos.every(Number.isFinite)) return;
    const f = fwd ?? [0, 1];
    const len = Math.hypot(f[0], f[1]);
    this.listener = {
      pos,
      fwd: Number.isFinite(len) && len > 1e-6 ? [f[0] / len, f[1] / len] : [0, 1],
    };
    this.pushSpatialGains();
    // The beacon tick sends it within 100 ms. Sending here would put one
    // datagram on the wire per pointer event, ten times what the server relays.
    this.positionDirty = true;
  }

  /** Start or stop sharing our own position with the channel. */
  setPositionSync(enabled: boolean): void {
    this.positionSync = enabled;
    if (enabled) {
      // Everyone else's placement was our local guess until now
      this.positions.clear();
      this.pushSpatialGains();
      this.positionDirty = true;
    }
  }

  /**
   * Forget every placement (room reset, or a game disconnecting). Goes
   * through the normal push, which sends an empty list — a `spatial-clear`
   * would also drop the settings panel's test for a frame.
   */
  clearPositions(): void {
    this.positions.clear();
    this.listener = defaultListener();
    this.pushSpatialGains();
  }

  setSpatialSetting(key: string, value: boolean): void {
    if (key === "spatial_audio") this.spatialEnabled = value;
    else if (key === "screen_audio_spatial") this.screenAudioSpatial = value;
    this.pushSpatialGains();
  }

  /** A peer shared their position (encrypted position beacon, type 0x06). */
  onPositionPacket(bytes: Uint8Array): void {
    const c = this.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return;
    // While we are not syncing, our own layout of the room is authoritative
    if (!this.positionSync) return;
    let info;
    try {
      info = wasm().decryptPositionPacket(c.mediaKeys, c.channelId, bytes);
    } catch {
      return;
    }
    const existing = this.positions.get(info.session_id);
    const pos: [number, number, number] = [info.x, info.y, info.z];
    this.positions.set(info.session_id, existing ? { ...existing, pos } : defaultSource(pos));
    this.pushSpatialGains();
    c.emit("user-position", { user_id: info.session_id, x: info.x, y: info.y, z: info.z });
  }

  /** Drop a user's placement (they left the channel). */
  onUserLeft(userId: number): void {
    if (this.positions.delete(userId)) this.pushSpatialGains();
  }

  private sendPositionBeacon(): void {
    // Unreliable datagrams, and members who join later missed every earlier
    // one — the keepalive is what makes the room converge.
    if (!this.positionSync || this.proximity === "off") return;
    const now = performance.now();
    if (!this.positionDirty && now - this.positionSentAt < POSITION_KEEPALIVE_MS) return;
    this.positionDirty = false;
    this.positionSentAt = now;
    this.sendPosition(this.listener.pos);
  }

  private sendPosition(pos: [number, number, number]): void {
    const c = this.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return;
    try {
      const packet = wasm().buildPositionPacket(
        c.mediaKeys,
        c.sessionId,
        this.positionSequence++,
        pos[0],
        pos[1],
        pos[2],
      );
      c.sendDatagram(packet);
    } catch (e) {
      console.error("failed to send position:", e);
    }
  }

  /**
   * Recompute every source's stereo gains and hand them to the worklet. An
   * empty list clears the worklet's map, so this is also how placements are
   * dropped — the settings panel's test keeps its own gains through that.
   */
  private pushSpatialGains(mixer: AudioWorkletNode | null = this.mixer): void {
    if (!mixer) return;
    const entries: [number, number, number, number][] = [];
    const push = (key: number, g: Gains) => entries.push([key, g.l, g.r, g.lpA]);
    if (this.proximity !== "off" && this.spatialEnabled) {
      for (const [userId, src] of this.positions) {
        const g = spatialGains(this.proximity, this.listener, src);
        push(userId, g);
        // A share's audio follows its sharer, unless the viewer turned that off
        push((userId | SCREEN_AUDIO_FLAG) >>> 0, this.screenAudioSpatial ? g : FLAT);
      }
    }
    // The test has its own mode and runs in any channel, the lobby included
    const test = this.spatialTest;
    if (test) {
      const t = (performance.now() - test.startedMs) / 1000;
      push(
        SPATIAL_TEST_KEY,
        this.spatialEnabled
          ? spatialGains(test.mode, defaultListener(), testSource(test.mode, t))
          : FLAT,
      );
    }
    mixer.port.postMessage({ type: "spatial", gains: entries });
  }

  // ── The settings panel's spatial test ────────────────────────────────

  /**
   * A synthetic voice orbits the listener through the real worklet, so what
   * the user hears is what proximity chat does. No session needed: the audio
   * graph stands on its own, like the mic test.
   */
  async startSpatialTest(mode: ProximityMode): Promise<void> {
    if (mode === "off") throw new Error("Pick 2d or 3d");
    const ac = await this.ensureGraph();
    const previous = this.spatialTest;
    if (previous) clearInterval(previous.timer);
    // Switching modes keeps the generator phase and the sequence: no click
    this.spatialTest = {
      mode,
      startedMs: performance.now(),
      startedAt: ac.currentTime,
      sample: previous?.sample ?? 0,
      sequence: previous?.sequence ?? 0,
      posted: 0,
      timer: setInterval(() => this.spatialTestTick(), SPATIAL_TEST_TICK_MS),
    };
    this.spatialTestTick();
  }

  private spatialTestTick(): void {
    const test = this.spatialTest;
    const ac = this.audioContext;
    if (!test || !this.mixer || !ac) return;
    // Scheduled against the audio clock, not the timer: a throttled or late
    // timer posts the backlog at once instead of drifting, and a suspended
    // context (autoplay policy) does not pile frames up at all.
    const due = Math.floor((ac.currentTime - test.startedAt) * 50) + SPATIAL_TEST_LEAD;
    while (test.posted < due) {
      const pcm = testVoiceFrame(test.sample);
      test.sample += pcm.length;
      test.posted++;
      this.mixer.port.postMessage(
        { type: "frame", source: SPATIAL_TEST_KEY, sequence: test.sequence++, pcm },
        [pcm.buffer],
      );
    }
    this.pushSpatialGains(); // the orbit moved
  }

  stopSpatialTest(): void {
    const test = this.spatialTest;
    if (!test) return;
    clearInterval(test.timer);
    this.spatialTest = null;
    if (this.mixer) {
      // One frame faded to silence: cutting mid-syllable would click
      const pcm = testVoiceFrame(test.sample);
      for (let i = 0; i < pcm.length; i++) pcm[i] *= 1 - i / pcm.length;
      this.mixer.port.postMessage(
        { type: "frame", source: SPATIAL_TEST_KEY, sequence: test.sequence, pcm },
        [pcm.buffer],
      );
      this.mixer.port.postMessage({ type: "eot", source: SPATIAL_TEST_KEY });
    }
    // No gain push: the worklet keeps the last gains for the buffered tail,
    // and the next push (any placement change) drops the key.
  }

  async setVoiceMode(mode: string): Promise<void> {
    this.voiceMode = mode === "vad" || mode === "always_on" ? mode : "ptt";
  }

  setVadThreshold(thresholdDb: number): void {
    this.vadThresholdDb = Math.min(Math.max(thresholdDb, -96), 0);
  }

  getAudioLevel(): number {
    return this.levelDb;
  }

  applySettings(s: {
    muted: boolean;
    deafened: boolean;
    volume: number;
    input_gain: number;
    noise_suppression: boolean;
    voice_mode: string;
    vad_threshold_db: number;
    input_device: string | null;
    output_device: string | null;
    spatial_audio?: boolean;
    screen_audio_spatial?: boolean;
    mic_effect?: string;
    mic_muffle?: number;
    mic_reverb?: number;
    mic_water?: number;
  }): void {
    this._muted = s.muted;
    this._deafened = s.deafened;
    this.mixer?.port.postMessage({ type: "deafen", value: this._deafened });
    // Push-to-talk: a mute or deafen from settings closes an idle open microphone too
    if (this.ctx && this.transmitting && this.voiceMode === "ptt" && (this._muted || (this._deafened && !this.pttHeld))) {
      this.closeMic(this.ctx);
    }
    this.setVolume(s.volume);
    this.setInputGain(s.input_gain);
    this.noiseSuppression = s.noise_suppression;
    void this.setVoiceMode(s.voice_mode);
    this.setVadThreshold(s.vad_threshold_db);
    this.inputDevice = s.input_device;
    this.outputDevice = s.output_device;
    // The persisted spatial preferences, like network.rs seeds SpatialState
    this.spatialEnabled = s.spatial_audio ?? true;
    this.screenAudioSpatial = s.screen_audio_spatial ?? true;
    this.setMicFx(s.mic_effect ?? "none", s.mic_muffle ?? 0, s.mic_reverb ?? 0, s.mic_water ?? 0);
    this.pushSpatialGains();
    if (this.mixer) void this.applyOutputDevice();
  }

  // ── Devices ──────────────────────────────────────────────────────────

  private async listDevices(kind: MediaDeviceKind): Promise<AudioDeviceInfo[]> {
    if (!navigator.mediaDevices?.enumerateDevices) return [];
    const enumerate = async () =>
      (await navigator.mediaDevices.enumerateDevices()).filter((d) => d.kind === kind);
    let list = await enumerate();
    if (list.length > 0 && list.every((d) => !d.label)) {
      // Labels are only exposed after a media permission grant
      try {
        const s = await navigator.mediaDevices.getUserMedia({ audio: true });
        for (const t of s.getTracks()) t.stop();
        list = await enumerate();
      } catch {
        // keep the unlabeled list
      }
    }
    const hasDefault = list.some((d) => d.deviceId === "default");
    return list.map((d, i) => ({
      name: d.label || fallbackDeviceName(kind, i),
      is_default: hasDefault ? d.deviceId === "default" : i === 0,
    }));
  }

  getInputDevices(): Promise<AudioDeviceInfo[]> {
    return this.listDevices("audioinput");
  }

  getOutputDevices(): Promise<AudioDeviceInfo[]> {
    return this.listDevices("audiooutput");
  }

  async setInputDevice(name: string): Promise<void> {
    this.inputDevice = name;
    // Re-open the live voice capture on the new device (the settings panel
    // restarts its own mic test)
    if (this.transmitting && this.capture && this.audioContext) {
      this.capture.close();
      this.capture = null;
      const gen = ++this.captureGen;
      try {
        const { cap, chosen } = await this.openVoiceCapture(this.audioContext, true);
        if (!this.transmitting || gen !== this.captureGen) {
          cap.close();
          return;
        }
        cap.onended = () => this.onCaptureEnded();
        this.capture = cap;
        this.captureChosen = chosen;
      } catch (e) {
        emit("audio-device-error", { error: describeError(e) });
      }
    }
  }

  async setOutputDevice(name: string): Promise<void> {
    this.outputDevice = name;
    await this.applyOutputDevice();
  }

  // ── Mic test ─────────────────────────────────────────────────────────

  async startMicTest(monitor = false): Promise<void> {
    // A push-to-talk microphone open between presses lends the device to the test
    if (this.transmitting && this.ctx && this.voiceMode === "ptt" && !this.pttHeld) this.closeMic(this.ctx);
    if (this.transmitting) throw new Error("Cannot test microphone while transmitting");
    if (this.micTestActive) return;
    this.micTestActive = true;
    const gen = ++this.micTestGen;
    // The sequence deliberately carries on from the last test rather than
    // restarting at 0: the worklet keeps a source for SOURCE_IDLE_PRUNE (60 s)
    // and discards frames that arrive before the one it is waiting for, so a
    // second test inside a minute used to spend MAX_LATE_DISCARDS frames
    // (~500 ms of silence) re-syncing. A fresh source adopts whatever number
    // arrives first, so nothing needs the counter to start at zero.
    try {
      const ac = await this.ensureGraph();
      const cap = await this.openCapture(ac, ({ pcm, levelDb }) => {
        const now = performance.now();
        if (now - this.lastMicLevelEmit >= MIC_TEST_EMIT_MS) {
          this.lastMicLevelEmit = now;
          emit("mic-test-level", { db: levelDb });
        }
        // Self-monitoring: our own voice, through our own lane, into the mixer
        // that is already up. The same message a real source uses, so deafen
        // and the master volume apply as they should — and the whole lane, so
        // "hear myself" is what everybody else hears.
        if (monitor && this.mixer) {
          const frame = new Float32Array(pcm);
          applySenderFx(
            frame,
            this.senderFx,
            this.sidetoneFxState,
            true,
            this.senderMuffleA,
            this.sidetoneRoom,
            this.senderWater,
            this.senderReverb,
          );
          this.mixer.port.postMessage(
            { type: "frame", source: SIDETONE_KEY, sequence: this.sidetoneSequence++, pcm: frame },
            [frame.buffer],
          );
        }
      });
      if (!this.micTestActive || gen !== this.micTestGen) {
        cap.close();
        return;
      }
      this.micTest = cap;
    } catch (e) {
      if (gen !== this.micTestGen) return;
      this.micTestActive = false;
      emit("mic-test-error", { error: describeError(e) });
    }
  }

  stopMicTest(): void {
    this.micTestActive = false;
    this.micTestGen++;
    this.micTest?.close();
    this.micTest = null;
  }

  // ── Output test ──────────────────────────────────────────────────────

  /**
   * The synthetic voice, hard left then hard right, until stopped.
   *
   * Answers the one question the spatial test cannot: *is my left ear my left
   * ear?* It plays through the graph rather than a bare `Audio` element so
   * `setSinkId` applies and the chosen output device is really the one being
   * tested. Emits `output-test-side` on every swap, because an answer the user
   * has to guess the sides of is not an answer.
   */
  async startOutputTest(): Promise<void> {
    if (this.outputTest || this.outputTestStarting) return;
    // Claimed before the first await: building the graph can take a moment on
    // the first run — which is exactly when this is used, in the setup, before
    // anybody has connected — and two clicks would otherwise start two looping
    // voices, of which Stop could only ever reach one.
    this.outputTestStarting = true;
    let ac: AudioContext;
    try {
      ac = await this.ensureGraph();
    } catch (e) {
      // Or the flag stays up and no later click can start the test again
      this.outputTestStarting = false;
      throw e;
    }
    if (!this.outputTestStarting) return; // stopped while the graph came up
    this.outputTestStarting = false;
    // One second of the voice, looped: it is periodic per second by design,
    // so the loop is seamless and there is nothing to schedule.
    const buffer = ac.createBuffer(1, SAMPLE_RATE, SAMPLE_RATE);
    buffer.copyToChannel(testVoiceFrame(0, SAMPLE_RATE), 0);
    const source = ac.createBufferSource();
    source.buffer = buffer;
    source.loop = true;
    const panner = ac.createStereoPanner();
    panner.pan.value = -1;
    source.connect(panner).connect(ac.destination);
    source.start();
    emit("output-test-side", { side: "left" });
    const timer = setInterval(() => {
      const test = this.outputTest;
      if (!test) return;
      test.left = !test.left;
      test.panner.pan.value = test.left ? -1 : 1;
      emit("output-test-side", { side: test.left ? "left" : "right" });
    }, OUTPUT_TEST_SIDE_MS);
    this.outputTest = { source, panner, timer, left: true };
  }

  stopOutputTest(): void {
    // Also cancels one that is still coming up, so a Stop during the graph's
    // first build is not lost.
    this.outputTestStarting = false;
    const test = this.outputTest;
    if (!test) return;
    this.outputTest = null;
    clearInterval(test.timer);
    try {
      test.source.stop();
    } catch {
      // already stopped
    }
    test.source.disconnect();
    test.panner.disconnect();
  }

  /**
   * Can this browser send audio to a device the user picks?
   *
   * `AudioContext.setSinkId` is Chromium-only. Elsewhere the output device
   * list is still shown — it is the system's, and picking from it does
   * nothing — so the setup says so rather than letting somebody conclude
   * their headphones are broken.
   */
  canPickOutput(): boolean {
    const ac = this.audioContext as (AudioContext & { setSinkId?: unknown }) | null;
    const target = (ac ?? AudioContext.prototype) as { setSinkId?: unknown };
    return typeof target.setSinkId === "function";
  }

  /**
   * Ask for the microphone, and let the refusal through.
   *
   * Everywhere else a denial is swallowed (device labels stay blank) or
   * arrives as a toast about retrying. The first-run setup is the one place
   * that should ask on purpose and say plainly what happened.
   */
  async requestMicrophone(): Promise<void> {
    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      for (const t of stream.getTracks()) t.stop();
    } catch (e) {
      throw describeError(e);
    }
  }

  // ── Screen-share audio (send side) ───────────────────────────────────

  /**
   * Send the desktop audio of a share we are hosting. `stream` is the
   * getDisplayMedia stream; its audio track (when the browser gave one) is
   * encoded like voice but sent as screen audio (0x15). Chromium offers a
   * track for tab and system audio, Firefox on Linux offers none.
   */
  startScreenAudio(stream: MediaStream): void {
    // The flag is set before the first await so two quick calls (share start
    // and an audio toggle) cannot build two captures on the same stream.
    if (this.screenCapture || this.screenAudioStarting) return;
    if (stream.getAudioTracks().length === 0) return;
    this.screenAudioStarting = true;
    void this.ensureGraph()
      .then((ac) => {
        // Sharing may have stopped while the graph was coming up
        if (!this.screenAudioStarting || stream.getAudioTracks().length === 0) return;
        this.screenEncodeTimestampUs = 0;
        this.screenEncoderFailed = false;
        this.screenCapture = Capture.fromStream(ac, stream, (f) => this.onScreenAudioFrame(f));
        this.screenCapture.onended = () => this.stopScreenAudio();
      })
      .catch((e) => console.warn("screen audio capture failed:", e))
      .finally(() => {
        this.screenAudioStarting = false;
      });
  }

  stopScreenAudio(): void {
    this.screenAudioStarting = false;
    this.screenCapture?.close();
    this.screenCapture = null;
    const enc = this.screenEncoder;
    this.screenEncoder = null;
    if (enc && enc.state !== "closed") {
      try {
        enc.close();
      } catch {
        // already closed
      }
    }
  }

  private onScreenAudioFrame({ pcm }: CaptureFrame): void {
    const ctx = this.ctx;
    if (!ctx || !this.screenCapture) return;
    const enc = this.ensureScreenEncoder();
    if (!enc) return;
    const data = new AudioData({
      format: "f32",
      sampleRate: SAMPLE_RATE,
      numberOfFrames: pcm.length,
      numberOfChannels: 1,
      timestamp: this.screenEncodeTimestampUs,
      data: pcm,
    });
    this.screenEncodeTimestampUs += FRAME_US;
    try {
      enc.encode(data);
    } catch (e) {
      console.warn("screen audio encode failed:", e);
    } finally {
      data.close();
    }
  }

  private ensureScreenEncoder(): AudioEncoder | null {
    if (this.screenEncoder && this.screenEncoder.state === "configured") return this.screenEncoder;
    if (this.screenEncoderFailed || typeof AudioEncoder === "undefined") return null;
    const enc = new AudioEncoder({
      output: (chunk) => this.onScreenAudioChunk(chunk),
      error: (e) => this.onScreenEncoderError(e.message),
    });
    try {
      // 64 kbps mono, the native sharer's SCREEN_AUDIO_BITRATE (screenshare/mod.rs)
      enc.configure({
        codec: "opus",
        sampleRate: SAMPLE_RATE,
        numberOfChannels: 1,
        bitrate: 64_000,
        opus: { application: "audio", frameDuration: FRAME_US } as OpusEncoderConfig,
      });
    } catch (e) {
      this.onScreenEncoderError(e instanceof Error ? e.message : String(e));
      return null;
    }
    this.screenEncoder = enc;
    return enc;
  }

  /**
   * A browser without an Opus encoder would otherwise rebuild one (and warn)
   * for every 20 ms frame of the whole share. Report once and send video only.
   */
  private onScreenEncoderError(message: string): void {
    this.screenEncoder = null;
    if (this.screenEncoderFailed) return;
    this.screenEncoderFailed = true;
    console.warn("screen audio encoder failed, sharing video only:", message);
    this.ctx?.emit("screenshare-error", { reason: `Screen audio is not being sent: ${message}` });
  }

  private onScreenAudioChunk(chunk: EncodedAudioChunk): void {
    const ctx = this.ctx;
    if (!ctx || !this.screenCapture) return;
    if (!ctx.mediaKeys.hasChannel(ctx.channelId)) return; // never send plaintext
    // The sequence never restarts within a connection (AES-GCM nonce)
    const sequence = ctx.nextScreenAudioSequence();
    const opus = new Uint8Array(chunk.byteLength);
    chunk.copyTo(opus);
    try {
      ctx.sendDatagram(
        wasm().buildScreenAudioPacket(
          ctx.mediaKeys,
          ctx.sessionId,
          sequence,
          Math.round(chunk.timestamp / 1000),
          opus,
        ),
      );
      this.screenAudioSent++;
    } catch (e) {
      console.warn(`screen audio encryption failed (seq ${sequence}):`, e);
    }
  }

  // ── Stats ────────────────────────────────────────────────────────────

  /** Which decoder plays incoming voice: the worklet's wasm Opus, or WebCodecs. */
  voiceDecoder(): "worklet" | "webcodecs" {
    return this.opusInWorklet ? "worklet" : "webcodecs";
  }

  /** The relay's summary of our voice's last second (protocol 27). A browser cannot send
   *  DRED, so only the uplink figure comes of it here. */
  onVoiceLossSummary(uplinkPermille: number, listeners?: number, lossyListeners?: number): void {
    this.uplinkPermille = Math.min(Math.max(uplinkPermille, 0), 1000);
    this.uplinkAt = performance.now();
    this.voiceListeners =
      typeof listeners === "number" && typeof lossyListeners === "number"
        ? [listeners, Math.min(lossyListeners, listeners)]
        : null;
  }

  getVoiceStats(): [number, number, number, number, number, number | null] {
    const uplink = uplinkPercent(this.uplinkPermille, this.uplinkAt, performance.now());
    const [frames, concealed, networkLost] = this.voiceCounts;
    return [this.framesPlayed, this.framesLost, frames, concealed, networkLost, uplink];
  }

  getCallStats(): CallStats {
    const uplink = uplinkPercent(this.uplinkPermille, this.uplinkAt, performance.now());
    return callStatsOf(
      this.voiceCounts,
      this.voiceJitter,
      uplink,
      this.voiceListeners,
      playbackUnderruns(this.audioContext),
    );
  }

  getScreenAudioStatus(): [number, number] {
    return [this.screenAudioSent, this.screenAudioRecv];
  }
}

export const audio: AudioApi = new AudioEngine();
