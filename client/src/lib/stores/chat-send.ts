// Sending a message: what this device writes into a channel or a direct conversation, as it goes
// to the backend (the destruction timer, emote tokens, a forward's label, the away path). The
// composer and the forward and report dialogs call it; what is on screen stays theirs.

import { invoke } from "@tauri-apps/api/core";
import { channels } from "./channels.js";
import { userId } from "./connection.js";
import { addNotification } from "./notifications.js";
import { get } from "svelte/store";
import { account, accountHex } from "./account.js";
import { emoteSets, noteEmotes } from "./emotes.js";
import { EMOTE_TOKEN, tokenize, tokensFor } from "../emote-rules.js";
import { emoteTokenHex } from "../relay-rules.js";
import { olderRelay } from "./relay.js";
import { expiryFor, messageRefs } from "../chat-rules.js";
import type { ChatEvent, ChatMessage, FileConv, FileRef, Forwarded } from "../types.js";
import { fetchFile } from "../files.js";
import { addDmMessage, applyDmEvent, attachDm } from "./chat.js";
import { noteOutgoing } from "./chat-outgoing.js";
import { channelMessageTtl, dmMessageTtl, notePost, unhurriedOn } from "./channel-ui.js";

/** Where a message goes: a direct conversation (by user id, or by account while they are away) or a channel. */
export type Target =
  | { server: string; dm: { peer: number; name: string; away?: string } }
  | { server: string; channelId: number };

/**
 * The conversation a file is posted in and fetched from, as the relay names
 * it: a channel by id; a direct one by the other's user id, the one its
 * words go to (a slot of this server run: a reconnect forgets it, see
 * `resetServer`), else by their account while they are away; null where
 * neither names them. Not `users`: that is our voice room, and the other
 * may well be talking elsewhere.
 */
export function fileConvOf(t: Target): FileConv | null {
  if (!("dm" in t)) return t.channelId ? { channel: t.channelId } : null;
  if (t.dm.peer > 0) return { direct: t.dm.peer };
  return t.dm.away ? { account: t.dm.away } : null;
}

/** What is left of a message's timer, in whole seconds; undefined with none. */
export function timeLeft(m: ChatMessage): number | undefined {
  return m.expires_at === undefined ? undefined : Math.floor((m.expires_at - Date.now()) / 1000);
}

/** The most seconds a copy of `m` may live (undefined: no limit); null, and told, once its timer
 *  has run out. */
function timeToCopy(m: ChatMessage): number | undefined | null {
  const left = timeLeft(m);
  if (left === undefined || left >= 1) return left;
  addNotification("That message's timer has run out", "warning");
  return null;
}

/** Send to `t`; false (and a notice) where it did not go. `more`: a
 *  forwarded message's label, or the event it is instead of a message;
 *  `ttlCap`, the most seconds it may live, whatever the conversation says; `id`, the one it
 *  had when it did not go (`sendAgain`); `onSlowPost`, told the moment slow mode counts the
 *  post (the composer's countdown starts then). */
export async function sendTo(
  t: Target,
  content: string,
  replyTo: string | null,
  thread: string | null,
  file?: FileRef,
  more: { fwd?: Forwarded; event?: ChatEvent; ttlCap?: number; id?: string; onSlowPost?: () => void } = {},
): Promise<boolean> {
  const { fwd, event, ttlCap, id: messageId, onSlowPost } = more;
  const capped = (ttl: number) => (ttlCap === undefined ? ttl || null : Math.min(ttl || Infinity, ttlCap));
  const server = t.server;
  // `:name:` of a server emote goes as its token (emote-rules.ts), as long
  // as the relay's readers read it
  const hex = emoteTokenHex(get(olderRelay.peek(server))?.protocol ?? null);
  content = tokensFor(tokenize(content, get(emoteSets.peek(server)).emotes), hex);
  noteEmotes(server, [...content.matchAll(EMOTE_TOKEN)].map((m) => m[1]));
  try {
    // The destruction timer this conversation carries, stamped inside the
    // ciphertext so every copy of the message dies at the same moment: the
    // channel's own, or for a direct message the one this user set for that
    // person. Zero is no timer, which the backend reads as none.
    if ("dm" in t) {
      // Their row stands under the id this goes to, so our echo is filed there
      if (t.dm.peer > 0) attachDm(server, t.dm.name, t.dm.peer);
      const ttlSecs = capped(dmMessageTtl(server, t.dm.name));
      if (t.dm.away) {
        // They are away: the server's copy is the one way it reaches them,
        // and this is our own copy of it.
        const id = await invoke<string>("send_kept_dm", { server, account: t.dm.away, content, ttlSecs, replyTo, thread, file, fwd, event, messageId });
        const own = get(account.peek(server));
        const myId = get(userId.peek(server));
        const now = Date.now();
        const by = { user_id: myId, username: own?.name ?? "", account: own ? accountHex(own.info.id) : undefined };
        noteOutgoing(server, { dm: t.dm.name, peer: t.dm.peer }, event ? undefined : id, false);
        if (event) {
          applyDmEvent(server, myId, myId, by.username, t.dm.peer, { event, by, at: now, content });
          return true;
        }
        addDmMessage(server, myId, myId, own?.name ?? "", t.dm.peer, {
          user_id: myId,
          username: own?.name ?? "",
          content,
          timestamp: now,
          id,
          account: own ? accountHex(own.info.id) : undefined,
          expires_at: expiryFor(now, ttlSecs, ttlSecs),
          ...messageRefs({ reply_to: replyTo, thread, file, fwd }),
        });
      } else {
        await invoke("send_direct_message", { server, targetUserId: t.dm.peer, content, ttlSecs, replyTo, thread, file, fwd, event, messageId });
      }
    } else {
      const channelId = t.channelId;
      // The countdown of the channel written in, which a forward may not
      // be the one on screen
      const slow = get(channels.peek(server)).find((c) => c.channel_id === channelId)?.slow_mode_secs ?? 0;
      if (slow > 0 && !unhurriedOn(server)) {
        notePost(server, channelId);
        onSlowPost?.();
      }
      await invoke("send_channel_message", {
        server,
        content,
        channelId,
        ttlSecs: capped(channelMessageTtl(server, channelId)),
        replyTo,
        thread,
        file,
        fwd,
        event,
        messageId,
      });
    }
  } catch (e) {
    console.error("Failed to send message:", e);
    addNotification(`Failed to send message: ${e}`, "error");
    return false;
  }
  return true;
}

/**
 * Our message `m` in `t`, which did not go (`not_sent`), once more and under its own id: whoever
 * got it after all shows it once. Its new row takes this one's place (chat.ts `dropResent`), and
 * where it does not go this one stands. It dies no later than it would have, whatever timer the
 * conversation has now. `from`: where its file, if it has one, is fetched from.
 */
export async function sendAgain(t: Target, m: ChatMessage, from: FileConv | null, onSlowPost?: () => void): Promise<boolean> {
  // Pressed twice: once
  if (!m.id || goingAgain.has(m.id)) return false;
  const ttlCap = timeToCopy(m);
  if (ttlCap === null) return false;
  goingAgain.add(m.id);
  try {
    if (m.file && !(await postFile({ file: m.file, from, server: t.server }, t, "send"))) return false;
    return await sendTo(t, m.content, m.reply_to ?? null, m.thread ?? null, m.file, { fwd: m.fwd, id: m.id, ttlCap, onSlowPost });
  } finally {
    goingAgain.delete(m.id);
  }
}
const goingAgain = new Set<string>();

/** Post a file this device has or can fetch into `t` as it is, the same blob and key; false, and
 *  told, where that fails. */
async function postFile(f: { file: FileRef; from: FileConv | null; server: string }, t: Target, verb: "send" | "forward"): Promise<boolean> {
  try {
    const to = fileConvOf(t);
    if (!to) throw new Error("files cannot be sent to them now");
    if (f.from) await fetchFile(f.server, f.from, f.file);
    await invoke("forward_file", { server: t.server, conv: to, hash: f.file.hash });
    return true;
  } catch (e) {
    addNotification(`Could not ${verb} the file: ${e}`, "error");
    return false;
  }
}

/**
 * `f`'s message as a new one of ours in `t`, under the label `fwd`. Its file goes as
 * it is: the same blob and key, posted there too (`forward_file`), after loading it
 * here if it is not. A failed file stops it unless `textAnyway`, when the words still
 * go. A copy only ever dies sooner: no later than the message it copies, whatever
 * timer its new conversation has. `onSlowPost` as for `sendTo`.
 */
export async function copyTo(
  f: { m: ChatMessage; from: FileConv | null; server: string },
  t: Target,
  fwd: Forwarded,
  textAnyway: boolean,
  onSlowPost?: () => void,
): Promise<boolean> {
  const { m } = f;
  const ttlCap = timeToCopy(m);
  if (ttlCap === null) return false;
  let file = m.file;
  if (file && !(await postFile({ file, from: f.from, server: f.server }, t, "forward"))) {
    if (!textAnyway) return false;
    file = undefined;
  }
  return sendTo(t, m.content, null, null, file, { fwd, ttlCap, onSlowPost });
}
