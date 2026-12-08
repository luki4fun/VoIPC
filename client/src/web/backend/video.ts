// Screen-share viewer: encrypted fragments -> wasm VideoAssembler -> the shared WebCodecs
// sink (lib/video-sink.ts) -> <canvas>. Port of the receive side of
// client/src-tauri/src/network.rs (the video arm of udp_receiver_task). Sharing our own screen
// lives in share.ts, which fills in the sender half of getStats().

import { gapHoldsForKey } from "../../lib/share-rules";
import { probeCodec, VideoSink, type SinkHost } from "../../lib/video-sink";
import { viewStats } from "../../lib/share-view-stats";
import type { ShareStats } from "../../lib/share-stats";
import { emit } from "./events";
import { share } from "./share";
import { audio } from "./audio";
import { wasm } from "./wasm";
import { traceDraw } from "./share-trace";
import type { AssembledFrame, VideoAssembler } from "./wasm";
import type { SessionContext, VideoApi, VideoCodec } from "./types";

/** What to tell the user when their browser has no decoder for this share. */
function unsupportedReason(codec: VideoCodec): string {
  if (codec === "H265") {
    return "This browser cannot decode H.265 video — ask the sharer to switch to H.264 in Settings, or use the desktop app";
  }
  return `This browser cannot decode the ${codec} video this share uses — try another browser or the desktop app`;
}
const KEYFRAME_REQUEST_INTERVAL_MS = 1_000;
/** Loss-report window: dropped/received frame counts sent to the sharer via the server. */
const LOSS_REPORT_INTERVAL_MS = 2_000;

export class VideoViewer implements VideoApi, SinkHost {
  private ctx: SessionContext | null = null;
  private canvas: HTMLCanvasElement | null = null;
  private sink: VideoSink | null = null;
  /** Codec of the share we are watching, from WatchingScreenShare. */
  private shareCodec: VideoCodec = "H264";
  private assembler: VideoAssembler | null = null;
  private sharerUserId = 0;
  /** The sharer stamps sound and picture off one clock (WatchingScreenShare.same_clock, row 5.6). */
  private sameClock = false;
  private watching = false;
  /**
   * Bumped by every start and stop. Two starts for the same sharer while the
   * codec probe is out (a double click) both got past the check below, and
   * the second overwrote the first's assembler and loss-report timer, which
   * nothing could free or clear after that.
   */
  private watchGen = 0;
  private lastKeyframeRequest = -Infinity;
  private firstFrameShown = false;
  private framesReceived = 0;
  private framesDropped = 0;
  private bytesReceived = 0;
  private resolution = 0;
  /** Current loss-report window (transport loss only, not decrypt failures). */
  private windowDropped = 0;
  private windowReceived = 0;
  private lossReportTimer: ReturnType<typeof setInterval> | null = null;
  /** Asks again each second while no keyframe came: a still share sends nothing to ask on. */
  private keyAskTimer: ReturnType<typeof setInterval> | null = null;
  /** Gives up a frame that is missing, when no fragment comes to do it (`assembler.deadline()`). */
  private reorderTimer: ReturnType<typeof setTimeout> | null = null;

  attach(ctx: SessionContext): void {
    this.ctx = ctx;
  }

  detach(): void {
    this.stopWatching();
    this.ctx = null;
  }

  /**
   * Where the share's sound stands (SinkHost, row 5.6): the picture is held to it only when
   * the sharer says its sound and picture share one clock; an older sharer's are two, and
   * holding by them would hold by the gap between them.
   */
  soundOffset(): number | null {
    return this.sameClock ? audio.mixer.soundOffset(this.sharerUserId) : null;
  }

  async startWatching(sharerUserId: number, codec: VideoCodec, sameClock = false): Promise<void> {
    this.stopWatching();
    this.sharerUserId = sharerUserId;
    this.shareCodec = codec;
    this.sameClock = sameClock;
    this.watching = true;
    this.framesReceived = 0;
    this.framesDropped = 0;
    this.bytesReceived = 0;
    this.resolution = 0;
    this.firstFrameShown = false;

    const gen = this.watchGen;
    // AV1 is on the wire (protocol 28) but no sharer sends it yet, and this viewer has no
    // decoder strings for it: such a share reads as one this browser cannot decode
    const decoderCodec = codec === "Av1" ? null : await probeCodec(codec);
    if (gen !== this.watchGen) return; // stopped, or started again, meanwhile
    if (!decoderCodec) return this.unsupported();
    this.assembler = wasm().newVideoAssembler();
    this.sink = new VideoSink(this, decoderCodec);
    this.sink.setCanvas(this.canvas);
    this.windowDropped = 0;
    this.windowReceived = 0;
    this.lossReportTimer = setInterval(() => this.sendLossReport(), LOSS_REPORT_INTERVAL_MS);
    // Ask at once rather than wait for the next periodic IDR, which is up to
    // thirty seconds of a blank viewer. And again each second while none came:
    // a request the relay's budget refused, or a key lost on the way, on a still
    // screen would otherwise wait for that periodic one (the asks on each packet
    // below need packets).
    this.requestKeyframe();
    this.keyAskTimer = setInterval(() => {
      if (this.sink?.waitingForKey) this.requestKeyframe();
    }, KEYFRAME_REQUEST_INTERVAL_MS);
  }

  stopWatching(): void {
    this.watchGen++;
    this.watching = false;
    this.sharerUserId = 0;
    if (this.lossReportTimer !== null) {
      clearInterval(this.lossReportTimer);
      this.lossReportTimer = null;
    }
    if (this.keyAskTimer !== null) {
      clearInterval(this.keyAskTimer);
      this.keyAskTimer = null;
    }
    if (this.reorderTimer !== null) {
      clearTimeout(this.reorderTimer);
      this.reorderTimer = null;
    }
    this.windowDropped = 0;
    this.windowReceived = 0;
    // A fresh watch must be able to ask for its keyframe right away, even if
    // the previous one asked less than KEYFRAME_REQUEST_INTERVAL_MS ago.
    // The resolution stays: it is the last thing we decoded, and the native
    // client keeps reporting it too until the next share replaces it.
    this.lastKeyframeRequest = -Infinity;
    this.sink?.close();
    this.sink = null;
    this.assembler?.free();
    this.assembler = null;
  }

  onVideoPacket(bytes: Uint8Array): void {
    const sink = this.sink;
    if (!this.watching || !sink || !this.assembler) return;
    this.bytesReceived += bytes.length;
    const c = this.ctx;
    if (!c?.mediaKeys.hasChannel(c.channelId)) return; // no key: the fragment is dropped
    let r;
    try {
      r = this.assembler.push(c.mediaKeys, c.channelId, bytes, performance.now());
    } catch (e) {
      console.warn("video decryption failed:", e);
      this.framesDropped++;
      return;
    }
    for (const f of r.frames) this.onFrame(sink, f);
    // Asked on every delta while waiting: the assembler hides every delta until
    // the first keyframe without flagging a drop, and the server rate-limits
    // keyframe relays and relies on the client asking again.
    if (sink.waitingForKey && !r.is_keyframe) this.requestKeyframe();
    this.armReorderTimer();
  }

  /** One whole frame, in frame id order. */
  private onFrame(sink: VideoSink, f: AssembledFrame): void {
    if (f.gap_before) {
      // A frame went missing: it counts; hold rendering and ask the sharer for a keyframe,
      // unless this one is a key (share-rules.ts gapHoldsForKey)
      this.framesDropped++;
      this.windowDropped++;
      if (gapHoldsForKey(f.is_keyframe)) sink.lost();
    }
    this.framesReceived++;
    this.windowReceived++;
    viewStats.came(Date.now(), f.gap_before);
    // The sharer's timestamp (not authenticated) is only the playout clock's hint; the sink
    // orders chunks by its own count, so the number handed back in `drawn` is just a label
    sink.push(f.frame, f.is_keyframe, f.timestamp * 1000, f.timestamp);
  }

  /** A whole frame waits for a missing one: give it up at the assembler's deadline if no
   *  fragment comes first (a still screen sends nothing for seconds). */
  private armReorderTimer(): void {
    if (this.reorderTimer !== null) clearTimeout(this.reorderTimer);
    this.reorderTimer = null;
    const at = this.assembler?.deadline();
    if (at === undefined) return;
    this.reorderTimer = setTimeout(() => {
      this.reorderTimer = null;
      const sink = this.sink;
      if (!this.watching || !sink || !this.assembler) return;
      for (const f of this.assembler.poll(performance.now())) this.onFrame(sink, f);
      this.armReorderTimer();
    }, Math.max(0, at - performance.now()));
  }

  getStats(): Pick<ShareStats, "frames_recv" | "frames_dropped" | "bytes_recv" | "resolution"> {
    return {
      frames_recv: this.framesReceived,
      frames_dropped: this.framesDropped,
      bytes_recv: this.bytesReceived,
      resolution: this.resolution,
    };
  }

  setCanvas(canvas: HTMLCanvasElement | null): void {
    this.canvas = canvas;
    this.sink?.setCanvas(canvas);
  }

  // ── SinkHost ──────────────────────────────────────────────────────────────

  failed(why: "unsupported" | "too-large"): void {
    if (!this.watching) return;
    if (why === "unsupported") return this.unsupported();
    // Not "screenshare-error", which also ends a share of our own
    const c = this.ctx;
    c?.stopWatching();
    c?.emit("stopped-watching-screenshare", { reason: "its picture is larger than VoIPC shows" });
    this.stopWatching();
  }

  drawn(timestamp: number, width: number, height: number): void {
    viewStats.drawn();
    // `timestamp` is what onFrame handed the sink: the share-clock stamp in µs
    if (__SELFTEST__) traceDraw(timestamp);
    this.resolution = (((width & 0xffff) << 16) | (height & 0xffff)) >>> 0;
    if (!this.firstFrameShown) {
      // Flips the viewer from "Waiting for video stream..." to the canvas.
      // Bare, like the native frame event: there is only one viewer.
      this.firstFrameShown = true;
      emit("screenshare-frame", "canvas");
    }
  }

  requestKeyframe(): void {
    const c = this.ctx;
    if (!c || this.sharerUserId === 0) return;
    const now = performance.now();
    if (now - this.lastKeyframeRequest < KEYFRAME_REQUEST_INTERVAL_MS) return;
    this.lastKeyframeRequest = now;
    c.sendControl({ RequestKeyframe: { sharer_user_id: this.sharerUserId } });
  }

  /** No decoder here for this share, or one that fails on every keyframe: say so and stop. */
  private unsupported(): void {
    const c = this.ctx;
    const codec = this.shareCodec;
    this.stopWatching();
    c?.emit("screenshare-error", { reason: unsupportedReason(codec) });
    c?.stopWatching();
    c?.emit("stopped-watching-screenshare", { reason: "unsupported" });
  }

  /** Every LOSS_REPORT_INTERVAL_MS: tell the sharer about lost frames (only when there were any). */
  private sendLossReport(): void {
    const dropped = this.windowDropped;
    const received = this.windowReceived;
    this.windowDropped = 0;
    this.windowReceived = 0;
    const c = this.ctx;
    if (!c || !this.watching || this.sharerUserId === 0 || dropped === 0) return;
    c.sendControl({
      VideoLossReport: { sharer_user_id: this.sharerUserId, frames_dropped: dropped, frames_received: received },
    });
  }
}

export const video: VideoApi = new VideoViewer();

// The only bridge from the Svelte layer to the web backend (components never
// import src/web): the viewer component hands over its <canvas>, and the
// sharer's preview borrows the stream being captured.
if (typeof window !== "undefined") {
  (window as unknown as { __voipc_web: unknown }).__voipc_web = {
    setVideoCanvas: (canvas: HTMLCanvasElement | null) => video.setCanvas(canvas),
    shareStream: (): MediaStream | null => share.previewStream,
  };
}
