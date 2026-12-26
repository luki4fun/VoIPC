// Channels made, changed, laid out or deleted, as the backend reports them.

import { get } from "svelte/store";
import { userId } from "../stores/connection.js";
import {
  channelLayout,
  layoutArrived,
  channels,
  previewChannelId,
  previewUsers,
  channelNameById,
} from "../stores/channels.js";
import { refused } from "../stores/notifications.js";
import { openTextChannel } from "../stores/chat.js";
import { activeTextChannelId, joinedTextChannelIds } from "../stores/chat-state.js";
import { clearChannelUnread, noteChannelLogNames } from "../stores/chat-unread.js";
import type { ChannelInfo } from "../types.js";
import { fromServer } from "../connect.js";
import { channelRosters } from "../stores/rosters.js";
import { pendingInvites } from "../stores/invites.js";
import { olderRelay } from "../stores/relay.js";
import { livePath } from "../relay-rules.js";
import { askArchiveChannels } from "../stores/imported.js";
import { noteMade } from "../stores/sweep.js";
import { channelRenamed, forgetAutoJoinAsk, ownChannelMade, passwordRefused } from "../stores/channel-ui.js";
import { cleanLayout, type ChannelLayout } from "../channel-groups.js";
import { channelErrorText } from "../chat-rules.js";
import { upsertById } from "../stores/upsert.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const channelsListeners = {
  "channel-created": (server: string, created: ChannelInfo) => {
    // Idempotent: the channel list snapshot may already contain it
    channels.of(server).update((chs) => upsertById(chs, created, (c) => c.channel_id).list);
    if (created.created_by !== null && created.created_by === get(userId.peek(server))) ownChannelMade(server, created.name);
    if (created.text && created.created_by !== null && created.created_by === get(userId.peek(server))) {
      noteMade(server, created.channel_id);
    }
  },
  "channel-deleted": (server: string, data: { channel_id: number }) => {
    const goneId = data.channel_id;
    // Read before the list loses it: the name is the key to everything the
    // channel owns here, and the list is the only place it exists.
    const goneName = channelNameById(server, goneId);
    forgetAutoJoinAsk(server, goneId);
    // The badge goes with the channel. What the user *deleted* there does
    // not: `clearedBefore` outlives the channel on purpose, so a channel
    // recreated under the same name cannot be used to hand the messages
    // they threw away straight back to them.
    if (goneName) clearChannelUnread(server, goneName);
    channels.of(server).update((chs) => chs.filter((ch) => ch.channel_id !== goneId));
    // An invite to it leads nowhere now
    pendingInvites.update((inv) => inv.filter((i) => i.server !== server || i.channel_id !== goneId));
    // Nobody is in a channel that does not exist, and the id will be handed
    // out again — a roster left here would be drawn under whatever gets it.
    channelRosters.of(server).update((m) => {
      if (!m.has(goneId)) return m;
      const next = new Map(m);
      next.delete(goneId);
      return next;
    });
    joinedTextChannelIds.of(server).update((s) => {
      if (!s.has(goneId)) return s;
      const next = new Set(s);
      next.delete(goneId);
      return next;
    });
    if (get(activeTextChannelId.peek(server)) === goneId) openTextChannel(server, null);
    // Nothing to do about the voice channel: the server deletes only an
    // empty one, so it was never the one we stand in.
    // Clear preview if previewing the deleted channel
    if (get(previewChannelId.peek(server)) === goneId) {
      previewChannelId.of(server).set(null);
      previewUsers.of(server).set([]);
    }
  },
  "channel-error": (server: string, data: { reason: string }) => {
    // A post past 16 KiB, said plainly (one the composer never let by: a forward, say)
    const reason = channelErrorText(data.reason);
    // In the prompt it answers, where one is open
    if (!passwordRefused(server, reason)) refused(`${fromServer(server)}${reason}`);
  },
  "channel-layout": (server: string, layout: ChannelLayout) => {
    channelLayout.of(server).set(cleanLayout(layout));
    layoutArrived.of(server).set(true);
    // An import's end comes as this, to everybody at once, so asking names no channel
    if (livePath(get(olderRelay.peek(server))?.protocol ?? null)) askArchiveChannels(server);
  },
  "channel-updated": (server: string, updated: ChannelInfo) => {
    const before = get(channels.peek(server)).find((c) => c.channel_id === updated.channel_id);
    if (before && before.name !== updated.name) channelRenamed(server, before.name, updated.name);
    noteChannelLogNames(server, [updated]);
    channels.of(server).update((chs) =>
      chs.map((ch) => (ch.channel_id === updated.channel_id ? updated : ch)),
    );
  },
};
