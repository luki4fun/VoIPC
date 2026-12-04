// Who is where on one connection, as the relay says it: the channel list, who joined, left or
// changed, and our own seat. network/roster.rs does the same on the desktop.

import { entryAsksHistory, roomAsksBundles, seatNeedsAsk } from "./types";
import type { ChannelInfo } from "../../lib/types";
import type { ProximityMode } from "../../lib/spatial";
import { audio } from "./audio";
import { video } from "./video";
import { share } from "./share";
import { asksBundles, ChannelListParts } from "./live";
import { voiceOwner, detachVoice, takeVoice } from "./call";
import { gkPageState } from "./page";
import type { Session } from "./session";

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

export class Roster {
  readonly s: Session;

  constructor(s: Session) {
    this.s = s;
  }

  /** The channel list as last received — the source of each channel's proximity mode. */
  channels: ChannelInfo[] = [];

  /** A list too long for one frame, until its last. */
  private readonly channelParts = new ChannelListParts<ChannelInfo>();

  /** A channel's proximity mode, "off" for one we have never seen. */
  proximityOf(channelId: number): ProximityMode {
    return this.channels.find((c) => c.channel_id === channelId)?.proximity ?? "off";
  }

  /** Never mutates in place: the array must not be shared with anything emitted. */
  private upsertChannel(channel: ChannelInfo): void {
    const known = this.channels.some((c) => c.channel_id === channel.channel_id);
    this.channels = known
      ? this.channels.map((c) => (c.channel_id === channel.channel_id ? channel : c))
      : [...this.channels, channel];
  }

  handleChannelList(b: Body): void {
    // Our own copy: the emitted array ends up in the UI's store
    this.channels = [...b.channels];
    this.s.emit("channel-list", b.channels);
    this.s.gk.trackAll();
  }

  // A list too long for one frame. The front end hears it at its end, whole, so a reader
  // of `channel-list` needs to know of no frames.
  handleChannelListMore(b: Body): void {
    const whole = this.channelParts.take(b.channels as ChannelInfo[], b.more);
    if (whole) {
      this.channels = [...whole];
      this.s.emit("channel-list", whole);
      this.s.gk.trackAll();
    }
  }

  handleUserList(b: Body): void {
    this.noteRows(b.users);
    // In a channel with a log: keep it (with cloud copies on), and read
    // what it kept since last time.
    const log = this.channels.find((c) => c.channel_id === b.channel_id)?.log;
    if (log) this.s.account?.enter(this.s, log);
    this.onUserList(b.channel_id, b.users);
  }

  handleUserJoined(b: Body): void {
    this.noteRows([b.user]);
    // Somebody joined the room we stand in: a key dance to do. A text channel's key
    // goes to who a check named, never because a relay said someone joined.
    if (b.user.user_id !== this.s.userId && asksBundles(b.user.channel_id, this.s.channelId)) {
      if (roomAsksBundles(true, this.s.gk.room(b.user.channel_id))) this.s.e2e.requestPrekeyBundlesForUsers([b.user]);
      this.s.signal.addMember(b.user.channel_id, b.user.user_id);
      if (this.s.e2e.establishedSessions.has(b.user.user_id)) {
        this.s.e2e.distributeSenderKeyToUser(b.user.channel_id, b.user.user_id);
      }
    }
    this.s.emit("user-joined", b.user);
  }

  handleUserUpdated(b: Body): void {
    this.noteRows([b.user]);
    this.s.emit("user-updated", b.user);
  }

  handleUserLeft(b: Body): void {
    const uid: number = b.user_id;
    this.s.signal.gkUserLeft(uid, b.channel_id);
    // Leaving a text channel is not leaving the server: the person is
    // still online and still someone we DM. Only that channel's keys go.
    if (this.isTextChannel(b.channel_id)) {
      this.s.signal.dropMember(b.channel_id, uid);
      if (uid === this.s.userId) {
        // Our own chain there goes with the subscription: leaving it
        // behind is what let a re-join write on the key every former
        // member still had.
        this.s.signal.forgetChannel(this.s.userId, b.channel_id);
        // Out of the channel's log too: the relay took us out of it
        // (1.0, D10), and a rejoin keeps it again
        const log = this.channels.find((c) => c.channel_id === b.channel_id)?.log;
        if (log) this.s.account?.leave(this.s, log, false);
        this.s.gk.followed.delete(b.channel_id);
        this.s.gk.trackAll();
      }
      this.s.emit("user-left", { user_id: uid, channel_id: b.channel_id });
      return;
    }
    // The pairwise session stays: it is per person and per connection, not
    // per room. They are still someone we DM and may still be in text
    // channels with us. Dropping it made their next appearance anywhere
    // run X3DH a second time — two session states for one person — and
    // made us skip handing them our sender key next door.
    // Only the channel they left: walking out of a voice room says nothing
    // about the text channels we still share with them, and forgetting
    // those keys leaves both sides unreadable with nothing left to re-key.
    this.s.signal.dropMember(b.channel_id, uid);
    // Channel 0 has no key to rotate: nobody there is in voice
    if (uid !== this.s.userId && b.channel_id === this.s.channelId && b.channel_id !== 0) {
      this.s.signal.noteStale(b.channel_id);
      // Their copy of the room's media key stops working from the next
      // generation on, if we are the one elected to mint it.
      this.s.e2e.rotateMediaKeyIfMinter(b.channel_id);
    }
    // Only the voice session's ids are the mixer's: another server's user
    // with the same number is somebody else.
    if (this.s.carriesVoice()) audio.onUserLeft(uid);
    this.s.emit("user-left", { user_id: uid, channel_id: b.channel_id });
  }

  handleChannelCreated(b: Body): void {
    this.upsertChannel(b.channel);
    this.s.emit("channel-created", b.channel);
  }

  handleChannelDeleted(b: Body): void {
    this.channels = this.channels.filter((c) => c.channel_id !== b.channel_id);
    this.s.signal.forgetChannel(this.s.userId, b.channel_id);
    this.s.gk.followed.delete(b.channel_id);
    this.s.gk.trackAll();
    this.s.emit("channel-deleted", { channel_id: b.channel_id });
  }

  handleChannelError(b: Body): void {
    // A leave the relay refused (its join budget, 2 a second) still seats us while the
    // microphone stays shut for it (dive 6 F10): asked again once a token is back, until
    // it is taken (review R2)
    if (this.s.carriesVoice() && audio.leavePending) {
      setTimeout(() => {
        if (this.s.carriesVoice() && audio.leavePending) {
          this.s.sendControl({ JoinChannel: { channel_id: 0, password: null } });
        }
      }, 800);
    }
    this.s.emit("channel-error", { reason: b.reason });
  }

  handleChannelUpdated(b: Body): void {
    this.upsertChannel(b.channel);
    // The mode of the channel we are in may have just changed. Only for
    // the voice session: a background server would switch off the spatial
    // audio of the call we are actually in.
    if (this.s.carriesVoice()) audio.spatial.setProximityMode(this.proximityOf(this.s.channelId));
    this.s.gk.trackAll();
    this.s.emit("channel-updated", b.channel);
  }

  handleChannelUsers(b: Body): void {
    // Who is which account, also of people in rooms we are not in: a
    // direct message to them is kept only if we know.
    this.noteRows(b.users);
    this.s.emit("channel-users", { channel_id: b.channel_id, users: b.users });
  }

  // The lobby on a big relay (protocol 25): counts (passthrough.ts), pages and lookups, never whole
  handleLobbyPage(b: Body): void {
    this.noteRows(b.rows);
    this.s.emit("lobby-page", { rows: b.rows, next: b.next ?? null, total: b.total, sections: b.sections, prefix: b.prefix });
  }

  handleUsers(b: Body): void {
    this.noteRows(b.rows);
    this.s.emit("users", { rows: b.rows, gone: b.gone });
  }

  /** The rows of a list: who is which account, for the pins, and a bare id in `KeysOwed`
   *  goes by these. A first sight is checked against the pins. */
  private noteRows(users: unknown[]): void {
    this.s.account?.noteRoster(this.s, users);
    try {
      for (const row of this.s.signal.liveNoteRows(users)) {
        if (row.identity) this.s.account?.checkIdentity(this.s, row.user_id, row.identity);
      }
      // A keyholder line told before any list named its holders (after a relay restart) is
      // told again, named (A-1)
      for (const { name, payload } of this.s.signal.gkAgain()) this.s.emit(name, payload);
    } catch (e) {
      console.warn("could not read a list's rows:", e);
    }
  }

  /** Whether a channel id names a text channel, per the list the server sent. */
  isTextChannel(channelId: number): boolean {
    return this.channels.some((c) => c.channel_id === channelId && c.text);
  }

  private onUserList(channelId: number, users: { user_id: number; shares_history?: boolean }[]): void {
    // A text channel is a subscription, not a move: nothing below applies —
    // no media key, no room, no share, and we stay where we stand. No key work
    // starts from a list either: only who it names, and only so it can be drawn.
    if (this.isTextChannel(channelId)) {
      this.s.emit("user-list", { channel_id: channelId, users });
      return;
    }

    // A voice seat we did not ask this server for is refused, before anything
    // here changes: taking voice ends the call on whichever server had it and
    // opens the microphone into a room whose members, and so whose media key,
    // this server chooses. A move to another room by the server that carries the
    // call is refused the same way (dive 6 F7, types.ts `seatNeedsAsk`), and the
    // microphone closes at once rather than at the server's answer to the leave.
    if (seatNeedsAsk(channelId, voiceOwner === this.s, this.s.channelId) && !this.s.takeVoiceAsk()) {
      console.warn(`${this.s.server} seated us in voice channel ${channelId} unasked; leaving it`);
      if (voiceOwner === this.s) void audio.closeForLeave();
      this.s.sendControl({ JoinChannel: { channel_id: 0, password: null } });
      this.s.emit("channel-error", {
        reason: "The server put you in a voice channel you did not join — you were taken out of it again",
      });
      return;
    }

    // Moves we asked for (a join, a room we made, an invite we took) and kicks land here
    const oldChannel = this.s.channelId;
    this.s.channelId = channelId;
    // Before the move below, so what it does to the media lands on this
    // session's freshly attached modules.
    const tookVoice = channelId !== 0 && voiceOwner !== this.s;
    if (tookVoice) takeVoice(this.s);
    // The room we left is not ours to key any more; the one we joined is
    // The room we left is not ours to key any more: roster, the record of who
    // holds our chain there, and the chain itself — the same as walking out of
    // a text channel.
    if (oldChannel !== channelId) this.s.signal.forgetChannel(this.s.userId, oldChannel);
    this.s.signal.setMembers(channelId, Uint32Array.from(users.map((u) => u.user_id)));
    if (oldChannel !== channelId) {
      // The new channel's key comes from an existing member over Signal,
      // or we generate one if alone (below, once the user list is known)
      this.s.mediaKeys.clear();
      this.s.signal.resetChannel(this.s.userId, channelId);
      const anonymous = this.channels.find((c) => c.channel_id === channelId)?.anonymous;
      const sources = anonymous ? new Uint32Array() : this.s.messaging.historySources(users);
      // The old path asks each sharer once its sender key arrives; under the group key none
      // does, so the ask goes now, the DM way (`askHistory`)
      if (entryAsksHistory(this.s.gk.room(channelId), channelId)) this.s.messaging.askHistory(channelId, [...sources]);
      else this.s.signal.wantHistoryFrom(channelId, sources);
      if (this.s.watch.watchingUserId !== 0) {
        this.s.watch.watchingUserId = 0;
        this.s.watch.closeEdge();
        this.s.sendControl("StopWatchingScreenShare");
        this.s.emit("screen-share-force-stopped");
        if (this.s === voiceOwner) video.stopWatching();
      }
      // Our own share belonged to the old channel's members and its media key
      if (this.s === voiceOwner && share.sharing) share.stop();
    }
    // A fresh attach starts flat, so the room's mode is set even when the
    // channel id itself did not change.
    if (this.s === voiceOwner && (tookVoice || oldChannel !== channelId)) {
      audio.onChannelChanged(this.proximityOf(channelId));
    }
    // Out of voice, a kick included: close the mic. VAD and always-on would
    // otherwise keep capturing in a channel that carries no media.
    if (channelId === 0 && this.s === voiceOwner) {
      void audio.stopTransmit();
      detachVoice();
      gkPageState();
    }
    // The room's group key from the confirmed change on, whoever started it (plan part 5)
    this.s.gk.trackAll();

    // Only a room has a key dance to do; General's list costs nothing, and anyone in it
    // gets a session when there is something to say to them.
    if (roomAsksBundles(asksBundles(channelId, channelId), this.s.gk.room(channelId))) this.s.e2e.requestPrekeyBundlesForUsers(users);

    // Media keys never touch the server: the first member generates one,
    // everyone else receives it from a member over a pairwise Signal session
    // Which member mints it is the same election that picks who re-keys after
    // somebody leaves: the lowest user id in the roster. "Whoever is alone
    // here" was the old rule, but two people arriving in the same instant each
    // see the other in their first roster, so neither is alone and the channel
    // ends up with no key at all. Ids only increase, so a newcomer never mints
    // over a key that already exists.
    if (
      channelId !== 0 &&
      !this.s.mediaKeys.hasChannel(channelId) &&
      this.s.signal.mediaKeyMinter(channelId) === this.s.userId
    ) {
      this.s.e2e.mintMediaKey(channelId, 0);
    }

    this.s.emit("user-list", { channel_id: channelId, users });
  }

  /** Follow these text channels, whole or quiet, in one frame. It tells nobody, and a gate or
   *  a channel that is not there comes back in `TextJoined`'s `refused`, in the same words. */
  joinTextChannels(channels: number[], quiet: number[]): void {
    const sorted = (ids: number[]) => [...new Set(ids)].sort((a, b) => a - b);
    this.s.signal.liveSetQuiet(Uint32Array.from(quiet), true);
    this.s.sendControl({ JoinTextChannels: { channels: sorted(channels), quiet: sorted(quiet) } });
  }

  /** Take followed channels whole or quiet: going quiet is no exit, and whole again is
   *  answered like a join. */
  setQuiet(channels: number[], quiet: boolean): void {
    this.s.signal.liveSetQuiet(Uint32Array.from(channels), quiet);
    this.s.sendControl({ SetQuiet: { channels, quiet } });
  }
}
