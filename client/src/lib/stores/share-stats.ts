// The share's stats as this window shows them (row 6.1): the backend's counts read every 500 ms
// while a share is sent or watched (App.svelte's poll, the pop-out's own), joined with what this
// window drew of it (share-view-stats.ts), or while the share is popped out, what the pop-out drew.
// Counted on this device; nothing of it leaves it.

import { invoke } from "@tauri-apps/api/core";
import { emitTo } from "@tauri-apps/api/event";
import { get } from "svelte/store";

import { figuresOf, viewShown, type ShareStats } from "../share-stats.js";
import { viewStats, type ViewFigures } from "../share-view-stats.js";
import { poppedOut, shareFigures } from "./screenshare.js";

/** The event the pop-out sends its draws to the main window with (`popoutDrew`). */
export const POPOUT_VIEW_EVENT = "share-view-figures";

/** The last read and when it came (performance.now()), for the rates. */
let last: { stats: ShareStats; at: number } | null = null;
/** The read when the watch began, for the counts since then; and whose watch that was. */
let base: ShareStats | null = null;
let baseFor: number | null = null;
/** What the pop-out last said it drew, while the share is popped out (the desktop app). */
let popoutView: ViewFigures | null = null;

/** One read of the share's stats while `watching` (the sharer watched; null: none), into
 *  `shareFigures`. A new watch takes a new base. */
export function sampleShareStats(watching: number | null): void {
  invoke<ShareStats>("get_screen_share_stats")
    .then((stats) => {
      const at = performance.now();
      if (base === null || watching !== baseFor) {
        base = stats;
        baseFor = watching;
      }
      const popped = get(poppedOut);
      if (!popped) popoutView = null;
      const view = viewShown(popped, popoutView, viewStats.read());
      shareFigures.set(figuresOf(stats, last?.stats ?? null, last ? at - last.at : 0, base, view));
      last = { stats, at };
    })
    .catch(() => {});
}

/** Nothing is shared or watched: no figures, and the next share or watch starts afresh. */
export function clearShareStats(): void {
  last = null;
  base = null;
  baseFor = null;
  popoutView = null;
  shareFigures.set(null);
}

/** The pop-out's read (its own poll): what it drew, to the main window, whose stats panel and
 *  "Copy diagnostics" show it while the share is popped out. */
export function tellMainWindow(): void {
  emitTo("main", POPOUT_VIEW_EVENT, viewStats.read()).catch(() => {});
}

/** The main window: what the pop-out drew (`tellMainWindow`). */
export function popoutDrew(view: ViewFigures): void {
  popoutView = view;
}
