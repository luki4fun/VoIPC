// The call view (1.18): its tiles (call-view-rules.ts `callTiles`: the call's shares, then its
// people), how they stand around the focus (stores/call-focus.ts), and the focus's life: it
// follows a share we start to watch and ends with that watch, lapses when its tile leaves the call,
// and starts over when our seat changes. Whether a call view is on screen at all is here too, for
// what shows only where none is (our share's floating card).

import { derived, get, writable, type Readable } from "svelte/store";
import { callMembers } from "./roster.js";
import { voice } from "./channels.js";
import { userId } from "./connection.js";
import { isSharingScreen, watchingUserId } from "./screenshare.js";
import { callFocus } from "./call-focus.js";
import {
  arrange,
  callTiles as tilesOf,
  focusLapsed,
  shareKey,
  type Arrangement,
  type CallTile,
} from "../call-view-rules.js";

/** The call's tiles, in its order: its shares, then its people. */
export const callTiles: Readable<CallTile[]> = derived(
  [callMembers, userId, isSharingScreen, watchingUserId],
  ([$members, $own, $sharing, $watching]) =>
    tilesOf({ members: $members, own: $own, ownSharing: $sharing, watching: $watching }),
);

/** The big tile and the rest. */
export const callArrangement: Readable<Arrangement> = derived([callTiles, callFocus], ([$tiles, $focus]) =>
  arrange($tiles, $focus),
);

// A focus whose tile left (its person, or the share they ended) is not kept for its return
callTiles.subscribe((tiles) => {
  if (focusLapsed(tiles, get(callFocus))) callFocus.set(null);
});

// A share we start to watch is shown big; stopping it gives the grid back
let watched: number | null = null;
watchingUserId.subscribe((now) => {
  const was = watched;
  watched = now;
  if (now !== null && now !== was) callFocus.set(shareKey(now));
  else if (now === null && was !== null && get(callFocus) === shareKey(was)) callFocus.set(null);
});

// Another room, another server, or none: nothing big
let seat: string | null = null;
voice.subscribe((v) => {
  const now = v === null ? null : `${v.server}#${v.channelId}`;
  if (now === seat) return;
  seat = now;
  callFocus.set(null);
});

const views = writable(0);

/** A call view is on screen. */
export const callViewShown: Readable<boolean> = derived(views, (n) => n > 0);

/** A call view came on screen: the returned function says it went. */
export function callViewOnScreen(): () => void {
  views.update((n) => n + 1);
  let gone = false;
  return () => {
    if (gone) return;
    gone = true;
    views.update((n) => n - 1);
  };
}
