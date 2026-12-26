// How a post or poke arriving from someone lands on this device: a block, a mention, a call on
// everybody, the read mark.

import { get } from "svelte/store";
import { serverAddress, userId, username } from "./connection.js";
import { groupStyles, channels } from "./channels.js";
import { activeDmUserId } from "./chat-state.js";
import type { UserInfo } from "../types.js";
import { displayChannelId } from "./roster.js";
import { exchangedKey, currentRosterOf, rosterAccount, textSeats } from "./rosters.js";
import { users } from "./users.js";
import { blocked } from "./blocks.js";
import { isBlocked } from "../block-rules.js";
import { olderRelay } from "./relay.js";
import { community, livePath } from "../relay-rules.js";
import { goesByList } from "../follow-rules.js";
import { clearRing, moveRead } from "./marks.js";
import type { PostFlags } from "./channel-ui.js";
import { chatOnScreen } from "./platform.js";
import { pageInFront } from "./page-shown.js";
import { hasPower, ownMentionNames, powerTokens } from "../mention-rules.js";
import { mentionPower } from "./powers.js";
import { mentionsName, parse } from "../markdown.js";

/** Whether `content` names us with an `@`. Never in an anonymous channel, where names are pseudonyms;
 *  by our short name only where nobody else in the channel goes by it (R2-11). */
export function mentionsUs(server: string, channelId: number, content: string): boolean {
  if (!content.includes("@")) return false;
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (channel?.anonymous) return false;
  const own = get(username.peek(server));
  if (!own) return false;
  const names = ownMentionNames(
    own,
    currentRosterOf(server, channelId).map((u) => u.username),
    !!channel?.text && livePath(get(olderRelay.peek(server))?.protocol ?? null),
  );
  const tree = parse(content, { names });
  return names.some((n) => mentionsName(tree, n));
}

/** Whether this message came with its sender's power to call on everybody. A post on the
 *  live path says itself whether its writer is an admin; no list may hold them. */
export function arrivedWithPower(server: string, channelId: number, uid: number, content: string, post?: PostFlags): boolean {
  if (!community(get(olderRelay.peek(server))?.protocol ?? null)) return false;
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  const row = post ?? currentRosterOf(server, channelId).find((u) => u.user_id === uid);
  return hasPower(
    content,
    { holder: get(mentionPower.peek(server)).has(uid), isAdmin: !!row?.is_admin },
    { anonymous: !!channel?.anonymous },
    powerTokens(get(groupStyles.peek(server))),
  );
}

/** A live post is here. It moves where they read to it, ends a ring if they are looking,
 *  and in a channel that goes by a list its writer is on the list from now on: this app has
 *  a key from them. */
export function noteArrival(server: string, channelId: number, uid: number, name: string, at: number, post: PostFlags | undefined, writer: number[] | null | undefined): void {
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!channel?.text) return;
  moveRead(server, channel, at);
  if (uid === get(userId.peek(server))) return;
  if (channelOnScreen(server, channelId)) clearRing(server, channelId);
  if (!post) return;
  if (!goesByList(channel, get(textSeats.peek(server)).get(channelId)?.gated)) return;
  exchangedKey(server, channelId, bareRow(channelId, uid, name, writer, post));
}

/** A person a frame named, as a row of a list. */
export function bareRow(channelId: number, uid: number, name: string, account: number[] | null | undefined, post?: PostFlags): UserInfo {
  return {
    user_id: uid,
    username: name,
    channel_id: channelId,
    is_muted: false,
    is_deafened: false,
    is_screen_sharing: false,
    is_admin: !!post?.is_admin,
    is_moderator: post?.is_moderator,
    shares_history: false,
    account,
  };
}

/** That channel's chat is being read: it is on screen, and the person has this window in front of
 *  them. Else its posts count and sound as any other channel's. */
export function viewingChannel(server: string, channelId: number): boolean {
  return channelOnScreen(server, channelId) && get(pageInFront);
}

/** The same for the direct conversation with them. */
export function viewingDm(server: string, uid: number): boolean {
  return server === get(serverAddress) && get(chatOnScreen) && get(pageInFront) && get(activeDmUserId.peek(server)) === uid;
}

/** That channel's chat is on screen: this server, the chat shown at all, no DM over the pane,
 *  and this channel in it. */
export function channelOnScreen(server: string, channelId: number): boolean {
  return (
    server === get(serverAddress) &&
    get(chatOnScreen) &&
    get(activeDmUserId.peek(server)) === null &&
    channelId === get(displayChannelId)
  );
}

/** Whether someone here is blocked: by their account where a list we see has
 *  it, else by the name. */
export function blockedSender(server: string, uid: number, name: string, said?: number[] | null): boolean {
  // `said`: the account the relay put on the frame (protocol 25), where no list may hold them
  const known = said ?? get(users.peek(server)).find((u) => u.user_id === uid)?.account ?? rosterAccount(server, uid);
  return isBlocked(get(blocked.peek(server)), { account: known, username: name }, false);
}
