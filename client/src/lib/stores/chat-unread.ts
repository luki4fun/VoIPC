// Unread: the counts, where "New" begins, and the channels never opened that still ring.

import { writable, get } from "svelte/store";
import { MAX_MESSAGES, readingAt } from "../chat-rules.js";
import { serverKey } from "./connection.js";
import { historyPrefix, onServer } from "./history-scope.js";
import type { ChatMessage } from "../types.js";
import {
  channelMessages,
  chatKey,
  clearedBefore,
  dmConversations,
  dmKey,
  dmMessages,
  openedIds,
  unreadPerChannel,
  unseenChannels,
} from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";
import { thisConnection, held, hidesSeen, postsMarks, postsMarkCount } from "./chat-hides.js";

/** Followed and never opened on this device: what such a channel keeps here, when the server
 *  has hundreds of them. It keeps the usual number from the first opening on. */
const NEVER_OPENED_KEEPS = 100;
/** How long a reader holds a post with no key (`channel_state.rs`, HOLD_MS). */
export const HOLD_MS = 60_000;
const neverOpened = new Set<string>();

/** What a conversation keeps. Nothing already here goes for this: an archive from before it
 *  was asked, say, is someone's own. */
export function keptIn(key: string, holds: number): number {
  return neverOpened.has(key) && holds <= NEVER_OPENED_KEEPS ? NEVER_OPENED_KEEPS : MAX_MESSAGES;
}

/** A followed channel not yet opened on this device, or one opened at last. */
export function noteNeverOpened(server: string, channelName: string, never: boolean): void {
  const key = chatKey(server, channelName);
  if (never) neverOpened.add(key);
  else neverOpened.delete(key);
}

export function forgetMark(mark: string): void {
  if (!get(clearedBefore).has(mark)) return;
  clearedBefore.update((marks) => {
    const next = new Map(marks);
    next.delete(mark);
    return next;
  });
  scheduleSave();
}

// ── Where "New" begins ──────────────────────────────────────────────────────
//
// The count of a conversation is cleared the moment it comes on screen, which
// is also the moment the pane wants to know where the unread part began. So
// the time its count left zero is kept, handed to `newMessagesAt` when the
// count is cleared, and kept there until the reader moves on.

/** When each conversation's first unread message arrived, by chat key. */
export const unreadSince = new Map<string, number>();
/** Per chat key, where the conversation's "New" divider goes (a timestamp). */
export const newMessagesAt = writable<Map<string, number>>(new Map());

export function noteUnread(key: string, at: number) {
  if (!unreadSince.has(key)) unreadSince.set(key, at);
}

/** A conversation came on screen: what was unread there is now where "New" begins. */
export function markRead(key: string) {
  const at = unreadSince.get(key);
  if (at === undefined) return;
  unreadSince.delete(key);
  newMessagesAt.update((map) => new Map(map).set(key, at));
}

/** The reader moved on: the conversation's divider has done its job. */
export function forgetNewMessages(key: string) {
  if (!get(newMessagesAt).has(key)) return;
  newMessagesAt.update((map) => {
    const next = new Map(map);
    next.delete(key);
    return next;
  });
}

export function incrementChannelUnread(server: string, channelName: string, at = Date.now()) {
  const key = chatKey(server, channelName);
  noteUnread(key, at);
  unreadPerChannel.update((map) => {
    map.set(key, (map.get(key) ?? 0) + 1);
    return new Map(map);
  });
}

/** One name's two chats as one, by time, each message once, and no more than one keeps. */
export function mergedChat(kept: ChatMessage[], moved: ChatMessage[]): ChatMessage[] {
  const out = [...kept];
  for (const m of moved) if (!held(kept, m)) out.push(m);
  out.sort((a, b) => readingAt(a) - readingAt(b));
  return out.slice(-MAX_MESSAGES);
}

/** Where this device keeps the name a channel's stored log last went by, beside the
 *  deletion marks in the same encrypted map: it goes where the chat filed under that name
 *  goes. No name holds a control character. */
const LOG_MARK = "\u0003";

/** The name each logged channel on `server` last had here, by its log. */
export function channelLogNames(server: string): Map<string, string> {
  const out = new Map<string, string>();
  const prefix = historyPrefix(server);
  if (!prefix) return out;
  for (const mark of get(clearedBefore).keys()) {
    const at = mark.indexOf(LOG_MARK);
    if (at > prefix.length && mark.startsWith(prefix)) out.set(mark.slice(at + 1), mark.slice(prefix.length, at));
  }
  return out;
}

/** These channels' names, kept by their logs, each log's older name dropped. */
export function noteChannelLogNames(server: string, listed: { log?: string; name: string }[]): void {
  if (!serverKey(server)) return;
  const known = channelLogNames(server);
  const changed = listed.filter((c) => c.log && known.get(c.log) !== c.name);
  if (changed.length === 0) return;
  clearedBefore.update((marks) => {
    const next = new Map(marks);
    for (const c of changed) {
      const was = known.get(c.log!);
      if (was !== undefined) next.delete(`${chatKey(server, was)}${LOG_MARK}${c.log}`);
      next.set(`${chatKey(server, c.name)}${LOG_MARK}${c.log}`, Date.now());
    }
    return next;
  });
  scheduleSave();
}

/** Run when an archive has just been read in, for each open server: what it keeps by a
 *  channel's name has not seen the list that came first. */
export let afterArchive: ((server: string) => void) | null = null;
export function onArchiveRead(run: (server: string) => void): void {
  afterArchive = run;
}

/** Not counted (`notify-rules.ts`), though "New" still begins here. */
export function noteChannelUnseen(server: string, channelName: string, at = Date.now()) {
  const key = chatKey(server, channelName);
  noteUnread(key, at);
  if (!get(unseenChannels).has(key)) unseenChannels.update((set) => new Set(set).add(key));
}

export function clearChannelUnread(server: string, channelName: string) {
  const key = chatKey(server, channelName);
  markRead(key);
  if (get(unseenChannels).has(key)) {
    unseenChannels.update((set) => {
      const next = new Set(set);
      next.delete(key);
      return next;
    });
  }
  if (!get(unreadPerChannel).has(key)) return;
  unreadPerChannel.update((map) => {
    map.delete(key);
    return new Map(map);
  });
}

/**
 * We wrote in this conversation at `at` on another device (`own`: our account), so what stands
 * before that was read there: only what came after goes on counting, and "New" begins there.
 */
export function readElsewhere(server: string, kind: "channel" | "dm", name: string, at: number, own: string): void {
  const key = kind === "dm" ? dmKey(server, name) : chatKey(server, name);
  const rows = get(kind === "dm" ? dmMessages : channelMessages).get(key) ?? [];
  const later = rows.filter((m) => !m.kind && m.account !== own && readingAt(m) > at);
  const counted =
    kind === "dm"
      ? (get(dmConversations.peek(server)).find((c) => c.username === name)?.unread ?? 0)
      : (get(unreadPerChannel).get(key) ?? 0);
  const count = Math.min(counted, later.length);
  if (count > 0) unreadSince.set(key, later[0].timestamp);
  else unreadSince.delete(key);
  if (kind === "channel" && later.length === 0 && get(unseenChannels).has(key)) {
    unseenChannels.update((set) => new Set([...set].filter((k) => k !== key)));
  }
  if (count === counted) return;
  if (kind === "dm") {
    dmConversations.of(server).update((convos) => convos.map((c) => (c.username === name ? { ...c, unread: count } : c)));
  } else {
    unreadPerChannel.update((map) => {
      const next = new Map(map);
      if (count > 0) next.set(key, count);
      else next.delete(key);
      return next;
    });
  }
}

/**
 * What was unread on one server goes with its connection. Counts belong to a
 * session: nobody comes back to a badge for messages they were told about
 * before the drop. The other servers' counts are theirs and stay.
 */
export function clearServerUnread(server: string) {
  // What this connection received goes with it too (`receivedNow`), and whom
  // its ids were (`peerName`)
  thisConnection.delete(server);
  openedIds.delete(server);
  postsMarks.delete(server);
  postsMarkCount.delete(server);
  // Whoever's history it was: what this connection counted goes with it
  const here = (key: string) => onServer(key, server);
  unseenChannels.update((set) => {
    const next = new Set([...set].filter((key) => !here(key)));
    return next.size === set.size ? set : next;
  });
  for (const key of [...neverOpened]) if (here(key)) neverOpened.delete(key);
  for (const key of [...unreadSince.keys()]) if (here(key)) unreadSince.delete(key);
  for (const key of [...hidesSeen.keys()]) if (here(key)) hidesSeen.delete(key);
  unreadPerChannel.update((map) => {
    const next = new Map([...map].filter(([key]) => !here(key)));
    return next.size === map.size ? map : next;
  });
}
