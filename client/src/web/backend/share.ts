// Sharing our own screen from the browser: getDisplayMedia -> WebCodecs
// VideoEncoder -> wasm fragment+encrypt -> one WebTransport stream per frame.
// The send-side mirror of video.ts, and a port of the native sharer
// (crates/voipc-share, which client/src-tauri/src/screenshare runs): same
// bitrate table, same keyframe cadence, same quality ladder, same packet bytes
// on the wire.
//
// Codec: Chromium encodes H.264, which every viewer decodes. Firefox cannot
// (Bugzilla 1918769 — isConfigSupported says yes and the encoder then refuses),
// so it falls back to VP9, which every viewer also decodes. The codec is picked
// by actually encoding a frame, never by asking, and is fixed for the share.
//
// Frame source: MediaStreamTrackProcessor where it exists (Chromium), which
// reads the capture track directly and keeps running while the tab is hidden —
// which is where a sharer's tab lives. Firefox has no such API, so it draws
// from a <video> element on a Worker clock; page timers are throttled in a
// hidden tab but a worker's are not. Both paths tick on that clock, which is
// also what encodes the newest frame again when the screen stands still.

import { wasm } from "./wasm";
import { displayConstraints } from "../../lib/display-capture";
import { ShareClock } from "../../lib/share-clock";
import {
  BOTTOM_LEVEL,
  CLIMB_AFTER_MS,
  LEVELS,
  LOSS_REPORT_TTL_MS,
  LossTally,
  MAX_FRAME_BYTES,
  START_LEVEL,
  climbHeld,
  climbWaitAfter,
  linkCountsStepDown,
  startLevel,
  rungOf,
  rungSize,
  type ShareContent,
  lossMajority,
  nextLevel,
  reportsStepDown,
  paceFrame,
  shouldForceKey,
  StartKey,
  tickEncode,
  refusedFrame,
  nextEncoder,
  type Refusal,
  type LadderChange,
} from "../../lib/share-rules";
import type { SessionContext, ShareApi, VideoCodec } from "./types";
import type { ShareStats } from "../../lib/share-stats";
import { audio } from "./audio";
import { PACE_GATE_MS } from "../../lib/video-pacer";
import { traceFrame, traceShareClockStart } from "./share-trace";

/** Encoder candidates in preference order: first one that really encodes wins. */
const ENCODER_CANDIDATES: { codec: VideoCodec; webCodec: string }[] = [
  // High profile, level 5.1 — what Chromium uses for a 1080p screen share.
  { codec: "H264", webCodec: "avc1.640033" },
  { codec: "H264", webCodec: "avc1.4d0033" },
  { codec: "Vp9", webCodec: "vp09.00.10.08" },
  { codec: "Vp8", webCodec: "vp8" },
];

/** Bitrate per resolution, kbps — l4f_video::Resolution::bitrate_kbps_at. */
const BITRATE_KBPS: Record<number, number> = { 480: 1500, 720: 3000, 1080: 5000 };
/** l4f_video::Resolution: the width that goes with each share height. */
const WIDTH_FOR_HEIGHT: Record<number, number> = { 480: 854, 720: 1280, 1080: 1920 };
/** Consecutive encoder failures before the share gives up and tells the user. */
const MAX_ENCODER_FAILURES = 3;

/** The ladder's last changes, kept for the self-test (capped-link lane). */
const LADDER_STEPS_KEPT = 64;
/**
 * Our own uplink found queued steps the ladder down without its 3 s hold, which waits out the
 * viewers' reports of one loss: the find is ours and comes once (lib/video-pacer.ts), and the
 * share is paced at the link's rate from then on. A step from the start level goes at once,
 * one after a step waits this long for the step before to show.
 */
const UPLINK_STEP_HOLD_MS = 1000;

/** Chromium reads the capture track directly; Firefox goes through a <video>. */
function hasTrackProcessor(): boolean {
  return typeof (globalThis as { MediaStreamTrackProcessor?: unknown }).MediaStreamTrackProcessor
    !== "undefined";
}

export class ShareSender implements ShareApi {
  private ctx: SessionContext | null = null;
  private stream: MediaStream | null = null;
  private videoEl: HTMLVideoElement | null = null;
  private encoder: VideoEncoder | null = null;
  private worker: Worker | null = null;
  /** Cancels the MediaStreamTrackProcessor read loop (Chromium path). */
  private frameReader: ReadableStreamDefaultReader<VideoFrame> | null = null;

  private codec: VideoCodec = "H264";
  private webCodec = "";
  /** Size the encoder is configured for — the captured frames', not the request. */
  private width = 0;
  private height = 0;
  /** Share height as announced to the server (480/720/1080). */
  private shareHeight = 720;
  private fps = 30;
  private baseBitrateKbps = 3000;
  /** What the share shows (the sharer's choice): what the ladder gives up, frames or size. */
  private content: ShareContent = "text";
  /** The size the encoder is configured at: the source's, or a video rung's share of it. */
  private encWidth = 0;
  private encHeight = 0;

  private _sharing = false;
  /** Set before the first await in start(), so a second call cannot race in. */
  private starting = false;
  /** StartScreenShare was sent; cleared once the server confirms or refuses. */
  private announced = false;
  private encoding = false;
  private audioEnabled = true;
  private startedAt = 0;
  private keyframeRequested = false;
  /** The newest captured frame, for the tick to encode when no newer one comes. */
  private lastFrame: VideoFrame | null = null;
  /** Whether lastFrame reached the encoder, or was held back by pacing. */
  private lastFrameEncoded = true;
  /** When lastFrame arrived (performance.now()). */
  private lastArrivalAt = 0;
  /** Capture-clock deadline (µs) the next frame is paced against. */
  private dueUs = -Infinity;
  /** When a keyframe last went out on the wire. */
  private lastKeyAt = -Infinity;
  /** When a keyframe was last forced into the encoder. */
  private lastKeyForcedAt = -Infinity;
  /** A frame was dropped: every delta until the next keyframe references it. */
  private dropDeltasUntilKey = false;
  /** Which requests a watch's start key answers (share-rules.ts StartKey). */
  private readonly startKey = new StartKey();
  /** When a frame last went into the encoder, fresh or again. */
  private lastEncodeAt = -Infinity;
  /** Frames encoded again by the tick since the last fresh frame or key (share-rules.ts tickEncode). */
  private idleEncodes = 0;
  private encoderFailures = 0;
  /** The share is asking the browser for the next encoder of the probe list (fallToNext). */
  private fallingBack = false;
  /** The share's one clock for its picture and sound (row 5.6): their wire stamps. */
  private clock: ShareClock | null = null;

  // Quality ladder (share-rules.ts nextLevel)
  private level = START_LEVEL;
  private levelChangedAt = 0;
  private lastChange: LadderChange = "start";
  private lossAt = 0;
  /** How long climbs wait now (share-rules.ts climbWaitAfter). */
  private climbWait = CLIMB_AFTER_MS;
  /** Viewers who reported loss lately, and how many watch (ViewerCountChanged)... */
  private readonly tally = new LossTally();
  private viewers = 0;
  /** ...and when the relay last counted a viewer's link dropped for or behind (ShareLinkSummary). */
  private linkSaidAt = -Infinity;
  /** A frame went out since the video started: until one does, the first climb's quiet does not count. */
  private sentSinceStart = true;
  /** Each change: ms since the share started, the wall clock, the level, what it was. */
  private steps: { at: number; t: number; level: number; change: LadderChange }[] = [];

  private framesSent = 0;
  private bytesSent = 0;
  /** Frames not encoded because the pacer held more than PACE_GATE_MS (self-test). */
  private pacedSkips = 0;
  /** The last find of our own uplink queued that the ladder took (performance.now() ms). */
  private uplinkSeenAt = 0;
  /** Self-test (row 4.7's hook): the keyFrame flag each encode was given, by the frame's timestamp. */
  private readonly askedKeys = new Map<number, boolean>();
  /** When the gate last held a frame back (row 4.4): no climb within HELD_BLOCKS_CLIMB_MS of it. */
  private heldAt = -Infinity;

  get available(): boolean {
    return (
      typeof VideoEncoder !== "undefined" &&
      typeof VideoFrame !== "undefined" &&
      typeof navigator !== "undefined" &&
      !!navigator.mediaDevices?.getDisplayMedia
    );
  }

  get sharing(): boolean {
    return this._sharing;
  }

  get previewStream(): MediaStream | null {
    return this.stream;
  }

  attach(ctx: SessionContext): void {
    this.ctx = ctx;
  }

  detach(): void {
    this.stop();
    this.ctx = null;
  }

  async start(resolution: number, fps: number): Promise<void> {
    if (!this.available) throw new Error("This browser cannot share a screen (no WebCodecs encoder)");
    const ctx = this.ctx;
    if (!ctx) throw new Error("Not in a voice channel");
    if (ctx.channelId === 0) throw new Error("Join a voice channel first");
    if (this._sharing || this.starting) throw new Error("Already screen sharing");

    // Claimed before the first await: the picker can stay open for a long time,
    // and a second Start (or a channel change) must not slip in behind it.
    this.starting = true;
    const channelAtStart = ctx.channelId;
    this.setQuality(resolution, fps);

    let stream: MediaStream;
    let picked: { codec: VideoCodec; webCodec: string } | null;
    try {
      // The browser's own picker. Must be the first await after the user's
      // click: getDisplayMedia needs the transient activation that click gave.
      // Audio is not asked for on Firefox — see display-capture.ts.
      stream = await navigator.mediaDevices.getDisplayMedia(
        displayConstraints({ width: this.width, height: this.height, fps: this.fps }),
      );
    } catch (e) {
      this.starting = false;
      throw e;
    }

    try {
      picked = await this.pickCodec();
    } catch (e) {
      stopStream(stream);
      this.starting = false;
      throw e;
    }
    // The session may have ended, moved channel, or been stopped while the
    // picker was open — do not announce a share on it.
    if (!this.starting || this.ctx !== ctx || ctx.channelId !== channelAtStart) {
      stopStream(stream);
      this.starting = false;
      throw new Error("Screen sharing was cancelled");
    }
    if (!picked) {
      stopStream(stream);
      this.starting = false;
      throw new Error("This browser could not encode video in any codec VoIPC supports");
    }
    this.codec = picked.codec;
    this.webCodec = picked.webCodec;

    this.stream = stream;
    // The user pressed the browser's own "Stop sharing" bar: end the share and
    // tell the UI, which resets its own sharing state on this event. Only the
    // video track ends the share; an ending audio track is the audio path's.
    for (const track of stream.getVideoTracks()) {
      track.addEventListener("ended", () => {
        if (!this._sharing) return;
        this.stop();
        // Still the session it started on: a share never outlives its attach
        ctx.emit("screen-share-force-stopped");
      });
    }

    this._sharing = true;
    this.starting = false;
    this.announced = true;
    this.startedAt = performance.now();
    this.clock = new ShareClock(this.startedAt);
    if (__SELFTEST__) traceShareClockStart(this.startedAt);
    this.framesSent = 0;
    this.bytesSent = 0;
    this.level = START_LEVEL;
    this.levelChangedAt = performance.now();
    this.lastChange = "start";
    this.lossAt = 0;
    this.tally.clear();
    this.linkSaidAt = -Infinity;
    this.steps = [];
    this.pacedSkips = 0;

    ctx.sendControl({
      // same_clock (protocol 28): our sound and picture are stamped off one clock (ShareClock)
      StartScreenShare: { source: "browser", resolution: this.shareHeight, codec: this.codec, same_clock: true },
    });
    console.info(`screen share started: ${this.shareHeight}p@${this.fps} ${this.codec}`);

    // Desktop audio, when the browser gave us a track (Chromium for tab and
    // system audio; Firefox is not even asked — see display-capture.ts — and
    // the UI shows "no signal").
    const audioTrack = stream.getAudioTracks()[0];
    if (audioTrack && this.audioEnabled) audio.screenAudio.startScreenAudio(stream, this.clock);
  }

  stop(): void {
    // Cancels a start that is still waiting on the picker or the codec probe.
    this.starting = false;
    if (!this._sharing) return;
    this._sharing = false;
    this.announced = false;
    this.audioEnabled = true;
    this.stopEncoding();
    audio.screenAudio.stopScreenAudio();
    // The next share starts unwatched: its sound waits for its own first viewer
    audio.screenAudio.setViewers(0);
    if (this.stream) stopStream(this.stream);
    this.stream = null;
    this.ctx?.sendControl("StopScreenShare");
  }

  /** ScreenShareStarted for our own user: the server accepted the share. */
  onStarted(): void {
    this.announced = false;
  }

  /**
   * ScreenShareError. The server refuses a share (already sharing, not in a
   * voice channel) after we have already opened the capture, so tear it down
   * instead of leaving the browser's sharing bar up with nothing behind it.
   * Errors that arrive later belong to watching, not to our share.
   */
  onServerError(): void {
    if (!this.announced || !this._sharing) return;
    this.stop();
    this.ctx?.emit("screen-share-force-stopped");
  }

  startEncoding(resolution: number, fps: number, content: ShareContent = "text"): void {
    if (!this._sharing || this.encoding || !this.stream) return;
    // The picker's values win; a later start_screen_capture repeats them.
    this.setQuality(resolution, fps);
    this.content = content;

    this.encoding = true;
    this.keyframeRequested = true; // the first frame of a share is always an IDR
    this.startKey.watchStarted();
    this.lastEncodeAt = -Infinity;
    this.idleEncodes = 0;
    this.lastFrame?.close();
    this.lastFrame = null;
    this.lastFrameEncoded = true;
    this.lastArrivalAt = 0;
    this.dueUs = -Infinity;
    this.lastKeyAt = -Infinity;
    this.lastKeyForcedAt = -Infinity;
    this.dropDeltasUntilKey = false;
    this.encoderFailures = 0;
    // Sent as it comes until the link shows a queue (transport, lib/video-pacer.ts)
    this.ctx?.uplinkReset();
    this.uplinkSeenAt = 0;
    this.heldAt = -Infinity;
    // Its video starts one level low (two over the TCP fallback, row 4.4) and climbs once the
    // link carries it (nextLevel); a level the ladder stepped below that stays, and its quiet
    // counts again from now: time with nobody watching tells nothing of the link.
    const start = startLevel(this.ctx?.onTunnel() ?? false);
    if (this.level <= start) this.setLevel(start, "start");
    else this.levelChangedAt = performance.now();
    // The encoder opens on the first frame, whose size is the one that counts.
    this.closeEncoder();

    const track = this.stream.getVideoTracks()[0];
    if (track && hasTrackProcessor()) this.readTrack(track);
    else this.readVideoElement();
    // Both paths tick: Firefox samples its <video> on it, and on Chromium it
    // is what still encodes once the capture track goes quiet.
    const worker = new Worker(new URL("./worklets/tick-worker.js", import.meta.url), {
      type: "module",
    });
    worker.onmessage = () => this.onTick();
    worker.postMessage({ type: "start", intervalMs: 1000 / this.fps });
    this.worker = worker;
  }

  stopEncoding(): void {
    this.encoding = false;
    this.worker?.postMessage({ type: "stop" });
    this.worker?.terminate();
    this.worker = null;
    void this.frameReader?.cancel().catch(() => {});
    this.frameReader = null;
    this.lastFrame?.close();
    this.lastFrame = null;
    this.closeEncoder();
    if (this.videoEl) {
      this.videoEl.pause();
      this.videoEl.srcObject = null;
      this.videoEl = null;
    }
  }

  requestKeyframe(): void {
    // The start's own request (its viewer's, a round trip after the start) is answered by its key
    if (this.startKey.answers(performance.now())) return;
    this.keyframeRequested = true;
  }

  onLossReport(viewer: number, framesDropped: number): void {
    if (framesDropped <= 0) return;
    const now = performance.now();
    // Any one viewer's loss: our sound repeats each packet a while (row 5.4)
    audio.screenAudio.noteLoss(now);
    const reporters = this.tally.report(viewer, now);
    // This page's relay is its own protocol (28): it counts its viewers' links
    if (reportsStepDown(reporters, this.viewers, true, now - this.linkSaidAt < LOSS_REPORT_TTL_MS)) this.lossAt = now;
  }

  onLossSummary(reporters: number, viewers: number): void {
    if (reporters > 0) audio.screenAudio.noteLoss(performance.now());
    if (lossMajority(reporters, viewers)) this.lossAt = performance.now();
  }

  onLinkSummary(viewers: number, dropped: number, behind: number): void {
    const now = performance.now();
    if (dropped > 0 || behind > 0) this.linkSaidAt = now;
    if (linkCountsStepDown(viewers, dropped, behind)) this.lossAt = now;
  }

  onViewerCount(viewers: number): void {
    this.viewers = viewers;
    audio.screenAudio.setViewers(viewers);
  }

  toggleAudio(): boolean {
    this.audioEnabled = !this.audioEnabled;
    const track = this.stream?.getAudioTracks()[0];
    if (this.audioEnabled && track && this._sharing && this.clock) {
      audio.screenAudio.startScreenAudio(this.stream!, this.clock);
    }
    else audio.screenAudio.stopScreenAudio();
    return this.audioEnabled;
  }

  getStats(): Pick<ShareStats, "frames_sent" | "bytes_sent" | "level" | "width" | "height" | "fps" | "codec"> {
    // What the last frame went out at: none before one did
    const out = this.framesSent > 0 && this.encoder !== null;
    return {
      frames_sent: this.framesSent,
      bytes_sent: this.bytesSent,
      level: out ? this.level : null,
      width: out ? this.encWidth : 0,
      height: out ? this.encHeight : 0,
      fps: out ? this.currentFps() : 0,
      codec: this.encoder !== null ? this.webCodec : null,
    };
  }

  // ── internals ──

  /** Resolution preset and frame rate, with the bitrate that goes with them. */
  private setQuality(resolution: number, fps: number): void {
    this.shareHeight = resolution in WIDTH_FOR_HEIGHT ? resolution : 720;
    // Requested capture size; the encoder follows the frames we actually get.
    this.height = this.shareHeight;
    this.width = WIDTH_FOR_HEIGHT[this.shareHeight];
    this.fps = Math.min(60, Math.max(1, Math.round(fps) || 30));
    // +50% at 60 fps, like Resolution::bitrate_kbps_at
    const base = BITRATE_KBPS[this.shareHeight] ?? 3000;
    this.baseBitrateKbps = this.fps >= 60 ? Math.round((base * 3) / 2) : base;
  }

  /**
   * Chromium: frames straight off the capture track. Not throttled when the
   * tab is hidden, and no <video> decode in between.
   * bernd: runs on the main thread; move the reader into a worker if a
   * hidden tab ever starves it.
   */
  private readTrack(track: MediaStreamTrack): void {
    type Processor = new (init: { track: MediaStreamTrack }) => {
      readable: ReadableStream<VideoFrame>;
    };
    const Ctor = (globalThis as unknown as { MediaStreamTrackProcessor: Processor })
      .MediaStreamTrackProcessor;
    const reader = new Ctor({ track }).readable.getReader();
    this.frameReader = reader;
    void (async () => {
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) return;
          if (!this.encoding) {
            value.close();
            return;
          }
          this.onFrame(value);
        }
      } catch {
        // Cancelled by stopEncoding, or the track ended.
      }
    })();
  }

  /** Firefox: a hidden <video> sampled on a worker clock. */
  private readVideoElement(): void {
    const video = document.createElement("video");
    video.autoplay = true;
    video.muted = true;
    video.playsInline = true;
    video.srcObject = this.stream;
    void video.play().catch((e) => console.warn("share preview play failed:", e));
    this.videoEl = video;
  }

  /**
   * One worker tick. Firefox: grab the current <video> frame and hand it on.
   * Then, on either path, work on the newest frame when nothing newer came
   * (share-rules.ts tickEncode): Chromium's track is damage-driven, so a
   * held-back frame and a keyframe request would otherwise wait for the next
   * change on screen, and a still screen is refined, then kept alive.
   */
  private onTick(): void {
    if (!this.encoding) return;
    // The uplink's judge and pacer on this clock too, which a hidden tab does not clamp
    this.ctx?.uplinkTick();
    const video = this.videoEl;
    if (video && video.readyState >= 2) {
      let frame: VideoFrame | null = null;
      try {
        frame = new VideoFrame(video, {
          timestamp: Math.round((performance.now() - this.startedAt) * 1000),
        });
      } catch (e) {
        console.warn("could not capture a frame:", e);
      }
      if (frame) this.onFrame(frame);
    }
    const last = this.lastFrame;
    if (!last) return;
    const now = performance.now();
    const sinceArrival = now - this.lastArrivalAt;
    const what = tickEncode({
      encoded: this.lastFrameEncoded,
      keyWanted: this.wantKey(false),
      quietMs: sinceArrival,
      intervalMs: 1000 / this.currentFps(),
      idleEncodes: this.idleEncodes,
      sinceEncodeMs: now - this.lastEncodeAt,
    });
    if (what === "none") return;
    // Stamped as shown now: encoders pace their rate control on timestamps,
    // and some refuse one that does not move forward.
    let again: VideoFrame;
    try {
      again = new VideoFrame(last, { timestamp: last.timestamp + Math.round(sinceArrival * 1000) });
    } catch (e) {
      console.warn("could not repeat a frame:", e);
      return;
    }
    try {
      // A held-back frame is still a fresh one: the periodic key may fall on it
      this.encode(again, what === "held");
    } finally {
      again.close();
    }
  }

  /** Keep, pace, encode. Closes `frame` in every path. */
  private onFrame(frame: VideoFrame): void {
    try {
      if (!this.encoding) return;
      this.lastFrame?.close();
      this.lastFrame = frame.clone();
      this.lastFrameEncoded = false;
      this.lastArrivalAt = performance.now();
      // Where the track's capture clock sits on the page's (row 5.6)
      this.clock?.note("video", frame.timestamp / 1000, this.lastArrivalAt);
      // The ladder can halve the frame rate, and a capture track can deliver
      // faster than we asked: hold back anything that comes in too early.
      const due = paceFrame(this.dueUs, frame.timestamp, 1e6 / this.currentFps());
      if (due === null) return;
      this.dueUs = due;
      this.encode(frame);
    } finally {
      frame.close();
    }
  }

  /**
   * Adapt, (re)open the encoder, encode `frame`. Does not close it. `fresh`: a frame not encoded
   * before (only such a one takes the periodic key).
   */
  private encode(frame: VideoFrame, fresh = true): void {
    // No media key yet: nothing could be sent, so spend no encode on it and
    // leave an owed keyframe owed (voipc-share sender.rs does the same).
    const ctx = this.ctx;
    if (!ctx?.mediaKeys.hasChannel(ctx.channelId)) return;
    this.adapt();

    // The first frame decides the encoder's size (the browser rarely gives
    // exactly the size we asked for), and a resized window or a renegotiated
    // capture rebuilds it. The *visible* size, not the coded one: a capture
    // track pads its buffers to the codec's macroblock grid, and encoding at
    // the padded size ships the padding to every viewer.
    const sizeChanged =
      frame.displayWidth !== this.width || frame.displayHeight !== this.height;
    if (!this.encoder || sizeChanged) {
      if (this.encoder && sizeChanged) {
        console.info(`share source is now ${frame.displayWidth}x${frame.displayHeight}`);
      }
      this.width = frame.displayWidth;
      this.height = frame.displayHeight;
      this.openEncoder();
    }
    const encoder = this.encoder;
    if (!encoder || encoder.state !== "configured") return;
    // A backlog in the encoder means we cannot keep up: skip this frame.
    if (encoder.encodeQueueSize > 2) return;
    // Our uplink queued, so video is paced at what it delivers, and more waits for the pacer
    // than that lets out soon (or, on the TCP fallback, in the socket ahead of a ping): the
    // encoder is over the link (WebCodecs has no VBV), so this frame is skipped, and the next
    // one, or the tick's repeat, comes once that went out. Never a frame dropped after
    // encoding: the deltas after it would go too. Unpaced, nothing waits there. On the bottom
    // rung video yields to voice (row 4.3): a frame only once nothing of ours waits at all.
    if (ctx.videoQueuedMs() > (this.level >= BOTTOM_LEVEL ? 0 : PACE_GATE_MS)) {
      this.pacedSkips++;
      // Held back: no quiet for the ladder (row 4.4)
      this.heldAt = performance.now();
      return;
    }

    const keyFrame = this.wantKey(fresh);
    // A video rung's smaller picture: the frame drawn down to it here, so no browser is relied on
    // to scale what it encodes
    let scaled: VideoFrame | null = null;
    try {
      scaled = this.scaledFrame(frame);
      encoder.encode(scaled ?? frame, { keyFrame });
      if (__SELFTEST__) {
        this.askedKeys.set(frame.timestamp, keyFrame);
        if (this.askedKeys.size > 64) this.askedKeys.delete(this.askedKeys.keys().next().value!);
      }
      this.lastFrameEncoded = true;
      this.lastEncodeAt = performance.now();
      this.idleEncodes = fresh || keyFrame ? 0 : this.idleEncodes + 1;
      // Only a key that was forced answers the request: clearing it on every
      // frame would lose one the spacing held back.
      if (keyFrame) {
        this.keyframeRequested = false;
        this.lastKeyForcedAt = performance.now();
      }
    } catch (e) {
      console.warn("encode failed:", e);
    } finally {
      scaled?.close();
    }
  }

  /** `frame` drawn at the encoder's size when a rung shrinks the picture; null at full size. */
  private scaledFrame(frame: VideoFrame): VideoFrame | null {
    if (this.encWidth === frame.displayWidth && this.encHeight === frame.displayHeight) return null;
    const canvas = new OffscreenCanvas(this.encWidth, this.encHeight);
    canvas.getContext("2d")?.drawImage(frame, 0, 0, this.encWidth, this.encHeight);
    return new VideoFrame(canvas, { timestamp: frame.timestamp });
  }

  /**
   * Whether the next frame is a keyframe (share-rules.ts shouldForceKey). The
   * periodic IDR counts from a forced key too: its chunk is only sent after the
   * encoder is done with it, and a slow encoder would otherwise be told to make
   * a second one first. A forced key that is then dropped asks again anyway.
   * `periodic`: whether the periodic key may fall on this frame (a fresh one).
   */
  private wantKey(periodic: boolean): boolean {
    const now = performance.now();
    return shouldForceKey(
      this.keyframeRequested,
      periodic ? now - Math.max(this.lastKeyAt, this.lastKeyForcedAt) : 0,
      now - this.lastKeyForcedAt,
      this.ctx?.videoBacklog() ?? 0,
    );
  }

  private currentBitrate(): number {
    const [scale] = rungOf(this.content, this.level);
    return Math.max(100_000, Math.round(this.baseBitrateKbps * scale * 1000));
  }

  private currentFps(): number {
    const [, divisor] = rungOf(this.content, this.level);
    return Math.max(1, Math.round(this.fps / divisor));
  }

  private encoderConfig(): VideoEncoderConfig {
    [this.encWidth, this.encHeight] = rungSize(this.width, this.height, rungOf(this.content, this.level)[2]);
    return {
      codec: this.webCodec,
      width: this.encWidth,
      height: this.encHeight,
      bitrate: this.currentBitrate(),
      framerate: this.currentFps(),
      latencyMode: "realtime",
      ...(this.codec === "H264" ? { avc: { format: "annexb" as const } } : {}),
      ...CONTENT_HINT,
    };
  }

  private openEncoder(): void {
    // Not while the next encoder is being asked for: its answer opens it
    if (this.fallingBack) return;
    this.closeEncoder();
    const encoder = new VideoEncoder({
      output: (chunk) => this.onEncodedChunk(chunk),
      error: (e) => this.onEncoderError(e),
    });
    try {
      encoder.configure(this.encoderConfig());
    } catch (e) {
      this.onEncoderError(e instanceof Error ? e : new Error(String(e)));
      return;
    }
    this.encoder = encoder;
    this.keyframeRequested = true;
  }

  /**
   * A WebCodecs encoder is closed after an error. Rebuild it, like the native
   * sharer rebuilds its encoder on every ladder step; once it keeps failing,
   * fall to the next encoder of the probe list with the share's codec
   * (share-rules nextEncoder); with none left, give up (and tell the user),
   * instead of leaving a share that sends nothing while the UI still says
   * "Sharing".
   */
  private onEncoderError(e: Error): void {
    console.warn("video encode error:", e.message);
    this.closeEncoder();
    if (!this.encoding || this.fallingBack) return;
    if (++this.encoderFailures >= MAX_ENCODER_FAILURES) {
      void this.fallToNext(e);
      return;
    }
    this.openEncoder();
  }

  /**
   * The next encoder of the probe list with the share's codec that the browser takes at the
   * share's own size and rate, opened with a key; the share ends when none is left.
   */
  private async fallToNext(e: Error): Promise<void> {
    this.fallingBack = true;
    let next = nextEncoder(ENCODER_CANDIDATES, this.webCodec);
    while (next) {
      let supported = false;
      try {
        const support = await VideoEncoder.isConfigSupported({
          ...this.encoderConfig(),
          codec: next.webCodec,
        });
        supported = support.supported === true;
      } catch {
        // not this one
      }
      if (!this.encoding) {
        this.fallingBack = false;
        return;
      }
      if (supported) break;
      next = nextEncoder(ENCODER_CANDIDATES, next.webCodec);
    }
    this.fallingBack = false;
    if (!next) {
      const ctx = this.ctx;
      ctx?.emit("screenshare-error", {
        reason: `Screen sharing stopped: the video encoder failed (${e.message})`,
      });
      this.stop();
      ctx?.emit("screen-share-force-stopped");
      return;
    }
    console.info(`video encoder ${this.webCodec} keeps failing: falling to ${next.webCodec}`);
    this.webCodec = next.webCodec;
    this.encoderFailures = 0;
    this.openEncoder();
  }

  private closeEncoder(): void {
    const enc = this.encoder;
    this.encoder = null;
    if (enc && enc.state !== "closed") {
      try {
        enc.close();
      } catch {
        // already closed
      }
    }
  }

  /**
   * Apply the current level to the running encoder (bitrate and frame rate).
   * No keyframe: Chromium changes the rate without one, and an IDR here would
   * land in the link that just reported loss (H3-08).
   */
  private reconfigure(): void {
    if (!this.encoder || this.encoder.state !== "configured") return;
    const [w, h] = [this.encWidth, this.encHeight];
    try {
      this.encoder.configure(this.encoderConfig());
      // A video rung changed the picture's size: its first frame must be a key
      if (this.encWidth !== w || this.encHeight !== h) this.keyframeRequested = true;
    } catch (e) {
      console.warn("could not apply the new quality level:", e);
    }
  }

  /**
   * Encode one frame with each candidate until one produces a chunk.
   * `isConfigSupported` alone is not enough: Firefox answers true for H.264 and
   * the encoder then fails, so the probe has to do a real encode.
   */
  private async pickCodec(): Promise<{ codec: VideoCodec; webCodec: string } | null> {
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

  /** Step the quality ladder when the loss picture changed (voipc-share sender.rs adapt). */
  private adapt(): void {
    const now = performance.now();
    // Our own uplink found queued: loss to the ladder, as network.rs congestion_task's is,
    // and a step down now rather than after the hold (UPLINK_STEP_HOLD_MS)
    const queuedAt = this.ctx?.uplinkQueuedAt() ?? 0;
    if (queuedAt > this.uplinkSeenAt) {
      this.uplinkSeenAt = queuedAt;
      if (__SELFTEST__) console.info(`own uplink queued ${Math.round(queuedAt - this.startedAt)} ms into the share: counted as loss`);
      this.lossAt = Math.max(this.lossAt, queuedAt);
      const hold = this.lastChange === "start" ? 0 : UPLINK_STEP_HOLD_MS;
      if (this.level < LEVELS.length - 1 && now - this.levelChangedAt >= hold) {
        this.setLevel(this.level + 1, "down");
        this.reconfigure();
        console.info(
          `screen share quality level ${this.level}: ${Math.round(this.currentBitrate() / 1000)} kbps, ${this.currentFps()} fps (own uplink queued)`,
        );
        return;
      }
    }
    const lossAge = this.lossAt === 0 ? Number.MAX_SAFE_INTEGER : now - this.lossAt;
    // Nothing has crossed the link yet (no media key, a still screen): no quiet to count
    const since = this.lastChange === "start" && !this.sentSinceStart ? 0 : now - this.levelChangedAt;
    const next = nextLevel(this.level, lossAge, since, this.lastChange, this.climbWait);
    // A frame held back lately: the link does not carry this level, so no climb (row 4.4)
    if (next === this.level || climbHeld(this.level, next, now - this.heldAt)) return;
    this.setLevel(next, next < this.level ? "up" : "down");
    this.reconfigure();
    console.info(
      `screen share quality level ${next}: ${Math.round(this.currentBitrate() / 1000)} kbps, ${this.currentFps()} fps`,
    );
  }

  private setLevel(level: number, change: LadderChange): void {
    this.climbWait =
      change === "start"
        ? CLIMB_AFTER_MS
        : climbWaitAfter(this.climbWait, this.level, this.lastChange, change, performance.now() - this.levelChangedAt);
    this.level = level;
    this.lastChange = change;
    this.levelChangedAt = performance.now();
    if (change === "start") this.sentSinceStart = false;
    const at = Math.round(this.levelChangedAt - this.startedAt);
    this.steps.push({ at, t: Date.now(), level, change });
    if (this.steps.length > LADDER_STEPS_KEPT) this.steps.shift();
  }

  /** Frames the pacer's gate skipped since the share started (self-test). */
  pacedSkipCount(): number {
    return this.pacedSkips;
  }

  /**
   * Each time this share found its uplink queued (self-test): ms since it started, delivered and
   * paced kbps, the link's least and the floor past it (ms), 1 if it was what was still out.
   */
  uplinkFinds(): number[][] {
    return (this.ctx?.uplinkFinds() ?? []).map(([at, delivered, paced, ...rest]) => [
      Math.round(at - this.startedAt),
      Math.round(delivered / 1000),
      Math.round(paced / 1000),
      ...rest,
    ]);
  }

  /** The ladder's changes since the share started (self-test). */
  ladderSteps(): { at: number; t: number; level: number; change: LadderChange }[] {
    return [...this.steps];
  }

  private onEncodedChunk(chunk: EncodedVideoChunk): void {
    const ctx = this.ctx;
    if (!ctx || !this.encoding) return;
    // A chunk came out, so this encoder works — reset the failure count.
    this.encoderFailures = 0;
    const key = chunk.type === "key";
    // Deltas after a dropped frame reference something no viewer got. The
    // drops below take no frame id, so no viewer would see the gap either.
    if (this.dropDeltasUntilKey && !key) return;
    if (!ctx.mediaKeys.hasChannel(ctx.channelId)) {
      // Never send plaintext (voipc-share sender.rs)
      return this.refuse("no-media-key");
    }

    if (chunk.byteLength > MAX_FRAME_BYTES) {
      // No VBV in WebCodecs: this frame would need more fragments than the
      // wire format has. Drop it and encode the next one smaller.
      console.warn(`dropping a ${chunk.byteLength}-byte frame: over the fragment limit`);
      return this.refuse("too-large");
    }

    const data = new Uint8Array(chunk.byteLength);
    chunk.copyTo(data);
    const frameId = ctx.nextVideoFrameId();
    // Milliseconds since the share started, on the clock the sound is stamped on too (row 5.6):
    // a capture track's timestamps start at an arbitrary origin, ShareClock maps them
    const timestamp = this.clock?.stamp("video", chunk.timestamp / 1000) ?? 0;
    let body: Uint8Array;
    try {
      body = wasm().buildVideoFrameStream(
        ctx.mediaKeys,
        ctx.sessionId,
        frameId,
        timestamp,
        key,
        data,
      );
    } catch (e) {
      // Not sent, like a frame refused anywhere else: every delta after it
      // references a frame no viewer got, so they wait for the next keyframe.
      console.warn(`video encryption failed (frame ${frameId}):`, e);
      return this.refuse("seal-failed");
    }
    const sent = ctx.sendVideoFrame(body, key);
    if (__SELFTEST__) {
      traceFrame(body.length, key, this.level, sent, ctx.videoBacklog(), ctx.videoQueuedMs(), this.askedKeys.get(chunk.timestamp));
      this.askedKeys.delete(chunk.timestamp);
    }
    if (!sent) {
      // Our uplink is the bottleneck: the ladder treats it as loss, like the
      // native sender's full video channel does.
      return this.refuse("not-sent");
    }
    if (key) {
      this.lastKeyAt = performance.now();
      this.dropDeltasUntilKey = false;
      this.startKey.sent(this.lastKeyAt);
    }
    // The first frame out since the video started: the first climb's quiet counts from here
    if (!this.sentSinceStart) {
      this.sentSinceStart = true;
      if (this.lastChange === "start") this.levelChangedAt = performance.now();
    }
    this.framesSent++;
    this.bytesSent += body.length;
  }

  /** A frame that did not go out (share-rules.ts refusedFrame): the deltas after it wait for a key. */
  private refuse(why: Refusal): void {
    const r = refusedFrame(why);
    this.dropDeltasUntilKey = true;
    if (r.loss) this.lossAt = performance.now();
    if (r.stepDown) this.lowerBitrate();
    if (r.oweKey) this.keyframeRequested = true;
  }

  /** Emergency step down after an oversized frame (outside the ladder's timing). */
  private lowerBitrate(): void {
    if (this.level < LEVELS.length - 1) this.setLevel(this.level + 1, "down");
    this.reconfigure();
    this.keyframeRequested = true;
  }
}

/** Configure, encode one frame, and see whether anything comes out. */
/**
 * A screen is text: keep detail over motion. +1.3 dB on text for H.264 in
 * Chromium, fewer bits for VP9 (H3-16). Not in TypeScript's DOM types yet, and
 * a browser that does not know it ignores it.
 */
const CONTENT_HINT = { contentHint: "detail" } as const;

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

function stopStream(stream: MediaStream): void {
  for (const track of stream.getTracks()) track.stop();
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export const share: ShareApi = new ShareSender();
