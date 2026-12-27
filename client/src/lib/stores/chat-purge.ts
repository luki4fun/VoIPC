// Clearing chat: one channel, one conversation, or all of it, here and in the archive.

import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { newestTimestamp } from "../chat-rules.js";
import { closeMarkKey } from "../dm-rules.js";
import type { ChatMessage } from "../types.js";
import { closeDm } from "./chat.js";
import {
  channelMessages,
  clearedBefore,
  chatKey,
  dmMessages,
  activeDmUserId,
  dmConversations,
  dmKey,
} from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";
import { dropAllDrafts, dropDrafts } from "./chat-drafts.js";
import { forgetMark } from "./chat-unread.js";
import { purgeMarkKey, namedMark } from "./chat-purged.js";

/**
 * Delete a channel's chat here, and remember that it was deleted.
 *
 * The watermark is what makes that stick: every other member still holds a
 * copy, and without it the next one to share would hand it all straight back.
 */
export function clearChannelChat(server: string, channelName: string) {
  const key = chatKey(server, channelName);
  channelMessages.update((map) => {
    const newest = newestTimestamp(map.get(key) ?? []);
    if (newest > 0) {
      clearedBefore.update((marks) => new Map(marks).set(key, newest));
    }
    map.delete(key);
    return new Map(map);
  });
  dropDrafts(server, "channel", channelName);
  scheduleSave();
}

/**
 * A tombstone from a stored log: everything `account` wrote in this chat up to
 * `before` goes, and stays gone when copies of it are offered again. So do the
 * copies members handed over that name the writer (`writerName`, the relay's
 * name for that account) as written by then (D-13, R3-01): what only claims
 * to be theirs, taken away at their own request.
 */
export function purgeWritten(
  server: string,
  kind: "channel" | "dm",
  name: string,
  account: string,
  before: number,
  writerName = "",
) {
  const key = kind === "channel" ? chatKey(server, name) : dmKey(server, name);
  const marks = [purgeMarkKey(key, account), ...(writerName ? [namedMark(key, writerName)] : [])];
  clearedBefore.update((all) => {
    if (marks.every((mark) => (all.get(mark) ?? 0) >= before)) return all;
    const next = new Map(all);
    for (const mark of marks) if ((next.get(mark) ?? 0) < before) next.set(mark, before);
    return next;
  });
  const store = kind === "channel" ? channelMessages : dmMessages;
  const theirs = (m: ChatMessage) =>
    m.timestamp <= before &&
    (m.account === account || (!!writerName && m.kind === "shared" && m.username === writerName));
  store.update((map) => {
    const msgs = map.get(key);
    if (!msgs) return map;
    const kept = msgs.filter((m) => !theirs(m));
    if (kept.length === msgs.length) return map;
    map.set(key, kept);
    return new Map(map);
  });
  scheduleSave();
}

/**
 * Take back a deletion: history offered for this channel counts again.
 *
 * Deliberate, and the only way past the watermark — deleting by accident is
 * recoverable, being re-handed what you meant to delete is not.
 */
export function forgetClearedBefore(server: string, channelName: string) {
  const key = chatKey(server, channelName);
  clearedBefore.update((marks) => {
    if (!marks.has(key)) return marks;
    const next = new Map(marks);
    next.delete(key);
    return next;
  });
  scheduleSave();
}

export function clearDmChat(server: string, peerId: number, peerUsername: string) {
  const key = dmKey(server, peerUsername);
  dmMessages.update((map) => {
    // Remembered, so the conversation's stored log does not hand it back
    const newest = newestTimestamp(map.get(key) ?? []);
    if (newest > 0) clearedBefore.update((marks) => new Map(marks).set(key, newest));
    forgetMark(closeMarkKey(key));
    map.delete(key);
    return new Map(map);
  });
  dmConversations.of(server).update((convos) =>
    convos.filter((c) => c.user_id !== peerId),
  );
  dropDrafts(server, "dm", peerUsername);
  // If we're viewing this DM, close it
  if (get(activeDmUserId.peek(server)) === peerId) {
    closeDm(server);
  }
  scheduleSave();
}

/**
 * Clear every channel's and every direct conversation's history, on every
 * server. Resolves to null when it worked, or to why the saved copy on disk
 * could not be removed — the screen is cleared either way, and the caller
 * says which of the two happened instead of "cleared" for both.
 */
export async function clearAllHistory(): Promise<string | null> {
  // Same rule as one channel: what was deleted must not be handed back
  const marks = new Map(get(clearedBefore));
  for (const chats of [get(channelMessages), get(dmMessages)]) {
    chats.forEach((msgs, key) => {
      const newest = newestTimestamp(msgs);
      if (newest > 0) marks.set(key, newest);
    });
  }
  clearedBefore.set(marks);

  let failure: string | null = null;
  try {
    await invoke("clear_chat_history");
  } catch (e) {
    console.error("Failed to clear chat history:", e);
    failure = String(e);
  }
  channelMessages.set(new Map());
  dmMessages.set(new Map());
  dropAllDrafts();
  for (const server of get(dmConversations.all()).keys()) dmConversations.of(server).set([]);
  // The watermarks the backend kept are rewritten from what we just cleared
  scheduleSave();
  return failure;
}
