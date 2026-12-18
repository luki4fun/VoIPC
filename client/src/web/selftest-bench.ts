// The voice bench's in-page half (tools/voice-bench/live-browser.sh): what a listener hears
// in the browser client, over the real relay with real E2E, from a known speech input.
// Loaded only by selftest.ts, and only with ?selftest=1&bench=1, so only in a VOIPC_SELFTEST
// build (main.ts drops the self-test from every other bundle).
//
// It changes no product path. It finds the app's own worklet nodes by wrapping the
// AudioWorkletNode constructor on this page, as fakeDisplayCapture shadows getDisplayMedia:
//   talker   records what the capture worklet hands the encoder ("sent": after the browser's
//            own AEC/NS/AGC and the input gain, before the Opus encoder), with each frame's
//            arrival on the wall clock. bench_apm=0 asks getUserMedia for no AEC/NS/AGC, to
//            separate the browser's processing from codec and network (default: as the app).
//   listener switches on the mixer worklet's tap (mixer-worklet.js `bench-tap`): what it
//            outputs after the limiter and before the master gain, in 1 s chunks, each with the
//            render frame and wall clock it started at, and the frame counters.
// Both leave window.__voiceBench for the driver to pull over DevTools (float32 as base64).

import { listen } from "@tauri-apps/api/event";

type Log = (line: string, data?: unknown) => void;

interface TapChunk {
  /** Which mixer node (a rebuilt graph starts a new one with its own frame clock). */
  node: number;
  frame: number;
  wall: number;
  sampleRate: number;
  pcm: Float32Array;
  counters: Record<string, number>;
  done: boolean;
  target: number;
  depth: number;
}

/** Sent frames exported per block: 50 x 20 ms = 1 s. */
const SENT_BLOCK = 50;

function base64(f: Float32Array): string {
  const u8 = new Uint8Array(f.buffer, f.byteOffset, f.byteLength);
  let s = "";
  for (let i = 0; i < u8.length; i += 0x8000) s += String.fromCharCode(...u8.subarray(i, i + 0x8000));
  return btoa(s);
}

export interface Bench {
  /** Listener: alice's talk is over (her speaking went true, then false for 2.5 s, and the
   *  talk's length has passed since it first went true). */
  listenerDone(): boolean;
  /** After the main loop: the tap off and its last chunk in, the summary logged. */
  finish(): Promise<void>;
}

export function installBench(role: string, params: URLSearchParams, myUserId: () => number, log: Log): Bench {
  const talkMs = Number(params.get("talk_ms") ?? 4000);
  const apmOff = params.get("bench_apm") === "0";
  const tap: TapChunk[] = [];
  const sent: Float32Array[] = [];
  const sentArrivals: number[] = [];
  const gum: unknown[] = [];
  const mixers: AudioWorkletNode[] = [];
  let tapDone: (() => void) | null = null;
  let ctxInfo: Record<string, unknown> = {};

  // The app's nodes as it builds them: every voipc-mixer gets the tap, every voipc-capture
  // a second listener on its port (added first, so it copies a frame before the app's
  // handler uses it)
  const Base = window.AudioWorkletNode;
  class Tapped extends Base {
    constructor(ctx: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
      // The mixer worklet obeys `bench-tap` only on a node built with this option; the
      // app's own construction (audio.ts) never passes it
      const tapMe = name === "voipc-mixer" && role === "listener";
      super(
        ctx,
        name,
        tapMe ? { ...options, processorOptions: { ...options?.processorOptions, benchTap: true } } : options,
      );
      if (tapMe) {
        const node = mixers.push(this) - 1;
        const ac = ctx as AudioContext;
        ctxInfo = { sampleRate: ac.sampleRate, baseLatency: ac.baseLatency, outputLatency: ac.outputLatency };
        this.port.addEventListener("message", (e: MessageEvent) => {
          const d = e.data as Omit<TapChunk, "node"> & { type: string };
          if (d?.type !== "bench-tap") return;
          tap.push({ ...d, node });
          if (d.done && tapDone) tapDone();
        });
        setTimeout(() => {
          this.port.postMessage({ type: "bench-tap", on: true });
          log("bench-tap-on", { node, sample_rate: ac.sampleRate });
        }, 0);
      }
      if (name === "voipc-capture" && role === "talker") {
        this.port.addEventListener("message", (e: MessageEvent) => {
          const pcm = (e.data as { pcm?: Float32Array })?.pcm;
          if (!(pcm instanceof Float32Array)) return;
          sent.push(pcm.slice());
          sentArrivals.push(Date.now());
        });
      }
    }
  }
  (window as unknown as { AudioWorkletNode: typeof AudioWorkletNode }).AudioWorkletNode = Tapped;

  // What the browser was asked for and gave: its AEC/NS/AGC work on this fake-file input too
  if (role === "talker" && typeof navigator.mediaDevices?.getUserMedia === "function") {
    const md = navigator.mediaDevices;
    const original = md.getUserMedia.bind(md);
    md.getUserMedia = async (c?: MediaStreamConstraints) => {
      const asked = Date.now();
      let constraints = c;
      if (apmOff && c && typeof c.audio === "object") {
        constraints = {
          ...c,
          audio: { ...c.audio, echoCancellation: false, noiseSuppression: false, autoGainControl: false },
        };
      }
      const stream = await original(constraints);
      const settings = stream.getAudioTracks()[0]?.getSettings();
      gum.push({ asked, got: Date.now(), constraints: constraints?.audio, settings });
      log("bench-gum", { asked, got: Date.now(), apm_off: apmOff, settings });
      return stream;
    };
  }

  // The listener's end: alice's talk, as speaking events say, plus 2.5 s of her silence
  let firstTrue = 0;
  let lastTrue = 0;
  let lastFalse = 0;
  if (role === "listener") {
    void listen("user-speaking", (raw: { payload: unknown }) => {
      const p = (raw.payload as { data?: { user_id?: number; speaking?: boolean } })?.data;
      if (!p || p.user_id === myUserId()) return;
      const now = Date.now();
      if (p.speaking) {
        lastTrue = now;
        if (!firstTrue) firstTrue = now;
      } else {
        lastFalse = now;
      }
    });
  }

  (window as unknown as { __voiceBench: unknown }).__voiceBench = {
    role,
    ready: false,
    info: () => ({
      role,
      apm_off: apmOff,
      talk_ms: talkMs,
      ctx: ctxInfo,
      gum,
      tap: tap.map(({ pcm, ...rest }) => ({ ...rest, n: pcm.length })),
      sent_frames: sent.length,
      sent_frame_len: sent[0]?.length ?? 0,
      sent_arrivals: sentArrivals,
      sent_blocks: Math.ceil(sent.length / SENT_BLOCK),
      speaking: { first_true: firstTrue, last_true: lastTrue, last_false: lastFalse },
    }),
    tapPcm: (i: number) => base64(tap[i].pcm),
    sentPcm: (i: number) => {
      const frames = sent.slice(i * SENT_BLOCK, (i + 1) * SENT_BLOCK);
      const out = new Float32Array(frames.reduce((n, f) => n + f.length, 0));
      let o = 0;
      for (const f of frames) {
        out.set(f, o);
        o += f.length;
      }
      return base64(out);
    },
  };

  return {
    listenerDone: () =>
      firstTrue !== 0 &&
      lastFalse > lastTrue &&
      Date.now() - firstTrue > talkMs &&
      Date.now() - lastFalse > 2500,
    finish: async () => {
      if (role === "listener") {
        const node = mixers[mixers.length - 1];
        if (node) {
          const done = new Promise<void>((r) => {
            tapDone = r;
          });
          node.port.postMessage({ type: "bench-tap", on: false });
          await Promise.race([done, new Promise((r) => setTimeout(r, 3000))]);
        }
        const last = tap[tap.length - 1];
        log("bench-tap-done", {
          chunks: tap.length,
          nodes: mixers.length,
          seconds: tap.reduce((n, c) => n + c.pcm.length, 0) / (last?.sampleRate ?? 48000),
          counters: last?.counters ?? null,
          ctx: ctxInfo,
        });
      } else {
        log("bench-sent-done", { frames: sent.length, gum: gum.length, apm_off: apmOff });
      }
      (window as unknown as { __voiceBench: { ready: boolean } }).__voiceBench.ready = true;
      log("bench-ready");
    },
  };
}
