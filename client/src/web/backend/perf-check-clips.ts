// The performance check's clips in the browser (the twin of perf_check/clips.rs and scene.rs):
// a screen (text that scrolls, a box that moves, a patch of noise) and a face drawn the same on
// every run, encoded at a call's pace with the share's and the camera's real WebCodecs settings
// (video-encode.ts), each frame's time from the picture taken to its chunk out, kept in memory.
// Asked between pictures whether to stop (the page stopped the check, a call started).

import { CAMERA_DEFAULT_TOP, CAMERA_LEVELS } from "../../lib/camera-rules";
import { rungOf } from "../../lib/share-rules";
import type { ClipResult, Figures } from "../../lib/perf-check-report";
import { cameraEncoderConfig, closeEncoder, shareEncoderConfig } from "./video-encode";
import type { VideoCodec } from "./types";

export const SHARE_SIZE = [1920, 1080] as const;
export const SHARE_FPS = 60;
export const SHARE_FRAMES = 240;
export const CAMERA_FRAMES = 60;
/** A 1080p share's rate at 60 fps, its top level (share.ts: 5000 kbps, +50 % at 60). */
export const SHARE_KBPS = Math.round(5000 * 1.5 * rungOf("text", 0)[0]);

/** One encoded frame. */
export interface ClipFrame {
  data: Uint8Array<ArrayBuffer>;
  key: boolean;
}

export interface Clip {
  frames: ClipFrame[];
  fps: number;
  codec: VideoCodec;
}

/** What an encode stopped between pictures throws (perf_check/clips.rs `Stopped`). */
export const STOPPED = "stopped";

const PAPER = "#eef0f2";
const INK = "#262a30";
const BOX = "#2070d0";
const LINE = 28;
const LETTERS = [8, 20] as const;
const SCROLL = 3;

function splitmix(seed: { s: bigint }): number {
  seed.s = (seed.s + 0x9e3779b97f4a7c15n) & 0xffffffffffffffffn;
  let z = seed.s;
  z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & 0xffffffffffffffffn;
  z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & 0xffffffffffffffffn;
  return Number((z ^ (z >> 31n)) & 0xffffffffn);
}

const bounce = (t: number, room: number) => {
  const p = t % (2 * room);
  return p < room ? p : 2 * room - p;
};

/** Picture `n` of the screen on `ctx` (`w` x `h`). */
export function drawScreen(ctx: OffscreenCanvasRenderingContext2D, w: number, h: number, n: number, noise: ImageData): void {
  const textEnd = Math.floor((w * 2) / 3);
  const scroll = n * SCROLL;
  ctx.fillStyle = PAPER;
  ctx.fillRect(0, 0, w, h);
  ctx.fillStyle = INK;
  const margin = Math.floor((4 * w) / 100);
  for (let line = Math.floor(scroll / LINE); line * LINE - scroll < h; line++) {
    if (line % 7 === 6) continue;
    const y = line * LINE - scroll + LETTERS[0];
    const seed = { s: (BigInt(line) * 0x9e3779b97f4a7c15n) | 1n };
    const stop = textEnd - margin - ((splitmix(seed) % 4) * textEnd) / 8;
    for (let x = margin; x < stop; ) {
      const word = 12 + (splitmix(seed) % 90);
      ctx.fillRect(x, y, Math.min(word, stop - x), LETTERS[1] - LETTERS[0]);
      x += word + 10;
    }
  }
  const side = Math.max(2, Math.floor(h / 7));
  ctx.fillStyle = BOX;
  ctx.fillRect(textEnd + bounce(n * 7, Math.max(1, w - textEnd - side)), bounce(n * 5, Math.max(1, Math.floor(h / 2) - side)), side, side);
  // Noise, new every picture
  let seed = (Math.imul(n, 2654435761) | 1) >>> 0;
  const px = noise.data;
  for (let i = 0; i < px.length; i += 4) {
    seed ^= seed << 13;
    seed >>>= 0;
    seed ^= seed >>> 17;
    seed ^= seed << 5;
    seed >>>= 0;
    const v = seed >>> 24;
    px[i] = v;
    px[i + 1] = v;
    px[i + 2] = v;
    px[i + 3] = 255;
  }
  ctx.putImageData(noise, textEnd + Math.floor((w - textEnd - noise.width) / 2), Math.floor((h * 2) / 3));
}

/** Picture `n` of the face (30 a second) on `ctx`. */
export function drawFace(ctx: OffscreenCanvasRenderingContext2D, w: number, h: number, n: number): void {
  const t = n / 30;
  const cx = w / 2 + (w / 16) * Math.sin(t * 1.3);
  const cy = h / 2 + (h / 30) * Math.sin(t * 2.1);
  const [rx, ry] = [w / 7, h / 3.2];
  const wall = ctx.createLinearGradient(0, 0, w, 0);
  wall.addColorStop(0, "#464646");
  wall.addColorStop(1, "#787878");
  ctx.fillStyle = wall;
  ctx.fillRect(0, 0, w, h);
  ctx.fillStyle = "#d8a888";
  ctx.beginPath();
  ctx.ellipse(cx, cy, rx, ry, 0, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = "#282828";
  for (const ex of [cx - rx / 2.5, cx + rx / 2.5]) {
    ctx.beginPath();
    ctx.arc(ex, cy - ry / 4, rx / 6, 0, Math.PI * 2);
    ctx.fill();
  }
  const open = 0.5 + 0.5 * Math.sin(t * 9);
  const mh = 4 + (ry / 4) * open;
  ctx.fillRect(cx - rx / 2.5, cy + ry / 2.5 - mh / 2, (2 * rx) / 2.5, mh);
}

/** Mean, nearest-rank p95 and max (perf_check/figures.rs). */
export function figuresOf(values: number[]): Figures {
  if (values.length === 0) return { mean: 0, p95: 0, max: 0 };
  const s = [...values].sort((a, b) => a - b);
  const r2 = (x: number) => Math.round(x * 100) / 100;
  const rank = Math.min(s.length, Math.max(1, Math.ceil(0.95 * s.length))) - 1;
  return { mean: r2(s.reduce((a, b) => a + b, 0) / s.length), p95: r2(s[rank]), max: r2(s[s.length - 1]) };
}

/** The NAL unit types of an Annex B frame. */
export function nalTypes(data: Uint8Array): number[] {
  const out: number[] = [];
  for (let i = 0; i + 3 < data.length; ) {
    if (data[i] === 0 && data[i + 1] === 0 && data[i + 2] === 1) {
      out.push(data[i + 3] & 0x1f);
      i += 3;
    } else i++;
  }
  return out;
}

/**
 * `want` pictures drawn by `draw` encoded with `config`, one every `1000 / fps` ms as a capture
 * comes: per picture the time to take it off the canvas ("convert") and from then to its chunk
 * out ("encode"), the first a keyframe. Throws `STOPPED` once `stopped` says so.
 */
async function encodeClip(
  config: VideoEncoderConfig,
  codec: VideoCodec,
  fps: number,
  want: number,
  draw: (ctx: OffscreenCanvasRenderingContext2D, n: number) => void,
  stopped: () => boolean,
): Promise<{ clip: Clip; figures: ClipResult }> {
  const canvas = new OffscreenCanvas(config.width, config.height);
  const ctx = canvas.getContext("2d", { willReadFrequently: false });
  if (!ctx) throw new Error("no 2D canvas here");
  const frames: ClipFrame[] = [];
  const convert: number[] = [];
  const encode: number[] = [];
  const submitted = new Map<number, number>();
  let fed = 0;
  let firstOut: number | null = null;
  let failed: Error | null = null;
  const encoder = new VideoEncoder({
    output: (chunk) => {
      const at = submitted.get(chunk.timestamp);
      if (at !== undefined) encode.push(performance.now() - at);
      firstOut ??= fed;
      const data = new Uint8Array(chunk.byteLength);
      chunk.copyTo(data);
      frames.push({ data, key: chunk.type === "key" });
    },
    error: (e) => {
      failed = e instanceof Error ? e : new Error(String(e));
    },
  });
  try {
    encoder.configure(config);
    const start = performance.now();
    for (let n = 0; n < want; n++) {
      const due = start + (n * 1000) / fps;
      const wait = due - performance.now();
      if (wait > 1) await new Promise((ok) => setTimeout(ok, wait));
      if (failed) throw failed;
      if (stopped()) throw new Error(STOPPED);
      draw(ctx, n);
      const t0 = performance.now();
      const timestamp = Math.round((n * 1_000_000) / fps);
      const frame = new VideoFrame(canvas, { timestamp });
      const t1 = performance.now();
      convert.push(t1 - t0);
      submitted.set(timestamp, t1);
      fed++;
      encoder.encode(frame, { keyFrame: n === 0 });
      frame.close();
    }
    await encoder.flush();
    if (failed) throw failed;
  } finally {
    closeEncoder(encoder);
  }
  const total = frames.reduce((a, f) => a + f.data.length, 0);
  const first = frames[0];
  return {
    clip: { frames, fps, codec },
    figures: {
      encoder: config.codec,
      width: config.width,
      height: config.height,
      fps,
      kbps: Math.round((config.bitrate ?? 0) / 1000),
      frames: frames.length,
      delay: Math.max(0, (firstOut ?? 1) - 1),
      convert_ms: figuresOf(convert),
      encode_ms: figuresOf(encode),
      encode_timed: "latency",
      key_bytes: first?.data.length ?? 0,
      mean_bytes: Math.round(total / Math.max(1, frames.length)),
      key_params:
        !!first?.key && (codec !== "H264" || [7, 8, 5].every((t) => nalTypes(first.data).includes(t))),
    },
  };
}

/** The share's clip: 240 pictures of the screen at 1080p60, with the share's encoder settings. */
export function shareClip(pick: { codec: VideoCodec; webCodec: string }, stopped: () => boolean) {
  const [w, h] = SHARE_SIZE;
  const noise = new ImageData(Math.floor(h / 6), Math.floor(h / 6));
  const config = shareEncoderConfig(pick.codec, pick.webCodec, w, h, SHARE_KBPS * 1000, SHARE_FPS);
  return encodeClip(config, pick.codec, SHARE_FPS, SHARE_FRAMES, (ctx, n) => drawScreen(ctx, w, h, n, noise), stopped);
}

/** The camera's clip: 2 seconds of the face at the size a camera goes out at by default, with the
 *  camera's encoder settings. */
export function cameraClip(pick: { codec: VideoCodec; webCodec: string }, stopped: () => boolean) {
  const rung = CAMERA_LEVELS[CAMERA_DEFAULT_TOP];
  const config = cameraEncoderConfig(pick.codec, pick.webCodec, rung.width, rung.height, rung);
  return encodeClip(
    config,
    pick.codec,
    rung.fps,
    CAMERA_FRAMES,
    (ctx, n) => drawFace(ctx, rung.width, rung.height, n),
    stopped,
  );
}
