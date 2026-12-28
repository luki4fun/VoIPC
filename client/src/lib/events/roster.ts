// Who is where: the channel list, rosters, joins and leaves, and the lobby's pages, as the backend reports them.

import { get } from "svelte/store";
import { userId, isAdmin, serverKey } from "../stores/connection.js";
import {
  channels,
  currentChannelId,
  previewChannelId,
  previewUsers,
  voice,
  channelNameById,
  inVoice,
} from "../stores/channels.js";
import { patchUser, users, speakingUsers } from "../stores/users.js";
import { addAsWritten, addNotification } from "../stores/notifications.js";
import { openTextChannel } from "../stores/chat.js";
import { activeTextChannelId, joinedTextChannelIds } from "../stores/chat-state.js";
import { noteNeverOpened, clearChannelUnread } from "../stores/chat-unread.js";
import type { ChannelInfo, LobbyCursor, UserInfo } from "../types.js";
import { channelListArrived, fromServer } from "../connect.js";
import { uiPrefs } from "../stores/ui-prefs.js";
import {
  addToRoster,
  noteJoin,
  noteLeft,
  patchRosters,
  requestAllRosters,
  requestRoster,
  setCounts,
  setRoster,
  textSeats,
  lazyHere,
} from "../stores/rosters.js";
import { lobbyPage, lookedUp, resetLobby } from "../stores/lobby.js";
import { olderRelay } from "../stores/relay.js";
import { livePath } from "../relay-rules.js";
import { askArchiveChannels } from "../stores/imported.js";
import { joinedMade, noteMemberGone, onSweepPage, startSweeps } from "../stores/sweep.js";
import { joinedNow } from "../stores/join-wait.js";
import { marksChannel } from "../follow-rules.js";
import { takesSwitch } from "../roster-rules.js";
import { gateNoted } from "../stores/noticing.js";
import { forgetHandOff } from "../stores/handoff.js";
import { noteLastPost, ringBack } from "../stores/marks.js";
import { isTextChannel, listenOnly, channelsListed } from "../stores/channel-ui.js";
import { onRestrictions, restrictions } from "../stores/restrictions.js";
import { heldNotice, type RestrictionRow } from "../restrict-rules.js";
import { stopTransmit } from "../stores/voice.js";
import { playChannelSwitchSound, playUserJoinedSound, playUserLeftSound } from "../sounds.js";
import { audibleIds, clearRoom, drivenBy, positions, selectedUserId } from "../stores/room.js";
import { eachOnce, upsertById } from "../stores/upsert.js";
import { resetScreenShareState } from "../stores/screenshare.js";

/** Channels we have already explained the `routed` flag for this session,
 *  as `server/channel id`. */
const routedNoticeShown = new Set<string>();

/** What each of this area's server events does, by name (`listenTable`). */
export const rosterListeners = {
  "channel-list": (server: string, raw: ChannelInfo[]) => {
    const list = eachOnce(raw, (c) => c.channel_id);
    channels.of(server).set(list);
    // Renamed while this device was away: what it keeps by name follows
    channelsListed(server, list);
    // A reconnect waits for this before deciding where to put the user back
    channelListArrived(server, list);
    // The sidebar draws the people under every channel, and the names for
    // any channel but our own have to be asked for — a UserJoined broadcast
    // deliberately carries no username to outsiders.
    requestAllRosters(server);
  },
  "user-list": (server: string, raw: { channel_id: number; users: UserInfo[] }) => {
    const data = { ...raw, users: eachOnce(raw.users, (u) => u.user_id) };
    const oldChannelId = get(currentChannelId.peek(server));
    const newChannelId = data.channel_id;
    // A join: whether we may only listen there comes right after
    listenOnly.of(server).update((s) => {
      if (!s.has(newChannelId)) return s;
      const next = new Set(s);
      next.delete(newChannelId);
      return next;
    });

    // A text channel is a subscription: we did not move, so none of the
    // channel-switch work below applies, and the chat pane stays where the
    // user put it.
    if (isTextChannel(server, newChannelId)) {
      joinedTextChannelIds.of(server).update((s) => new Set(s).add(newChannelId));
      // setRoster settles the row's member count from this same list
      setRoster(server, newChannelId, data.users);
      if (get(activeTextChannelId.peek(server)) === newChannelId) {
        const name = channelNameById(server, newChannelId);
        if (name) clearChannelUnread(server, name);
      }
      joinedNow(server, [newChannelId]);
      return;
    }

    // We are excluded from the UserJoined/UserLeft broadcasts about our own
    // movement, so the channel we left loses us here. The one we joined is
    // counted from the list below, by setRoster.
    if (oldChannelId !== newChannelId) {
      channels.of(server).update((chs) =>
        chs.map((ch) =>
          ch.channel_id === oldChannelId
            ? { ...ch, user_count: Math.max(0, ch.user_count - 1) }
            : ch,
        ),
      );
    }

    currentChannelId.of(server).set(newChannelId);
    users.of(server).set(data.users);
    setRoster(server, newChannelId, data.users);
    // Since 25 the lobby's list is our own row: its people come a page at a time again
    if (newChannelId === 0 && lazyHere(server)) resetLobby(server);
    // A room can hold an archive too, and the relay is what moved us
    if (newChannelId !== 0 && livePath(get(olderRelay.peek(server))?.protocol ?? null)) askArchiveChannels(server);
    // We just left one, and the channel we joined may have been listed with
    // a roster we fetched before joining.
    if (oldChannelId !== newChannelId) {
      requestRoster(server, oldChannelId);
      requestAllRosters(server);
    }
    const joinedName = channelNameById(server, newChannelId);
    if (joinedName) clearChannelUnread(server, joinedName);

    // Where voice is, mirrored from the backend: a voice channel confirmed
    // here makes this the voice server, whatever held it before — the
    // backend has already taken voice off that one and asked it to leave —
    // and the lobby confirmed here ends voice if it was here. The lobby
    // confirmed by a server that no longer holds voice is that leave
    // arriving, and is not the call's business.
    const heldVoice = inVoice(server);
    if (newChannelId !== 0) {
      // A repeat of the same seat is not a move: every change of this
      // store reads as one (recent speakers, for a start)
      if (!heldVoice || get(voice)?.channelId !== newChannelId) {
        voice.set({ server, channelId: newChannelId });
      }
    } else if (heldVoice) {
      voice.set(null);
    }

    // Clear screenshare state and play channel switch sound
    if (oldChannelId !== newChannelId && (heldVoice || newChannelId !== 0)) {
      // A room layout belongs to the channel it was made in
      clearRoom();
      // The backend disarms the game SDK per channel: its player ids mean
      // nothing here, and its next update is refused until it says hello
      // again. Without this the room view and the mixer's incoming lanes
      // stay locked in every channel once any game has ever connected.
      drivenBy.set(null);
      audibleIds.set(null);
      resetScreenShareState();
      playChannelSwitchSound();
      // A routed channel is the one place the server is told anything
      // about who hears whom. Say so on the way in, once per channel per
      // session, in the words the README uses.
      const joined = get(channels.peek(server)).find((c) => c.channel_id === newChannelId);
      const noticeKey = `${server}/${newChannelId}`;
      if (joined?.routed && !routedNoticeShown.has(noticeKey)) {
        routedNoticeShown.add(noticeKey);
        addNotification(
          `#${joined.name} is a routed channel: the server is told which members you want ` +
            `to hear, so it forwards only their voice, and a game server connected to it ` +
            `may narrow that further. It still never receives positions, or audio it can read.`,
          "info",
          0,
        );
      }
    }

    // Clear preview when we actually join a channel
    previewChannelId.of(server).set(null);
    previewUsers.of(server).set([]);
    if (newChannelId !== 0) joinedNow(server, [newChannelId]);
  },
  // Badges or the channel-manager mark changed (1.7): in place, no count
  "user-updated": (server: string, u: UserInfo) => {
    const patch = { badges: u.badges ?? [], is_moderator: u.is_moderator };
    users.of(server).update((all) => patchUser(all, u.user_id, patch));
    patchRosters(server, u.user_id, patch);
  },
  "listen-only": (server: string, d: { channel_id: number; on: boolean }) => {
    listenOnly.of(server).update((s) => {
      const next = new Set(s);
      if (d.on) next.add(d.channel_id);
      else next.delete(d.channel_id);
      return next;
    });
    const name = channelNameById(server, d.channel_id);
    // A gate letting us speak again means nothing while we are held on the whole server
    if (!d.on && get(restrictions.peek(server)).get(get(userId.peek(server)))?.voice) return;
    addNotification(
      `${fromServer(server)}${d.on ? `You can only listen and read in ${name}` : `You may speak in ${name} again`}`,
      "info",
    );
  },
  "restrictions": (server: string, d: { list: RestrictionRow[] }) => {
    const me = get(userId.peek(server));
    const before = get(restrictions.peek(server)).get(me) ?? null;
    onRestrictions(server, d.list);
    const after = get(restrictions.peek(server)).get(me) ?? null;
    const notice = heldNotice(before, after, Date.now());
    if (notice && after) addAsWritten(`${fromServer(server)}${notice}`, "warning");
    else if (notice) addNotification(`${fromServer(server)}${notice}`, "info");
    // Not through the mute, which goes across every server, is kept and is
    // announced: this is one server's. A lift re-arms voice activation (VoiceKeys)
    if (after?.voice && !before?.voice && inVoice(server)) void stopTransmit();
  },
  "user-joined": (server: string, joiner: UserInfo) => {
    // The user list snapshot and this broadcast are built separately on
    // the server, so a user we already have can arrive again (two joins
    // at once). Replacing is idempotent; appending twice would throw
    // each_key_duplicate and wedge the UI.
    const current = get(currentChannelId.peek(server));
    if (joiner.channel_id === current) {
      let isNew = true;
      users.of(server).update((u) => {
        const next = upsertById(u, joiner, (x) => x.user_id);
        isNew = next.added;
        return next.list;
      });
      // Play join sound: only in the call — not the lobby, not a server
      // we are only reading — and not for ourselves
      if (
        isNew &&
        current !== 0 &&
        inVoice(server) &&
        joiner.user_id !== get(userId.peek(server))
      ) {
        playUserJoinedSound();
      }
    }
    // The row's count and its list, with the next ones. The broadcast told us somebody
    // joined but maybe not who, and then it is asked, as one question, not ten.
    noteJoin(server, joiner);
  },
  "user-left": (server: string, data: { user_id: number; channel_id: number }) => {
    const self = get(userId.peek(server));
    // Our own departure from a text channel is how we learn a leave (or a
    // kick from one) went through.
    if (data.user_id === self && isTextChannel(server, data.channel_id)) {
      joinedTextChannelIds.of(server).update((s) => {
        const next = new Set(s);
        next.delete(data.channel_id);
        return next;
      });
      if (get(activeTextChannelId.peek(server)) === data.channel_id) openTextChannel(server, null);
      forgetHandOff(server, data.channel_id);
    }

    // Only remove from local user list if they left our channel
    const current = get(currentChannelId.peek(server));
    if (data.channel_id === current) {
      const inCall = current !== 0 && inVoice(server);
      // Play leave sound before removing (only in the call, not for ourselves)
      if (inCall && data.user_id !== self) {
        playUserLeftSound();
      }
      users.of(server).update((u) => u.filter((user) => user.user_id !== data.user_id));
      if (inCall) {
        // Forget where they stood: the id belongs to the next joiner
        positions.update((m) => {
          if (!m.has(data.user_id)) return m;
          const next = new Map(m);
          next.delete(data.user_id);
          return next;
        });
        // A selection pointing at nobody would move a ghost on the next click
        selectedUserId.update((id) => (id === data.user_id ? null : id));
      }
    }
    noteLeft(server, data.channel_id, data.user_id);
  },
  "user-muted": (server: string, data: { user_id: number; muted: boolean }) => {
    users.of(server).update((u) =>
      u.map((user) =>
        user.user_id === data.user_id ? { ...user, is_muted: data.muted } : user,
      ),
    );
    patchRosters(server, data.user_id, { is_muted: data.muted });
  },
  "user-history-sharing": (server: string, data: { user_id: number; enabled: boolean }) => {
    // Never onto a pseudonym's row: that one keeps it off, as the relay told it (G1)
    const list = get(channels.peek(server));
    const me = get(userId.peek(server));
    const admin = get(isAdmin.peek(server));
    const takes = (channelId: number) =>
      takesSwitch(list.find((c) => c.channel_id === channelId), data.user_id, me, admin);
    users.of(server).update((u) =>
      u.map((user) =>
        user.user_id === data.user_id && takes(user.channel_id) ? { ...user, shares_history: data.enabled } : user,
      ),
    );
    patchRosters(server, data.user_id, { shares_history: data.enabled }, takes);
  },
  "user-deafened": (server: string, data: { user_id: number; deafened: boolean }) => {
    users.of(server).update((u) =>
      u.map((user) =>
        user.user_id === data.user_id ? { ...user, is_deafened: data.deafened } : user,
      ),
    );
    patchRosters(server, data.user_id, { is_deafened: data.deafened });
  },
  // A member of a proximity channel shared where they stand
  "user-position": (server: string, data: { user_id: number; x: number; y: number; z: number }) => {
    if (!inVoice(server)) return;
    const { user_id, x, y, z } = data;
    positions.update((m) => new Map(m).set(user_id, { x, y, z }));
  },
  "user-speaking": (server: string, data: { user_id: number; speaking: boolean }) => {
    // Only the voice connection plays audio; anything else is a straggler
    // from the one voice just left, and its ids are another server's.
    if (!inVoice(server)) return;
    // A new set wakes every member list; only when the answer moved
    if (get(speakingUsers).has(data.user_id) === data.speaking) return;
    speakingUsers.update((set) => {
      const next = new Set(set);
      if (data.speaking) {
        next.add(data.user_id);
      } else {
        next.delete(data.user_id);
      }
      return next;
    });
  },
  // On the live path a text channel is followed with no roster: this is the join, and a
  // gate that came or went on one we hold.
  "text-joined": (server: string, data: {
    joined: { channel_id: number; listen_only: boolean; gated: boolean; last_post_ms: number }[];
    refused: number[];
  }) => {
    const ids = data.joined.map((row) => row.channel_id);
    joinedTextChannelIds.of(server).update((had) => new Set([...had, ...ids]));
    joinedNow(server, ids);
    textSeats.of(server).update((had) => {
      const next = new Map(had);
      for (const row of data.joined) next.set(row.channel_id, { gated: row.gated, lastPost: row.last_post_ms });
      return next;
    });
    const list = get(channels.peek(server));
    const seen = get(uiPrefs).opened_channels[serverKey(server)] ?? [];
    for (const row of data.joined) {
      const channel = list.find((c) => c.channel_id === row.channel_id);
      if (!channel) continue;
      if (gateNoted(server, channel, row.gated)) {
        addAsWritten(`${fromServer(server)}#${channel.name} no longer has a gate.`, "warning");
      }
      noteLastPost(server, row.channel_id, row.last_post_ms);
      ringBack(server, channel);
      if (!marksChannel(seen, channel)) noteNeverOpened(server, channel.name, true);
    }
    listenOnly.of(server).update((had) => {
      const next = new Set(had);
      for (const row of data.joined) {
        if (row.listen_only) next.add(row.channel_id);
        else next.delete(row.channel_id);
      }
      return next;
    });
    // What they are reading stays on screen: a preview ends as its channel is followed,
    // and the pane would go back to the text channel open before it
    const previewed = get(previewChannelId.peek(server));
    if (previewed !== null && ids.includes(previewed)) {
      activeTextChannelId.of(server).set(previewed);
      previewChannelId.of(server).set(null);
      previewUsers.of(server).set([]);
    }
    const active = get(activeTextChannelId.peek(server));
    if (active !== null && ids.includes(active)) {
      const name = channelNameById(server, active);
      if (name) clearChannelUnread(server, name);
    }
    askArchiveChannels(server);
    joinedMade(server, ids);
    startSweeps(server);
  },
  "member-gone": (server: string, data: { channel_id: number; user_id: number }) => {
    noteMemberGone(server, data.channel_id, data.user_id);
  },
  // A page of a sweep, or the rest of a roster too long for one frame
  "channel-page": (server: string, data: { channel_id: number; ids?: number[]; rows: UserInfo[]; next: number }) => {
    if (!onSweepPage(server, data)) addToRoster(server, data.channel_id, eachOnce(data.rows, (u) => u.user_id));
  },
  // Channel preview response
  "channel-users": (server: string, raw: { channel_id: number; users: UserInfo[] }) => {
    const data = { ...raw, users: eachOnce(raw.users, (u) => u.user_id) };
    setRoster(server, data.channel_id, data.users);
    if (data.channel_id === get(previewChannelId.peek(server))) {
      previewUsers.of(server).set(data.users);
    }
  },
  // The lobby on a big relay (protocol 25): counts, pages, lookups
  "channel-counts": (server: string, data: { counts: [number, number][] }) => setCounts(server, data.counts),
  "lobby-page": (server: string, data: { rows: UserInfo[]; next: LobbyCursor | null; total: number; sections: [number, number][]; prefix?: string }) => lobbyPage(server, { ...data, rows: eachOnce(data.rows, (u) => u.user_id) }),
  "users": (server: string, data: { rows: UserInfo[]; gone: number[] }) =>
    lookedUp(server, eachOnce(data.rows, (u) => u.user_id), data.gone),
};
