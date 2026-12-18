// The native viewers' half of the `share view:` line (view-tally.ts): each window that draws
// a share counts its own frames and reports every 2 s while they come.

import { invoke } from "@tauri-apps/api/core";
import { ViewTally, type DrawnBy, type SharedFrame } from "./view-tally.js";

const REPORT_MS = 2000;

let tally: ViewTally | null = null;
let timer: ReturnType<typeof setInterval> | null = null;
/** What a WebView that decodes the share itself drew last, `(width << 16) | height`; 0 since
 *  the last change of path. Only a report of what the decoder drew carries it (view-tally.ts). */
let resolution = 0;
/** The path the last frame took: this WebView's own decoder, or the native decoder's JPEG. */
let drawnBy: DrawnBy | null = null;

function report(): void {
  const r = tally?.take(performance.now());
  if (!r) {
    // Nothing came for a whole report: watching ended, or the sharer is still
    if (timer !== null) clearInterval(timer);
    timer = null;
    tally = null;
    resolution = 0;
    drawnBy = null;
    return;
  }
  const size = drawnBy === "decoder" ? resolution : 0;
  invoke("report_view_timing", { report: { ...r, resolution: size, drawn_by: drawnBy ?? undefined } }).catch(() => {});
}

/** A `screenshare-frame` event: the picture to show, its arrival noted. */
export function frameArrived(payload: SharedFrame | string): string {
  if (typeof payload === "string") return payload;
  frameCame(payload.seq, payload.at_ms, "jpeg");
  return payload.url;
}

/** A frame reached this WebView: its number, the wall-clock ms it left the app at, and the
 *  path it is drawn by. */
export function frameCame(seq: number, atMs: number, by: DrawnBy): void {
  // A watch handed to another path (the WebView's decoder gave the share back to the JPEG
  // path) numbers its frames from another counter: what the last path drew is reported under
  // its name, and the count starts over, else the new path's paints match none of its numbers.
  // The size the decoder drew went with it: the share's stats take a report's size as the
  // share's (report_view_timing), and the JPEG path's pictures say their own
  if (tally && drawnBy !== null && drawnBy !== by) {
    report();
    if (tally) tally = new ViewTally(performance.now());
    resolution = 0;
  }
  drawnBy = by;
  if (!tally) {
    tally = new ViewTally(performance.now());
    timer = setInterval(report, REPORT_MS);
  }
  tally.arrive({ seq, at_ms: atMs });
}

/** Frame `seq` was drawn to a canvas just now (native-view.ts draws in an animation frame). */
export function frameDrawn(seq: number): void {
  tally?.paint(seq, Date.now());
}

/** The size of what the canvas shows, for the stats. */
export function setViewResolution(packed: number): void {
  resolution = packed >>> 0;
}

/** A new watch's pull starts (native-view.ts): the size the last watch drew is not its, and its
 *  reports carry none until it draws (a report also counts the last watch's frames that came). */
export function viewStarts(): void {
  resolution = 0;
}

/** The number of the newest frame that arrived, for a draw that starts now; -1 for none. */
export function latestFrame(): number {
  return tally?.latest() ?? -1;
}

/** Frame `seq` loaded into its `<img>`: on screen at the next animation frame. */
export function framePainted(seq: number): void {
  if (seq < 0) return;
  requestAnimationFrame(() => tally?.paint(seq, Date.now()));
}
