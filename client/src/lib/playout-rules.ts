// When a share viewer draws each decoded frame (lib/video-sink.ts): at the spacing the sharer
// captured the frames at, a little later than they arrive, instead of at the first animation
// frame after each one decodes, which put every millisecond of jitter on the way (the sharer's
// encoder, two hops, the decoder) on the screen (fa1-findings F3).
//
// The sharer's capture timestamp is a hint only: it is not authenticated (THREAT-MODEL), so
// the hold it sets is clamped to PLAYOUT_MAX_MS, and a timestamp that does not rise, or is far
// off the arrival clock, is not used (the frame is drawn as it comes). A relay that lies about
// it can add at most that much delay or judder, as it can today by holding packets.

/** The most a frame is held past the moment it is ready. */
export const PLAYOUT_MAX_MS = 120;
/** The fastest a share is sent (SHARE_FPS 60): frames come at least this far apart. */
export const PLAYOUT_FASTEST_FPS = 60;
/**
 * How many decoded frames the sink keeps waiting for their time (video-sink.ts): every frame the
 * clock may hold PLAYOUT_MAX_MS at the fastest rate, plus the one just decoded. Fewer, and a
 * 60 fps share on a skewed link (most frames on time, a few 100 ms late) filled the queue, which
 * then dropped every waiting frame but the newest and started the clock over (review R12).
 */
export const PLAYOUT_READY_FRAMES = Math.ceil(PLAYOUT_MAX_MS / (1000 / PLAYOUT_FASTEST_FPS)) + 1;
/** The least margin over the fastest arrival: one display frame at 60 Hz. */
export const PLAYOUT_MIN_MARGIN_MS = 16;
/** Arrivals the delay follows: about a second at 30 fps, so a slow start is soon forgotten. */
export const PLAYOUT_SAMPLES = 32;
/** A timestamp further than this from the clock's estimate is not believed: the clock starts over. */
export const PLAYOUT_TRUST_MS = 2000;
/** The share of recent frames the margin covers: a rarer late one (behind a keyframe) is drawn
 *  late, at once, rather than every frame held for it. */
export const PLAYOUT_COVER = 0.9;
/** How fast the delay comes down once arrivals are steadier, per frame... */
export const PLAYOUT_EASE_MS = 2;
/** ...and past this much above where it should be (the slow frames of a start), at once. */
export const PLAYOUT_SNAP_MS = 60;

/**
 * Maps a sharer's capture times to when frames are drawn here: due = capture + offset, where
 * the offset is the fastest recent transit (ready here minus captured there, on two clocks)
 * plus a margin of how much later than that most frames (PLAYOUT_COVER) came, at least one
 * display frame and at most PLAYOUT_MAX_MS. The offset rises at once (a frame drawn late is
 * the stutter this removes) and comes down gently, or at once from far above.
 */
export class PlayoutClock {
  /** Recent transits (ready - captured), oldest first. */
  private transit: number[] = [];
  private offset: number | null = null;
  private lastCapture = -Infinity;

  /**
   * When to draw a frame captured at `captureMs` (the sharer's clock) that is ready at
   * `nowMs`: at once if it has no usable timestamp or is late, never more than PLAYOUT_MAX_MS
   * after now.
   */
  due(captureMs: number | undefined, nowMs: number): number {
    if (captureMs === undefined || !Number.isFinite(captureMs)) return nowMs;
    if (captureMs <= this.lastCapture) {
      // The same frame again (a still screen's top-up keeps its capture time) or an older one:
      // as it comes. Far below the last: the sharer's clock went back, or the last one was a
      // lie far ahead; either way the clock starts over from this frame.
      if (this.lastCapture - captureMs <= PLAYOUT_TRUST_MS) return nowMs;
      this.reset();
    }
    const t = nowMs - captureMs;
    if (this.transit.length > 0 && Math.abs(t - Math.min(...this.transit)) > PLAYOUT_TRUST_MS) {
      // Another clock (a new share, a sharer restarted) or a lie: start over from this frame
      this.reset();
    }
    this.lastCapture = captureMs;
    this.transit.push(t);
    if (this.transit.length > PLAYOUT_SAMPLES) this.transit.shift();
    const fastest = Math.min(...this.transit);
    const later = this.transit.map((x) => x - fastest).sort((a, b) => a - b);
    const most = later[Math.min(later.length - 1, Math.floor(later.length * PLAYOUT_COVER))];
    const target = fastest + Math.min(PLAYOUT_MAX_MS, Math.max(PLAYOUT_MIN_MARGIN_MS, most));
    if (this.offset === null || target > this.offset || this.offset - target > PLAYOUT_SNAP_MS) this.offset = target;
    else this.offset = Math.max(target, this.offset - PLAYOUT_EASE_MS);
    return Math.min(nowMs + PLAYOUT_MAX_MS, Math.max(nowMs, captureMs + this.offset));
  }

  /** Forget the clock: a new decoder, a new share. */
  reset(): void {
    this.transit = [];
    this.offset = null;
    this.lastCapture = -Infinity;
  }
}
