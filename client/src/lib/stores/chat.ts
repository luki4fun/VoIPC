// The chat's operations: messages arriving, merged and filed, conversations opened and closed.
// The state is chat-state.ts; saving, unread, hides and clearing are its siblings.

import { get } from "svelte/store";
import {
  applyEvent,
  marked,
  MAX_MESSAGES,
  mergeHistory,
  newestTimestamp,
  placedByTime,
  readingAt,
  receivedText,
  sanitizeHistory,
  messageRefs,
  timeHeld,
  type EventIn,
} from "../chat-rules.js";
import { isBlocked } from "../block-rules.js";
import { archivedPeers, closeMarkKey, dmCountsUnread } from "../dm-rules.js";
import { blocked } from "./blocks.js";
import { previewChannelId, previewUsers } from "./channels.js";
import { serverAddress, userId } from "./connection.js";
import { historyKey, historyPrefix } from "./history-scope.js";
import type { ChatMessage } from "../types.js";
import {
  type DmConversation,
  channelMessages,
  clearedBefore,
  chatKey,
  dmMessages,
  activeDmUserId,
  activeDmUsername,
  activeTextChannelId,
  dmConversations,
  unreadPerChannel,
  unseenChannels,
  dmKey,
  noteOpened,
  peerName,
} from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";
import {
  noteReceived,
  receivedNow,
  bounded,
  held,
  MAX_HIDES_SEEN,
  hidesSeen,
  rehide,
  postsMarks,
} from "./chat-hides.js";
import {
  HOLD_MS,
  keptIn,
  forgetMark,
  unreadSince,
  newMessagesAt,
  noteUnread,
  markRead,
  mergedChat,
  readElsewhere,
} from "./chat-unread.js";
import { purged } from "./chat-purged.js";
import { chatOnScreen } from "./platform.js";
import { pageInFront } from "./page-shown.js";
import { moveDrafts } from "./chat-drafts.js";

/** The next id an archived conversation stands under: below the ones a
 *  stored-log row takes from its account (`fileStoredDm`), so never the same. */
let archivedId = -(2 ** 30);

/**
 * List the archive's conversations on `server` again. The list belongs to a
 * connection and starts empty, while the messages are kept: without this an
 * old conversation could only be read once its person wrote again. Each
 * stands under a made-up negative id until they are here (`attachDm`).
 *
 * Runs where a server's list is new (connecting, `claimLegacyKeys`) and where
 * the archive is (unlocking, `populateFromArchive`).
 */
export function seedArchivedDms(server: string): void {
  const key = historyKey(server);
  if (!key) return;
  const peers = archivedPeers(get(dmMessages), key);
  if (peers.length === 0) return;
  dmConversations.of(server).update((convos) => {
    const fresh = peers.filter((p) => !convos.some((c) => c.username === p.name));
    if (fresh.length === 0) return convos;
    return [
      ...convos,
      ...fresh.map((p) => ({ user_id: archivedId--, username: p.name, unread: 0, ...(p.account ? { account: p.account } : {}) })),
    ];
  });
}

/**
 * Their conversation stands under `id` now: the one by that name, and the open
 * one with it if it is that. Without the second, the conversation on screen
 * kept an id nobody had, counted its own messages as unread, and lost where
 * writing to them goes.
 */
export function attachDm(server: string, name: string, id: number): void {
  noteOpened(server, id, name);
  // Asked first: an update that changes nothing still wakes every list
  const row = get(dmConversations.peek(server)).find((x) => x.username === name);
  if (row && row.user_id !== id) {
    dmConversations.of(server).update((convos) => {
      const c = convos.find((x) => x.username === name);
      if (c) c.user_id = id;
      return [...convos];
    });
  }
  const active = get(activeDmUserId.peek(server));
  if (active !== null && active !== id && get(activeDmUsername.peek(server)) === name) activeDmUserId.of(server).set(id);
}

/**
 * The relay says nobody has `id` any more. Their conversation goes back to a
 * made-up id, as an archived one has: away until they are on a list we see,
 * and it attaches again (ChatPanel). Keeping the old id looked "live" and sent
 * every message after it into nothing.
 */
export function detachDm(server: string, id: number): void {
  const row = get(dmConversations.peek(server)).find((c) => c.user_id === id);
  if (!row) return;
  const name = row.username;
  noteOpened(server, id, name);
  const away = archivedId--;
  // Where writing to them goes now: the row may have seen only live messages
  const account = row.account ?? archivedPeers(get(dmMessages), historyKey(server)).find((p) => p.name === name)?.account;
  dmConversations.of(server).update((convos) => {
    const c = convos.find((x) => x.username === name);
    if (c) {
      c.user_id = away;
      if (account) c.account = account;
    }
    return [...convos];
  });
  if (get(activeDmUserId.peek(server)) === id) activeDmUserId.of(server).set(away);
}

/**
 * The row of a conversation with someone away, made if it is not there: what is
 * written to them is filed by the row's id (`dmKeyOf`), and with no row that would be
 * the open conversation's name, or "Unknown". Returns the id to write under.
 */
export function ensureAwayDm(server: string, name: string, account: string): number {
  const row = get(dmConversations.peek(server)).find((c) => c.username === name);
  const id = row?.user_id ?? archivedId--;
  if (row?.account !== account) {
    dmConversations.of(server).update((convos) => {
      const c = convos.find((x) => x.username === name);
      if (c) c.account = account;
      return c ? [...convos] : [...convos, { user_id: id, username: name, unread: 0, account }];
    });
  }
  return id;
}

/** Not-sent marks whose row had not come yet (a backend may say so before it shows the row):
 *  by conversation and message id, the writer's user id and why. A few, the oldest go first. */
const notSentEarly = new Map<string, { userId: number; reason: string }>();
const NOT_SENT_EARLY_MOST = 32;

/**
 * Our own post `id` in `channelName` never went (`channel-not-sent`): the relay would have
 * refused it, and its refusal would name no message. Its row, shown as sent, says so instead,
 * now or when it comes. Only a row of `userId`'s (ours): an id is the writer's to choose, and
 * someone else's row may carry the same one.
 */
export function markNotSent(server: string, channelName: string, id: string, userId: number, reason: string): void {
  const key = chatKey(server, channelName);
  if (setNotSent(channelMessages, key, (m) => m.id === id && m.user_id === userId, reason)) return;
  notSentEarly.set(`${key}\u0000${id}`, { userId, reason });
  while (notSentEarly.size > NOT_SENT_EARLY_MOST) notSentEarly.delete(notSentEarly.keys().next().value!);
}

/** As `markNotSent`, for a direct message of ours, whose row stands already. */
export function markDmNotSent(server: string, peerName: string, id: string, userId: number, reason: string): void {
  setNotSent(dmMessages, dmKey(server, peerName), (m) => m.id === id && m.user_id === userId, reason);
}

/** `reason` on the rows `which` names, or with none their mark taken off. Whether there was one. */
function setNotSent(chats: typeof channelMessages, key: string, which: (m: ChatMessage) => boolean, reason?: string): boolean {
  if (!get(chats).get(key)?.some(which)) return false;
  chats.update((map) => {
    map.set(
      key,
      map.get(key)!.map((m) => {
        if (!which(m)) return m;
        const { not_sent: _, ...sent } = m;
        return reason === undefined ? sent : { ...sent, not_sent: reason };
      }),
    );
    return new Map(map);
  });
  scheduleSave();
  return true;
}

/** Our own message, sent again under its id: the row marked not sent goes, the new one stands
 *  in its place. Only for ours: the id is the writer's to choose. */
function dropResent(server: string, chats: typeof channelMessages, key: string, msg: ChatMessage): void {
  if (!msg.id || msg.user_id !== get(userId.peek(server))) return;
  const resent = (m: ChatMessage) => m.id === msg.id && m.not_sent !== undefined;
  if (!get(chats).get(key)?.some(resent)) return;
  chats.update((map) => new Map(map).set(key, map.get(key)!.filter((m) => !resent(m))));
}

/** Returns whether it was new, and is there to be told of. `held`: it waited for its key,
 *  so it goes in at its own time, no further back than the wait, and not at the end. */
export function addChannelMessage(server: string, channelName: string, msg: ChatMessage, held_ = false): boolean {
  const key = chatKey(server, channelName);
  dropResent(server, channelMessages, key, msg);
  if (held(get(channelMessages).get(key), msg)) return false;
  msg = marked(bounded(msg), postsMarks.get(server));
  const early = msg.id === undefined ? undefined : notSentEarly.get(`${key}\u0000${msg.id}`);
  if (early && early.userId === msg.user_id) {
    notSentEarly.delete(`${key}\u0000${msg.id}`);
    msg = { ...msg, not_sent: early.reason };
  }
  noteReceived(server, msg);
  channelMessages.update((map) => {
    const existing = map.get(key) ?? [];
    const msgs = held_ ? placedByTime(existing, msg, Date.now() - HOLD_MS) : [...existing, msg];
    const most = keptIn(key, existing.length);
    if (msgs.length > most) {
      msgs.splice(0, msgs.length - most);
    }
    map.set(key, msgs);
    return new Map(map);
  });
  scheduleSave();
  return !rehide(key, msg.id) && !msg.hide?.ban;
}

/**
 * A quiet line above everything in a channel, once: what a read could not bring. Not a
 * message, and nothing to be told of.
 */
export function addChannelLineAtTop(server: string, channelName: string, content: string): void {
  const key = chatKey(server, channelName);
  channelMessages.update((map) => {
    const existing = map.get(key) ?? [];
    if (existing.some((m) => m.kind === "notice" && m.content === content)) return map;
    const line: ChatMessage = {
      user_id: 0,
      username: "",
      content,
      // Above the oldest, where a merge by time leaves it
      timestamp: (existing[0]?.timestamp ?? Date.now()) - 1,
      kind: "notice",
    };
    // The oldest makes way: `existing` runs oldest to newest, and the newest is what they read
    map.set(key, [line, ...existing.slice(Math.max(0, existing.length - (MAX_MESSAGES - 1)))]);
    return new Map(map);
  });
  scheduleSave();
}

/**
 * A message from a channel's stored log (`ChannelInfo.log`), merged the way
 * a member's history is — a copy of one already here is the same message, by
 * its writer's account and id — but not hearsay: its writer signed it. What
 * the user cleared stays cleared. Returns whether it was new, and is there to be
 * told of.
 */
export function fileStoredChannelMessage(server: string, channelName: string, msg: ChatMessage): boolean {
  if (msg.expires_at !== undefined && msg.expires_at <= Date.now()) return false;
  msg = marked(bounded(msg), postsMarks.get(server));
  const key = chatKey(server, channelName);
  if (purged(key, msg)) return false;
  const watermark = get(clearedBefore).get(key) ?? 0;
  let added = false;
  let changed = false;
  channelMessages.update((map) => {
    const existing = map.get(key) ?? [];
    const { messages, added: n } = mergeHistory(existing, [msg], "", watermark);
    // Not only when it is new: its writer's copy replaces a member's
    if (messages === existing) return map;
    changed = true;
    added = n > 0;
    map.set(key, messages.filter((x) => x.kind !== "history-marker").slice(-keptIn(key, existing.length)));
    return new Map(map);
  });
  if (changed) scheduleSave();
  return !rehide(key, msg.id) && added && !msg.hide?.ban;
}

/**
 * Merge channel history shared by a member.
 *
 * Several members may share the same channel — they hold different parts of it
 * — so this is a merge rather than a hand-over: see chat-rules.ts for how the
 * same message is recognised in two people's copies, and why what the user
 * deleted is not brought back.
 */
export function mergeChannelHistory(
  server: string,
  channelName: string,
  incoming: unknown[],
  sharedBy: string,
  // The channel's own destruction timer, as it is advertised right now. What a
  // sharer claims is clamped by it, and a message with no claim at all takes
  // it — see `expiryFor`.
  policyTtlSecs?: number | null,
) {
  const key = chatKey(server, channelName);
  const marks = postsMarks.get(server);
  const valid = sanitizeHistory(incoming, policyTtlSecs)
    .filter((m) => !purged(key, m))
    .map((m) => marked(m, marks));
  if (valid.length === 0) return;

  const watermark = get(clearedBefore).get(key) ?? 0;
  let added = 0;
  channelMessages.update((map) => {
    const result = mergeHistory(map.get(key) ?? [], valid, sharedBy, watermark);
    added = result.added;
    if (added === 0) return map;
    map.set(key, result.messages);
    return new Map(map);
  });
  if (added > 0) scheduleSave();
  for (const m of valid) rehide(key, m.id);
}

/**
 * An edit, delete, reaction, pin or hide, done to a message of a channel's chat
 * (`applyEvent` in chat-rules.ts has the rules). `mayPin`: its sender is one
 * of the channel's managers, by the roster's roles. `mayHide`: on which messages a
 * hide of theirs counts (`hideCheck`). Returns whether it changed anything.
 */
export function applyChannelEvent(
  server: string,
  channelName: string,
  ev: EventIn,
  mayPin: boolean,
  mayHide?: (m: ChatMessage) => boolean,
): boolean {
  const key = chatKey(server, channelName);
  if (ev.event.kind === "hide" && mayHide) {
    const seen = hidesSeen.get(key) ?? [];
    seen.push({ ev, may: mayHide });
    if (seen.length > MAX_HIDES_SEEN) seen.shift();
    hidesSeen.set(key, seen);
  }
  return applyTo(server, channelMessages, key, ev, mayPin, mayHide);
}

/** `applyChannelEvent` for a direct conversation, filed as `addDmMessage`
 *  files a message (`dmKeyOf`). There is nothing to pin in one. */
export function applyDmEvent(server: string, myId: number, fromId: number, fromName: string, toId: number, ev: EventIn): boolean {
  return applyTo(server, dmMessages, dmKeyOf(server, myId, fromId, fromName, toId), ev, false);
}

/** A stored log's event in a direct conversation, filed under the peer's name
 *  as `fileStoredDm` files its messages. */
export function applyStoredDmEvent(server: string, peerName: string, ev: EventIn): boolean {
  return applyTo(server, dmMessages, dmKey(server, peerName), ev, false);
}

function applyTo(
  server: string,
  store: typeof channelMessages,
  key: string,
  ev: EventIn,
  mayPin: boolean,
  mayHide?: (m: ChatMessage) => boolean,
): boolean {
  let changed = false;
  // An edit's new text is a message's text: cut where it arrives too
  const content = receivedText(ev.content);
  const current = (m: ChatMessage) => receivedNow(server, m);
  store.update((map) => {
    const list = map.get(key);
    if (!list) return map;
    const next = applyEvent(list, content === ev.content ? ev : { ...ev, content }, { mayPin, current, mayHide });
    if (next === list) return map;
    changed = true;
    return new Map(map).set(key, next);
  });
  if (changed) scheduleSave();
  return changed;
}

/** The key a direct message is filed under: the peer's name, which for our
 *  own echo is that server's open conversation, not the one on screen. */
function dmKeyOf(server: string, myId: number, fromId: number, fromName: string, toId: number): string {
  const isEcho = fromId === myId;
  const peerId = isEcho ? toId : fromId;
  const activeName = get(activeDmUsername.peek(server));
  // Our own echo carries our name, not theirs; theirs is what the
  // conversation is filed under.
  return dmKey(server, isEcho ? peerName(server, peerId, activeName || "Unknown") : fromName);
}

export function addDmMessage(
  server: string,
  myId: number,
  fromId: number,
  fromName: string,
  toId: number,
  msg: ChatMessage,
) {
  const isEcho = fromId === myId;
  const peerId = isEcho ? toId : fromId;
  // Their id now, whatever becomes of this copy: the stored log may have
  // brought it first, and our answer must not go to the id they had before.
  if (!isEcho) attachDm(server, fromName, fromId);
  // That server's open conversation, not the one on screen: an echo names its
  // peer by what is open where it was sent.
  const activeName = get(activeDmUsername.peek(server));
  const activeId = get(activeDmUserId.peek(server));
  // Read only if it is on screen: a conversation left open on a server the
  // user has since switched away from is not being looked at, and its unread
  // count is the only thing that puts a badge on that server's rail icon.
  // Nor is one the call hides (`chatOnScreen`), nor one in a window they are not looking at.
  const onScreen =
    server === get(serverAddress) && get(chatOnScreen) && get(pageInFront) && (activeId === peerId || (!isEcho && activeId !== null && activeName === fromName));
  const key = dmKeyOf(server, myId, fromId, fromName, toId);
  dropResent(server, dmMessages, key, msg);
  if (held(get(dmMessages).get(key), msg)) return;
  msg = bounded(msg);
  noteReceived(server, msg);

  dmMessages.update((map) => {
    const existing = map.get(key) ?? [];
    const msgs = [...existing, msg];
    if (msgs.length > MAX_MESSAGES) {
      msgs.splice(0, msgs.length - MAX_MESSAGES);
    }
    map.set(key, msgs);
    return new Map(map);
  });
  scheduleSave();

  // Update DM conversations list
  let moved: number | undefined;
  dmConversations.of(server).update((convos) => {
    // A conversation filed under the same name becomes theirs: one from the
    // stored log or the archive, before its peer was here (a made-up negative
    // id), or one from before they reconnected under a new id (H5-07). Names
    // carry their tag, so a name is one person on a server, and one row.
    // The name it is filed under (`dmKeyOf`); for our echo, whom we opened it with
    const name = isEcho ? peerName(server, peerId, activeName || "Unknown") : fromName;
    const existing = convos.find((c) => c.user_id === peerId) ?? convos.find((c) => c.username === name);
    // Not for our notice: it is about an id that is gone, and the row may have
    // moved on to the one they have now.
    const notice = msg.kind === "notice";
    const fromBlocked = isBlocked(get(blocked.peek(server)), { account: msg.account, username: fromName }, false);
    const counts = dmCountsUnread({ echo: isEcho, onScreen, notice, blocked: fromBlocked });
    if (existing && existing.user_id !== peerId && !notice) {
      moved = existing.user_id;
      existing.user_id = peerId;
    }
    if (existing) {
      // Only update peer name from incoming messages, not our own echo
      if (!isEcho) {
        existing.username = fromName;
      }
      if (counts) {
        existing.unread++;
        noteUnread(dmKey(server, existing.username), msg.timestamp);
      }
      return [...convos];
    } else {
      if (counts) noteUnread(dmKey(server, name), msg.timestamp);
      return [
        ...convos,
        {
          user_id: peerId,
          username: name,
          unread: counts ? 1 : 0,
        },
      ];
    }
  });
  // The open conversation goes with its row (`attachDm`)
  if (moved !== undefined && activeId === moved) activeDmUserId.of(server).set(peerId);
}

/**
 * A quiet line at the end of the conversation with `peerName`, where one is kept here: what has to
 * be seen before the next message to them, after its toast is long closed. Never a conversation of
 * its own, and each line once between two messages: a server that says it a thousand times would
 * push the messages themselves out. The name in any case, as an account's pins know it.
 */
export function noteInDm(server: string, peerName: string, content: string): void {
  const exact = dmKey(server, peerName);
  const all = get(dmMessages);
  const key = all.has(exact) ? exact : [...all.keys()].find((k) => k.toLowerCase() === exact.toLowerCase());
  const had = key === undefined ? undefined : all.get(key);
  if (key === undefined || !had?.length) return;
  for (let i = had.length - 1; i >= 0 && had[i].kind === "notice"; i--) if (had[i].content === content) return;
  const line: ChatMessage = { user_id: 0, username: "", content, timestamp: Date.now(), kind: "notice" };
  dmMessages.update((map) => new Map(map).set(key, [...had, line].slice(-MAX_MESSAGES)));
  scheduleSave();
}

/**
 * A message from a direct conversation's stored log (an account's, kept on the
 * relay while one of us was away), filed under the peer's name and merged the
 * way a member's history is: a copy of one already here — live, or fetched
 * on another occasion — is the same message, by its sender's account and id.
 * `"news"`: to this person, who did not have it and does not see it now. `"own"`: they wrote it on
 * another device, so they have read what stands before it.
 */
export function fileStoredDm(
  server: string,
  m: {
    peer_name: string;
    peer_account: string;
    from_me: boolean;
    message_id: string | null;
    content: string;
    timestamp: number;
    /** When the relay filed it: where it stands when read back (`relay_at`). */
    server_at?: number;
    reply_to?: string | null;
    thread?: string | null;
    file?: unknown;
    fwd?: unknown;
    /** An earlier page read it, and this one reads it back (log-memory.ts). */
    replay?: boolean;
  },
  own: { name: string; account: string },
  expires_at: number | undefined,
  peerUserId: number | undefined,
): "news" | "own" | null {
  // A name the relay did not give: filed under the account instead of lost,
  // since the read cursor has already moved past it.
  const peerName = m.peer_name || `account ${m.peer_account.slice(0, 8)}`;
  const key = dmKey(server, peerName);
  const msg: ChatMessage = {
    user_id: m.from_me ? get(userId.peek(server)) : (peerUserId ?? 0),
    username: m.from_me ? own.name : peerName,
    content: receivedText(m.content),
    timestamp: timeHeld(m.timestamp),
    id: m.message_id ?? undefined,
    account: m.from_me ? own.account : m.peer_account,
    expires_at,
    ...(typeof m.server_at === "number" ? { relay_at: m.server_at } : {}),
    ...messageRefs(m),
  };
  if (expires_at !== undefined && expires_at <= Date.now()) return null;
  if (purged(key, msg)) return null;
  // What the user cleared stays cleared, as in a channel (1.0 audit H2-06)
  const watermark = get(clearedBefore).get(key) ?? 0;
  let added = false;
  let changed = false;
  dmMessages.update((map) => {
    const existing = map.get(key) ?? [];
    const { messages, added: n } = mergeHistory(existing, [msg], "", watermark);
    // Not only when it is new: its writer's copy replaces a live one that
    // could not say whose it was
    if (messages === existing) return map;
    changed = true;
    added = n > 0;
    // The marker a member's hand-off draws is not wanted here: the log is the
    // conversation itself, not somebody's copy of it.
    map.set(key, messages.filter((x) => x.kind !== "history-marker").slice(-MAX_MESSAGES));
    return new Map(map);
  });
  // Never an older id: the roster it came from can be behind the row
  const rowId = get(dmConversations.peek(server)).find((c) => c.username === peerName)?.user_id ?? 0;
  if (peerUserId !== undefined && peerUserId > rowId) attachDm(server, peerName, peerUserId);
  if (changed) scheduleSave();
  const onScreen =
    server === get(serverAddress) && get(chatOnScreen) && get(pageInFront) && get(activeDmUserId.peek(server)) !== null && get(activeDmUsername.peek(server)) === peerName;
  const fromBlocked = isBlocked(get(blocked.peek(server)), { account: m.peer_account, username: peerName }, false);
  const news = added && !m.from_me && !m.replay && !onScreen && !fromBlocked;
  dmConversations.of(server).update((convos) => {
    const existing = convos.find((c) => c.username === peerName);
    if (existing) {
      // Even for a copy we hold: where writing to them goes once they are away
      if (existing.account === m.peer_account && !news) return convos;
      existing.account = m.peer_account;
      if (news) {
        existing.unread++;
        noteUnread(key, m.timestamp);
      }
      return [...convos];
    }
    if (!added) return convos;
    // Not here now: a negative id stands in until they are (addDmMessage).
    const id = peerUserId ?? -parseInt(m.peer_account.slice(0, 7), 16) - 1;
    if (news) noteUnread(key, m.timestamp);
    return [...convos, { user_id: id, username: peerName, unread: news ? 1 : 0, account: m.peer_account }];
  });
  if (added && m.from_me && !m.replay) {
    readElsewhere(server, "dm", peerName, readingAt(msg), own.account);
    return "own";
  }
  return news ? "news" : null;
}

/** The accounts whose names rows on this device for this server show (`headerAccount`). */
export function authorsHere(server: string): Set<string> {
  const prefix = historyPrefix(server);
  const authors = new Set<string>();
  for (const map of [get(channelMessages), get(dmMessages)]) {
    for (const [key, messages] of map) {
      if (!key.startsWith(prefix)) continue;
      for (const m of messages) if (m.account && m.kind !== "shared") authors.add(m.account);
    }
  }
  return authors;
}

/** Show a text channel's chat, or (null) the chat of the channel we stand in. */
export function openTextChannel(server: string, channelId: number | null) {
  activeTextChannelId.of(server).set(channelId);
  // A preview outranks this in `displayChannelId`, so asking for a channel has
  // to drop one that is up: looking at any channel you are not in otherwise
  // wedges the pane there, and every later click on a channel you *are* in
  // sets this and changes nothing on screen.
  //
  // Not for null, which means "back to where I stand" rather than "show me
  // this": it is passed when a channel disappears under the user, and a preview
  // up at that moment is what they are reading. The one place that wants both —
  // clicking the voice channel you are in — drops the preview itself.
  if (channelId !== null) {
    previewChannelId.of(server).set(null);
    previewUsers.of(server).set([]);
  }
  closeDm(server);
}

export function openDm(server: string, userId: number, username: string) {
  attachDm(server, username, userId);
  activeDmUserId.of(server).set(userId);
  activeDmUsername.of(server).set(username);
  // Opened on purpose (a row, search, a user's menu): a closed one is listed again
  forgetMark(closeMarkKey(dmKey(server, username)));

  // Clear unread for this conversation
  dmConversations.of(server).update((convos) => {
    const c = convos.find((x) => x.user_id === userId);
    if (c?.unread) markRead(dmKey(server, c.username));
    if (c) c.unread = 0;
    return [...convos];
  });
}

export function closeDm(server: string) {
  activeDmUserId.of(server).set(null);
  activeDmUsername.of(server).set("");
}

/**
 * What somebody just blocked had waiting is not unread any more: their row is off
 * the list, and the server's badge would go on counting it.
 */
export function quietBlockedDms(server: string): void {
  const list = get(blocked.peek(server));
  const quiet = (c: DmConversation) => c.unread > 0 && isBlocked(list, c, false);
  // Asked first: an update that changes nothing still wakes every list
  if (!get(dmConversations.peek(server)).some(quiet)) return;
  dmConversations.of(server).update((convos) => {
    for (const c of convos) {
      if (!quiet(c)) continue;
      c.unread = 0;
      unreadSince.delete(dmKey(server, c.username));
    }
    return [...convos];
  });
}

/**
 * Take a conversation off the list, keeping every message: it comes back when
 * something newer is written there, or when it is opened again. The mark is
 * kept with the deletion watermarks, in the encrypted archive, so it goes
 * where the conversation goes. At least its newest message's time, so a
 * sender's clock ahead of ours does not bring it straight back.
 */
export function closeDmRow(server: string, name: string): void {
  const key = dmKey(server, name);
  const at = Math.max(Date.now(), newestTimestamp(get(dmMessages).get(key) ?? []));
  clearedBefore.update((marks) => new Map(marks).set(closeMarkKey(key), at));
  unreadSince.delete(key);
  dmConversations.of(server).update((convos) => {
    const c = convos.find((x) => x.username === name);
    if (!c?.unread) return convos;
    c.unread = 0;
    return [...convos];
  });
  if (get(activeDmUserId.peek(server)) !== null && get(activeDmUsername.peek(server)) === name) closeDm(server);
  scheduleSave();
}

/** A channel has a new name: what is filed under the old one moves. */
export function renameChannelChat(server: string, from: string, to: string) {
  const [old, next] = [chatKey(server, from), chatKey(server, to)];
  // Onto a name this device still holds a chat for (a channel deleted, its chat kept on
  // purpose) the two go together, as with a channel made again under that name: the moved
  // one written over it lost it for good, and its deletion marks with it (W2-12)
  const move = <T>(map: Map<string, T>, both?: (kept: T, moved: T) => T) => {
    if (!map.has(old)) return map;
    const out = new Map(map);
    const [kept, moved] = [out.get(next), out.get(old) as T];
    out.set(next, kept !== undefined && both ? both(kept, moved) : moved);
    out.delete(old);
    return out;
  };
  channelMessages.update((map) => move(map, mergedChat));
  moveDrafts(server, from, to);
  unreadPerChannel.update((map) => move(map, (a, b) => a + b));
  unseenChannels.update((set) => {
    if (!set.has(old)) return set;
    const moved = new Set(set);
    moved.delete(old);
    return moved.add(next);
  });
  const hides = hidesSeen.get(old);
  if (hides) {
    hidesSeen.set(next, hides);
    hidesSeen.delete(old);
  }
  // With what its writers deleted, kept beside it: without those their messages
  // would be taken back from a member's copy
  clearedBefore.update((map) => {
    const out = move(map, Math.max);
    const marks = `${old}\u0001`;
    const moved = new Map(out);
    for (const [k, v] of out) {
      if (k.startsWith(marks)) {
        moved.delete(k);
        const to = `${next}\u0001${k.slice(marks.length)}`;
        moved.set(to, Math.max(v, moved.get(to) ?? 0));
      }
    }
    return moved;
  });
  newMessagesAt.update(move);
  scheduleSave();
  const since = unreadSince.get(old);
  if (since !== undefined) {
    unreadSince.set(next, since);
    unreadSince.delete(old);
  }
}
