// The WebCodecs encoder parts both of the browser's video senders use, our share (share.ts) and
// our camera (camera.ts): which encoder this browser really has, each one's encoder settings,
// frames off a capture track, a frame drawn at the encoder's size, and closing what they opened.

import type { VideoCodec } from "./types";

/**
 * A screen is text: keep detail over motion. +1.3 dB on text for H.264 in
 * Chromium, fewer bits for VP9 (H3-16). Not in TypeScript's DOM types yet, and
 * a browser that does not know it ignores it.
 */
const SHARE_CONTENT_HINT = { contentHint: "detail" } as const;

/** A face moves: keep motion smooth over detail (the share's is "detail"). */
const CAMERA_CONTENT_HINT = { contentHint: "motion" } as const;

/** Encoder candidates in preference order: first one that really encodes wins. */
export const ENCODER_CANDIDATES: { codec: VideoCodec; webCodec: string }[] = [
  // High profile, level 5.1 — what Chromium uses for a 1080p screen share.
  { codec: "H264", webCodec: "avc1.640033" },
  { codec: "H264", webCodec: "avc1.4d0033" },
  { codec: "Vp9", webCodec: "vp09.00.10.08" },
  { codec: "Vp8", webCodec: "vp8" },
];

/** The share's encoder settings: `webCodec` (which makes `codec`) at `width` x `height`, `bitrate`
 *  bps and `framerate`. */
export function shareEncoderConfig(
  codec: VideoCodec,
  webCodec: string,
  width: number,
  height: number,
  bitrate: number,
  framerate: number,
): VideoEncoderConfig {
  return {
    codec: webCodec,
    width,
    height,
    bitrate,
    framerate,
    latencyMode: "realtime",
    ...(codec === "H264" ? { avc: { format: "annexb" as const } } : {}),
    ...SHARE_CONTENT_HINT,
  };
}

/** Our camera's encoder settings: `webCodec` (which makes `codec`) at `width` x `height`, at the
 *  face ladder rung's rate and frame rate. */
export function cameraEncoderConfig(
  codec: VideoCodec,
  webCodec: string,
  width: number,
  height: number,
  rung: { kbps: number; fps: number },
): VideoEncoderConfig {
  return {
    codec: webCodec,
    width,
    height,
    bitrate: rung.kbps * 1000,
    framerate: rung.fps,
    latencyMode: "realtime",
    ...(codec === "H264" ? { avc: { format: "annexb" as const } } : {}),
    ...CAMERA_CONTENT_HINT,
  };
}

/** Chromium reads the capture track directly; Firefox goes through a <video>. */
export function hasTrackProcessor(): boolean {
  return typeof (globalThis as { MediaStreamTrackProcessor?: unknown }).MediaStreamTrackProcessor
    !== "undefined";
}

/**
 * Encode one frame with each candidate until one produces a chunk.
 * `isConfigSupported` alone is not enough: Firefox answers true for H.264 and
 * the encoder then fails, so the probe has to do a real encode.
 */
export async function pickEncoder(): Promise<{ codec: VideoCodec; webCodec: string } | null> {
  for (const candidate of ENCODER_CANDIDATES) {
    const config: VideoEncoderConfig = {
      codec: candidate.webCodec,
      width: 64,
      height: 64,
      bitrate: 200_000,
      framerate: 30,
      latencyMode: "realtime",
      ...(candidate.codec === "H264" ? { avc: { format: "annexb" as const } } : {}),
    };
    try {
      const support = await VideoEncoder.isConfigSupported(config);
      if (!support.supported) continue;
    } catch {
      continue;
    }
    if (await trialEncode(config)) return candidate;
    console.info(`${candidate.webCodec}: reported as supported but could not encode`);
  }
  return null;
}

/**
 * Chromium: frames straight off the capture track. Not throttled when the
 * tab is hidden, and no <video> decode in between. `take` gets each frame and closes it in
 * every path; once it says false (its sender stopped) the reading ends. Cancel the reader to end
 * it sooner.
 * bernd: runs on the main thread; move the reader into a worker if a
 * hidden tab ever starves it.
 */
export function readTrack(
  track: MediaStreamTrack,
  take: (frame: VideoFrame) => boolean,
): ReadableStreamDefaultReader<VideoFrame> {
  type Processor = new (init: { track: MediaStreamTrack }) => {
    readable: ReadableStream<VideoFrame>;
  };
  const Ctor = (globalThis as unknown as { MediaStreamTrackProcessor: Processor })
    .MediaStreamTrackProcessor;
  const reader = new Ctor({ track }).readable.getReader();
  void (async () => {
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) return;
        if (!take(value)) return;
      }
    } catch {
      // Cancelled by its sender, or the track ended.
    }
  })();
  return reader;
}

/** Firefox: `stream` in a hidden, muted <video> to sample frames from (`frameOf`). */
export function playing(stream: MediaStream, what: string): HTMLVideoElement {
  const video = document.createElement("video");
  video.autoplay = true;
  video.muted = true;
  video.playsInline = true;
  video.srcObject = stream;
  void video.play().catch((e) => console.warn(`${what} play failed:`, e));
  return video;
}

/** The picture `video` shows now, stamped in µs since `startedAt` (performance.now()); null
 *  before it has one. */
export function frameOf(video: HTMLVideoElement, startedAt: number): VideoFrame | null {
  if (video.readyState < 2) return null;
  try {
    return new VideoFrame(video, {
      timestamp: Math.round((performance.now() - startedAt) * 1000),
    });
  } catch (e) {
    console.warn("could not capture a frame:", e);
    return null;
  }
}

/** What `drawnAt` draws on, kept between frames: a canvas each was 20 MB a second to collect.
 *  shortcut: one for every sender, so a scaled camera beside a scaled share resizes it twice a
 *  frame, as a new one each cost before; one per sender if that shows in a profile. */
let canvas: OffscreenCanvas | null = null;

/** `frame` drawn at `width` x `height` (a smaller rung's picture); null when it is that size. */
export function drawnAt(frame: VideoFrame, width: number, height: number): VideoFrame | null {
  if (width === frame.displayWidth && height === frame.displayHeight) return null;
  canvas ??= new OffscreenCanvas(width, height);
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  canvas.getContext("2d")?.drawImage(frame, 0, 0, width, height);
  return new VideoFrame(canvas, { timestamp: frame.timestamp });
}

/** Closes `encoder` unless it already is (an error closes it). */
export function closeEncoder(encoder: VideoEncoder | null): void {
  if (encoder && encoder.state !== "closed") {
    try {
      encoder.close();
    } catch {
      // already closed
    }
  }
}

/** Configure, encode one frame, and see whether anything comes out. */
async function trialEncode(config: VideoEncoderConfig): Promise<boolean> {
  let chunks = 0;
  let failed = false;
  let encoder: VideoEncoder;
  try {
    encoder = new VideoEncoder({
      output: () => {
        chunks++;
      },
      error: () => {
        failed = true;
      },
    });
    encoder.configure(config);
  } catch {
    return false;
  }
  try {
    const canvas = document.createElement("canvas");
    canvas.width = config.width;
    canvas.height = config.height;
    const frame = new VideoFrame(canvas, { timestamp: 0 });
    encoder.encode(frame, { keyFrame: true });
    frame.close();
    await Promise.race([encoder.flush(), sleep(1000)]);
  } catch {
    failed = true;
  }
  try {
    if (encoder.state !== "closed") encoder.close();
  } catch {
    // already closed by the error
  }
  return chunks > 0 && !failed;
}

/** Stops every track of `stream`: the device (camera, screen) is closed. */
export function stopStream(stream: MediaStream): void {
  for (const track of stream.getTracks()) track.stop();
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
