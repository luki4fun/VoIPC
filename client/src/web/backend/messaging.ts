// Chat for one connection: posts, direct messages, pokes and channel history, sent and
// received, on top of the keying in e2e.ts. messaging/ does the same on the desktop.

import { wasm, type MessageRefs, type Sealed } from "./wasm";
import { historyAskSealed } from "./types";
import { TOO_LARGE_REASON } from "../../lib/chat-rules";
import { gkPosts } from "./live";
import type { Session } from "./session";

const utf8 = new TextEncoder();
/** Lossy like String::from_utf8_lossy. */
const utf8Decoder = new TextDecoder();

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

export class Messaging {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  /** The members of a roster worth asking for recent chat: the ones who say
   *  they share it, ourselves excluded, and of those the few the shared
   *  picker chooses (channel_state.rs history_sources). */
  historySources(users: { user_id: number; shares_history?: boolean }[]): Uint32Array {
    const sharers = Uint32Array.from(
      users.filter((u) => u.user_id !== this.s.userId && u.shares_history).map((u) => u.user_id),
    );
    return wasm().pickHistorySources(sharers);
  }

  /** Recent channel chat for a newcomer, pairwise-encrypted (commands.rs send_channel_history).
   *  `sealed`: the ask came as a direct message, so the answer goes the same way. */
  sendChannelHistory(channelId: number, targetUserId: number, messages: unknown[], sealed: boolean): void {
    if (this.s.signal.livePinsOut()) throw new Error("the pins are not in yet");
    if (sealed) {
      this.s.sendRaw(this.s.signal.liveSealAnswer(channelId, targetUserId, JSON.stringify(messages)));
      return;
    }
    // The channel travels inside the ciphertext, not only on the envelope the
    // server writes (envelope.rs history_payload).
    const payload = wasm().historyPayload(channelId, JSON.stringify(messages));
    if (payload.length > wasm().maxRelayCiphertext()) throw new Error("history payload too large");
    const { ciphertext, message_type } = this.s.signal.encrypt(targetUserId, payload);
    this.s.sendControl({
      SendChannelHistory: { channel_id: channelId, target_user_id: targetUserId, ciphertext, message_type },
    });
  }

  onChannelHistoryReceived(
    channelId: number,
    fromUserId: number,
    fromUsername: string,
    ciphertext: Uint8Array,
    messageType: number,
  ): void {
    // A conversation from somebody the roster does not put in that channel
    // with us is not history, it is an injection: we would file it, show it
    // and hand it to the next newcomer as `shared`. No roster says who is in a
    // text channel: there it has to be somebody we asked, lately.
    const welcome = this.s.signal.isTextChannel(channelId)
      ? this.s.signal.liveAnswerWanted(channelId, fromUserId)
      : this.s.signal.sharesChannelWith(this.s.channelId, channelId, fromUserId);
    if (!welcome) {
      console.warn(`channel history from ${fromUserId} for channel ${channelId}: not a member, dropped`);
      return;
    }
    let messages: unknown[];
    try {
      const plaintext = this.s.e2e.decrypt(fromUserId, ciphertext, messageType);
      messages = JSON.parse(wasm().openHistoryPayload(channelId, plaintext));
    } catch (e) {
      console.warn(`channel history from ${fromUserId} rejected:`, e);
      return;
    }
    if (messageType === 1) this.s.e2e.markEstablished(fromUserId);
    this.s.emit("channel-history-received", {
      channel_id: channelId,
      from_user_id: fromUserId,
      from_username: fromUsername,
      messages,
    });
  }

  drainPendingDms(targetUserId: number): void {
    const waiting = this.s.e2e.takePending((t) => (t.kind === "direct" || t.kind === "poke") && t.targetUserId === targetUserId, [
      "dm-undelivered",
      { user_id: targetUserId },
    ]);
    for (const { target, id, content, ttlSecs, refs } of waiting) {
      try {
        if (target.kind === "poke") {
          this.sendPokeNow(targetUserId, content);
          continue;
        }
        const { ciphertext, message_type } = this.s.signal.encrypt(
          targetUserId,
          wasm().envelope(id, content, ttlSecs, refs),
        );
        this.s.sendControl({ SendEncryptedDirectMessage: { target_user_id: targetUserId, ciphertext, message_type } });
      } catch (e) {
        console.warn(`failed to encrypt queued DM to ${targetUserId}:`, e);
      }
    }
  }

  drainPendingChannelMessages(channelId: number): void {
    const pending = this.s.e2e.takePending((t) => t.kind === "channel" && t.channelId === channelId, [
      "channel-undelivered",
      { channel_id: channelId },
    ]);
    if (pending.length === 0) return;
    // Written before we had anybody to send them to, and somebody may have
    // left the channel in between — in which case our chain is stale and the
    // leaver can still read along it. Sending is what costs a rotation, and
    // this is a send (network.rs drain_pending_channel_messages).
    this.s.e2e.rotateSenderKeyIfStale(channelId);
    for (const { id, content, ttlSecs, refs } of pending) {
      try {
        const ciphertext = this.s.signal.groupEncrypt(
          this.s.userId,
          channelId,
          wasm().envelope(id, content, ttlSecs, refs),
        );
        this.sendChannelCiphertext(channelId, id, ciphertext);
      } catch (e) {
        console.warn(`failed to encrypt queued channel message for ${channelId}:`, e);
      }
    }
  }

  onEncryptedDirectMessage(
    fromUserId: number,
    fromUsername: string,
    toUserId: number,
    ciphertext: Uint8Array,
    messageType: number,
    timestamp: number,
    // The sender's account, as a roster row shows it (protocol 25; null before)
    fromAccount: number[] | null,
  ): void {
    // The server echoes our own DMs back; the sender emits locally and
    // decrypting our own ciphertext would corrupt the ratchet.
    if (fromUserId === this.s.userId) return;
    const event = {
      from_user_id: fromUserId,
      from_username: fromUsername,
      from_account: fromAccount,
      to_user_id: toUserId,
      timestamp,
      encrypted: true,
    };
    try {
      const plaintext = this.s.e2e.decrypt(fromUserId, ciphertext, messageType);
      if (messageType === 1) this.s.e2e.markEstablished(fromUserId);
      // A history hand-off, before anything could show it: no line, no toast, no copy,
      // and no window flashing at the person who was only asked.
      const sealed = wasm().openSealed(plaintext);
      if (sealed) {
        this.routeSealed(sealed, fromUserId, fromUsername);
        return;
      }
      this.s.account?.noteDirect(fromUserId);
      // A DM carries the same envelope a channel message does since 0.9.0;
      // anything else reads as the text itself.
      const { id, text, ttl_secs, reply_to, thread, file, fwd, event: done } = wasm().openEnvelope(plaintext);
      this.s.emit("direct-chat-message", { ...event, content: text, message_id: id, ttl_secs, reply_to, thread, file, fwd, event: done });
    } catch (e) {
      console.warn(`failed to decrypt direct message from ${fromUserId}:`, e);
      this.s.emit("direct-chat-message", {
        ...event,
        content: "[encrypted message — decryption failed]",
        decryption_failed: true,
      });
    }
  }

  /** A hand-off that came as a direct message, into what the relay-checked frames come to.
   *  An ask goes to the front end, whose one rule decides (`answersHandOff`); an answer is
   *  taken only from someone we asked. */
  private routeSealed(sealed: Sealed, fromUserId: number, fromUsername: string): void {
    if ("ask" in sealed) {
      this.s.emit("channel-history-requested", { channel_id: sealed.ask, from_user_id: fromUserId, sealed: true });
    } else if ("answer" in sealed && this.s.signal.liveAnswerWanted(sealed.answer, fromUserId)) {
      this.s.emit("channel-history-received", {
        channel_id: sealed.answer,
        from_user_id: fromUserId,
        from_username: fromUsername,
        messages: sealed.messages,
      });
    }
  }

  onEncryptedChannelMessage(
    channelId: number,
    userId: number,
    username: string,
    ciphertext: Uint8Array,
    timestamp: number,
  ): void {
    // Our own message, echoed back: the local copy was shown when it was sent,
    // and a second one only has our own sender chain to decrypt with.
    if (userId === this.s.userId) return;
    const event = { channel_id: channelId, user_id: userId, username, timestamp, encrypted: true };
    // A message for a channel we are not in has no business being shown, let
    // alone stored under that channel's name. The ciphertext is bound to its
    // channel too (group.rs decrypt_group_message); this is the cheap half.
    if (!this.s.signal.inChannel(this.s.channelId, channelId)) {
      console.warn(`dropped a message for channel ${channelId}, which we are not in`);
      return;
    }
    try {
      const plaintext = this.s.signal.groupDecrypt(userId, channelId, ciphertext);
      const { id, text, ttl_secs, reply_to, thread, file, fwd, event: done } = wasm().openEnvelope(plaintext);
      // What the sender says this message's life is; the store takes the
      // shorter of it and the channel's own timer (expiryFor, chat-rules.ts).
      this.s.emit("channel-chat-message", { ...event, content: text, message_id: id, ttl_secs, reply_to, thread, file, fwd, event: done });
    } catch (e) {
      console.warn(`failed to decrypt channel message from ${userId}:`, e);
      this.s.emit("channel-chat-message", {
        ...event,
        content: "[encrypted message — decryption failed]",
        decryption_failed: true,
      });
    }
  }

  onPokeReceived(
    fromUserId: number,
    fromUsername: string,
    ciphertext: Uint8Array,
    messageType: number,
    fromAccount: number[] | null,
  ): void {
    let message = "";
    try {
      const plaintext = this.s.e2e.decrypt(fromUserId, ciphertext, messageType);
      if (messageType === 1) this.s.e2e.markEstablished(fromUserId);
      message = utf8Decoder.decode(plaintext);
    } catch (e) {
      console.warn(`failed to decrypt poke from ${fromUserId}:`, e);
    }
    this.s.emit("poke-received", {
      from_user_id: fromUserId,
      from_username: fromUsername,
      from_account: fromAccount,
      message,
    });
    // Also inject the poke as a DM so it appears in chat history
    if (message !== "") {
      this.s.emit("direct-chat-message", {
        from_user_id: fromUserId,
        from_username: fromUsername,
        from_account: fromAccount,
        to_user_id: this.s.userId,
        content: `[Poke] ${message}`,
        timestamp: Date.now(),
      });
    }
  }

  private sendPokeNow(targetUserId: number, message: string): void {
    const { ciphertext, message_type } = this.s.signal.encrypt(targetUserId, utf8.encode(message));
    this.s.sendControl({ SendPoke: { target_user_id: targetUserId, ciphertext, message_type } });
  }

  /** Poke: pairwise-encrypted. Nothing opened a session with them yet, and one kept from
   *  before is a key's alone: it waits, as a direct message does, for one both ends hold. */
  sendPoke(targetUserId: number, message: string): void {
    if (this.s.e2e.establishedSessions.has(targetUserId)) {
      try {
        this.sendPokeNow(targetUserId, message);
      } catch (e) {
        throw new Error(`poke encryption failed: ${errorText(e)}`);
      }
    } else {
      this.s.e2e.pendingMessages.push({ target: { kind: "poke", targetUserId }, id: "", content: message, queuedAt: Date.now() });
      this.s.e2e.requestPrekeyBundlesForUsers([{ user_id: targetUserId }]);
    }
    // Emit the poke as a local DM for the sender's chat history
    if (message !== "") {
      this.s.emit("direct-chat-message", {
        from_user_id: this.s.userId,
        from_username: this.s.username,
        to_user_id: targetUserId,
        content: `[Poke] ${message}`,
        timestamp: Date.now(),
      });
    }
  }

  /** A direct message for an account that is away (hex id): kept in the
   *  stored log only, which is the one way it reaches them. Returns its id. */
  sendKeptDm(accountHex: string, content: string, ttlSecs?: number, refs?: MessageRefs): string {
    if (!this.s.account) throw new Error("Not signed in to an account on that server");
    const messageId = wasm().newMessageId();
    // A report kept for this one message: the dialog asked. Anything else needs
    // cloud copies on.
    const once = !!refs?.fwd?.report;
    this.s.account.keptDm(this.s, accountHex, wasm().envelope(messageId, content, ttlSecs, refs), ttlSecs, once);
    return messageId;
  }

  /** Sender-key encrypted channel message; queued until a sender key was distributed. */
  sendChannelMessage(content: string, channelId = this.s.channelId, ttlSecs?: number, refs?: MessageRefs): void {
    if (channelId === 0) throw new Error("Chat is not available in the lobby");
    // Under the group key a text channel's posts and a voice room's chat both go through it
    const text = this.s.roster.isTextChannel(channelId);
    const gk = gkPosts(this.s.gk.path) && (text || channelId === this.s.channelId);

    // The id travels inside the ciphertext, so our own echo and every
    // receiver's copy file the message under the same one.
    const messageId = wasm().newMessageId();
    const envelope = wasm().envelope(messageId, content, ttlSecs, refs);
    const event = {
      channel_id: channelId,
      user_id: this.s.userId,
      username: this.s.username,
      content,
      timestamp: Date.now(),
      message_id: messageId,
      ttl_secs: ttlSecs ?? null,
      reply_to: refs?.replyTo ?? null,
      thread: refs?.thread ?? null,
      file: refs?.file ?? null,
      fwd: refs?.fwd ?? null,
      event: refs?.event ?? null,
    };
    // One the relay would refuse as too large, sealed as it goes (a forward of a long message,
    // say: the composer counts only what is typed), goes nowhere, kept copy and all, and its
    // row says so: the relay's refusal would name no message (`postFits`, the group key's rule)
    if (!wasm().postFits(envelope.length, gk)) {
      // An edit, a reaction: no row of its own to mark, and none done
      if (refs?.event) throw new Error(TOO_LARGE_REASON);
      this.s.emit("channel-chat-message", { ...event, encrypted: true, not_sent: TOO_LARGE_REASON });
      return;
    }
    if (!gk) this.s.e2e.rotateSenderKeyIfStale(channelId);
    // A channel with a log keeps it for its members too (cloud copies on),
    // whether or not anybody is here to read it now. Under the group key a text channel's
    // copy goes once the post does, under its epoch; a voice room's log keeps its own path.
    const log = this.s.roster.channels.find((c) => c.channel_id === channelId)?.log;
    if (log && !(gk && text)) this.s.account?.outgoingChannel(this.s, log, envelope, ttlSecs);
    // Shown as sent: what the group key cannot send it says (`gk-state`, `gk-post-dropped`)
    if (gk) {
      this.s.gk.run(() => this.s.signal.gkPost(channelId, messageId, envelope, text ? (log ?? "") : "", ttlSecs ?? null));
      this.s.emit("channel-chat-message", { ...event, encrypted: true });
      return;
    }
    // In a text channel the keys follow the post (`ChannelKeying::live_post`). Our own row
    // shows it as sent: the check and the keys are the app's to do, and
    // `channel-undelivered` says so if they cannot be.
    if (text) {
      this.s.live.run(this.s.signal.livePost(channelId, envelope));
      this.s.emit("channel-chat-message", { ...event, encrypted: true });
      return;
    }
    let ciphertext: Uint8Array | null = null;
    if (this.s.signal.anyoneHoldsOurKey(channelId)) {
      try {
        ciphertext = this.s.signal.groupEncrypt(this.s.userId, channelId, envelope);
      } catch (e) {
        console.info("group encryption not ready, queueing message:", e);
      }
    }
    if (ciphertext) {
      // The server excludes us from the encrypted broadcast: show it locally
      this.s.emit("channel-chat-message", { ...event, encrypted: true });
      this.sendChannelCiphertext(channelId, messageId, ciphertext);
    } else {
      // Sent once sender key distribution completes; shown immediately as pending
      this.s.e2e.pendingMessages.push({ target: { kind: "channel", channelId }, id: messageId, content, ttlSecs, refs, queuedAt: Date.now() });
      this.s.emit("channel-chat-message", { ...event, pending: true });
    }
  }

  /**
   * A voice room's post on the old path (the key off), sealed: sent, unless the relay would
   * refuse it as too large. Then its row, shown already, is marked not sent: the relay's
   * refusal would name no message (network.rs `drain_pending_channel_messages`).
   */
  private sendChannelCiphertext(channelId: number, messageId: string, ciphertext: Uint8Array): void {
    if (ciphertext.length > wasm().maxPostSealed()) {
      this.s.emit("channel-not-sent", { channel_id: channelId, message_id: messageId, reason: TOO_LARGE_REASON });
      return;
    }
    this.s.sendControl({ SendEncryptedChannelMessage: { channel_id: channelId, ciphertext } });
  }

  /**
   * Ask named members for a channel's recent chat (commands.rs
   * request_channel_history): the user asking again, after clearing a channel
   * by accident or because somebody who was away is here now. Who was asked.
   */
  requestChannelHistory(channelId: number, targetUserIds: number[]): number[] {
    if (this.s.roster.channels.find((c) => c.channel_id === channelId)?.anonymous) throw new Error("an anonymous channel shares no history");
    const asked = this.askHistory(channelId, targetUserIds);
    if (asked.length === 0) throw new Error("nobody here can share that history yet");
    return asked;
  }

  /** Ask a few of `targetUserIds` for a channel's recent chat. Who was asked. */
  askHistory(channelId: number, targetUserIds: number[]): number[] {
    const text = this.s.roster.isTextChannel(channelId);
    // Sealed: the relay sees "R wrote to S", not for which channel. It goes when a session
    // both ends hold is up, opened for it if need be. Under the new-member wait a direct
    // message is refused, so there the plain frames below ask whoever already has a session.
    if (historyAskSealed(text, this.s.gk.room(channelId), this.s.directHeld)) {
      const asked = this.s.signal.liveAskHistory(channelId, Uint32Array.from(targetUserIds));
      if (asked.length > 0) this.s.live.pump.wake();
      return [...asked];
    }
    // A pairwise session is all an answer needs — history travels over that,
    // not over the channel's group key, and asking for the group key here
    // would block the one repair a member has when keying went wrong.
    const reachable = Uint32Array.from(targetUserIds.filter((uid) => this.s.e2e.establishedSessions.has(uid)));
    const targets = wasm().pickHistorySources(reachable);
    for (const target_user_id of targets) {
      if (text) this.s.signal.liveNoteAsked(channelId, target_user_id);
      this.s.sendControl({ RequestChannelHistory: { channel_id: channelId, target_user_id } });
    }
    return [...targets];
  }

  /** Pairwise-encrypted DM; queued until the Signal session exists. */
  sendDirectMessage(targetUserId: number, content: string, ttlSecs?: number, refs?: MessageRefs): void {
    // The same envelope a channel message uses since 0.9.0: a DM had nowhere to
    // put a destruction timer while it was raw text, and this also gives it the
    // id it never had. `openEnvelope` reads plain text as text, so a peer that
    // sends the old shape still arrives.
    const messageId = wasm().newMessageId();
    // Between two accounts, and with cloud copies on, it is kept for them too.
    this.s.account?.outgoingDm(this.s, targetUserId, wasm().envelope(messageId, content, ttlSecs, refs), ttlSecs);
    let encrypted: { ciphertext: Uint8Array; message_type: number } | null = null;
    if (this.s.e2e.establishedSessions.has(targetUserId)) {
      try {
        encrypted = this.s.signal.encrypt(targetUserId, wasm().envelope(messageId, content, ttlSecs, refs));
      } catch (e) {
        console.info("pairwise encryption not ready, queueing DM:", e);
      }
    }
    const event = {
      from_user_id: this.s.userId,
      from_username: this.s.username,
      to_user_id: targetUserId,
      content,
      timestamp: Date.now(),
      message_id: messageId,
      ttl_secs: ttlSecs ?? null,
      reply_to: refs?.replyTo ?? null,
      thread: refs?.thread ?? null,
      file: refs?.file ?? null,
      fwd: refs?.fwd ?? null,
      event: refs?.event ?? null,
    };
    if (encrypted) {
      this.s.sendControl({
        SendEncryptedDirectMessage: {
          target_user_id: targetUserId,
          ciphertext: encrypted.ciphertext,
          message_type: encrypted.message_type,
        },
      });
      // The server echo cannot be decrypted by the sender (ratchet advanced): show it locally
      this.s.emit("direct-chat-message", { ...event, encrypted: true });
    } else {
      this.s.e2e.pendingMessages.push({ target: { kind: "direct", targetUserId }, id: messageId, content, ttlSecs, refs, queuedAt: Date.now() });
      this.s.emit("direct-chat-message", { ...event, pending: true });
      // Rosters only start one with people our rooms told us of
      this.s.e2e.requestPrekeyBundlesForUsers([{ user_id: targetUserId }]);
    }
  }

  handleDirectMessageUndelivered(b: Body): void {
    // About a hand-off: nobody wrote anything to anyone
    if (this.s.signal.liveUndeliveredWasSealed(b.target_user_id)) return;
    // Between two accounts with cloud copies on, it went into the stored log
    // as well (sendDirectMessage): they read it when they are back.
    this.s.emit("dm-undelivered", {
      user_id: b.target_user_id,
      kept: this.s.account?.keptFor(b.target_user_id) ?? false,
    });
  }
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
