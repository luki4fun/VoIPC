// The share bench's in-page half (tools/share-bench/lane_browser.sh): glass-to-glass timing,
// picture and sound of a screen share, over the real relay with real E2E, from a known scene.
// Loaded only by selftest.ts with ?selftest=1&sharebench=1, so only in a VOIPC_SELFTEST build
// (main.ts drops the self-test from every other bundle). It changes no product path:
//   sharer  getDisplayMedia answers with the scene: its lossless video (a VP9 4:4:4 webm made
//           from the scene's video.mkv) played in a <video> and drawn, frame by frame, to a
//           canvas whose capture track the share reads, plus, with scene_audio, a WAV played
//           through WebAudio as the display's audio track. Each frame that enters the capture
//           is logged with its barcode number (read back from the canvas strip) and the epoch
//           ms it was handed to the track. The share's audio is recorded where it enters the
//           app's share-audio capture (a second source of the same track in the same context).
//   viewer  every picture the viewer draws is logged with its epoch ms and, unless probe=0, its
//           barcode number (only the barcode strip is read back, never the whole frame). The
//           mixer's output is recorded in stereo after its limiter.
// Picture runs (pic_every=N): every Nth captured and every Nth drawn frame is kept whole as a
// PNG, for score_picture.py. Everything is left on window.__shareBench for the driver to pull
// over DevTools (tools/share-bench/pull.mjs).
//
// Query parameters (with sharebench=1):
//   scene=<url>, scene_w, scene_h, scene_fps   the scene's webm and its own size and rate
//   scene_audio=<url>                          a WAV the display's audio track plays (looped)
//   probe=0                                    viewer: no barcode read (its cost, measured)
//   pic_every=<N>, pic_max=<M>                 picture runs (default off, at most 40 kept)
//   watch_delay_ms=<ms>                        viewer: watch this long after the share started
//   talk=0                                     sharer: never transmit voice (sound runs)
//   pace=0|1                                   sharer: 0 hands each frame over as the <video> presents it,
//                                              1 on the scene's own clock (default: 1 below 50 fps)
//   judder_ms=<ms>                             control: every other frame handed over this much later
//   stall_at_ms=<ms>, stall_ms=<ms>            control: that long after the first frame, the sharer's
//                                              page stalls (its main thread busy) for stall_ms
// Pacing: headless Chromium presents a 30 fps <video> on its 60 Hz frame clock one vsync early or
// late (capture intervals 17/33/50 ms, phase error +-17 ms against the scene's clock), which would
// put the bench's own judder into every cadence figure. So each presented frame is copied to a
// staging canvas and handed to the track at its scene time (first frame + n / fps, plus a margin
// of two vsyncs); a frame that comes later than that moves the clock on (counted as `late`).

import { Capture } from "./backend/capture";

type Log = (line: string, data?: unknown) => void;

interface RecChunk {
  node: number;
  frame: number;
  sampleRate: number;
  left: Float32Array;
  right: Float32Array;
  walls: Float64Array;
  done: boolean;
}

/** Python's round(): half to even, as scenes.py's barcode geometry uses it. */
function pyRound(x: number): number {
  const f = Math.floor(x);
  const d = x - f;
  if (d > 0.5) return f + 1;
  if (d < 0.5) return f;
  return f % 2 === 0 ? f : f + 1;
}

/**
 * scenes.py's barcode_read on a canvas: the frame number in the strip at the top-left, or
 * null. `fw`×`fh` is what is on the canvas, `srcW`×`srcH` the scene's own size (the scene is
 * stretched over the whole canvas). Reads only the rows through the blocks' middle halves.
 */
export function barcodeRead(
  g: CanvasRenderingContext2D,
  fw: number,
  fh: number,
  srcW: number,
  srcH: number,
): number | null {
  const sx = fw / srcW;
  const sy = fh / srcH;
  const b = Math.max(8, pyRound(srcH / 40));
  const band = pyRound(b * 1.5);
  const by0 = Math.floor((band - b) / 2);
  const ya = Math.floor((by0 + b * 0.25) * sy);
  const yb = Math.max(ya + 1, Math.floor((by0 + b * 0.75) * sy));
  const blocks = 19;
  const xEnd = Math.min(fw, Math.ceil((Math.floor(b / 2) + blocks * b) * sx) + 1);
  if (yb > fh || xEnd <= 0) return null;
  const w = xEnd;
  const d = g.getImageData(0, ya, w, yb - ya).data;
  const vals: number[] = [];
  for (let k = 0; k < blocks; k++) {
    const bx0 = Math.floor(b / 2) + k * b;
    const xa = Math.floor((bx0 + b * 0.25) * sx);
    const xb = Math.max(xa + 1, Math.floor((bx0 + b * 0.75) * sx));
    if (xb > w) return null;
    let s = 0;
    let m = 0;
    for (let y = 0; y < yb - ya; y++) {
      for (let x = xa; x < xb; x++) {
        const i = (y * w + x) * 4;
        s += d[i] * 0.299 + d[i + 1] * 0.587 + d[i + 2] * 0.114;
        m++;
      }
    }
    vals.push(s / m);
  }
  const white = vals[0];
  const black = vals[1];
  if (white - black < 60) return null;
  const mid = (white + black) / 2;
  let n = 0;
  let parity = 0;
  for (let k = 0; k < 16; k++) {
    const bit = vals[2 + k] > mid ? 1 : 0;
    parity += bit;
    n = n * 2 + bit;
  }
  if ((parity & 1) !== (vals[18] > mid ? 1 : 0)) return null;
  return n;
}

const now = (): number => performance.timeOrigin + performance.now();

function base64(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
}
const f32b64 = (f: Float32Array) => base64(new Uint8Array(f.buffer, f.byteOffset, f.byteLength));

export interface ShareBench {
  /** Sharer: load the scene before connecting (the asset server is not on the shaped link). */
  prepare(): Promise<void>;
  /** Viewer: wrap the context the viewer draws on. */
  watchCanvas(canvas: HTMLCanvasElement, g: CanvasRenderingContext2D): void;
  /** Viewer: the watch was asked for now. */
  watchAsked(): void;
  /** After the main loop: recorders stopped, the summary logged, __shareBench.ready. */
  finish(): Promise<void>;
}

export function installShareBench(role: string, params: URLSearchParams, log: Log): ShareBench {
  const sceneUrl = params.get("scene") ?? "";
  const audioUrl = params.get("scene_audio");
  const srcW = Number(params.get("scene_w") ?? 1920);
  const srcH = Number(params.get("scene_h") ?? 1080);
  const sceneFps = Number(params.get("scene_fps") ?? 30);
  const shareRes = Number(params.get("share_res") ?? 1080);
  const probe = params.get("probe") !== "0";
  const picEvery = Number(params.get("pic_every") ?? 0);
  const picMax = Number(params.get("pic_max") ?? 40);
  // Paced by default only below 50 fps: a 60 fps scene is presented on every vsync already (step sd
  // 2 ms), and the staging copy cost 1080p60 9 % of its frames (59.2 -> 55.6 fps entering the share)
  const paceParam = params.get("pace");
  const pace = paceParam === "1" || (paceParam !== "0" && sceneFps < 50);
  const judderMs = Number(params.get("judder_ms") ?? 0);
  const stallAt = Number(params.get("stall_at_ms") ?? 0);
  const stallMs = Number(params.get("stall_ms") ?? 0);
  const isSharer = role === "talker";

  /** Sharer: [number or -1, epoch ms] per frame handed to the capture track. */
  const captures: number[][] = [];
  /** Viewer: [number or -1 (or -2 unread), epoch ms, width, height] per picture drawn. */
  const draws: number[][] = [];
  /** PNGs kept for the picture scorer: [side, number, epoch ms, blob]. */
  const pics: { side: string; n: number; at: number; blob: Blob | null }[] = [];
  const rec: RecChunk[] = [];
  const recNodes: AudioWorkletNode[] = [];
  /** Per recorder node: [epoch ms, contextTime, performanceTime] samples and its latencies. */
  const outTs: number[][][] = [];
  const ctxInfo: Record<string, unknown>[] = [];
  let watchAskedAt = 0;
  let sourceInfo: Record<string, unknown> = {};
  let recDone: (() => void) | null = null;
  let recOpen = 0;

  /** The scene video's own frame counts (a VideoPlaybackQuality does not serialise). */
  const playbackQuality = () => {
    if (!video) return null;
    const q = video.getVideoPlaybackQuality();
    return {
      total: q.totalVideoFrames,
      dropped: q.droppedVideoFrames,
      presented: presented,
      pace: pace ? { margin_ms: PACE_MARGIN_MS, ...paceStats } : null,
      judder_ms: judderMs,
      stall: stallMs > 0 ? { at_ms: stallAt, ms: stallMs, done: stalled } : null,
    };
  };

  const recUrl = new URL("./selftest-share-rec.js", import.meta.url);

  /** A stereo recorder on `ac`, fed by `connect(node)`; its chunks go to `rec`. */
  async function addRecorder(ac: AudioContext, feed: (rec: AudioWorkletNode) => void, what: string): Promise<void> {
    await ac.audioWorklet.addModule(recUrl);
    const node = new AudioWorkletNode(ac, "share-bench-rec", {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      channelCount: 2,
      channelCountMode: "explicit",
      channelInterpretation: "speakers",
      outputChannelCount: [2],
    });
    const index = recNodes.push(node) - 1;
    recOpen++;
    outTs.push([]);
    ctxInfo.push({ what, sampleRate: ac.sampleRate, baseLatency: ac.baseLatency, outputLatency: ac.outputLatency });
    node.port.onmessage = (e: MessageEvent) => {
      const d = e.data as Omit<RecChunk, "node"> & { type: string };
      if (d?.type !== "share-bench-rec") return;
      rec.push({ ...d, node: index });
      if (d.done) {
        recOpen--;
        if (recOpen === 0 && recDone) recDone();
      }
    };
    feed(node);
    node.connect(ac.destination);
    // Where a sample lands on the output, as the context says, once a second
    const stamp = () => {
      if (ac.state === "closed") return;
      const ts = ac.getOutputTimestamp();
      outTs[index].push([now(), ts.contextTime ?? 0, ts.performanceTime ?? 0]);
      ctxInfo[index].outputLatency = ac.outputLatency;
    };
    stamp();
    setInterval(stamp, 1000);
    log("sharebench-rec-on", { node: index, what, sample_rate: ac.sampleRate });
  }

  // ── Sharer: the scene as the display ──
  let video: HTMLVideoElement | null = null;
  let canvas: HTMLCanvasElement | null = null;
  let cg: CanvasRenderingContext2D | null = null;
  let track: CanvasCaptureMediaStreamTrack | null = null;
  let audioCtx: AudioContext | null = null;
  let audioBuf: AudioBuffer | null = null;
  let audioDest: MediaStreamAudioDestinationNode | null = null;
  let shareStream: MediaStream | null = null;
  let playing = false;
  let presented = 0;
  let lastN = -2;
  // Pacing (see the header): staging canvases, the scene clock's anchor, what it had to do
  const staging: { c: HTMLCanvasElement; g: CanvasRenderingContext2D; busy: boolean }[] = [];
  let clockBase = 0;
  let clockFrame0 = 0;
  let loops = 0;
  let lastK = -1;
  let handed = 0;
  let stalled = false;
  let firstAt = 0;
  const paceStats = { late: 0, late_ms_max: 0, staging: 0, timer_late_ms_max: 0 };
  const PACE_MARGIN_MS = 34;

  function freeStaging(): { c: HTMLCanvasElement; g: CanvasRenderingContext2D; busy: boolean } {
    let s = staging.find((x) => !x.busy);
    if (!s) {
      const c = document.createElement("canvas");
      c.width = canvas!.width;
      c.height = canvas!.height;
      s = { c, g: c.getContext("2d", { willReadFrequently: true })!, busy: false };
      staging.push(s);
      paceStats.staging = staging.length;
    }
    s.busy = true;
    return s;
  }

  function onSourceFrame(_now: number, meta: VideoFrameCallbackMetadata): void {
    if (!video || !cg || !canvas || !track) return;
    if (!pace) {
      cg.drawImage(video, 0, 0, canvas.width, canvas.height);
      const n = barcodeRead(cg, canvas.width, canvas.height, srcW, srcH) ?? -1;
      // A screen capture is damage-driven: an unchanged picture (the still scene, whose number
      // stays 0, or a repeated video frame) hands the track nothing
      if (n >= 0 && n === lastN) {
        video.requestVideoFrameCallback(onSourceFrame);
        return;
      }
      lastN = n;
      handOver(n, null);
      video.requestVideoFrameCallback(onSourceFrame);
      return;
    }
    const s = freeStaging();
    s.g.drawImage(video, 0, 0, canvas.width, canvas.height);
    const n = barcodeRead(s.g, canvas.width, canvas.height, srcW, srcH) ?? -1;
    if (n >= 0 && n === lastN) {
      s.busy = false;
      video.requestVideoFrameCallback(onSourceFrame);
      return;
    }
    lastN = n;
    // The frame's place on the scene's clock: its media time, unwrapped over the loops
    const dur = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 20;
    const loopFrames = Math.max(1, Math.round(dur * sceneFps));
    const k = Math.round(meta.mediaTime * sceneFps);
    if (lastK >= 0 && k < lastK - sceneFps) loops++;
    lastK = k;
    const u = k + loops * loopFrames;
    const t = now();
    if (handed === 0 && clockBase === 0) {
      clockBase = t + PACE_MARGIN_MS;
      clockFrame0 = u;
    }
    let due = clockBase + ((u - clockFrame0) * 1000) / sceneFps;
    if (t > due) {
      // Later than the margin: move the clock on (from this frame on)
      paceStats.late++;
      paceStats.late_ms_max = Math.max(paceStats.late_ms_max, Math.round(t - due));
      clockBase += t - due + 1;
      due = t + 1;
    }
    if (judderMs > 0 && u % 2 === 0) due += judderMs;
    setTimeout(() => {
      paceStats.timer_late_ms_max = Math.max(paceStats.timer_late_ms_max, Math.round(now() - due));
      cg!.drawImage(s.c, 0, 0);
      s.busy = false;
      handOver(n, meta);
    }, Math.max(0, due - now()));
    video.requestVideoFrameCallback(onSourceFrame);
  }

  /** The frame now on the capture canvas goes to the share's track. */
  function handOver(n: number, meta: VideoFrameCallbackMetadata | null): void {
    if (!video || !canvas || !track) return;
    if (stallMs > 0 && !stalled && handed > 0 && now() - firstAt >= stallAt) {
      // Control: the sharer's page stalls (as a busy machine would), this frame included
      stalled = true;
      const t0 = now();
      while (now() - t0 < stallMs) {
        /* busy */
      }
      log("sharebench-stall", { at: t0, ms: Math.round(now() - t0) });
    }
    const at = now();
    track.requestFrame();
    captures.push([n, Math.round(at * 10) / 10]);
    handed++;
    if (handed === 1) firstAt = at;
    presented++;
    if (presented === 1) {
      // The scene's sound starts with its first picture (score_sound.py measures the offset)
      if (audioCtx && audioBuf && audioDest) {
        const src = audioCtx.createBufferSource();
        src.buffer = audioBuf;
        src.loop = true;
        src.connect(audioDest);
        src.start();
      }
      log("sharebench-source-first", { n, media_time: meta?.mediaTime ?? null, at, pace });
    }
    if (picEvery > 0 && pics.length < picMax && captures.length % picEvery === 0 && n >= 0) {
      const entry = { side: "source", n, at, blob: null as Blob | null };
      pics.push(entry);
      canvas.toBlob((b) => (entry.blob = b), "image/png");
    }
  }

  async function prepare(): Promise<void> {
    if (!isSharer) return;
    const t0 = now();
    const blob = await (await fetch(sceneUrl)).blob();
    video = document.createElement("video");
    video.muted = true;
    video.loop = true;
    video.playsInline = true;
    video.src = URL.createObjectURL(blob);
    await new Promise<void>((resolve, reject) => {
      video!.oncanplaythrough = () => resolve();
      video!.onerror = () => reject(new Error(`scene: ${video!.error?.message ?? "error"}`));
      video!.load();
    });
    // What getDisplayMedia gives for a screen of the scene's size, asked for `shareRes`:
    // scaled down to fit, the shape kept (Chromium never scales up)
    const fitW = ({ 480: 854, 720: 1280, 1080: 1920 } as Record<number, number>)[shareRes] ?? 1920;
    const fitH = ({ 480: 480, 720: 720, 1080: 1080 } as Record<number, number>)[shareRes] ?? 1080;
    const scale = Math.min(1, fitW / srcW, fitH / srcH);
    canvas = document.createElement("canvas");
    canvas.width = Math.round(srcW * scale);
    canvas.height = Math.round(srcH * scale);
    cg = canvas.getContext("2d", { willReadFrequently: true })!;
    const stream = canvas.captureStream(0);
    track = stream.getVideoTracks()[0] as CanvasCaptureMediaStreamTrack;
    if (audioUrl) {
      audioCtx = new AudioContext({ sampleRate: 48000 });
      const bytes = await (await fetch(audioUrl)).arrayBuffer();
      audioBuf = await audioCtx.decodeAudioData(bytes);
      // The display's audio track from the start, silent until the source starts with the
      // first picture (onSourceFrame)
      audioDest = audioCtx.createMediaStreamDestination();
      audioDest.channelCount = 2;
      stream.addTrack(audioDest.stream.getAudioTracks()[0]);
    }
    shareStream = stream;
    sourceInfo = {
      scene: sceneUrl,
      scene_bytes: blob.size,
      capture_w: canvas.width,
      capture_h: canvas.height,
      scene_w: srcW,
      scene_h: srcH,
      scene_fps: sceneFps,
      audio: audioUrl,
      audio_seconds: audioBuf?.duration ?? null,
      load_ms: Math.round(now() - t0),
    };
    log("sharebench-source-ready", sourceInfo);
    navigator.mediaDevices.getDisplayMedia = async () => {
      if (!playing) {
        playing = true;
        video!.requestVideoFrameCallback(onSourceFrame);
        await video!.play();
      }
      return shareStream!;
    };
    // The share's sound where it enters the app's share-audio capture: a second source of the
    // same track in the same context, recorded (score_sound.py's reference on this clock)
    const fromStream = Capture.fromStream;
    (Capture as unknown as { fromStream: typeof Capture.fromStream }).fromStream = (ac, s, onFrame, channels) => {
      const cap = fromStream.call(Capture, ac, s, onFrame, channels);
      if (s === shareStream) {
        void addRecorder(ac, (node) => ac.createMediaStreamSource(s).connect(node), "share-in").catch((e) =>
          log("error", { message: `sharebench recorder: ${String(e)}` }),
        );
      }
      return cap;
    };
  }
  // ── Viewer: the mixer's output, recorded ──
  if (!isSharer) {
    const Base = window.AudioWorkletNode;
    class Tapped extends Base {
      constructor(ctx: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(ctx, name, options);
        if (name === "voipc-mixer") {
          const ac = ctx as AudioContext;
          void addRecorder(ac, (node) => this.connect(node), "mixer-out").catch((e) =>
            log("error", { message: `sharebench recorder: ${String(e)}` }),
          );
        }
      }
    }
    (window as unknown as { AudioWorkletNode: typeof AudioWorkletNode }).AudioWorkletNode = Tapped;
  }

  function watchCanvas(c: HTMLCanvasElement, g: CanvasRenderingContext2D): void {
    const draw = g.drawImage.bind(g) as (...a: unknown[]) => void;
    (g as unknown as { drawImage: (...a: unknown[]) => void }).drawImage = (...a: unknown[]) => {
      draw(...a);
      const at = now();
      const n = probe ? barcodeRead(g, c.width, c.height, srcW, srcH) ?? -1 : -2;
      draws.push([n, Math.round(at * 10) / 10, c.width, c.height]);
      if (picEvery > 0 && pics.length < picMax && draws.length % picEvery === 0) {
        const entry = { side: "viewer", n, at, blob: null as Blob | null };
        pics.push(entry);
        c.toBlob((b) => (entry.blob = b), "image/png");
      }
    };
  }

  const bench = {
    ready: false,
    info: () => ({
      role,
      source: sourceInfo,
      source_quality: playbackQuality(),
      watch_asked_at: watchAskedAt,
      probe,
      captures,
      draws,
      pics: pics.map(({ side, n, at, blob }) => ({ side, n, at, bytes: blob?.size ?? 0 })),
      rec: rec.map(({ node, frame, sampleRate, left, walls, done }) => ({
        node, frame, sampleRate, n: left.length, walls: Array.from(walls), done,
      })),
      out_ts: outTs,
      ctx: ctxInfo,
    }),
    recLeft: (i: number) => f32b64(rec[i].left),
    recRight: (i: number) => f32b64(rec[i].right),
    pic: async (i: number) => {
      const b = pics[i].blob;
      return b ? base64(new Uint8Array(await b.arrayBuffer())) : "";
    },
  };
  (window as unknown as { __shareBench: typeof bench }).__shareBench = bench;

  return {
    prepare,
    watchCanvas,
    watchAsked: () => {
      watchAskedAt = now();
    },
    finish: async () => {
      if (recNodes.length > 0) {
        const done = new Promise<void>((r) => {
          recDone = r;
        });
        for (const n of recNodes) n.port.postMessage("stop");
        await Promise.race([done, new Promise((r) => setTimeout(r, 3000))]);
      }
      // PNGs still being encoded
      for (let i = 0; i < 50 && pics.some((p) => p.blob === null); i++) await new Promise((r) => setTimeout(r, 100));
      log("sharebench-done", {
        captures: captures.length,
        draws: draws.length,
        rec_chunks: rec.length,
        pics: pics.length,
        source_quality: playbackQuality(),
      });
      bench.ready = true;
      log("sharebench-ready");
    },
  };
}
