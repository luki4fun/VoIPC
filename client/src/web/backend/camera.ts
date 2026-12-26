// Our own camera on one connection (1.17): the device and its local preview, on only after a
// click, encoded only while someone watches, its keyframes and its face ladder, its frames sealed
// on the camera's own packet types and sent under the share's. The cameras we watch are
// camera-view.ts; the rules are lib/camera-rules.ts.
//
// The device is closed (every track stopped) when the camera is turned off, the preview closed,
// on a refusal, when the relay ends it, on leaving voice or switching channel, and when the
// connection ends; a reconnect or a new channel never turns it on again by itself.

import { wasm } from "./wasm";
import { voiceSession } from "./call";
import type { Session } from "./session";
import {
  CAMERA_DEFAULT_TOP,
  CAMERA_LEVELS,
  CAMERA_PAUSED,
  cameraAsked,
  cameraInFlightCap,
  cameraLinkTrouble,
  cameraNextLevel,
  cameraRung,
  cameraSize,
  cameraTopAmong,
  cameraWantsKey,
  relayHasNoCameras,
} from "../../lib/camera-rules";
import { MAX_FRAME_BYTES, paceFrame } from "../../lib/share-rules";
import {
  cameraEncoderConfig,
  closeEncoder,
  drawnAt,
  frameOf,
  hasTrackProcessor,
  pickEncoder,
  playing,
  readTrack,
  stopStream,
} from "./video-encode";
import type { VideoCodec } from "./types";
import { CAMERA_GONE, facingOf, type Facing } from "../../lib/camera-stage-rules";
import { closeCameraTest } from "./camera-test";

/** Encoder errors in a row, with no chunk in between, before the camera is turned off. */
const MAX_ENCODER_FAILURES = 3;
/** Frames that had to yield (no room, `cameraRoom`) within a second that count as trouble: a
 *  share's keyframe spread over two round trips holds a frame or two, which is no trouble. Its
 *  own frames on their way are capped by the link's round trip (cameraInFlightCap), so a yield
 *  for them is a queue too, not the round trip's length (cam-a review F1). */
const YIELDS_FOR_TROUBLE = 5;

/** What the camera is now, for the page (`camera-own`) and the stats. */
export interface CameraState {
  /** The device is open: the preview shows, or the camera is on. */
  preview: boolean;
  /** Turned on: the room is told and may watch. */
  on: boolean;
  viewers: number;
  /** The face ladder's level (camera-rules.ts); CAMERA_PAUSED: "paused: weak link". */
  level: number;
  paused: boolean;
  /** Which way it looks, where the browser says (a phone's). */
  facing: Facing | null;
}

export class Camera {
  readonly s: Session;
  /** The device, open from the preview on. */
  private stream: MediaStream | null = null;
  /** Bumped by every open and stop: an open or a start that awaited meanwhile is void. */
  private gen = 0;
  private on = false;
  private viewers = 0;
  private codec: { codec: VideoCodec; webCodec: string } | null = null;

  private encoding = false;
  private encoder: VideoEncoder | null = null;
  private encoderFailures = 0;
  /** The size and level the encoder is configured for. */
  private encWidth = 0;
  private encHeight = 0;
  private encLevel = -1;
  private reader: ReadableStreamDefaultReader<VideoFrame> | null = null;
  private videoEl: HTMLVideoElement | null = null;
  private worker: Worker | null = null;
  private startedAt = 0;
  /** The capture timestamp (µs) the frames' wire stamps count from. */
  private originUs: number | null = null;
  private dueUs = -Infinity;

  /** The rung of the quality picked: where it starts, and as high as it climbs. */
  private top: number = CAMERA_DEFAULT_TOP;
  private level: number = CAMERA_DEFAULT_TOP;
  private levelChangedAt = 0;
  private troubleAt = -Infinity;
  /** What the last trouble was, for the console line of the step it causes. */
  private troubleWhy = "";
  private uplinkSeenAt = 0;
  private yieldTimes: number[] = [];

  private keyAsked = false;
  private lastKeyAt = -Infinity;
  private lastKeyForcedAt = -Infinity;
  private dropDeltasUntilKey = false;

  private framesSent = 0;
  private bytesSent = 0;
  private yields = 0;

  constructor(s: Session) {
    this.s = s;
  }

  /** The local preview's stream (the page shows it before and while the camera is on). */
  get previewStream(): MediaStream | null {
    return this.stream;
  }

  get state(): CameraState {
    return {
      preview: this.stream !== null,
      on: this.on,
      viewers: this.viewers,
      level: this.level,
      paused: this.on && this.level >= CAMERA_PAUSED,
      facing: facingOf(this.stream?.getVideoTracks()[0]?.getSettings().facingMode),
    };
  }

  /** What this browser can do with a camera (`camera_support`): send needs the camera and
   *  WebCodecs' encoder, view its decoder. */
  static support(): { send: boolean; view: boolean } {
    const canOpen = typeof navigator !== "undefined" && !!navigator.mediaDevices?.getUserMedia;
    return {
      send: canOpen && typeof VideoEncoder !== "undefined" && typeof VideoFrame !== "undefined",
      view: typeof VideoDecoder !== "undefined",
    };
  }

  /** The cameras this browser has (labels once a camera was allowed). */
  static async devices(): Promise<{ deviceId: string; label: string }[]> {
    const all = (await navigator.mediaDevices?.enumerateDevices?.()) ?? [];
    return all.filter((d) => d.kind === "videoinput").map((d) => ({ deviceId: d.deviceId, label: d.label }));
  }

  /**
   * Opens the camera (`deviceId`, or the browser's choice, looking `facing` where the page asks
   * for it) at the quality `top` (camera-rules.ts cameraTop) for the local preview: nothing goes out
   * until `turnOn`. Another device or quality while on replaces the picture the viewers get. The one
   * before closes once the new one is open; it closes first where the two are the same camera (Chrome
   * gives a second stream of one the size of the first) and where the browser opens only one at a
   * time, and opens again if the new one does not.
   */
  async openPreview(deviceId: string | null, facing: Facing | null = null, top: number = CAMERA_DEFAULT_TOP): Promise<void> {
    const s = this.s;
    if (!navigator.mediaDevices?.getUserMedia) throw new Error("This browser cannot open a camera");
    if (!s.carriesVoice() || s.channelId === 0) throw new Error("Join a voice channel first");
    // A test in Settings gives the device to the call's camera
    closeCameraTest();
    const gen = ++this.gen;
    const open = (id = deviceId, at = top) =>
      navigator.mediaDevices.getUserMedia({
        audio: false,
        video: {
          ...(id ? { deviceId: { exact: id } } : facing ? { facingMode: facing } : {}),
          ...cameraAsked(at),
        },
      });
    let refused: unknown = null;
    const before = this.stream?.getVideoTracks()[0]?.getSettings().deviceId;
    const closeFirst = () => {
      if (this.stream) stopStream(this.stream);
      this.stream = null;
      return open().catch((again: unknown) => {
        // Another app holds it, not we: back to the camera that was on, and the switch refused
        if (gen !== this.gen || !before) throw again;
        return open(before, this.top).then(
          (old) => ((refused = again), old),
          () => Promise.reject(again),
        );
      });
    };
    const same = this.stream !== null && (deviceId ? deviceId === before : !facing || facing === this.state.facing);
    const stream = await (same ? closeFirst() : open())
      .catch((e: unknown) => {
        // Many phones open one camera at a time and call the second one busy: ours is what
        // keeps it so. Any other refusal (not allowed, not there) leaves ours as it is.
        const busy = e instanceof Error && (e.name === "NotReadableError" || e.name === "AbortError");
        if (!busy || !this.stream || gen !== this.gen) throw e;
        return closeFirst();
      })
      .catch((e: unknown) => {
        // The last pick failed and none is open any more (ours was closed for it, or for a pick
        // it overtook): off, and the room told
        if (gen === this.gen && this.on && !this.stream) this.stop();
        // The camera picked is not there: said as the desktop app says it, for the page's one
        // rule (camera-stage-rules.ts cameraDeviceGone); the browser's error has no message
        if (deviceId && e instanceof Error && e.name === "OverconstrainedError") throw new Error(CAMERA_GONE);
        throw e;
      });
    // Stopped, or opened again, while the browser asked: this one is not wanted
    if (gen !== this.gen || !s.carriesVoice() || s.ended) {
      stopStream(stream);
      throw new Error("The camera was closed meanwhile");
    }
    const track = stream.getVideoTracks()[0];
    if (!track) {
      stopStream(stream);
      throw new Error("The browser gave no camera picture");
    }
    track.contentHint = "motion";
    // The device went away (unplugged, taken by the OS): off, said
    track.addEventListener("ended", () => {
      if (this.stream !== stream) return;
      this.stop();
      s.emit("camera-error", { reason: "The camera stopped (it was unplugged or taken by another app)" });
    });
    const old = this.stream;
    this.stream = stream;
    // It starts at its quality's rung, whatever the link did to the one before
    if (!refused) this.top = top;
    this.setLevel(this.top);
    if (old) stopStream(old);
    // Watched: the new device's frames from here on
    if (this.on && this.viewers > 0) {
      this.stopEncoding();
      this.startEncoding();
    }
    this.emitState();
    if (refused) throw refused;
  }

  /** "Turn on": the room is told (`StartCamera`); frames go once someone watches. */
  async turnOn(): Promise<void> {
    const s = this.s;
    if (this.on) return;
    if (!this.stream) throw new Error("Open the camera preview first");
    if (typeof VideoEncoder === "undefined") throw new Error("This browser cannot encode video (no WebCodecs)");
    if (!s.carriesVoice() || s.channelId === 0) throw new Error("Join a voice channel first");
    const gen = this.gen;
    this.codec ??= await pickEncoder();
    if (gen !== this.gen || !this.stream) throw new Error("The camera was closed meanwhile");
    if (!this.codec) throw new Error("This browser could not encode video in any codec VoIPC supports");
    this.on = true;
    this.viewers = 0;
    this.setLevel(this.top);
    this.troubleAt = -Infinity;
    this.framesSent = 0;
    this.bytesSent = 0;
    this.yields = 0;
    const [width, height] = this.sourceSize();
    const [w, h] = cameraSize(width, height, this.top);
    // same_clock false: its frames are stamped on the camera's own clock, not the voice's
    s.sendControl({ StartCamera: { codec: this.codec.codec, width: w, height: h, same_clock: false } });
    console.info(`camera on: ${w}x${h} ${this.codec.codec}`);
    this.emitState();
  }

  /**
   * Off: the device closed, the encode stopped, the room told (`StopCamera`) unless `tell` is
   * false (the relay ended it, or the connection is going). Also closes a preview never turned on.
   */
  stop(tell = true): void {
    this.gen++;
    const wasOn = this.on;
    const hadDevice = this.stream !== null;
    this.on = false;
    this.viewers = 0;
    this.stopEncoding();
    if (this.stream) stopStream(this.stream);
    this.stream = null;
    if (wasOn && tell) this.s.sendControl("StopCamera");
    if (wasOn || hadDevice) this.emitState();
  }

  /** The preview closed without "Turn on": the device closes (a camera on stays on), as the
   *  desktop app's `close_preview` (cam-b review F6: one rule for the command on both). */
  closePreview(): void {
    if (!this.on) this.stop();
  }

  // ── what the relay says of our camera ──

  /** `CameraStarted` for us: the room was told. */
  onStarted(): void {
    if (this.on) this.emitState();
  }

  /** `CameraStopped` for us: the relay ended it (a move, the channel's option, our right to speak). */
  onStoppedByRelay(): void {
    if (this.on) this.stop(false);
  }

  /** `CameraRefused`: never on, or no longer; the device closes either way. */
  onRefused(reason: string): void {
    this.stop(false);
    this.s.emit("camera-refused", { reason, no_cameras: relayHasNoCameras(reason) });
  }

  /** `CameraViewerCount`: encode only while someone watches. */
  onViewerCount(count: number): void {
    if (!this.on) return;
    this.viewers = count;
    if (count > 0) this.startEncoding();
    else this.stopEncoding();
    this.emitState();
  }

  /** `CameraKeyframeRequested`: a viewer needs one (the relay spaces them per camera). */
  onKeyframeRequested(): void {
    this.keyAsked = true;
  }

  /** `CameraLinkSummary`: most viewers dropping or behind is trouble for the ladder. */
  onLinkSummary(viewers: number, reporters: number, dropped: number, behind: number): void {
    if (!cameraLinkTrouble(viewers, reporters, dropped, behind)) return;
    this.trouble(performance.now(), `of ${viewers} viewers ${dropped} dropped, ${behind} behind, ${reporters} reports`);
  }

  getStats(): { frames_sent: number; bytes_sent: number; yields: number; width: number; height: number } & CameraState {
    return {
      ...this.state,
      frames_sent: this.framesSent,
      bytes_sent: this.bytesSent,
      yields: this.yields,
      width: this.encoder ? this.encWidth : 0,
      height: this.encoder ? this.encHeight : 0,
    };
  }

  // ── encoding ──

  private startEncoding(): void {
    const stream = this.stream;
    if (this.encoding || !stream) return;
    this.encoding = true;
    this.startedAt = performance.now();
    this.originUs = null;
    this.dueUs = -Infinity;
    this.lastKeyAt = -Infinity;
    this.lastKeyForcedAt = -Infinity;
    this.dropDeltasUntilKey = false;
    this.encoderFailures = 0;
    this.yieldTimes = [];
    const track = stream.getVideoTracks()[0];
    if (track && hasTrackProcessor()) {
      this.reader = readTrack(track, (frame) => {
        if (!this.encoding) {
          frame.close();
          return false;
        }
        this.onFrame(frame);
        return true;
      });
      return;
    }
    // Firefox: a hidden <video> sampled on a worker clock, which a hidden tab does not clamp
    this.videoEl = playing(stream, "camera");
    const worker = new Worker(new URL("./worklets/tick-worker.js", import.meta.url), { type: "module" });
    worker.onmessage = () => {
      const frame = this.encoding && this.videoEl ? frameOf(this.videoEl, this.startedAt) : null;
      if (frame) this.onFrame(frame);
    };
    worker.postMessage({ type: "start", intervalMs: 1000 / 30 });
    this.worker = worker;
  }

  private stopEncoding(): void {
    this.encoding = false;
    void this.reader?.cancel().catch(() => {});
    this.reader = null;
    this.worker?.postMessage({ type: "stop" });
    this.worker?.terminate();
    this.worker = null;
    if (this.videoEl) {
      this.videoEl.pause();
      this.videoEl.srcObject = null;
      this.videoEl = null;
    }
    this.closeEncoder();
  }

  /** Step the ladder, pace, encode. Closes `frame` in every path. */
  private onFrame(frame: VideoFrame): void {
    try {
      if (!this.encoding) return;
      // The camera alone keeps its link timed on the TCP fallback, as a share does: its queue
      // there shows in the pings only, and our voice waits in it
      this.s.uplinkTick();
      this.adapt();
      const rung = cameraRung(this.level);
      if (!rung) return; // paused: weak link
      const due = paceFrame(this.dueUs, frame.timestamp, 1e6 / rung.fps);
      if (due === null) return;
      this.dueUs = due;
      this.encode(frame);
    } finally {
      frame.close();
    }
  }

  private encode(frame: VideoFrame): void {
    const s = this.s;
    // No media key: nothing could be sent, so nothing is encoded
    if (!s.mediaKeys.hasChannel(s.channelId)) return;
    const [w, h] = cameraSize(frame.displayWidth, frame.displayHeight, this.level);
    if (!this.encoder || w !== this.encWidth || h !== this.encHeight || this.encLevel !== this.level) {
      this.openEncoder(w, h);
    }
    const encoder = this.encoder;
    if (!encoder || encoder.state !== "configured") return;
    if (encoder.encodeQueueSize > 2) return;
    // The camera yields (rule 6): to the share's frames waiting for the pacer or a stream, and to
    // its own frames still on their way past what the link's round trip holds. Before the encode,
    // so no delta is lost after it
    const rung = cameraRung(this.level);
    if (!s.cameraRoom(cameraInFlightCap(rung?.fps ?? 0, s.uplinkLeast()))) {
      this.yielded();
      return;
    }
    const now = performance.now();
    const key = cameraWantsKey(this.keyAsked || this.dropDeltasUntilKey, now - this.lastKeyAt, now - this.lastKeyForcedAt);
    let scaled: VideoFrame | null = null;
    try {
      scaled = drawnAt(frame, w, h);
      encoder.encode(scaled ?? frame, { keyFrame: key });
      if (key) {
        this.keyAsked = false;
        this.lastKeyForcedAt = now;
      }
    } catch (e) {
      console.warn("camera encode failed:", e);
    } finally {
      scaled?.close();
    }
  }

  private openEncoder(width: number, height: number): void {
    this.closeEncoder();
    const rung = cameraRung(this.level);
    if (!rung || !this.codec) return;
    const encoder = new VideoEncoder({
      output: (chunk) => this.onChunk(chunk),
      error: (e) => this.onEncoderError(e),
    });
    try {
      encoder.configure(cameraEncoderConfig(this.codec.codec, this.codec.webCodec, width, height, rung));
    } catch (e) {
      this.onEncoderError(e instanceof Error ? e : new Error(String(e)));
      return;
    }
    this.encoder = encoder;
    this.encWidth = width;
    this.encHeight = height;
    this.encLevel = this.level;
    // A fresh encoder starts on a keyframe
    this.lastKeyAt = -Infinity;
  }

  private closeEncoder(): void {
    const enc = this.encoder;
    this.encoder = null;
    closeEncoder(enc);
  }

  private onEncoderError(e: Error): void {
    console.warn("camera encode error:", e.message);
    this.closeEncoder();
    if (!this.encoding) return;
    if (++this.encoderFailures >= MAX_ENCODER_FAILURES) {
      this.stop();
      this.s.emit("camera-error", { reason: `The camera was turned off: the video encoder failed (${e.message})` });
    }
    // Otherwise the next frame opens a fresh one
  }

  /** One encoded frame: sealed on 0x16/0x17 and sent, or dropped with the deltas after it. */
  private onChunk(chunk: EncodedVideoChunk): void {
    const s = this.s;
    if (!this.encoding) return;
    this.encoderFailures = 0;
    const key = chunk.type === "key";
    if (this.dropDeltasUntilKey && !key) return;
    // Never plaintext; never a frame the wire cannot carry. Room was looked at before the
    // encode: a frame encoded goes, or every delta after it would wait for a key
    if (!s.mediaKeys.hasChannel(s.channelId) || chunk.byteLength > MAX_FRAME_BYTES) {
      this.dropped();
      return;
    }
    const data = new Uint8Array(chunk.byteLength);
    chunk.copyTo(data);
    this.originUs ??= chunk.timestamp;
    // Milliseconds on the camera's own clock: the viewer's playout clock takes it as a hint
    const timestamp = Math.max(0, Math.round((chunk.timestamp - this.originUs) / 1000)) >>> 0;
    let body: Uint8Array;
    try {
      body = wasm().buildCameraFrameStream(s.mediaKeys, s.sessionId, s.nextCameraFrameId(), timestamp, key, data);
    } catch (e) {
      console.warn("camera frame sealing failed:", e);
      this.dropped();
      return;
    }
    if (!s.sendCameraFrame(body)) {
      this.dropped();
      return;
    }
    if (key) {
      this.lastKeyAt = performance.now();
      this.dropDeltasUntilKey = false;
    }
    this.framesSent++;
    this.bytesSent += body.length;
  }

  /** A frame that did not go: the deltas after it wait for a keyframe, and it was a yield. */
  private dropped(): void {
    this.dropDeltasUntilKey = true;
    this.yielded();
  }

  /** A frame the link had no room for: enough of them in a second is trouble for the ladder. */
  private yielded(): void {
    const now = performance.now();
    this.yields++;
    this.yieldTimes.push(now);
    while (this.yieldTimes.length > 0 && now - this.yieldTimes[0] > 1000) this.yieldTimes.shift();
    if (this.yieldTimes.length >= YIELDS_FOR_TROUBLE) {
      this.trouble(now, "our frames had to yield");
      this.yieldTimes = [];
    }
  }

  private trouble(at: number, why: string): void {
    this.troubleAt = Math.max(this.troubleAt, at);
    this.troubleWhy = why;
  }

  /** The face ladder: trouble steps it down, quiet climbs it (camera-rules.ts cameraNextLevel). */
  private adapt(): void {
    const now = performance.now();
    // Our uplink found queued (by the share's frames' acks, transport.ts) is trouble: the camera
    // steps down before the share's own ladder needs to
    const queuedAt = this.s.uplinkQueuedAt();
    if (queuedAt > this.uplinkSeenAt) {
      this.uplinkSeenAt = queuedAt;
      this.trouble(queuedAt, "our uplink queued");
    }
    // Many cameras go out smaller: every viewer decodes them all
    const on = this.s.cameras.camerasOn().length;
    const top = cameraTopAmong(this.top, on);
    const next = cameraNextLevel(this.level, top, now - this.troubleAt, now - this.levelChangedAt);
    if (next === this.level) return;
    const was = this.level;
    this.setLevel(next);
    const rung = cameraRung(next);
    const why = was < top ? `${on} cameras are on` : next > was ? this.troubleWhy : "quiet";
    console.info(
      rung
        ? `camera level ${next}: ${rung.width}x${rung.height}@${rung.fps} ${rung.kbps} kbps (${why})`
        : `camera paused: weak link (${why})`,
    );
    if (next >= CAMERA_PAUSED || was >= CAMERA_PAUSED) this.emitState();
  }

  private setLevel(level: number): void {
    this.level = level;
    this.levelChangedAt = performance.now();
    if (level >= CAMERA_PAUSED) this.closeEncoder();
  }

  /** The device's picture size (the preview's settings, before any frame came). */
  private sourceSize(): [number, number] {
    const settings = this.stream?.getVideoTracks()[0]?.getSettings();
    return [settings?.width ?? CAMERA_LEVELS[this.top].width, settings?.height ?? CAMERA_LEVELS[this.top].height];
  }

  private emitState(): void {
    this.s.emit("camera-own", this.state);
  }
}

// The bridge from the Svelte layer (components never import src/web): our own tile shows the
// preview's stream, on the connection that carries the call.
if (typeof window !== "undefined") {
  const w = window as unknown as { __voipc_web?: Record<string, unknown> };
  w.__voipc_web = {
    ...w.__voipc_web,
    cameraStream: (): MediaStream | null => voiceSession()?.camera.previewStream ?? null,
  };
}
