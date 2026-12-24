// What we hear of the call: voice and screen-audio packets from each source, decoded into the
// mixer worklet (by WebCodecs, or by the worklet's own Opus), each person's volume and effect,
// who is speaking, and the call's figures for the stats. network/mixer.rs and the voice half of
// network/receive.rs do the same on the desktop.

import { emit } from "./events";
import { wasm } from "./wasm";
import { SCREEN_AUDIO_FLAG, type CallStats, type MixerApi } from "./types";
import { uplinkPercent } from "./uplink";
import { callStatsOf, playbackUnderruns, type VoiceCounts } from "./call-stats";
import { shareSoundOf, type ShareStats } from "../../lib/share-stats";
import { MAX_LEVEL, MAX_MUFFLE, muffleLpA } from "../../lib/spatial";
import { FX_NONE, effectFromId, preset } from "./worklets/mixer-worklet.js";
import { SAMPLE_RATE, FRAME_US } from "./capture";
import type { AudioEngine } from "./audio";
import { traceShareHeardAt } from "./share-trace";
import { cannotRun } from "./transport";

/** One scalable effect's level, rounded and clamped to its scale. */
export const clamp10 = (v: number, max: number) => Math.min(Math.max(Math.round(v), 0), max);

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
/** Decoders with no packets for this long are dropped (mirrors the mixer). */
const SOURCE_IDLE_PRUNE_MS = 60_000;
const SPEAKING_TIMEOUT_MS = 500;
const SPEAKING_SWEEP_MS = 300;

/** How far back a voice sequence still counts as before another (voice_mix.rs `SEQ_WINDOW`). */
const SEQ_WINDOW = 1000;
/** `a` is `b` or after it, by less than SEQ_WINDOW (wrap-safe). */
const atOrAfter = (a: number, b: number) => ((a - b) >>> 0) < SEQ_WINDOW;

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

export class Mixer implements MixerApi {
  readonly a: AudioEngine;

  constructor(a: AudioEngine) {
    this.a = a;
  }

  /** A browser without an Opus decoder is reported once, not per packet. */
  private noDecoderEmitted = false;

  /** Latest per-source RMS from the worklet, for the mixer's meters. */
  private sourceLevels: [number, number][] = [];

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

  private framesPlayed = 0;

  private framesLost = 0;

  /** The voice lanes' [frames, concealed, network-lost] for the connection bars, then
   *  [FEC-rebuilt, stall] for the stats panel. */
  private voiceCounts: VoiceCounts = [0, 0, 0, 0, 0];
  /** The share's sound's counts from the worklet (`shareSoundOf`). */
  private shareCounts = shareSoundOf({});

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

  /** session_id -> last voice packet time (edge-triggered speaking indicator). */
  private speaking = new Map<number, number>();

  /**
   * session_id -> the newest voice sequence heard and the last end of transmission taken: a repeated
   * or stale copy of an end is not news (the worklet's lane keeps the same rule for the audio).
   */
  private eotOrder = new Map<number, { newest: number | null; end: number | null }>();

  private sweepTimer: ReturnType<typeof setInterval> | null = null;

  /** A call begins: its figures from zero, the volumes and effects of the last one gone, and
   *  the speaking sweep running. */
  begin(): void {
    this.framesPlayed = 0;
    this.framesLost = 0;
    this.voiceCounts = [0, 0, 0, 0, 0];
    this.shareCounts = shareSoundOf({});
    this.voiceJitter = 0;
    this.voiceListeners = null;
    this.uplinkAt = null;
    this.screenAudioRecv = 0;
    this.noDecoderEmitted = false;
    this.userVolumes.clear();
    // Per-user effects die with the connection: a user id is a session id,
    // and the next one hands it to somebody else. The room is the listener's
    // and survives, like the spatial preferences.
    this.userFx.clear();
    if (!this.sweepTimer) {
      this.sweepTimer = setInterval(() => this.sweep(), SPEAKING_SWEEP_MS);
    }
  }

  /** Out of the call: every decoder closed, no one speaking, the sweep stopped. */
  end(): void {
    this.dropSources();
    this.speaking.clear();
    this.eotOrder.clear();
    if (this.sweepTimer) {
      clearInterval(this.sweepTimer);
      this.sweepTimer = null;
    }
  }

  /** What the mixer worklet `mixer` says: its figures, its sources' levels, whether it
   *  decodes Opus itself. */
  onWorkletMessage(
    mixer: AudioWorkletNode,
    e: MessageEvent<{
      type: string;
      played: number;
      lost: number;
      voiceFrames: number;
      voiceConcealed: number;
      voiceNetLost: number;
      voiceFec?: number;
      voiceStall?: number;
      shareFrames?: number;
      shareConcealed?: number;
      shareNetLost?: number;
      jitter?: number;
      levels: [number, number][];
    }>,
  ): void {
    if (e.data?.type === "share-playing") {
      const d = e.data as unknown as { source: number; ts: number; at: number };
      this.noteSharePlaying(mixer, d.source & 0x7fffffff, d.ts, d.at);
      if (__SELFTEST__) {
        const p = this.sharePlaying.get(d.source & 0x7fffffff);
        if (p) traceShareHeardAt(p.offset);
      }
      return;
    }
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
      this.shareCounts = shareSoundOf(e.data);
    } else if (e.data?.type === "levels") {
      this.sourceLevels = e.data.levels;
    } else if (e.data?.type === "opus-ready") {
      this.opusInWorklet = this.a.mixerNode === mixer;
    } else if (e.data?.type === "opus-failed") {
      // WebCodecs again, which plays a lost frame as silence
      console.warn("the worklet's Opus decoder failed:", (e.data as { error?: string }).error);
      this.opusInWorklet = false;
    }
  }

  /** A new mixer worklet: its own Opus decoder fetched for it, and what the listener set
   *  replayed to it. */
  newWorklet(mixer: AudioWorkletNode): void {
    // A new worklet decodes nothing until its own decoder is ready
    this.opusInWorklet = false;
    void fetchOpus().then((bytes) => {
      if (bytes) mixer.port.postMessage({ type: "opus", bytes });
    });
    for (const [userId, gain] of this.userVolumes) {
      mixer.port.postMessage({ type: "user-volume", userId, gain });
    }
    mixer.port.postMessage({ type: "share-volume", gain: this.shareVolume });
    // A rebuilt graph (reconnect, output-device change) starts a fresh
    // worklet at its defaults, so everything local has to be replayed
    for (const [userId, [fx, lpA, , reverb, water]] of this.userFx) {
      mixer.port.postMessage({ type: "user-fx", userId, fx, lpA, reverb, water });
    }
  }

  onVoicePacket(bytes: Uint8Array): void {
    const c = this.a.ctx;
    if (!c) return;
    // Never feed undecryptable audio anywhere: no key for the room, or none that fits
    if (!c.mediaKeys.hasChannel(c.channelId)) return c.keyHealth.failed(wasm().mediaSender(bytes), "voice: no key");
    let info;
    try {
      info = wasm().decryptVoicePacket(c.mediaKeys, c.channelId, bytes);
    } catch (e) {
      c.keyHealth.failed(wasm().mediaSender(bytes), "voice");
      console.warn("voice decryption failed:", e);
      return;
    }
    c.keyHealth.opened(info.session_id);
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
    } else this.a.mixerNode?.port.postMessage({ type: "eot", source: info.session_id, sequence });
    this.speaking.delete(info.session_id);
    this.a.ctx?.emit("user-speaking", { user_id: info.session_id, speaking: false });
  }

  onScreenAudioPacket(bytes: Uint8Array): void {
    const c = this.a.ctx;
    if (!c) return;
    if (!c.mediaKeys.hasChannel(c.channelId)) return c.keyHealth.failed(wasm().mediaSender(bytes), "share sound: no key");
    let info;
    try {
      info = wasm().parseScreenAudioPacket(c.mediaKeys, c.channelId, bytes);
    } catch (e) {
      c.keyHealth.failed(wasm().mediaSender(bytes), "share sound");
      console.warn("screen audio decryption failed:", e);
      return;
    }
    c.keyHealth.opened(info.session_id);
    this.feedSource((info.session_id | SCREEN_AUDIO_FLAG) >>> 0, info.sequence, info.opus, info.timestamp);
    this.screenAudioRecv++;
  }

  private feedSource(key: number, sequence: number, opus: Uint8Array, ts?: number): void {
    // The worklet decodes it when it plays, in order, with FEC and PLC (H3-05); a share's sound
    // carries its sender time, which the worklet reports back as it plays (row 5.6)
    if (this.opusInWorklet && this.a.mixerNode) {
      const packet = opus.slice();
      this.a.mixerNode.port.postMessage({ type: "packet", source: key, sequence, opus: packet, ts }, [packet.buffer]);
      return;
    }
    if (typeof AudioDecoder === "undefined") {
      // Silence would look like everyone else being quiet: say why, once.
      if (!this.noDecoderEmitted) {
        this.noDecoderEmitted = true;
        emit("audio-device-error", {
          device: "speaker",
          error: cannotRun("has no WebCodecs audio decoder (needs Chrome/Edge 94+ or Firefox 130+)"),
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
        if (sequence === undefined || !this.a.mixerNode) {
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
        this.a.mixerNode.port.postMessage({ type: "frame", source: key, sequence, pcm }, [pcm.buffer]);
        if (src.eotAfter && src.pending.length === 0) {
          src.eotAfter = false;
          this.a.mixerNode.port.postMessage({ type: "eot", source: key, sequence: src.eotSequence });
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

  dropSources(): void {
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
        this.a.ctx?.emit("user-speaking", { user_id: userId, speaking: false });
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

  setUserVolume(userId: number, volume: number): void {
    const gain = Math.min(Math.max(volume, 0), 2);
    if (gain === 1) this.userVolumes.delete(userId);
    else this.userVolumes.set(userId, gain);
    this.a.mixerNode?.port.postMessage({ type: "user-volume", userId, gain });
  }

  /** A share's sound's own volume, 0-2 (row 5.7): kept across calls, as the desktop's. */
  private shareVolume = 1;

  setShareVolume(volume: number): void {
    this.shareVolume = Math.min(Math.max(volume, 0), 2);
    this.a.mixerNode?.port.postMessage({ type: "share-volume", gain: this.shareVolume });
  }

  /** Each sharer's sound as it is heard: page ms minus sender ms, and when that was said. */
  private sharePlaying = new Map<number, { offset: number; at: number }>();

  /** The worklet played `sharer`'s sound stamped `ts` at its graph time `at` (row 5.6). */
  private noteSharePlaying(mixer: AudioWorkletNode, sharer: number, ts: number, at: number): void {
    const ac = mixer.context as AudioContext;
    if (typeof ac.getOutputTimestamp !== "function") return;
    const out = ac.getOutputTimestamp();
    if (out.contextTime === undefined || out.performanceTime === undefined) return;
    // When the sample at `at` leaves the mix: where the speakers play it (the mapping carries
    // the output latency) less that latency. Not the speakers' time: the picture has a display
    // latency of its own the page cannot know, of the order of the output's, and a sound a
    // little late is far better tolerated than one early (holding to the speakers put the
    // picture 26-35 ms after the mix's sound on the bench, 40 ms of output latency)
    const outLatencyMs = ((ac.baseLatency ?? 0) + (ac.outputLatency ?? 0)) * 1000;
    const leaves = out.performanceTime + (at - out.contextTime) * 1000 - outLatencyMs;
    this.sharePlaying.set(sharer, { offset: leaves - ts, at: performance.now() });
  }

  /** Where `sharer`'s share sound stands (page ms minus sender ms); null if not heard in the last second. */
  soundOffset(sharer: number): number | null {
    const p = this.sharePlaying.get(sharer);
    return p && performance.now() - p.at < 1_000 ? p.offset : null;
  }

  getUserVolume(userId: number): number {
    return this.userVolumes.get(userId) ?? 1;
  }

  /** One incoming lane: an effect, plus muffle, reverb and water, each 0-10. */
  setUserFx(userId: number, effect: string, muffle: number, reverb: number, water: number): void {
    const fx = effectFromId(effect);
    const level = clamp10(muffle, MAX_MUFFLE);
    const rv = clamp10(reverb, MAX_LEVEL);
    const wt = clamp10(water, MAX_LEVEL);
    const lpA = muffleLpA(level);
    if (fx === FX_NONE && level === 0 && rv === 0 && wt === 0) this.userFx.delete(userId);
    else this.userFx.set(userId, [fx, lpA, level, rv, wt]);
    this.a.mixerNode?.port.postMessage({ type: "user-fx", userId, fx, lpA, reverb: rv, water: wt });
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
      playbackUnderruns(this.a.audioContext),
    );
  }

  shareSound(): Pick<ShareStats, "sound_frames" | "sound_lost" | "sound_concealed"> {
    return this.shareCounts;
  }

  getScreenAudioStatus(): [number, number] {
    return [this.a.screenAudioSent, this.screenAudioRecv];
  }
}
