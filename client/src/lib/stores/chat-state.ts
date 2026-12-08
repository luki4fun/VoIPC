// The chat's state on each server: messages by conversation, the one on screen, and the unread
// counts the sidebar draws. Stores and their keys only; what changes them is in chat.ts and its
// siblings.

import { derived, writable, get } from "svelte/store";
import { isBlocked } from "../block-rules.js";
import { listRows } from "../dm-rules.js";
import { blocked } from "./blocks.js";
import { serverAddress } from "./connection.js";
import { scoped } from "./scoped.js";
import { historyKey, historyScopes } from "./history-scope.js";
import type { ChatMessage } from "../types.js";

export interface DmConversation {
  user_id: number;
  username: string;
  unread: number;
  /** Their relay account (hex), for a conversation filed from the stored
   *  log: while they are away (a negative `user_id`), a reply goes there. */
  account?: string;
}

/**
 * Channel chat: chat key -> messages, where the key is `"host:port/name"`, or
 * `"host:port~<account>/name"` for an account's own history (`historyKey`).
 *
 * Scoped to the server, because two servers' `#general` are two rooms. Without
 * that, a server that puts everybody in a text channel called `general` on
 * connect (`auto_join`) could ask a member for "the history of #general" and be
 * handed what its user wrote on somebody else's server.
 *
 * Use [`chatKey`] rather than a bare name to read or write it.
 */
export const channelMessages = writable<Map<string, ChatMessage[]>>(new Map());

/**
 * Chat key -> the newest timestamp the user deleted there.
 *
 * Deleting has to mean something in a design where everyone else holds a copy:
 * without this, clearing a channel and reconnecting would fill it straight back
 * up from the first member who offers. Nothing at or older than the watermark
 * is merged, until the user asks for a re-sync, which drops it.
 */
export const clearedBefore = writable<Map<string, number>>(new Map());

/**
 * The key a channel's messages are filed under, on one server.
 *
 * Without a server there is none to name; the bare channel name is used, which
 * is also the shape every key had before 0.9 — see [`adoptLegacyKeys`] for how
 * those are carried over.
 */
export function chatKey(server: string, channelName: string): string {
  const key = historyKey(server);
  return key ? `${key}/${channelName}` : channelName;
}

// DM messages: "min-max" key -> messages
export const dmMessages = writable<Map<string, ChatMessage[]>>(new Map());

// Which DM is currently open (null = showing channel chat), per server
export const activeDmUserId = scoped<number | null>(() => null);
export const activeDmUsername = scoped<string>(() => "");

/**
 * The text channel whose chat is on screen, or null for the voice channel's.
 *
 * The chat pane follows this rather than the channel you stand in, which is
 * what lets you read #general while sitting in a voice room — and what keeps
 * joining a voice room from yanking the pane away from what you were reading.
 */
export const activeTextChannelId = scoped<number | null>(() => null);

/** Text channels we are subscribed to, as the server confirmed them. */
export const joinedTextChannelIds = scoped<Set<number>>(() => new Set());

// List of DM conversations for the sidebar, keyed by that server's user ids
export const dmConversations = scoped<DmConversation[]>(() => []);

/** The direct conversations both sidebars list on the server on screen:
 *  newest first, closed ones and those with someone blocked left out (dm-rules.ts
 *  `listRows`). */
export const dmList = derived(
  [dmConversations, dmMessages, clearedBefore, activeDmUserId, activeDmUsername, serverAddress, blocked, historyScopes],
  ([$rows, $dms, $marks, $id, $name, $server, $blocked]) =>
    listRows($rows, $dms, historyKey($server), $marks, $id === null ? null : $name, (row) => isBlocked($blocked, row, false)),
);

/**
 * Unread message counts, chat key -> count.
 *
 * Keyed like the messages themselves, and for the same reason: two servers'
 * `#general` are two rooms. A server's `auto_join` puts everybody into a
 * channel of that name on connect, so with a bare name one server's unread
 * count sits on another's row, and the server rail — which sums this — badges
 * a server the user is not even on.
 *
 * Read it through [`channelUnread`] rather than by hand.
 */
export const unreadPerChannel = writable<Map<string, number>>(new Map());

/**
 * Chat keys with something new and no count: a dot on the row. It costs one write per channel
 * however many posts arrive, in a server where every channel is followed.
 */
export const unseenChannels = writable<ReadonlySet<string>>(new Set());

/** One channel row's unread count, in whichever sidebar is drawing the row. */
export function channelUnread(
  unread: Map<string, number>,
  server: string,
  channelName: string,
): number {
  // The map is passed in rather than read here so that the row re-renders when
  // it changes: the caller's `$unreadPerChannel` is the subscription.
  return unread.get(chatKey(server, channelName)) ?? 0;
}

// Encrypted chat history state
export const chatUnlocked = writable<boolean>(false);

export interface ChatHistoryStatus {
  path_configured: boolean;
  current_path: string;
  file_exists: boolean;
  /** "newer" and "unreadable" are files this version must neither open nor replace. */
  file_state: "none" | "ours" | "newer" | "unreadable";
}

export const chatHistoryStatus = writable<ChatHistoryStatus | null>(null);

/**
 * The key a conversation with one person is filed under.
 *
 * By their name and by the server, like everything else that is kept: it used
 * to be the two user ids, and a user id is a counter handed out afresh on
 * every connection and reused as people come and go. Yesterday's conversation
 * with one person was therefore shown as today's with whoever holds that pair
 * of numbers now — on any server. Names are not proof of who somebody is
 * either, but they are what the user reads, and a server keeps them unique
 * while people are on it.
 */
export function dmKey(server: string, peerName: string): string {
  return chatKey(server, peerName);
}

/**
 * Who each user id we opened a conversation with is, per server. An echo of
 * our own message carries our name, not theirs, and comes back after the
 * screen may have moved to somebody else: this, not what is open by then,
 * says whose conversation it is. Ids are the connection's, so this goes
 * with it (`clearServerUnread`).
 */
export const openedIds = new Map<string, Map<number, string>>();

export function noteOpened(server: string, id: number, name: string): void {
  if (id <= 0 || !name) return;
  let ids = openedIds.get(server);
  if (!ids) openedIds.set(server, (ids = new Map()));
  ids.set(id, name);
}

/** What we call the person behind an id: what their conversation is filed
 *  under already, whom we opened it with, or the name we were given. */
export function peerName(server: string, peerId: number, fallback: string): string {
  return (
    get(dmConversations.peek(server)).find((c) => c.user_id === peerId)?.username ||
    openedIds.get(server)?.get(peerId) ||
    fallback
  );
}
