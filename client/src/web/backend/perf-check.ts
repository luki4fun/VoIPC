// The performance check in the browser (1.17), behind the same commands as the desktop's
// perf_check.rs: the clips encoded once (perf-check-clips.ts) and kept, replayed at their own
// pace into VideoSinks of the check's own on the canvases its dialog hands over
// (`setPerfCheckCanvases`), a stream started over at its keyframe when its sink asks, and the
// webcam step. It refuses during a call and stops when one starts; its sinks are never a call's.

import { VideoSink, probeCodec, type ShareCodec, type SinkHost } from "../../lib/video-sink";
import { CAMERA_LEVELS, cameraSize } from "../../lib/camera-rules";
import type { WebcamResult } from "../../lib/perf-check-report";
import { voiceSession } from "./call";
import { cameraClip, figuresOf, shareClip, type Clip } from "./perf-check-clips";
import {
  cameraEncoderConfig,
  closeEncoder,
  drawnAt,
  hasTrackProcessor,
  pickEncoder,
  readTrack,
  stopStream,
} from "./video-encode";

const IN_CALL = "The performance check does not run during a call. Leave the voice room first.";
const BUSY = "A performance check is already running.";
/** The check's tiles' people, as the desktop's (replay.rs `TILE_USERS`). */
const TILE_USERS = [0xffffff01, 0xffffff02, 0xffffff03, 0xffffff04];
const STAGGER_MS = 8;
const RESTART_EVERY_MS = 1_000;
const VOICE_EVERY_MS = 250;
const MOST_BEHIND_MS = 500;
const MOST_RUN_MS = 150_000;
const WEBCAM_MS = 5_000;

type End = "stopped" | "voice" | "share_gone" | "time_up";

/** One clip looped into one sink of the check's own. */
class Stream implements SinkHost {
  readonly sink: VideoSink;
  private next = 0;
  private sent = 0;
  private lastRestart = -Infinity;
  private wantsKey = false;
  private readonly clip: Clip;
  private readonly start: { ms: number };
  private readonly failedWith: (why: string) => void;

  constructor(clip: Clip, codecName: string, canvas: HTMLCanvasElement | null, startMs: number, failed: (why: string) => void) {
    this.clip = clip;
    this.start = { ms: startMs };
    this.failedWith = failed;
    this.sink = new VideoSink(this, codecName);
    this.sink.setCanvas(canvas);
  }

  due(): number {
    return this.start.ms + (this.sent * 1000) / this.clip.fps;
  }

  /** Sends the frame due, stamped when due; whether it started over first. */
  send(now: number): boolean {
    const behind = now - this.due();
    if (behind > MOST_BEHIND_MS) this.start.ms += behind;
    const restart = this.next !== 0 && this.wantsKey && now - this.lastRestart >= RESTART_EVERY_MS;
    if (restart) {
      this.next = 0;
      this.lastRestart = now;
    }
    this.wantsKey = false;
    const f = this.clip.frames[this.next];
    this.sink.push(f.data, f.key, this.sent, Math.round(this.due()));
    this.next = (this.next + 1) % this.clip.frames.length;
    this.sent++;
    return restart;
  }

  requestKeyframe(): void {
    this.wantsKey = true;
  }

  failed(why: "unsupported" | "too-large"): void {
    this.failedWith(why === "too-large" ? "its picture is larger than VoIPC shows" : "this browser's decoder fails on it");
  }

  drawn(): void {
    // Counted on the canvas by the page (lib/perf-check.ts)
  }

  close(): void {
    this.sink.close();
  }
}

/** The run: the clips, the canvases, and the replay while it goes. */
class Check {
  private clips: { share: Clip; camera: Clip } | null = null;
  private shareCanvas: HTMLCanvasElement | null = null;
  private tileCanvases: HTMLCanvasElement[] = [];
  private busy = false;
  /** `stop` came while an encode ran: it ends at its next picture. */
  private halt = false;
  private share: Stream | null = null;
  private tiles: Stream[] = [];
  private codecName = "";
  private began = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private voiceAt = 0;
  private sharePushed = 0;
  private tilePushed = 0;
  private restarts = 0;
  private ended: End | null = null;

  setCanvases(share: HTMLCanvasElement | null, tiles: HTMLCanvasElement[]): void {
    this.shareCanvas = share;
    this.tileCanvases = tiles;
    if (!share) this.end("stopped");
  }

  private notInCall(): void {
    if (voiceSession()) throw new Error(IN_CALL);
  }

  /** Encodes the clips; "stopped" when `stop` or a call that starts ends it between pictures. */
  async encode(): Promise<unknown> {
    this.notInCall();
    if (this.busy || this.running()) throw new Error(BUSY);
    this.busy = true;
    this.halt = false;
    const stopped = () => this.halt || voiceSession() !== null;
    try {
      const pick = await pickEncoder();
      if (!pick) throw new Error("This browser could not encode video in any codec VoIPC supports");
      const share = await shareClip(pick, stopped);
      const camera = await cameraClip(pick, stopped);
      this.clips = { share: share.clip, camera: camera.clip };
      console.info(`performance check: share encoder ${pick.webCodec}, encode p95 ${share.figures.encode_ms.p95} ms`);
      return { share: share.figures, camera: camera.figures };
    } finally {
      this.busy = false;
    }
  }

  private running(): boolean {
    return this.share !== null && this.ended === null;
  }

  async play(): Promise<{ gen: number; codec: ShareCodec } | null> {
    this.notInCall();
    if (this.busy) throw new Error(BUSY);
    const clips = this.clips;
    if (!clips) throw new Error("The clips are not encoded yet.");
    this.end("stopped");
    const codec = clips.share.codec as ShareCodec;
    const name = await probeCodec(codec);
    if (!name) return null;
    this.codecName = name;
    this.ended = null;
    this.sharePushed = this.tilePushed = this.restarts = 0;
    this.began = performance.now();
    this.voiceAt = 0;
    this.share = new Stream(clips.share, name, this.shareCanvas, 0, (why) => this.fail(why));
    this.schedule();
    return { gen: 0, codec };
  }

  tilesNow(count: number): { user_id: number; gen: number }[] {
    const clips = this.clips;
    if (!this.running() || !clips) throw new Error("The check's share is not playing.");
    for (const t of this.tiles) t.close();
    const now = performance.now() - this.began;
    const n = Math.max(0, Math.min(count, TILE_USERS.length, this.tileCanvases.length));
    this.tiles = Array.from({ length: n }, (_, k) =>
      new Stream(clips.camera, this.codecName, this.tileCanvases[k], now + k * STAGGER_MS, (why) => this.fail(why)),
    );
    return this.tiles.map((_, k) => ({ user_id: TILE_USERS[k], gen: 0 }));
  }

  status(): unknown {
    return {
      share_pushed: this.sharePushed,
      tile_pushed: this.tilePushed,
      restarts: this.restarts,
      // The browser's tiles never give way to the share (share_first.rs is the desktop's)
      every: 1,
      ended: this.share ? this.ended : "stopped",
    };
  }

  stop(): void {
    if (this.busy) this.halt = true;
    this.end("stopped");
    this.clips = null;
  }

  private fail(why: string): void {
    console.warn(`performance check: ${why}`);
    this.end("share_gone");
  }

  private end(why: End): void {
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = null;
    if (this.share && this.ended === null) {
      this.ended = why;
      console.info(`performance check: replay ended (${why})`);
    }
    this.share?.close();
    for (const t of this.tiles) t.close();
    this.tiles = [];
  }

  /** Sends what is due, earliest first, then sleeps to the next frame. */
  private schedule(): void {
    this.timer = null;
    const share = this.share;
    if (!share || this.ended !== null) return;
    const now = performance.now() - this.began;
    if (now >= MOST_RUN_MS) return this.end("time_up");
    if (now >= this.voiceAt) {
      if (voiceSession()) return this.end("voice");
      this.voiceAt = now + VOICE_EVERY_MS;
    }
    for (;;) {
      const tile = this.tiles.filter((t) => t.due() < share.due()).sort((a, b) => a.due() - b.due())[0];
      const s = tile ?? share;
      if (s.due() > now) break;
      if (s.send(now)) this.restarts++;
      if (tile) this.tilePushed++;
      else this.sharePushed++;
    }
    const next = Math.min(share.due(), ...this.tiles.map((t) => t.due()), this.voiceAt);
    this.timer = setTimeout(() => this.schedule(), Math.max(0, next - (performance.now() - this.began)));
  }

  /** Five seconds of the camera, each picture encoded as our camera does. */
  async webcam(deviceId: string | null): Promise<WebcamResult> {
    this.notInCall();
    if (this.busy || this.running()) throw new Error(BUSY);
    if (!hasTrackProcessor()) {
      throw new Error("This browser cannot measure the camera's frames; Chromium-based browsers can.");
    }
    this.busy = true;
    let stream: MediaStream | null = null;
    try {
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          video: {
            ...(deviceId ? { deviceId: { exact: deviceId } } : {}),
            width: { ideal: CAMERA_LEVELS[0].width },
            height: { ideal: CAMERA_LEVELS[0].height },
            frameRate: { ideal: CAMERA_LEVELS[0].fps },
          },
        });
      } catch (e) {
        const name = (e as { name?: string }).name;
        throw new Error(
          name === "NotFoundError" || name === "OverconstrainedError"
            ? "No camera was found."
            : name === "NotAllowedError"
              ? "The camera was not allowed."
              : `The camera did not open: ${String(e)}`,
        );
      }
      const track = stream.getVideoTracks()[0];
      return await this.watchCamera(track);
    } finally {
      if (stream) stopStream(stream);
      this.busy = false;
    }
  }

  private async watchCamera(track: MediaStreamTrack): Promise<WebcamResult> {
    const pick = await pickEncoder();
    const out: WebcamResult = {
      label: track.label,
      width: 0,
      height: 0,
      pixels: "",
      full_range: false,
      frames: 0,
      fps: 0,
      interval_ms: figuresOf([]),
      longest_gap_ms: 0,
      convert_ms: figuresOf([]),
      encode_ms: figuresOf([]),
      encoder_error: pick ? null : "this browser has no encoder VoIPC uses",
    };
    const stamps: number[] = [];
    const convert: number[] = [];
    const encode: number[] = [];
    const submitted = new Map<number, number>();
    let encoder: VideoEncoder | null = null;
    let call = false;
    const done = new Promise<void>((resolve) => {
      const until = performance.now() + WEBCAM_MS;
      const reader = readTrack(track, (frame) => {
        try {
          if (voiceSession()) call = true;
          if (call || performance.now() >= until) {
            resolve();
            return false;
          }
          stamps.push(frame.timestamp / 1000);
          if (out.frames++ === 0) {
            out.width = frame.displayWidth;
            out.height = frame.displayHeight;
            out.pixels = frame.format ?? "unknown";
            out.full_range = frame.colorSpace?.fullRange === true;
          }
          if (pick && !out.encoder_error) {
            const [w, h] = cameraSize(frame.displayWidth, frame.displayHeight, 0);
            if (!encoder) {
              encoder = new VideoEncoder({
                output: (chunk) => {
                  const at = submitted.get(chunk.timestamp);
                  if (at !== undefined) encode.push(performance.now() - at);
                },
                error: (e) => {
                  out.encoder_error = String(e);
                },
              });
              encoder.configure(cameraEncoderConfig(pick.codec, pick.webCodec, w, h, CAMERA_LEVELS[0]));
            }
            const t0 = performance.now();
            const scaled = drawnAt(frame, w, h);
            const t1 = performance.now();
            convert.push(t1 - t0);
            submitted.set((scaled ?? frame).timestamp, t1);
            encoder.encode(scaled ?? frame, { keyFrame: convert.length === 1 });
            scaled?.close();
          }
        } catch (e) {
          out.encoder_error = String(e);
        } finally {
          frame.close();
        }
        return true;
      });
      setTimeout(() => {
        void reader.cancel().catch(() => {});
        resolve();
      }, WEBCAM_MS + 1_000);
    });
    await done;
    const enc = encoder as VideoEncoder | null;
    if (enc && enc.state === "configured") await enc.flush().catch(() => {});
    closeEncoder(enc);
    if (call) throw new Error("A call started, so the camera step stopped.");
    if (out.frames === 0) throw new Error("The camera opened but sent no picture in 5 seconds.");
    const gaps = stamps.slice(1).map((s, i) => s - stamps[i]);
    out.interval_ms = figuresOf(gaps);
    out.longest_gap_ms = out.interval_ms.max;
    const span = (stamps[stamps.length - 1] - stamps[0]) / 1000;
    out.fps = span > 0 ? Math.round(((stamps.length - 1) / span) * 10) / 10 : 0;
    out.convert_ms = figuresOf(convert);
    out.encode_ms = figuresOf(encode);
    return out;
  }
}

/** The one run of the check in this page. */
export const perfCheck = new Check();

// The bridge from the check's dialog (lib/perf-check.ts): its canvases, never a call's
if (typeof window !== "undefined") {
  const w = window as unknown as { __voipc_web?: Record<string, unknown> };
  w.__voipc_web = {
    ...w.__voipc_web,
    setPerfCheckCanvases: (share: HTMLCanvasElement | null, tiles: HTMLCanvasElement[]) =>
      perfCheck.setCanvases(share, tiles),
  };
}
