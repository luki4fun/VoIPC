// Which tile of the call view is big (1.18): the focus, as Discord's. A click on a camera or a
// share, or its "Show big", puts it there, the same again or Escape or Back gives the grid back.
// The call view (stores/call-view.ts) moves it to a share we start to watch, and clears it when its
// tile leaves the call or our seat changes.

import { writable } from "svelte/store";
import type { TileKey } from "../call-view-rules.js";

/** The big tile's key (call-view-rules.ts `tileKey`), or null: the grid. */
export const callFocus = writable<TileKey | null>(null);

/** `key` big. */
export function focusTile(key: TileKey): void {
  callFocus.set(key);
}

/** `key` big, or, when it is big already, the grid back. */
export function toggleFocus(key: TileKey): void {
  callFocus.update((f) => (f === key ? null : key));
}

/** The grid back. */
export function unfocus(): void {
  callFocus.set(null);
}
