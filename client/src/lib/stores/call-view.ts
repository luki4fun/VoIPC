// The call view (1.18): its tiles (call-view-rules.ts `callTiles`: the call's shares, then its
// people), how they stand around the focus (stores/call-focus.ts), and the focus's life: it
// follows a share we start to watch and ends with that watch, lapses when its tile leaves the call,
// and starts over when our seat changes. Here too: whether a call view is on screen at all, for
// what shows only where none is (our share's floating card), whether the chat is docked beside it,
// and what Back does over a watched share.

import { derived, get, writable, type Readable } from "svelte/store";
import { callMembers } from "./roster.js";
import { voice } from "./channels.js";
import { userId } from "./connection.js";
import { isSharingScreen, stopWatching, streamStage, watchingUserId } from "./screenshare.js";
import { callFocus, unfocus } from "./call-focus.js";
import { activeStreamChat } from "./ui-prefs.js";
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

/**
 * Back (Android's) over a watched share: a big tile gives the grid back first, then the share
 * stops. Decided here and not by the back stack's order: a watch starts big, so this layer and
 * the call view's own go up in one flush, this one on top.
 */
export function backFromWatch(): void {
  if (get(callFocus) !== null) unfocus();
  else void stopWatching();
}

/** The chat is docked beside the call view, where the layout docks one: a share is staged, and
 *  this layout's docked chat is open. */
export const chatDocked: Readable<boolean> = derived(
  [streamStage, activeStreamChat],
  ([$stage, $chat]) => $stage !== null && $chat.open,
);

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
