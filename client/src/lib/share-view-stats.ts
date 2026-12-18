// What a watched share's stats say it looked like on this device (row 6.1): pictures drawn
// per second, and the freezes of the last minute. Every host draws the share in its page (the
// browser's canvas, the apps' WebCodecs canvas, the apps' JPEG <img>), so one rule counts it for
// all of them; each feeder says when a frame came whole (and whether frames went missing before
// it) and when a picture went on screen. Counted here, on this device; nothing of it is sent.

/** A picture that stood this long while newer frames existed is a freeze: the share bench's
 *  `freezes_200`, a stall people see. */
export const FREEZE_MS = 200;
/** How far back the freezes are counted. */
export const FREEZE_WINDOW_MS = 60_000;
/** Draws counted for the frame rate: the last second's. */
const FPS_WINDOW_MS = 1_000;
/** Draw times kept for the frame rate: past any screen's rate for a second. */
const MOST_DRAWS = 256;
/** Freezes kept for the last minute: each is at least FREEZE_MS long, so 300 fill it. */
const MOST_FREEZES = 300;

/** What the stats show of the share we watch, now. */
export interface ViewFigures {
  /** Pictures drawn in the last second. */
  fps: number;
  /** Freezes that ended in the last minute, and one going on now. */
  freezes: number;
  /** The longest of those, in ms (the one going on: so far); 0 for none. */
  longestMs: number;
  /** The picture stands now while newer frames came or went missing: for how long, in ms; 0 when
   *  it does not (a freeze the relay causes shows only once its keyframe comes). */
  frozenMs: number;
}

/**
 * Draws and freezes of one watch, on one clock in ms (the feeders use the wall clock, which the
 * apps' frames are stamped with).
 *
 * A freeze is a picture that stood more than FREEZE_MS while newer frames of the share existed:
 * from when the first frame newer than it came whole to this device (waiting for a keyframe after
 * a loss, held behind a decoder that fell behind, a page that drew nothing), or, when frames went
 * missing before the next that came, from the picture's own draw. The relay sends nothing while
 * it drops a viewer's frames (its window, a viewer behind, the deltas until a keyframe), and the
 * keyframe that ends the drop is drawn at once: only the gap in the frame ids tells (W5 review
 * R2: the bench's slow viewer, frozen 18 s, counted none). A still screen sends a frame each
 * second at most (its heartbeat), each the next id, so its standing picture is no freeze; a lost
 * one counts from the last draw too, since this device cannot tell what it held. Nor is the wait
 * for the first picture a freeze (the time to it is its own figure).
 */
export class DrawTally {
  /** Draw times in the last FPS_WINDOW_MS, oldest first. */
  private draws: number[] = [];
  /** When the last picture went on screen; null before the first. */
  private lastDraw: number | null = null;
  /** Since when the picture has stood while newer frames existed; null while none did. */
  private waitingSince: number | null = null;
  /** Freezes that ended: when, and how long. */
  private freezes: { end: number; ms: number }[] = [];

  /** A frame of the share came whole to this device at `at` (told late is fine: the apps' JPEG
   *  path learns of frames its decoder took only with the next picture). `afterGap`: frames went
   *  missing before it (its assembler's `gap_before`, the apps' `GAP`), so the picture has stood
   *  since its draw, not since this frame came. */
  came(at: number, afterGap = false): void {
    if (this.lastDraw === null) return;
    const from = afterGap ? this.lastDraw : Math.max(at, this.lastDraw);
    if (this.waitingSince === null || from < this.waitingSince) this.waitingSince = from;
  }

  /** A picture went on screen at `at`. */
  drawn(at: number): void {
    if (this.waitingSince !== null && at - this.waitingSince > FREEZE_MS) {
      this.freezes.push({ end: at, ms: at - this.waitingSince });
      if (this.freezes.length > MOST_FREEZES) this.freezes.shift();
    }
    this.waitingSince = null;
    this.lastDraw = at;
    this.draws.push(at);
    if (this.draws.length > MOST_DRAWS) this.draws.shift();
  }

  /** The figures at `now`. */
  read(now: number): ViewFigures {
    while (this.draws.length > 0 && now - this.draws[0] >= FPS_WINDOW_MS) this.draws.shift();
    while (this.freezes.length > 0 && now - this.freezes[0].end > FREEZE_WINDOW_MS) this.freezes.shift();
    const frozenMs = this.waitingSince !== null && now - this.waitingSince > FREEZE_MS ? now - this.waitingSince : 0;
    let longestMs = frozenMs;
    for (const f of this.freezes) longestMs = Math.max(longestMs, f.ms);
    return {
      fps: this.draws.length,
      freezes: this.freezes.length + (frozenMs > 0 ? 1 : 0),
      longestMs: Math.round(longestMs),
      frozenMs: Math.round(frozenMs),
    };
  }
}

/** This window's watch: one share is watched at a time, and a new watch starts it over. */
let tally = new DrawTally();

export const viewStats = {
  /** A new watch: nothing of the last one counts. */
  start(): void {
    tally = new DrawTally();
  },
  came(at: number = Date.now(), afterGap = false): void {
    tally.came(at, afterGap);
  },
  /** The apps' JPEG path: a shown picture came (`screenshare-frame`), and with it when the first
   *  frame since the last shown one reached the decoder and whether frames went missing since;
   *  the browser's bare "canvas" is none. */
  cameShown(frame: { came_ms?: number; at_ms: number; gap?: boolean } | string): void {
    if (typeof frame !== "string") tally.came(frame.came_ms ?? frame.at_ms, frame.gap === true);
  },
  drawn(at: number = Date.now()): void {
    tally.drawn(at);
  },
  read(now: number = Date.now()): ViewFigures {
    return tally.read(now);
  },
};
