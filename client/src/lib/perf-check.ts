// The performance check's runner on the page (1.17): its steps in order (probe the screen and
// the decoder, encode the clips, draw them A B A B, the webcam on a click), on the canvases of
// the check's own dialog, through the same commands on both backends. On the desktop the draw
// step runs the app's real viewers (native-view.ts, native-camera-view.ts) on frames the app
// replays into its real view path (perf_check.rs), so the share's reports drive the real
// give-way of the tiles (share_first.rs); the browser's backend replays into VideoSinks of its
// own (web/backend/perf-check.ts). Draws are counted on the check's own canvases only. The
// moment a call starts it stops and gives everything back.

import { invoke } from "@tauri-apps/api/core";
import { get, type Unsubscriber } from "svelte/store";
import { voice } from "./stores/channels.js";
import { pageShown } from "./stores/page-shown.js";
import { isWeb } from "./stores/platform.js";
import { setNativeCanvas, startPull, stopPull } from "./native-view.js";
import { setNativeCameraCanvas, startCameraPull } from "./native-camera-view.js";
import type { ShareCodec } from "./video-sink.js";
import type { DrawWindow } from "./perf-check-rules.js";
import type { EncodeResult, PerfCheckRun, WebcamResult } from "./perf-check-report.js";

/** Each draw window: this long to settle (the playout clock, the tiles' first keyframes), then
 *  this long measured. */
export const SETTLE_MS = 3_000;
export const MEASURE_MS = 15_000;
/** Share alone, share and tiles, twice: a busy moment shows as two A windows apart. */
export const WINDOWS: readonly ("A" | "B")[] = ["A", "B", "A", "B"];
/** How often the replay is asked how it goes during a window. */
const STATUS_MS = 500;
/** How long the screen's drawing rate is counted in the probe. */
const PROBE_MS = 1_000;

/** Why the check stopped before its end. */
export class CheckStopped extends Error {}

/** The window's decoder gave up on the check's share (the replay ended `share_gone`): the draw
 *  step ends there, skipped with why, and what was measured before stays. */
class DecoderGaveUp extends Error {}

/** Why the draw step stopped when the decoder gave up. */
const DECODER_GAVE_UP = isWeb
  ? "this browser's video decoder failed on the test share"
  : "this window's video decoder failed on the test share; in a call the app's own decoder takes over, which the check does not measure";

export const CALL_STARTED = "A call started, so the check stopped. Run it again outside a call.";

export type StepName = "probe" | "encode" | "draw" | "webcam";

/** What the dialog shows while the check runs. */
export interface CheckProgress {
  step: StepName;
  /** What it measures now, in plain words. */
  doing: string;
  /** Seconds left of the current window or step, when it knows. */
  secondsLeft?: number;
}

/** The dialog's canvases: the share's, large, and the four tiles'. */
export interface CheckCanvases {
  share: HTMLCanvasElement;
  tiles: HTMLCanvasElement[];
}

interface Status {
  share_pushed: number;
  tile_pushed: number;
  restarts: number;
  every: number;
  ended: string | null;
}

/** The browser backend's half of the bridge (web/backend/perf-check.ts). */
interface WebBridge {
  setPerfCheckCanvases?: (share: HTMLCanvasElement | null, tiles: HTMLCanvasElement[]) => void;
}

function webBridge(): WebBridge | undefined {
  return (window as unknown as { __voipc_web?: WebBridge }).__voipc_web;
}

/** Counts `drawImage` on `canvas`'s own 2D context (VideoSink draws only through it); the undo. */
function countDraws(canvas: HTMLCanvasElement, counted: () => void): () => void {
  const ctx = canvas.getContext("2d");
  if (!ctx) return () => {};
  const original = ctx.drawImage;
  const wrapped = function (this: CanvasRenderingContext2D, ...args: unknown[]) {
    counted();
    return (original as (...a: unknown[]) => void).apply(this, args);
  };
  Object.defineProperty(ctx, "drawImage", { value: wrapped, configurable: true, writable: true });
  return () => {
    delete (ctx as unknown as { drawImage?: unknown }).drawImage;
  };
}

const noop = () => {};
const sleep = (ms: number) => new Promise<void>((ok) => setTimeout(ok, ms));

/** Animation frames a second over `ms`; 0 when the page draws none within twice that (a window
 *  that is not painted: the draw step then says the page drew too seldom, never waits forever). */
async function refreshRate(ms: number): Promise<number> {
  return new Promise((ok) => {
    let frames = 0;
    let first: number | null = null;
    let last = 0;
    let done = false;
    const finish = () => {
      if (done) return;
      done = true;
      ok(first !== null && last > first ? (frames - 1) / ((last - first) / 1000) : 0);
    };
    const tick = (now: number) => {
      if (done) return;
      first ??= now;
      frames++;
      last = now;
      if (now - first >= ms) finish();
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
    setTimeout(finish, 2 * ms);
  });
}

/** The graphics adapter as WebGL names it; null where it does not say. WebKit (the desktop app's
 *  window on Linux, Safari) names every adapter "Apple GPU", which says nothing. */
function gpuName(): string | null {
  try {
    const gl = document.createElement("canvas").getContext("webgl");
    if (!gl) return null;
    const info = gl.getExtension("WEBGL_debug_renderer_info");
    const name = info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER);
    gl.getExtension("WEBGL_lose_context")?.loseContext();
    return typeof name === "string" && name && name !== "Apple GPU" ? name.slice(0, 200) : null;
  } catch {
    return null;
  }
}

/** Whether the page has an H.264 decoder in hardware; null where it cannot tell. */
async function hardwareH264(): Promise<boolean | null> {
  if (typeof VideoDecoder === "undefined") return null;
  // Not asked where the app says this window does not decode (view_queue.rs `host_decodes`): a
  // WebKitGTK without its DMA-BUF renderer loses the page to a decoder, and would say "yes"
  if (!isWeb && !(await invoke<boolean>("view_decoder_wanted").catch(() => false))) return null;
  try {
    const r = await VideoDecoder.isConfigSupported({
      codec: "avc1.640033",
      hardwareAcceleration: "prefer-hardware",
    });
    return r.supported === true;
  } catch {
    return null;
  }
}

/** The host as the result names it. */
/** Where the page's WebGL hides the adapter (WebKitGTK says "Apple GPU"), the desktop app names
 *  it itself: the first adapter its problem report lists (`problem_report_facts`). */
async function nativeGpu(): Promise<string | null> {
  if (isWeb) return null;
  const facts = await invoke<{ gpus?: string[] }>("problem_report_facts").catch(() => null);
  return facts?.gpus?.[0]?.slice(0, 200) ?? null;
}

export function hostName(): string {
  const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
  const os = /Windows/.test(ua) ? "Windows" : /Android/.test(ua) ? "Android" : /Mac OS/.test(ua) ? "macOS" : /Linux/.test(ua) ? "Linux" : "another system";
  if (!isWeb) return `desktop app, ${os}`;
  const browser = /Firefox\//.test(ua) ? "Firefox" : /Edg\//.test(ua) ? "Edge" : /Chrome\//.test(ua) ? "Chromium" : /Safari\//.test(ua) ? "Safari" : "a browser";
  return `${browser}, ${os}`;
}

/**
 * One run of the check on the dialog's canvases. `run` does the probe, the encode and the draw
 * step; `webcam` the camera step on a click; `stop` ends whatever runs and gives the viewers
 * back. A call that starts stops it at once (`CALL_STARTED`).
 */
export class PerfCheckRunner {
  private readonly canvases: CheckCanvases;
  private readonly progress: (p: CheckProgress) => void;
  private stopped: string | null = null;
  private readonly undo: (() => void)[] = [];
  private shareDraws = 0;
  private tileDraws = 0;
  /** The tiles the desktop's viewer was handed, by person. */
  private tileUsers: number[] = [];
  private pulling = false;
  private voiceWatch: Unsubscriber | null = null;

  constructor(canvases: CheckCanvases, progress: (p: CheckProgress) => void) {
    this.canvases = canvases;
    this.progress = progress;
  }

  /** Probe, encode and draw. Throws `CheckStopped` when stopped or a call started. */
  async run(version: string): Promise<PerfCheckRun> {
    if (get(voice)) throw new CheckStopped(CALL_STARTED);
    this.watchVoice();
    const result: PerfCheckRun = {
      version,
      host: hostName(),
      at: new Date(),
      probe: { refreshHz: 0, gpu: null, hardwareH264: null, cores: null },
      encode: null,
      draw: null,
      webcam: null,
    };
    try {
      this.progress({ step: "probe", doing: "How often the screen draws, and the graphics adapter" });
      result.probe = {
        refreshHz: Math.round((await refreshRate(PROBE_MS)) * 10) / 10,
        gpu: gpuName() ?? (await nativeGpu()),
        hardwareH264: await hardwareH264(),
        cores: typeof navigator !== "undefined" ? navigator.hardwareConcurrency || null : null,
      };
      this.check();
      this.progress({
        step: "encode",
        doing: "Encoding 4 seconds of a 1080p60 screen share and 2 seconds of a camera, as a call does",
      });
      try {
        result.encode = await invoke<EncodeResult>("perf_check_encode");
      } catch (e) {
        this.check();
        result.encode = { error: String(e) };
        result.draw = { windows: [], restarts: 0, skipped: "the clips could not be encoded" };
        return result;
      }
      this.check();
      result.draw = await this.draw();
      return result;
    } finally {
      await this.release();
    }
  }

  /** The webcam step: `deviceId` (null: the system's choice) for 5 seconds. */
  async webcam(deviceId: string | null): Promise<WebcamResult | { error: string }> {
    if (get(voice)) throw new CheckStopped(CALL_STARTED);
    this.stopped = null;
    this.watchVoice();
    this.progress({ step: "webcam", doing: "Watching your camera for 5 seconds (nothing is sent)", secondsLeft: 5 });
    try {
      return await invoke<WebcamResult>("perf_check_webcam", { deviceId });
    } catch (e) {
      return { error: String(e) };
    } finally {
      this.voiceWatch?.();
      this.voiceWatch = null;
      if (this.stopped) throw new CheckStopped(this.stopped);
    }
  }

  /** Ends the check now: its replay, its viewers, its canvases. */
  stop(why = "The check was stopped."): void {
    if (this.stopped) return;
    this.stopped = why;
    void this.release();
  }

  private watchVoice(): void {
    this.voiceWatch?.();
    this.voiceWatch = voice.subscribe((v) => {
      // At once, before anything of the call's can want the viewers: they are given back now
      if (v) this.stop(CALL_STARTED);
    });
  }

  private check(): void {
    if (this.stopped) throw new CheckStopped(this.stopped);
  }

  /** Sleeps `ms`, stopping early when the check is stopped. */
  private async wait(ms: number): Promise<void> {
    const until = performance.now() + ms;
    while (performance.now() < until) {
      this.check();
      await sleep(Math.min(250, until - performance.now()));
    }
    this.check();
  }

  private async draw(): Promise<NonNullable<PerfCheckRun["draw"]>> {
    if (isWeb) webBridge()?.setPerfCheckCanvases?.(this.canvases.share, this.canvases.tiles);
    const play = await invoke<{ gen: number; codec: ShareCodec } | null>("perf_check_play");
    this.check();
    if (!play) {
      const decodes = await invoke<boolean>("view_decoder_wanted").catch(() => false);
      return {
        windows: [],
        restarts: 0,
        skipped: decodes
          ? "this window does not decode H.264 itself"
          : // Never "turn WebKit's DMA-BUF renderer on": lib.rs turns it off because it crashes
            // on NVIDIA under Wayland, and the window it gives paints nothing on the test rig
            "the app decodes video itself on this system, and this step times this window's own decoder",
      };
    }
    this.undo.push(countDraws(this.canvases.share, () => this.shareDraws++));
    for (const c of this.canvases.tiles) this.undo.push(countDraws(c, () => this.tileDraws++));
    if (!isWeb) {
      setNativeCanvas(this.canvases.share);
      this.pulling = true;
      startPull(play.gen, play.codec, {
        first: noop,
        tooLarge: () => this.stop("The check's share could not be shown."),
      });
    }
    const windows: DrawWindow[] = [];
    let restarts = 0;
    try {
      for (const [i, kind] of WINDOWS.entries()) {
        await this.setTiles(kind === "B" ? this.canvases.tiles.length : 0);
        const n = `${i + 1} of ${WINDOWS.length}`;
        const what = kind === "A" ? "the share alone" : "the share with four camera tiles";
        this.progress({ step: "draw", doing: `Window ${n}: ${what}, settling`, secondsLeft: Math.round(SETTLE_MS / 1000) });
        await this.wait(SETTLE_MS);
        const w = await this.measure(kind, (left) =>
          this.progress({ step: "draw", doing: `Window ${n}: ${what}, measuring`, secondsLeft: left }),
        );
        windows.push(w.window);
        restarts = w.restarts;
      }
    } catch (e) {
      if (!(e instanceof DecoderGaveUp)) throw e;
      return { windows, restarts, skipped: DECODER_GAVE_UP };
    } finally {
      await invoke("perf_check_stop").catch(noop);
    }
    return { windows, restarts, skipped: null };
  }

  /** The tiles beside the share: `count` of them, none for the share alone. */
  private async setTiles(count: number): Promise<void> {
    const tiles = await invoke<{ user_id: number; gen: number }[]>("perf_check_tiles", { count });
    this.check();
    if (isWeb) return;
    this.dropTiles();
    tiles.forEach((t, k) => {
      setNativeCameraCanvas(null, t.user_id, this.canvases.tiles[k] ?? null, noop);
      startCameraPull(t.user_id, t.gen, "H264");
      this.tileUsers.push(t.user_id);
    });
  }

  /** The desktop viewer lets go of the check's tile canvases (the app ends their pulls). */
  private dropTiles(): void {
    for (const user of this.tileUsers) setNativeCameraCanvas(null, user, null, noop);
    this.tileUsers = [];
  }

  /** One window of `MEASURE_MS`: what was drawn, how often the page drew, whether it was hidden,
   *  and how far the tiles gave way. */
  private async measure(
    kind: "A" | "B",
    tick: (secondsLeft: number) => void,
  ): Promise<{ window: DrawWindow; restarts: number }> {
    this.shareDraws = 0;
    this.tileDraws = 0;
    let frames = 0;
    let hidden = !get(pageShown) || document.visibilityState === "hidden";
    let mostEvery = 1;
    let restarts = 0;
    let measuring = true;
    const raf = () => {
      if (!measuring) return;
      frames++;
      requestAnimationFrame(raf);
    };
    requestAnimationFrame(raf);
    const shown = pageShown.subscribe((s) => {
      if (!s) hidden = true;
    });
    const start = performance.now();
    try {
      while (performance.now() - start < MEASURE_MS) {
        this.check();
        tick(Math.ceil((MEASURE_MS - (performance.now() - start)) / 1000));
        await sleep(STATUS_MS);
        if (document.visibilityState === "hidden") hidden = true;
        const s = await invoke<Status>("perf_check_status").catch(() => null);
        if (s) {
          mostEvery = Math.max(mostEvery, s.every);
          restarts = s.restarts;
          if (s.ended === "share_gone") throw new DecoderGaveUp();
          if (s.ended) throw new CheckStopped(s.ended === "voice" ? CALL_STARTED : `The check's replay ended (${s.ended.replace("_", " ")}).`);
        }
      }
    } finally {
      measuring = false;
      shown();
    }
    const secs = (performance.now() - start) / 1000;
    const r1 = (x: number) => Math.round(x * 10) / 10;
    return {
      window: {
        kind,
        fps: r1(this.shareDraws / secs),
        tileFps: r1(this.tileDraws / secs),
        refreshHz: r1(frames / secs),
        hidden,
        mostEvery,
      },
      restarts,
    };
  }

  /** Gives everything back: the replay stops, the viewers let go, the counters come off. */
  private async release(): Promise<void> {
    this.voiceWatch?.();
    this.voiceWatch = null;
    if (this.pulling) {
      stopPull();
      setNativeCanvas(null);
      this.pulling = false;
    }
    this.dropTiles();
    if (isWeb) webBridge()?.setPerfCheckCanvases?.(null, []);
    for (const u of this.undo.splice(0)) u();
    await invoke("perf_check_stop").catch(noop);
  }
}
