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
/**
 * A queue is not jitter (review R5, row 2.5's follow-up). On a congested link the transit wanders
 * as the link's queue fills and drains, slowly, by tens of ms over a second (capped-motion: 145 to
 * 260 ms and back), and every frame is late by the queue's height together, so holding the others
 * for it buys no smoother picture (its cadence did not change) and adds the queue's height to every
 * frame (+40 ms at p95). The margin covers how far each frame came after its own neighbours: the
 * least transit of the PLAYOUT_QUEUE_FRAMES up to it, where that stands more than PLAYOUT_QUEUE_MS
 * over the window's fastest (a queue's level), else the fastest as before (jitter on a clean link,
 * the encoder's and decoder's wobble).
 */
export const PLAYOUT_QUEUE_FRAMES = 8;
export const PLAYOUT_QUEUE_MS = 20;
/** How fast the delay comes down once arrivals are steadier, per frame... */
export const PLAYOUT_EASE_MS = 2;
/** ...and past this much above where it should be (the slow frames of a start), at once. */
export const PLAYOUT_SNAP_MS = 60;

/** Row 5.6: the most a picture is held for its sound (the playout clock's own bound). */
export const SYNC_HOLD_MAX_MS = PLAYOUT_MAX_MS;
/** A sound mapping this much later than the picture's own is not trusted (another clock, a lie). */
export const SYNC_TRUST_MS = 1_000;

/**
 * Row 5.6: the picture held to the share's sound. `soundOffset` is where the share's sound
 * stands: the page time (ms) a sender time is heard at, minus that sender time; null without
 * sound, from a sharer that does not stamp sound and picture off one clock (no `same_clock`),
 * or when the report is stale. A frame captured at `captureMs` and due at `due` is drawn no
 * earlier than its sound is heard, held at most SYNC_HOLD_MAX_MS past now. The sound is never
 * held for the picture: a picture later than its sound, or a frozen one, leaves it alone. Both
 * stamps are unauthenticated hints (invariant 5): the hold is bounded, and a mapping far later
 * than the picture's own is ignored.
 */
export function heldToSound(
  due: number,
  captureMs: number | undefined,
  soundOffset: number | null,
  nowMs: number,
): number {
  if (captureMs === undefined || soundOffset === null || !Number.isFinite(soundOffset)) return due;
  const heard = captureMs + soundOffset;
  if (heard <= due || heard - due > SYNC_TRUST_MS) return due;
  return Math.min(heard, nowMs + SYNC_HOLD_MAX_MS);
}

/**
 * Maps a sharer's capture times to when frames are drawn here: due = capture + offset, where
 * the offset is the fastest recent transit (ready here minus captured there, on two clocks)
 * plus a margin of how much later than that most frames (PLAYOUT_COVER) came, at least one
 * display frame and at most PLAYOUT_MAX_MS; a frame that came in a queue (PLAYOUT_QUEUE_MS)
 * counts only how much later than its neighbours. The offset rises at once (a frame drawn late
 * is the stutter this removes) and comes down gently, or at once from far above.
 */
export class PlayoutClock {
  /** Recent transits (ready - captured), oldest first... */
  private transit: number[] = [];
  /** ...and the least of the PLAYOUT_QUEUE_FRAMES up to each. */
  private floors: number[] = [];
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
    this.floors.push(Math.min(...this.transit.slice(-PLAYOUT_QUEUE_FRAMES)));
    if (this.transit.length > PLAYOUT_SAMPLES) {
      this.transit.shift();
      this.floors.shift();
    }
    const fastest = Math.min(...this.transit);
    // Each frame's lateness past its neighbours where they stood in a queue, else past the fastest
    const later = this.transit
      .map((x, i) => x - Math.max(fastest, this.floors[i] - PLAYOUT_QUEUE_MS))
      .sort((a, b) => a - b);
    const most = later[Math.min(later.length - 1, Math.floor(later.length * PLAYOUT_COVER))];
    const target = fastest + Math.min(PLAYOUT_MAX_MS, Math.max(PLAYOUT_MIN_MARGIN_MS, most));
    if (this.offset === null || target > this.offset || this.offset - target > PLAYOUT_SNAP_MS) this.offset = target;
    else this.offset = Math.max(target, this.offset - PLAYOUT_EASE_MS);
    return Math.min(nowMs + PLAYOUT_MAX_MS, Math.max(nowMs, captureMs + this.offset));
  }

  /** Forget the clock: a new decoder, a new share. */
  reset(): void {
    this.transit = [];
    this.floors = [];
    this.offset = null;
    this.lastCapture = -Infinity;
  }
}
