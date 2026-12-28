// The cameras we watch on one connection (1.17): whose camera is on in our room, which of them we
// ask the relay for (`WatchCameras`: the tiles on screen, at most nine), and per tile its frames
// into a decoder and onto its canvas, each tile with its own assembler, decoder and playout clock
// (video-feed.ts, lib/video-sink.ts), none of what the view showed before the tile was made
// (`ShownFloors`). Our own camera is camera.ts.

import { probeCodec, VideoSink, type SinkHost } from "../../lib/video-sink";
import { CAMERA_VIEW_PIXELS_MAX, CameraFrameBudget, camerasToWatch, ShownFloors, type TileFloor } from "../../lib/camera-rules";
import { cameraStalled } from "../../lib/camera-stage-rules";
import { gapHoldsForKey } from "../../lib/share-rules";
import { VideoFeed } from "./video-feed";
import { wasm, type AssembledFrame } from "./wasm";
import type { Session } from "./session";
import type { VideoCodec } from "./types";

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

/** A tile asks for its camera's keyframe at most this often (the relay spaces them too). */
const KEYFRAME_REQUEST_INTERVAL_MS = 1_000;
/** Each tile's loss window, reported to its sender through the relay as counts. */
const LOSS_REPORT_INTERVAL_MS = 2_000;
/**
 * A new set of tiles waits this long for the next before it is told: at most four a second, the
 * relay's `WatchCameras` budget (`camera_watch_rate`, 4/s), past which it drops one without a word
 * and the page would never know (cam-a review F6).
 */
const WATCH_SETTLE_MS = 250;

/**
 * The canvas each camera's tile draws on, by its user id: the page hands them over through the
 * bridge below (components never import src/web), whichever connection carries the call.
 */
const canvases = new Map<number, HTMLCanvasElement>();
/** The views to tell when a canvas comes or goes. */
const views = new Set<CameraView>();

/** A camera fragment's frame id and stream id, from its header (voipc-protocol video.rs
 *  `VideoPacket::to_bytes`: type, sender, frame id from byte 5, ..., stream id from byte 17, 21
 *  bytes in all); null for one too short to be sealed. Both make its nonce, so a fragment that
 *  opens carries its sender's own. */
function cameraIds(bytes: Uint8Array): { frameId: number; stream: number } | null {
  if (bytes.length < 21) return null;
  const v = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return { frameId: v.getUint32(5), stream: v.getUint32(17) };
}

/** One camera we watch: its fragments into whole frames, its decoder, its counts. */
class Tile implements SinkHost {
  readonly feed: VideoFeed;
  readonly sink: VideoSink;
  framesReceived = 0;
  framesDropped = 0;
  framesDrawn = 0;
  bytesReceived = 0;
  resolution = 0;
  private windowDropped = 0;
  private windowReceived = 0;
  private lastKeyAsk = -Infinity;
  private readonly budget = new CameraFrameBudget(performance.now());
  /** When its latest whole frame came, drawn or not; before the first, when the tile was made. */
  private lastFrame = performance.now();
  /** Said to the page (`camera-stalled`). */
  private stalled = false;
  /** The canvas whose first picture was told (`camera-frame`). */
  private announced: HTMLCanvasElement | null = null;
  private readonly timers: ReturnType<typeof setInterval>[] = [];

  constructor(
    private readonly view: CameraView,
    readonly userId: number,
    decoderCodec: string,
    /** What the view showed of this camera before the tile was made: a frame at or below it is a
     *  replay, dropped (cam-e2e-review E2). */
    private readonly floor: TileFloor,
  ) {
    this.sink = new VideoSink(this, decoderCodec, CAMERA_VIEW_PIXELS_MAX);
    this.sink.setCanvas(canvases.get(userId) ?? null);
    this.feed = new VideoFeed(wasm().newCameraAssembler(), (f) => this.onFrame(f));
    // No key asked at once: a first viewer's camera starts on one, and a camera already running
    // sends deltas, the first of which asks (`push`); each second while none came. Asked here
    // too, a first viewer cost its camera a second key (cam-a review F8). The loss window every 2 s
    this.timers.push(
      setInterval(() => {
        if (this.sink.waitingForKey) this.requestKeyframe();
        this.tellStalled(cameraStalled(this.lastFrame, performance.now()));
      }, KEYFRAME_REQUEST_INTERVAL_MS),
      setInterval(() => this.sendLossReport(), LOSS_REPORT_INTERVAL_MS),
    );
  }

  push(bytes: Uint8Array): void {
    const s = this.view.s;
    this.bytesReceived += bytes.length;
    const ids = cameraIds(bytes);
    if (ids !== null && this.floor.replayed(ids.stream, ids.frameId)) return; // shown already
    // No key: the fragment is dropped, and said (`key-health.ts`)
    if (!s.mediaKeys.hasChannel(s.channelId)) return s.keyHealth.failed(this.userId, "camera: no key");
    let r;
    try {
      r = this.feed.push(s.mediaKeys, s.channelId, bytes);
    } catch (e) {
      s.keyHealth.failed(this.userId, "camera");
      console.warn(`camera ${this.userId}: decryption failed:`, e);
      this.framesDropped++;
      return;
    }
    s.keyHealth.opened(this.userId);
    // It opened: its ids are the sender's own
    if (ids !== null) this.view.shown.handed(this.userId, ids.stream, ids.frameId);
    if (this.sink.waitingForKey && !r.is_keyframe) this.requestKeyframe();
  }

  private onFrame(f: AssembledFrame): void {
    if (f.gap_before) {
      this.framesDropped++;
      this.windowDropped++;
      if (gapHoldsForKey(f.is_keyframe)) this.sink.lost();
    }
    this.framesReceived++;
    this.windowReceived++;
    this.lastFrame = performance.now();
    this.tellStalled(false);
    // Past what any camera sends: lost like on the wire
    if (!this.budget.take(this.lastFrame)) {
      this.framesDropped++;
      this.windowDropped++;
      this.sink.lost();
      return;
    }
    // The sender's stamp (not authenticated) is only the playout clock's hint
    this.sink.push(f.frame, f.is_keyframe, f.timestamp * 1000, f.timestamp);
  }

  private tellStalled(stalled: boolean): void {
    if (stalled === this.stalled) return;
    this.stalled = stalled;
    this.view.s.emit("camera-stalled", { user_id: this.userId, stalled });
  }

  close(): void {
    for (const t of this.timers) clearInterval(t);
    this.tellStalled(false);
    this.feed.close();
    this.sink.close();
  }

  // ── SinkHost ──

  requestKeyframe(): void {
    // Its frames do not open here: a keyframe would not either. One viewer without the room's
    // keys cost a camera a keyframe a second, for everyone who watched it (ivy, 2026-12-22)
    if (this.view.s.keyHealth.isTold(this.userId)) return;
    const now = performance.now();
    if (now - this.lastKeyAsk < KEYFRAME_REQUEST_INTERVAL_MS) return;
    this.lastKeyAsk = now;
    this.view.s.sendControl({ RequestCameraKeyframe: { user_id: this.userId } });
  }

  failed(why: "unsupported" | "too-large"): void {
    this.view.tileFailed(this.userId, why);
  }

  drawn(_timestamp: number, width: number, height: number): void {
    this.framesDrawn++;
    this.resolution = (((width & 0xffff) << 16) | (height & 0xffff)) >>> 0;
    // The first picture on each canvas the page handed over: the tile shows it from then on
    const canvas = canvases.get(this.userId) ?? null;
    if (canvas !== null && canvas !== this.announced) {
      this.announced = canvas;
      this.view.s.emit("camera-frame", { user_id: this.userId });
    }
  }

  private sendLossReport(): void {
    const dropped = this.windowDropped;
    const received = this.windowReceived;
    this.windowDropped = 0;
    this.windowReceived = 0;
    if (dropped === 0) return;
    this.view.s.sendControl({
      CameraLossReport: { user_id: this.userId, frames_dropped: dropped, frames_received: received },
    });
  }
}

export class CameraView {
  readonly s: Session;
  /** The cameras on in our room, ours included, by user: their codec. */
  private readonly on = new Map<number, VideoCodec>();
  /** The tiles the page shows, in its order (`watch`). */
  private onScreen: number[] = [];
  /** The set last told to the relay. */
  private told: number[] = [];
  private readonly tiles = new Map<number, Tile>();
  /** The highest frame id handed to a tile, per sender and stream, until the room is left: a
   *  tile made later drops what this view already showed (cam-e2e-review E2). */
  readonly shown = new ShownFloors();
  /** Tiles whose decoder is being looked for. */
  private readonly opening = new Set<number>();
  /** Cameras this browser cannot decode: not asked for again in this room. */
  private readonly undecodable = new Set<number>();
  private settle: ReturnType<typeof setTimeout> | null = null;

  constructor(s: Session) {
    this.s = s;
    views.add(this);
  }

  /** The cameras on in our room, others' and ours. */
  camerasOn(): number[] {
    return [...this.on.keys()];
  }

  /** The tiles the page shows now, in its order: the cameras among them are watched. */
  watch(userIds: number[]): void {
    this.onScreen = userIds;
    this.rewatch();
  }

  handleCameraStarted(b: Body): void {
    const was = this.on.get(b.user_id);
    this.on.set(b.user_id, b.codec);
    this.s.emit("camera-started", { user_id: b.user_id, width: b.width, height: b.height });
    if (b.user_id === this.s.userId) return this.s.camera.onStarted();
    // Started again in another codec (a new format while on): its tile's decoder is the old
    // one's, so the tile is made again (cam-a review F9)
    if (was !== undefined && was !== b.codec) {
      this.tiles.get(b.user_id)?.close();
      this.tiles.delete(b.user_id);
      this.undecodable.delete(b.user_id);
    }
    this.rewatch();
  }

  handleCameraStopped(b: Body): void {
    this.on.delete(b.user_id);
    this.undecodable.delete(b.user_id);
    // The relay dropped it from our watched set: told again if it comes back (cam-a review F6)
    this.told = this.told.filter((id) => id !== b.user_id);
    this.s.emit("camera-stopped", { user_id: b.user_id });
    if (b.user_id === this.s.userId) this.s.camera.onStoppedByRelay();
    else this.rewatch();
  }

  /** A fragment of a camera (0x16/0x17), to its tile by its sender; none watched, dropped. */
  onPacket(bytes: Uint8Array): void {
    if (bytes.length < 5) return;
    const sender = ((bytes[1] << 24) | (bytes[2] << 16) | (bytes[3] << 8) | bytes[4]) >>> 0;
    this.tiles.get(sender)?.push(bytes);
  }

  /** A move to another room, or the call gone: every camera we knew belonged to the old one. */
  forget(): void {
    this.on.clear();
    this.undecodable.clear();
    this.told = [];
    this.shown.forget();
    this.closeTiles();
  }

  /** The connection ends. */
  close(): void {
    this.forget();
    views.delete(this);
  }

  /** What each tile got and drew (the stats, a test build's lane). */
  getStats(): { user_id: number; frames_recv: number; frames_dropped: number; frames_drawn: number; bytes_recv: number; width: number; height: number }[] {
    return [...this.tiles.values()].map((t) => ({
      user_id: t.userId,
      frames_recv: t.framesReceived,
      frames_dropped: t.framesDropped,
      frames_drawn: t.framesDrawn,
      bytes_recv: t.bytesReceived,
      width: t.resolution >>> 16,
      height: t.resolution & 0xffff,
    }));
  }

  /** A tile's canvas came or went. */
  canvasFor(userId: number, canvas: HTMLCanvasElement | null): void {
    this.tiles.get(userId)?.sink.setCanvas(canvas);
  }

  tileFailed(userId: number, why: "unsupported" | "too-large"): void {
    this.undecodable.add(userId);
    this.s.emit("camera-error", {
      user_id: userId,
      reason: why === "unsupported" ? "This browser cannot decode this camera" : "This camera's picture is larger than VoIPC shows",
    });
    this.rewatch();
  }

  /** The set to ask for: told to the relay once it settles, and the tiles made to match. */
  private rewatch(): void {
    if (this.settle !== null) return;
    this.settle = setTimeout(() => {
      this.settle = null;
      this.apply();
    }, WATCH_SETTLE_MS);
  }

  private apply(): void {
    const s = this.s;
    const others = new Set([...this.on.keys()].filter((id) => !this.undecodable.has(id)));
    // Only the connection that carries the call watches
    const next = s.carriesVoice() && !s.ended ? camerasToWatch(this.onScreen, others, s.userId) : [];
    for (const [id, tile] of this.tiles) {
      if (!next.includes(id)) {
        tile.close();
        this.tiles.delete(id);
      }
    }
    if (next.length !== this.told.length || next.some((id, i) => id !== this.told[i])) {
      this.told = next;
      s.sendControl({ WatchCameras: { user_ids: next, decodes: 0 } });
    }
    for (const id of next) if (!this.tiles.has(id)) void this.openTile(id);
  }

  private async openTile(userId: number): Promise<void> {
    const codec = this.on.get(userId);
    if (codec === undefined || this.opening.has(userId)) return;
    this.opening.add(userId);
    const decoder = codec === "Av1" ? null : await probeCodec(codec);
    this.opening.delete(userId);
    // Still wanted: on, told, no tile yet
    if (this.on.get(userId) !== codec || !this.told.includes(userId) || this.tiles.has(userId)) return;
    if (!decoder) return this.tileFailed(userId, "unsupported");
    this.tiles.set(userId, new Tile(this, userId, decoder, this.shown.floorOf(userId)));
  }

  private closeTiles(): void {
    if (this.settle !== null) clearTimeout(this.settle);
    this.settle = null;
    for (const tile of this.tiles.values()) tile.close();
    this.tiles.clear();
  }
}

// The bridge from the Svelte layer (components never import src/web): a tile hands over its
// <canvas> by the camera's user id, and our own tile shows the preview's stream.
if (typeof window !== "undefined") {
  const w = window as unknown as { __voipc_web?: Record<string, unknown> };
  w.__voipc_web = {
    ...w.__voipc_web,
    setCameraCanvas: (userId: number, canvas: HTMLCanvasElement | null) => {
      if (canvas) canvases.set(userId, canvas);
      else canvases.delete(userId);
      for (const v of views) v.canvasFor(userId, canvas);
    },
  };
}
