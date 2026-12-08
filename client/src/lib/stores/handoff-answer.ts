// Answering someone's ask for a channel's recent chat. The relay passes the ask on and may
// have made it up, so whether this device answers is decided here, on the device.

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { userId } from "./connection.js";
import { channelNameById, channels, currentChannelId } from "./channels.js";
import { shareRight } from "./account.js";
import { chatKey, channelMessages, joinedTextChannelIds } from "./chat-state.js";
import type { ChatMessage } from "../types.js";
import { shareChannelHistory } from "./settings.js";
import { goneFrom, currentRosterOf, onlineById, textSeats } from "./rosters.js";
import { afterLookup } from "./lobby.js";
import { metered } from "./emotes.js";
import { answersHandOff, spendServe, type ServeBudget } from "../history-rules.js";
import { olderRelay } from "./relay.js";
import { livePath } from "../relay-rules.js";
import { sweepForAsker } from "./sweep.js";
import { afterJoin } from "./join-wait.js";
import { goesByList } from "../follow-rules.js";
import { noteReaders } from "./noticing.js";
import { listenOnly } from "./channel-ui.js";
import { restrictions } from "./restrictions.js";
import { handOffOf } from "../chat-rules.js";

export type HandOffAskEvent = { channel_id: number; from_user_id: number; sealed?: boolean };

/** What this device has left for answering hand-offs, per server. */
const serveBudgets = new Map<string, ServeBudget>();

/**
 * Someone asks for a channel's recent chat. The request reaches us through the server, and the
 * server is the adversary this whole layer is built against: it can invent one, for any
 * channel and from any name, and forty-eight kilobytes of our plaintext would go straight back
 * out. A sealed one the relay could not even look at. So one rule for both, here on the device.
 *
 * A relay can still put a stranger *in* a list, as it is the one who sends it. In a gated
 * channel that is a name on screen, and answering names them to us too; in an open one it
 * reads no more than anyone on the server may. Off the live path every channel goes by its
 * list. `mayWait`: a stranger to the last list moves the next sweep up, and is looked at once
 * more when it is in.
 */
export function answerHandOff(server: string, data: HandOffAskEvent, mayWait: boolean, looked = false): void {
  // Someone standing in the lobby is on no list here since 25 until asked about
  if (!looked) {
    afterLookup(server, [data.from_user_id], () => answerHandOff(server, data, mayWait, true));
    return;
  }
  const channelId = data.channel_id;
  const chName = channelNameById(server, channelId);
  if (!chName) return;
  let msgs: ChatMessage[] = handOffOf(get(channelMessages).get(chatKey(server, chName)) ?? []);
  if (msgs.length === 0) return;
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  const seat = get(textSeats.peek(server)).get(channelId);
  const asker = currentRosterOf(server, channelId).find((u) => u.user_id === data.from_user_id);
  const hold = get(restrictions.peek(server)).get(get(userId.peek(server)));
  const live = livePath(get(olderRelay.peek(server))?.protocol ?? null);
  const swept = !live || goesByList(channel, seat?.gated);
  const right = get(shareChannelHistory) && get(shareRight.peek(server));
  const gone = !!get(goneFrom.peek(server)).get(channelId)?.has(data.from_user_id);
  if (mayWait && live && swept && right && !asker && !gone && seat) {
    sweepForAsker(server, () => answerHandOff(server, data, false));
    return;
  }
  const ours = channelId === get(currentChannelId.peek(server)) || get(joinedTextChannelIds.peek(server)).has(channelId);
  // Before its join: on a one-page account the relay answers the page first, so a held ask
  // always came early and was dropped with no word. It goes on at the join (device pass)
  if (mayWait && right && !ours && channel?.text) {
    afterJoin(server, channelId, () => answerHandOff(server, data, true));
    return;
  }
  const answer = answersHandOff({
    switchOn: get(shareChannelHistory),
    right: get(shareRight.peek(server)),
    anonymous: !!channel?.anonymous,
    listenOnly: get(listenOnly.peek(server)).has(channelId),
    held: !!hold?.text || !!hold?.direct,
    ours,
    swept,
    askerOnline: onlineById(server).has(data.from_user_id),
    askerOnSweep: !!asker,
    askerGone: gone,
    askerGuest: !!seat?.gated && !asker?.account,
    metered: metered(),
    spend: () => {
      let budget = serveBudgets.get(server);
      if (!budget) serveBudgets.set(server, (budget = { spent: 0, at: Date.now() }));
      return spendServe(budget, Date.now());
    },
  });
  if (!answer) return;
  // Stay well under the 64 KiB control-message cap (Signal envelope + framing)
  const bytes = (list: ChatMessage[]) => new TextEncoder().encode(JSON.stringify(list)).length;
  while (msgs.length > 0 && bytes(msgs) > 48 * 1024) msgs = msgs.slice(1);
  if (msgs.length === 0) return;
  // They can read this now: on the same line as a key, where who reads is what matters
  if (live && asker) noteReaders(server, channelId, [{ account: asker.account, name: asker.username }]);
  invoke("send_channel_history", {
    server,
    channelId,
    targetUserId: data.from_user_id,
    messages: msgs,
    sealed: data.sealed ?? false,
  }).catch((e: unknown) => console.warn("channel history hand-off failed:", e));
}
