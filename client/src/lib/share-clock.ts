// A share's one clock (row 5.6, op P5): the browser sharer's sound and picture are stamped in
// milliseconds since the share started, read off one clock, so a viewer can hold one to the
// other. Each source keeps its own capture clock (a video track's timestamps start at an
// arbitrary origin, the sound's are the AudioContext's): each is mapped onto the page's
// `performance.now()` by the least offset seen between a unit's capture time and the moment
// the page got it. The least is the one with the shortest hand-over, so a main-thread stall
// never moves the mapping, and it settles within the first units.

export type ClockSource = "video" | "audio";

export class ShareClock {
  private readonly least = new Map<ClockSource, number>();

  /** The share's start on `performance.now()`. */
  readonly startedAt: number;

  constructor(startedAt: number) {
    this.startedAt = startedAt;
  }

  /**
   * A unit of `source` captured at `captureMs` (its own clock) reached the page at `now`
   * (`performance.now()`), `handoverMs` after its capture at the least (the sound: its 20 ms
   * frame, which is posted after its last sample).
   */
  note(source: ClockSource, captureMs: number, now: number, handoverMs = 0): void {
    const offset = now - handoverMs - captureMs;
    const least = this.least.get(source);
    if (least === undefined || offset < least) this.least.set(source, offset);
  }

  /** The share-clock stamp (ms since the share started) of a unit captured at `captureMs`. */
  stamp(source: ClockSource, captureMs: number): number {
    const least = this.least.get(source);
    if (least === undefined) return 0;
    return Math.max(0, Math.round(captureMs + least - this.startedAt));
  }
}
