// One WebCodecs viewer for both clients (1.13): decodes a share's frames in order and draws
// the newest to a <canvas> once per animation frame. The browser feeds it from its wasm
// assembler (web/backend/video.ts), the apps from the frames their Rust side puts together
// (native-view.ts, view_queue.rs). Where frames come from, and how a keyframe is asked for,
// is the feeder's; the decoder's rules are here.
//
// Render suppression, as in network.rs: after a loss or a decode error the reference chain
// is broken, so the last good picture stays until a keyframe submitted after that point
// comes out of the decoder.
//
// Playout: a decoded frame is drawn when the playout clock says (playout-rules.ts), at the
// spacing the sharer captured the frames at, a little later than it is ready.

import { PLAYOUT_READY_FRAMES, PlayoutClock, heldToSound } from "./playout-rules.js";
import { DecodeBacklog, frameTooLarge } from "./share-rules.js";

export type ShareCodec = "H264" | "H265" | "Vp8" | "Vp9";

/**
 * WebCodecs codec strings to try per share codec, best first. Every stream is Annex B
 * (H.264/H.265) or raw frames (VP8/VP9) with the parameter sets in band, so no
 * `description` is needed. H.264: High/Main/Baseline at level 5.1, then 4.2 for decoders
 * that refuse the higher level. H.265: both the hev1 and hvc1 spellings, since some
 * browsers advertise only one.
 */
const CODEC_CANDIDATES: Record<ShareCodec, string[]> = {
  H264: ["avc1.640033", "avc1.4d0033", "avc1.420033", "avc1.64002a", "avc1.4d002a"],
  H265: ["hev1.1.6.L153.B0", "hvc1.1.6.L153.B0", "hev1.1.6.L120.B0", "hvc1.1.6.L120.B0"],
  Vp8: ["vp8"],
  Vp9: ["vp09.00.51.08", "vp09.00.10.08"],
};

/** Decode errors in a row, with no frame in between, before giving up. */
const MAX_DECODE_FAILURES = 3;
/** Decoded frames waiting for their time (every one the playout clock may hold at 60 fps); past
 *  it the clock is behind (a hidden page draws nothing) and starts over. */
const MAX_READY = PLAYOUT_READY_FRAMES;
/** A frame due within this much of an animation frame is drawn at it: half a 60 Hz frame. */
const DRAW_SLACK_MS = 8;
/** Capture times kept for chunks in the decoder: far past any decode queue. */
const MAX_HINTS = 128;

/** The codec string this WebView decodes `share` with, or null. */
export async function probeCodec(share: ShareCodec): Promise<string | null> {
  if (typeof VideoDecoder === "undefined") return null;
  for (const codec of CODEC_CANDIDATES[share] ?? []) {
    try {
      const r = await VideoDecoder.isConfigSupported({ codec, optimizeForLatency: true });
      if (r.supported) return codec;
    } catch {
      // try the next profile
    }
  }
  return null;
}

/** Every share codec this WebView decodes. */
export async function decodableCodecs(): Promise<ShareCodec[]> {
  const all: ShareCodec[] = ["H264", "H265", "Vp8", "Vp9"];
  const ok = await Promise.all(all.map((c) => probeCodec(c)));
  return all.filter((_, i) => ok[i] !== null);
}

export interface SinkHost {
  /** The sharer's keyframe is needed (the feeder rate-limits its asks). */
  requestKeyframe(): void;
  /** The sink cannot go on: the decoder fails on every keyframe, or a picture is too large. */
  failed(why: "unsupported" | "too-large"): void;
  /** A picture is on the canvas: its chunk's timestamp and its size. */
  drawn(timestamp: number, width: number, height: number): void;
  /** Where the share's sound stands (row 5.6, `heldToSound`); null: the picture plays alone. */
  soundOffset?(): number | null;
}

export class VideoSink {
  private decoder: VideoDecoder | null = null;
  private canvas: HTMLCanvasElement | null = null;
  /** A fresh decoder must see a key chunk first (WebCodecs refuses deltas). */
  private needKeyframe = true;
  private suppressRender = false;
  private resumeAtTimestamp = Infinity;
  private decodeFailures = 0;
  /** What the decoder holds, by when it went in (share-rules.ts). */
  private readonly backlog = new DecodeBacklog();
  /** Decoded pictures waiting for their time, oldest first. */
  private ready: { frame: VideoFrame; due: number }[] = [];
  /** When each decoded picture is drawn. */
  private readonly playout = new PlayoutClock();
  /** The sharer's capture time (ms) of each chunk in the decoder, by its chunk timestamp. */
  private readonly captured = new Map<number, number>();
  private rafScheduled = false;
  private closed = false;
  /** (width << 16) | height of the last picture decoded. */
  resolution = 0;

  constructor(
    private readonly host: SinkHost,
    private readonly codec: string,
  ) {
    this.openDecoder();
  }

  /** Waiting for a keyframe: none decoded since the start, a loss, or an error. */
  get waitingForKey(): boolean {
    return this.needKeyframe || this.suppressRender;
  }

  setCanvas(canvas: HTMLCanvasElement | null): void {
    this.canvas = canvas;
    if (canvas && this.ready.length > 0) this.scheduleDraw();
  }

  /** A frame went missing before the next one: hold the picture until a keyframe. */
  lost(): void {
    this.suppress();
    this.host.requestKeyframe();
  }

  /**
   * One whole frame, in order. `timestamp` in µs, rising; `capturedMs`, the sharer's capture
   * time (its own clock, a hint), when the feeder has it: the playout clock's input.
   */
  push(data: AllowSharedBufferSource, key: boolean, timestamp: number, capturedMs?: number): void {
    const dec = this.decoder;
    if (this.closed || !dec) return;
    if (this.needKeyframe && !key) {
      this.host.requestKeyframe();
      return;
    }
    // A decoder at or below real time otherwise grows its queue forever and the picture
    // drifts seconds behind the voice. A delta waits for a keyframe; a keyframe starts over
    // on an empty queue. Judged by how long chunks wait, not how many: a burst is decoded.
    const now = performance.now();
    if (this.backlog.behind(dec.decodeQueueSize, now)) {
      if (!key) {
        this.suppress();
        this.needKeyframe = true;
        this.host.requestKeyframe();
        return;
      }
      dec.reset();
      dec.configure({ codec: this.codec, optimizeForLatency: true });
      this.backlog.clear();
      this.captured.clear();
    }
    try {
      dec.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data }));
      this.backlog.submitted(now);
      if (capturedMs !== undefined) {
        this.captured.set(timestamp, capturedMs);
        // A chunk that never comes out (a decode that gives nothing) is forgotten in time
        if (this.captured.size > MAX_HINTS) this.captured.delete(this.captured.keys().next().value!);
      }
      if (key) {
        this.needKeyframe = false;
        if (this.suppressRender) this.resumeAtTimestamp = timestamp;
      }
    } catch (e) {
      this.onDecodeError(e instanceof Error ? e : new Error(String(e)));
    }
  }

  close(): void {
    this.closed = true;
    this.closeDecoder();
    for (const r of this.ready) r.frame.close();
    this.ready = [];
    this.captured.clear();
    const c = this.canvas?.getContext("2d");
    if (c && this.canvas) c.clearRect(0, 0, this.canvas.width, this.canvas.height);
  }

  private openDecoder(): void {
    this.closeDecoder();
    const dec = new VideoDecoder({
      output: (frame) => this.onDecoded(frame),
      error: (e) => this.onDecodeError(e),
    });
    dec.configure({ codec: this.codec, optimizeForLatency: true });
    this.decoder = dec;
    this.backlog.clear();
    this.captured.clear();
    this.playout.reset();
    this.needKeyframe = true;
  }

  private closeDecoder(): void {
    const dec = this.decoder;
    this.decoder = null;
    if (dec && dec.state !== "closed") {
      try {
        dec.close();
      } catch {
        // already closed
      }
    }
  }

  private suppress(): void {
    this.suppressRender = true;
    this.resumeAtTimestamp = Infinity;
  }

  private onDecodeError(e: Error): void {
    if (this.closed) return;
    console.warn(`${this.codec} decode error:`, e.message);
    // A decoder that probed fine and still fails on every keyframe will never show
    // anything: say so instead of a viewer that waits forever
    if (++this.decodeFailures >= MAX_DECODE_FAILURES) {
      this.close();
      this.host.failed("unsupported");
      return;
    }
    this.suppress();
    this.host.requestKeyframe();
    // A WebCodecs decoder is closed after an error: a fresh one waits for the next keyframe
    try {
      this.openDecoder();
    } catch (err) {
      console.warn(`${this.codec} decoder creation failed:`, err);
    }
  }

  private onDecoded(frame: VideoFrame): void {
    if (this.closed) {
      frame.close();
      return;
    }
    // Over the desktop viewer's cap: nothing VoIPC sends is this big
    if (frameTooLarge(frame)) {
      console.warn(`share frame ${frame.codedWidth}x${frame.codedHeight} (shown ${frame.displayWidth}x${frame.displayHeight}) is over the decode cap`);
      frame.close();
      this.close();
      this.host.failed("too-large");
      return;
    }
    this.decodeFailures = 0;
    if (this.suppressRender) {
      if (frame.timestamp < this.resumeAtTimestamp) {
        frame.close(); // a corrupted delta from before the keyframe
        return;
      }
      this.suppressRender = false;
      console.info("render resumed after keyframe");
    }
    this.resolution = (((frame.displayWidth & 0xffff) << 16) | (frame.displayHeight & 0xffff)) >>> 0;
    const captured = this.captured.get(frame.timestamp);
    this.captured.delete(frame.timestamp);
    const now = performance.now();
    const due = heldToSound(this.playout.due(captured, now), captured, this.host.soundOffset?.() ?? null, now);
    this.ready.push({ frame, due });
    if (this.ready.length > MAX_READY) {
      // Behind its own clock (or a page that draws nothing): the clock starts over from here
      while (this.ready.length > 1) this.ready.shift()?.frame.close();
      this.ready[0].due = performance.now();
      this.playout.reset();
    }
    this.scheduleDraw();
  }

  private scheduleDraw(): void {
    if (this.rafScheduled || !this.canvas) return;
    this.rafScheduled = true;
    requestAnimationFrame(() => {
      this.rafScheduled = false;
      this.drawPending();
    });
  }

  private drawPending(): void {
    const canvas = this.canvas;
    if (!canvas || this.ready.length === 0) return;
    // The newest picture that is due; the older ones are passed over
    const now = performance.now() + DRAW_SLACK_MS;
    let i = -1;
    for (let k = 0; k < this.ready.length && this.ready[k].due <= now; k++) i = k;
    if (i < 0) {
      this.scheduleDraw();
      return;
    }
    const passed = this.ready.splice(0, i + 1);
    for (const r of passed.slice(0, -1)) r.frame.close();
    const frame = passed[passed.length - 1].frame;
    if (this.ready.length > 0) this.scheduleDraw();
    try {
      const w = frame.displayWidth;
      const h = frame.displayHeight;
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      canvas.getContext("2d")?.drawImage(frame, 0, 0, w, h);
      this.host.drawn(frame.timestamp, w, h);
    } finally {
      frame.close();
    }
  }
}
