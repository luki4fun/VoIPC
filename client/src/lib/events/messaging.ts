// Posts, direct messages, pokes and history hand-offs arriving from the backend.

import type { Event } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { userId } from "../stores/connection.js";
import { groupStyles, channels, channelNameById } from "../stores/channels.js";
import { users } from "../stores/users.js";
import { account, accountHex, ownAccount } from "../stores/account.js";
import { blocked } from "../stores/blocks.js";
import { isBlocked } from "../block-rules.js";
import { pendingPokes, createPoke, addPoke } from "../stores/pokes.js";
import {
  addChannelMessage,
  markNotSent,
  addChannelLineAtTop,
  addDmMessage,
  detachDm,
  applyChannelEvent,
  applyDmEvent,
  fileStoredChannelMessage,
  mergeChannelHistory,
} from "../stores/chat.js";
import { answered, cameLive, noteAwayNews } from "../stores/away-news.js";
import { noteOutgoing } from "../stores/chat-outgoing.js";
import { gkChannels } from "../stores/gk.js";
import { postWaits } from "../gk-rules.js";
import { peerName, activeDmUsername, chatKey, channelMessages } from "../stores/chat-state.js";
import { receivedNow } from "../stores/chat-hides.js";
import { incrementChannelUnread, noteChannelUnseen, readElsewhere } from "../stores/chat-unread.js";
import { fromServer } from "../connect.js";
import { currentRosterOf, forgetUser, rosterAccount, textSeats, ownDisplayName } from "../stores/rosters.js";
import { UNOPENED_LINE, clampedLine } from "../history-rules.js";
import { handOffAnswered } from "../stores/handoff.js";
import { clearRing, moveRead, noteLastPost, ringForPost } from "../stores/marks.js";
import {
  channelMessageTtl,
  dmMessageTtl,
  hideCheck,
  managesChannel,
  channelNotify,
  type PostFlags,
} from "../stores/channel-ui.js";
import { arrival } from "../notify-rules.js";
import { callsOn, powerTokens, tokensForMe } from "../mention-rules.js";
import { myBadges } from "../stores/powers.js";
import { writerTag } from "../profile-rules.js";
import { askProfile } from "../stores/profiles.js";
import { chatEvent, expiryFor, messageRefs, notificationBody, receivedText } from "../chat-rules.js";
import { playDirectMessageSound, playChannelMessageSound, playPokeSound } from "../sounds.js";
import { shortName } from "../username.js";
import { findTarget, isOwn } from "../thread-rules.js";
import { type HandOffAskEvent, answerHandOff } from "../stores/handoff-answer.js";
import { notifyUnfocused } from "../desktop-notify.js";
import { sayNew } from "../stores/spoken-lines.js";
import {
  arrivedWithPower,
  blockedSender,
  channelOnScreen,
  mentionsUs,
  noteArrival,
  viewingChannel,
  viewingDm,
} from "../stores/chat-arrival.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const messagingListeners = {
  // ── Channel history hand-off (E2E, member → newcomer) ──
  "channel-history-requested": (server: string, data: HandOffAskEvent) => answerHandOff(server, data, true),
  "channel-history-received": (server: string, data: {
    channel_id: number;
    from_user_id: number;
    from_username: string;
    messages: unknown[];
  }) => {
    const chName = channelNameById(server, data.channel_id);
    handOffAnswered(server, data.channel_id);
    // Not from someone blocked. Read and dropped here: the sharer never knows
    const anonymous = !!get(channels.peek(server)).find((c) => c.channel_id === data.channel_id)?.anonymous;
    if (!anonymous && blockedSender(server, data.from_user_id, data.from_username)) return;
    // Something was read: the ring's work is done
    if (data.messages.length > 0) clearRing(server, data.channel_id);
    if (chName) {
      mergeChannelHistory(
        server,
        chName,
        data.messages,
        shortName(data.from_username),
        // What the channel says now. A sharer's claim is clamped by it,
        // and a message arriving with no claim at all takes it — which is
        // what stops somebody keeping a message alive by dropping the
        // field on the way through.
        channelMessageTtl(server, data.channel_id),
      );
    }
  },
  // Marks for channels followed quietly
  "channel-marks": (server: string, data: { marks: { channel_id: number; last_post_ms: number }[] }) => {
    textSeats.of(server).update((had) => {
      const next = new Map(had);
      for (const m of data.marks) {
        const seat = next.get(m.channel_id);
        if (seat) next.set(m.channel_id, { ...seat, lastPost: m.last_post_ms });
      }
      return next;
    });
    for (const m of data.marks) if (!channelOnScreen(server, m.channel_id)) noteLastPost(server, m.channel_id, m.last_post_ms);
  },
  // A post that will never open here: all a row can honestly say is that someone wrote
  "channel-ring": (server: string, data: { channel_id: number; timestamp: number }) => {
    ringForPost(server, data.channel_id, data.timestamp);
  },
  // Poke events
  "poke-received": (server: string, data: { from_user_id: number; from_username: string; from_account?: number[] | null; message: string }) => {
    if (blockedSender(server, data.from_user_id, data.from_username, data.from_account)) return;
    const poke = createPoke(server, data.from_user_id, data.from_username, data.message);
    let fresh = false;
    pendingPokes.update((p) => {
      const added = addPoke(p, poke);
      fresh = added.fresh;
      return added.list;
    });
    // A sender poking again only refreshes their popup
    if (!fresh) return;
    playPokeSound();
    const from = { server, kind: "dm", name: data.from_username } as const;
    notifyUnfocused(`${fromServer(server)}Poke from ${shortName(data.from_username)}`, data.message || "", from);
  },
  // Chat events
  "channel-chat-message": (server: string, data: {
    channel_id: number;
    user_id: number;
    username: string;
    content: string;
    timestamp: number;
    message_id?: string | null;
    ttl_secs?: number | null;
    reply_to?: string | null;
    thread?: string | null;
    event?: unknown;
    decryption_failed?: boolean;
    /** Past here only on the live path: the post's own word, for want of a list. */
    account?: number[] | null;
    is_admin?: boolean;
    is_moderator?: boolean;
    /** It waited for its key. */
    held?: boolean;
    /** Our own post, which never went: why (the relay's words). */
    not_sent?: string;
    /** Our own, waiting for its keys on a relay without the group key. */
    pending?: boolean;
  }) => {
    const { channel_id, user_id: uid, username, timestamp, message_id } = data;
    // Cut where it arrives (D-7): what follows parses it, for a mention
    const content = receivedText(data.content);
    const chName = channelNameById(server, channel_id);
    if (chName) {
      // The moment this message is to be deleted, worked out once, here:
      // the shorter of what its sender put inside the ciphertext and what
      // the channel itself says now. Every copy of it — ours, the sender's,
      // and any archive it is shared into later — names the same instant.
      const expires_at = expiryFor(timestamp, data.ttl_secs, channelMessageTtl(server, channel_id));
      // Our own messages are echoed locally under the name we connected
      // with; in an anonymous channel that is not the name anyone else
      // sees, so use the one the channel knows us by.
      const self = get(userId.peek(server));
      const uname = uid === self ? ownDisplayName(server, username, channel_id) : username;
      if (uid === self && !data.not_sent) {
        const waits = !!data.pending || postWaits(get(gkChannels.peek(server)).get(channel_id));
        noteOutgoing(server, { channel: chName }, data.event != null ? undefined : (message_id ?? undefined), waits);
      }
      // Tagged with the writer's account, so the same message read from
      // the channel's stored log is recognised (sameMessage).
      const post: PostFlags | undefined =
        data.is_admin === undefined ? undefined : { user_id: uid, is_admin: data.is_admin, is_moderator: data.is_moderator };
      const writer = writerTag(
        uid === self,
        !!get(channels.peek(server)).find((c) => c.channel_id === channel_id)?.anonymous,
        get(account.peek(server))?.info.id,
        () =>
          post
            ? (data.account ?? undefined)
            : (currentRosterOf(server, channel_id).find((u) => u.user_id === uid)?.account ??
              get(users.peek(server)).find((u) => u.user_id === uid)?.account),
      );
      // Their chosen name, on arrival: so drawing the row later says nothing of what is
      // on screen, which asking then would
      if (post && writer && uid !== self) askProfile(server, accountHex(writer));
      // An edit, delete, reaction, pin or hide: done to an earlier message
      // here, never a message itself. A pin counts only from one of the
      // channel's managers, as the roster has the sender now; a hide only from
      // a holder of its privilege.
      if (data.event != null) {
        const event = chatEvent(data.event);
        const by = { user_id: uid, username: uname, account: writer ? accountHex(writer) : undefined };
        const mayPin = event?.kind === "pin" && managesChannel(server, channel_id, uid, post);
        const mayHide = event?.kind === "hide" ? hideCheck(server, channel_id, by, post) : undefined;
        if (event) applyChannelEvent(server, chName, { event, by, at: timestamp, content }, mayPin, mayHide);
        return;
      }
      // A forward only repeats what somebody else said, as a quote does
      const power = !messageRefs(data).fwd && arrivedWithPower(server, channel_id, uid, content, post);
      const added = addChannelMessage(
        server,
        chName,
        {
          user_id: uid,
          username: uname,
          content,
          timestamp,
          ...(power ? { power: true } : {}),
          id: message_id ?? undefined,
          expires_at,
          // Marked, so it is never handed on as history: a placeholder is
          // not what the sender wrote, and passing it to the next person to
          // join spreads one member's missing key to everybody after them.
          kind: data.decryption_failed ? "undecryptable" : undefined,
          account: writer ? accountHex(writer) : undefined,
          ...messageRefs(data),
          ...(uid === self && data.not_sent ? { not_sent: data.not_sent } : {}),
        },
        !!data.held,
      );
      noteArrival(server, channel_id, uid, uname, timestamp, post, writer);
      // Kept, and nothing more: no count, no sound, no notification, whoever
      // they call on. The channel's own anonymity decides, not the tag.
      const anonymous = !!get(channels.peek(server)).find((c) => c.channel_id === channel_id)?.anonymous;
      const quiet = uid !== self && isBlocked(get(blocked.peek(server)), { account: writer, username: uname }, anonymous);
      if (added && !quiet) {
        // An answer to something we wrote, or our name after an @, reaches
        // us like a direct message does
        const mine = uid === self;
        const target =
          !mine && data.reply_to
            ? findTarget(get(channelMessages).get(chatKey(server, chName)) ?? [], data.reply_to, timestamp)
            : undefined;
        const me = { account: ownAccount(server), user_id: self };
        const answered = !!target && isOwn(target, me, (m) => receivedNow(server, m));
        const called = power && callsOn(content, tokensForMe(get(myBadges.peek(server))), powerTokens(get(groupStyles.peek(server))));
        const named = !mine && !answered && (called || mentionsUs(server, channel_id, content));
        const onScreen = viewingChannel(server, channel_id);
        if (!mine) sayNew(() => viewingChannel(server, channel_id), uname, { ...messageRefs(data), content });
        const here = get(channels.peek(server)).find((c) => c.channel_id === channel_id);
        const does = arrival(here ? channelNotify(server, here) : "mentions", { mine, onScreen, forMe: answered || named });
        if (does.count) incrementChannelUnread(server, chName, timestamp);
        else if (!onScreen) noteChannelUnseen(server, chName, timestamp);
        if (does.sound) playChannelMessageSound(does.os);
        if (does.os) {
          notifyUnfocused(
            `${fromServer(server)}${shortName(uname)} ${answered ? "replied to you" : "mentioned you"}`,
            notificationBody({ ...messageRefs(data), content, expires_at }),
            { server, kind: "channel", name: chName },
          );
        }
      }
    }
  },
  // A channel's stored log: what was written while we were away (or that
  // nobody was here to receive live), filed like the channel's chat.
  "stored-channel-message": (server: string, m: {
    conv: string;
    sender_account: string;
    sender_name: string;
    from_me: boolean;
    message_id: string | null;
    content: string;
    ttl_secs: number | null;
    timestamp: number;
    /** When the relay filed it: where it stands when read back. */
    server_at?: number;
    reply_to?: string | null;
    thread?: string | null;
    replay?: boolean;
  }) => {
    const ch = get(channels.peek(server)).find((c) => c.log === m.conv);
    if (!ch) return;
    // As with a post: the read named this log already, and a draw later says nothing
    if (!m.from_me) askProfile(server, m.sender_account);
    const self = get(userId.peek(server));
    const online = m.from_me ? undefined : get(users.peek(server)).find((u) => u.username === m.sender_name);
    const added = fileStoredChannelMessage(server, ch.name, {
      user_id: m.from_me ? self : (online?.user_id ?? 0),
      username: m.sender_name,
      content: m.content,
      timestamp: m.timestamp,
      id: m.message_id ?? undefined,
      account: m.sender_account,
      expires_at: expiryFor(m.timestamp, m.ttl_secs, channelMessageTtl(server, ch.channel_id)),
      ...(typeof m.server_at === "number" ? { relay_at: m.server_at } : {}),
      ...messageRefs(m),
    });
    const quiet = isBlocked(get(blocked.peek(server)), { account: m.sender_account, username: m.sender_name }, !!ch.anonymous);
    // The words a ring only hinted at are here, or some of them are. One's own too: after an
    // exit with no save it reads back, and may be all the ring was about.
    if (added && !m.replay) {
      moveRead(server, ch, m.timestamp);
      clearRing(server, ch.channel_id);
      if (m.from_me) {
        readElsewhere(server, "channel", ch.name, m.server_at ?? m.timestamp, m.sender_account);
        answered({ server, kind: "channel", name: ch.name });
      }
    }
    if (added && !quiet && !m.from_me && !m.replay && !viewingChannel(server, ch.channel_id)) {
      const forMe = mentionsUs(server, ch.channel_id, m.content);
      const does = arrival(channelNotify(server, ch), { mine: false, onScreen: false, forMe });
      if (does.count) incrementChannelUnread(server, ch.name, m.timestamp);
      else noteChannelUnseen(server, ch.name, m.timestamp);
      if (does.os) noteAwayNews({ server, kind: "channel", name: ch.name }, m.sender_name, m.message_id);
    }
  },
  // What a read could not bring, in a quiet line above what it did: no toast, no mark
  "stored-unopened": (server: string, d: { conv: string }) => {
    const ch = get(channels.peek(server)).find((c) => c.log === d.conv);
    if (ch) addChannelLineAtTop(server, ch.name, UNOPENED_LINE);
  },
  "stored-clamped": (server: string, d: { conv: string; window: number }) => {
    const ch = get(channels.peek(server)).find((c) => c.log === d.conv);
    if (ch) addChannelLineAtTop(server, ch.name, clampedLine(d.window));
  },
  "direct-chat-message": (server: string, data: {
    from_user_id: number;
    from_username: string;
    to_user_id: number;
    content: string;
    timestamp: number;
    message_id?: string | null;
    ttl_secs?: number | null;
    reply_to?: string | null;
    thread?: string | null;
    event?: unknown;
    /** As a roster row would show it (protocol 25); none on an older relay. */
    from_account?: number[] | null;
    /** Our own, waiting for a session with them. */
    pending?: boolean;
  }) => {
    const { from_user_id, to_user_id, timestamp } = data;
    const content = receivedText(data.content);
    const myId = get(userId.peek(server));
    const from_username =
      from_user_id === myId ? ownDisplayName(server, data.from_username) : data.from_username;
    // A direct message has no channel to take a policy from, so the two
    // answers are the sender's timer and this user's own for that person,
    // and the shorter wins. Their name is how the conversation is filed.
    const peer = from_user_id === myId ? peerName(server, to_user_id, get(activeDmUsername.peek(server))) : from_username;
    const expires_at = expiryFor(timestamp, data.ttl_secs, dmMessageTtl(server, peer));
    // A poke's copy carries no id: nothing to mark
    if (from_user_id === myId && (data.message_id || data.event != null)) {
      const id = data.event != null ? undefined : data.message_id!;
      noteOutgoing(server, { dm: peer, peer: to_user_id }, id, !!data.pending);
    }
    // Tagged with the sender's account, so the same message read back from
    // the stored log later is recognised (sameMessage).
    const sender = from_user_id === myId
      ? get(account.peek(server))?.info.id
      : (data.from_account ??
        get(users.peek(server)).find((u) => u.user_id === from_user_id)?.account ??
        rosterAccount(server, from_user_id));
    // Done to an earlier message of the conversation: no message, no sound
    if (data.event != null) {
      const event = chatEvent(data.event);
      const by = { user_id: from_user_id, username: from_username, account: sender ? accountHex(sender) : undefined };
      if (event) applyDmEvent(server, myId, from_user_id, from_username, to_user_id, { event, by, at: timestamp, content });
      return;
    }
    addDmMessage(server, myId, from_user_id, from_username, to_user_id, {
      user_id: from_user_id,
      username: from_username,
      content,
      timestamp,
      id: data.message_id ?? undefined,
      expires_at,
      account: sender ? accountHex(sender) : undefined,
      ...messageRefs(data),
    });
    if (from_user_id !== myId && !isBlocked(get(blocked.peek(server)), { account: sender, username: from_username }, false)) {
      if (data.message_id) cameLive(from_username, data.message_id);
      sayNew(() => viewingDm(server, from_user_id), from_username, { ...messageRefs(data), content });
      playDirectMessageSound();
      // Never the text of a message with a timer (R2-14), nor of a report
      const body = notificationBody({ ...messageRefs(data), content, expires_at });
      const from = { server, kind: "dm", name: from_username } as const;
      notifyUnfocused(`${fromServer(server)}${shortName(from_username)}`, body || "New message", from);
    }
  },
  // A direct message found nobody: the person it was for has left. Said
  // in the conversation, under the message, which is where it was missed.
  // `expired`: it waited for a secure session with them and none came up,
  // so it was never sent at all. That says nothing about where they are;
  // the rest says their id is gone, which is what ends writing to it.
  "dm-undelivered": (server: string, { user_id, kept, expired }: { user_id: number; kept?: boolean; expired?: number }) => {
    const myId = get(userId.peek(server));
    const peer = peerName(server, user_id, "");
    const who = peer ? shortName(peer) : "they";
    addDmMessage(server, myId, myId, "", user_id, {
      user_id: 0,
      username: "",
      content: expired
        ? kept
          ? `No secure session with ${peer ? who : "them"} — kept on the server for them`
          : `Not delivered — no secure session with ${peer ? who : "them"}`
        : kept
          ? `${who} left the server — kept there for when they are back`
          : `Not delivered — ${who} left the server`,
      timestamp: Date.now(),
      kind: "notice",
    });
    if (!expired) {
      detachDm(server, user_id);
      forgetUser(server, user_id);
    }
  },
  // A post of ours that never went, though its row showed it sent: the relay would have
  // refused it as too large, sealed, naming no message. Its row says so.
  "channel-not-sent": (server: string, d: { channel_id: number; message_id: string; reason: string }) => {
    const name = channelNameById(server, d.channel_id);
    if (name) markNotSent(server, name, d.message_id, get(userId.peek(server)), d.reason);
  },
};

/** The app-wide events of this area, by name (`listenAppTable`). */
export const messagingAppListeners = {
  // The channel's keys did not get out, so what was written then was never
  // sent, though it showed as sent.
  // A connection's end says which channel by name: its ids have gone from the stores by then,
  // and if the person is the one who closed it, the server has too. It goes in that chat.
  "channel-undelivered": ({ payload: { server, data: d } }: Event<{ server: string; data: { channel_id: number; expired: number; name?: string | null } }>) => {
    const name = d.name ?? get(channels.peek(server)).find((c) => c.channel_id === d.channel_id)?.name;
    if (!name) return;
    addChannelMessage(server, name, {
      user_id: 0,
      username: "",
      content: `Not delivered — the channel's keys could not be sent (${d.expired} ${d.expired === 1 ? "message" : "messages"})`,
      timestamp: Date.now(),
      kind: "notice",
    });
  },
};
