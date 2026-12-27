// Posts a moderator hid: the marks the relay sends, and hiding again what arrives after them.

import { get } from "svelte/store";
import {
  addMarks,
  applyEvent,
  applyMarks,
  isHidden,
  receivedText,
  rowKey,
  timeHeld,
  type EventIn,
  type MarkIndex,
  type PostsMark,
} from "../chat-rules.js";
import { accountHex } from "./account.js";
import { historyPrefix } from "./history-scope.js";
import type { ChatMessage } from "../types.js";
import { channelMessages } from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";

// ---------------------------------------------------------------------------
// Message operations
// ---------------------------------------------------------------------------

/**
 * The messages each server's connection received, by row (`rowKey`): what a
 * guest's edit or delete may change, and what can be "ours" by user id alone
 * (thread-rules.ts `isOwn`). The relay hands user ids out again after a
 * restart, so an archived message under an id says nothing about who has it
 * now. Forgotten with the connection (`clearServerUnread`).
 */
export const thisConnection = new Map<string, WeakSet<ChatMessage>>();

export function noteReceived(server: string, m: ChatMessage): void {
  let seen = thisConnection.get(server);
  if (!seen) thisConnection.set(server, (seen = new WeakSet()));
  seen.add(rowKey(m));
}

/** Whether `m` reached us on `server`'s current connection. */
export function receivedNow(server: string, m: ChatMessage): boolean {
  return !!thisConnection.get(server)?.has(rowKey(m));
}

/** A message as it is kept: its text cut where it arrives (D-7), its time one that can be shown. */
export function bounded(m: ChatMessage): ChatMessage {
  const content = receivedText(m.content);
  const timestamp = timeHeld(m.timestamp);
  return content === m.content && timestamp === m.timestamp ? m : { ...m, content, timestamp };
}

/** Already here: the same message by its sender's account and id, read from
 *  the stored log before it came live (a message queued while its writer was
 *  alone goes out live later), or sent again after a drop. A live copy may not know the
 *  account, when its writer is on no list we see, and a guest has none: then by the name
 *  (`sameMessage`). What a member handed over under a name (`shared`) is only hearsay, and
 *  never stands in the way of the message itself. */
export function held(existing: ChatMessage[] | undefined, m: ChatMessage): boolean {
  return (
    !!m.id &&
    !!existing?.some(
      (h) =>
        h.id === m.id &&
        (h.account && m.account ? h.account === m.account : h.username === m.username && (!!h.account || h.kind !== "shared")),
    )
  );
}

/** Hides remembered, per chat key. */
export const MAX_HIDES_SEEN = 256;

/**
 * The hides that counted on this connection, by chat key. A copy of their target
 * can still arrive: from a writer first met in the stored log, which holds their
 * entries back until it has their key, or under an id a second account repeats.
 */
export const hidesSeen = new Map<string, { ev: EventIn; may: (m: ChatMessage) => boolean }[]>();

/** What `hidesSeen` holds for `id` done to the channel chat `key`. Returns whether
 *  that left it hidden: what just arrived then counts as news for nobody. */
export function rehide(key: string, id: string | undefined): boolean {
  const seen = id ? hidesSeen.get(key)?.filter((h) => h.ev.event.target === id) : undefined;
  if (!seen?.length) return false;
  let changed = false;
  channelMessages.update((map) => {
    const list = map.get(key);
    if (!list) return map;
    const next = seen.reduce((l, h) => applyEvent(l, h.ev, { mayPin: false, mayHide: h.may }), list);
    if (next === list) return map;
    changed = true;
    return new Map(map).set(key, next);
  });
  if (changed) scheduleSave();
  return !!get(channelMessages).get(key)?.some((m) => m.id === id && isHidden(m));
}

/** What each server said it removed, remembered on this connection: the relay says
 *  it all again at the next. */
export const postsMarks = new Map<string, MarkIndex>();
/** Marks remembered per server, past what an honest relay says on one connection. */
const MAX_POSTS_MARKS = 4096;
export const postsMarkCount = new Map<string, number>();

/** `marks` taken to every channel chat on `server`, never to a direct conversation:
 *  one is the other party's too. Never `clearedBefore` either: that erases for good,
 *  and would let a relay do so with a push. */
export function markChannels(server: string, marks: MarkIndex): void {
  const prefix = historyPrefix(server);
  const map = get(channelMessages);
  let next = map;
  for (const [key, list] of map) {
    if (!key.startsWith(prefix)) continue;
    const hidden = applyMarks(list, marks);
    if (hidden === list) continue;
    if (next === map) next = new Map(map);
    next.set(key, hidden);
  }
  // Asked first: an update that changes nothing still wakes every list
  if (next === map) return;
  channelMessages.set(next);
  scheduleSave();
}

/** The server says these posts were removed (`PostsHidden`): now, or at connect.
 *  Copies still to arrive are held against them where they do. */
export function onPostsHidden(server: string, wire: readonly (Omit<PostsMark, "account"> & { account: number[] | null })[]): void {
  const marks = wire.map((m) => ({ ...m, account: m.account ? accountHex(m.account) : null }));
  let index = postsMarks.get(server);
  if (!index) postsMarks.set(server, (index = new Map()));
  const count = postsMarkCount.get(server) ?? 0;
  if (count < MAX_POSTS_MARKS) {
    addMarks(index, marks);
    postsMarkCount.set(server, count + marks.length);
  }
  markChannels(server, addMarks(new Map(), marks));
}
