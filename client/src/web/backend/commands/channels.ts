// Channels: joining, leaving, creating and changing them, and the lists that show them.
// Each entry mirrors the Tauri command of the same name.

import { audio } from "../audio";
import { standsIn, voiceSession } from "../call";
import { setMetered } from "../page";
import { share } from "../share";
import { bool, byteLength, fail, ids, need, optStr, proximityMode, str, u32 } from "./args";
import type { Handler } from "./args";

/** Where a lobby page ended (protocol 25), or null from the start. */
function lobbyCursor(v: unknown): { section: number; name: string; user_id: number } | null {
  if (v === null || v === undefined) return null;
  if (typeof v !== "object") fail("invalid after");
  const c = v as Record<string, unknown>;
  const section = u32(c.section, "after.section");
  if (section > 0xffff) fail("invalid after.section");
  return { section, name: str(c.name, "after.name"), user_id: u32(c.user_id, "after.user_id") };
}

/** Account ids: 16 bytes each. */
function accountIds(v: unknown): number[][] {
  if (!Array.isArray(v)) fail("invalid accounts");
  return v.map((a) => {
    if (!Array.isArray(a) || a.length !== 16) fail("invalid account");
    return a.map((b) => (Number.isInteger(b) && b >= 0 && b <= 255 ? (b as number) : fail("invalid account")));
  });
}

export const channelsCommands: Record<string, Handler> = {
  join_channel: async ({ server, channelId, password }) => {
    const s = need(server);
    const channel = u32(channelId, "channelId");
    // Subscribing to a text channel is not a move, so it costs no share and no
    // viewer: only a voice join does (roster.ts onUserList tears down the rest).
    if (!s.roster.isTextChannel(channel)) {
      // The room we stand in, the call on this session: no move, nothing sent, nothing ends
      if (standsIn(s, channel)) return;
      // Leaving the call ends what we watch here. A move to another room ends it once the relay
      // confirms it (roster.ts), since one it refuses leaves us where we are
      if (channel === 0) s.watch.stopWatchingScreenShare();
      // Leaving the call: our share and the camera's device end here, as the microphone below
      if (channel === 0 && voiceSession() === s) {
        share.stop();
        s.camera.stop();
      }
      if (channel !== 0) s.askVoice();
      // Leaving the call: the microphone shuts here, not when the relay answers, and stays
      // shut until it does (dive 6 F10). The room's state still waits for the answer
      else if (voiceSession() === s) await audio.closeForLeave();
    }
    s.sendControl({ JoinChannel: { channel_id: channel, password: optStr(password, "password") } });
  },
  leave_channel: ({ server, channelId }) =>
    need(server).sendControl({ LeaveChannel: { channel_id: u32(channelId, "channelId") } }),
  join_text_channels: ({ server, channels, quiet }) =>
    need(server).roster.joinTextChannels(ids(channels, "channels"), ids(quiet, "quiet")),
  set_quiet: ({ server, channels, quiet }) => need(server).roster.setQuiet(ids(channels, "channels"), bool(quiet, "quiet")),
  request_channel_page: ({ server, channelId, after }) =>
    need(server).sendControl({ RequestChannelPage: { channel_id: u32(channelId, "channelId"), after: u32(after, "after") } }),
  request_lobby_page: ({ server, after, prefix }) =>
    need(server).sendControl({ RequestLobbyPage: { after: lobbyCursor(after), prefix: str(prefix ?? "", "prefix") } }),
  lookup_users: ({ server, ids: asked, names, accounts }) => {
    const n = Array.isArray(names) ? names.map((x) => str(x, "names")) : fail("invalid names");
    need(server).sendControl({ LookupUsers: { ids: ids(asked, "ids"), names: n, accounts: accountIds(accounts) } });
  },
  watch_lobby: ({ server, on }) => need(server).sendControl({ WatchLobby: { on: bool(on, "on") } }),
  set_metered: ({ metered }) => setMetered(bool(metered, "metered")),
  key_job_answer: ({ server, channelId, go }) => need(server).live.keyJobAnswer(u32(channelId, "channelId"), bool(go, "go")),
  create_channel: ({ server, name, password, proximity, anonymous, text }) => {
    const channelName = str(name, "name");
    if (channelName.length === 0 || byteLength(channelName) > 128) fail("channel name must be 1-128 characters");
    const pw = optStr(password, "password");
    if (pw !== null && byteLength(pw) > 128) fail("password too long");
    const isText = text == null ? false : bool(text, "text");
    const s = need(server);
    // The server seats the creator in a new voice channel
    if (!isText) s.askVoice();
    s.sendControl({
      CreateChannel: {
        name: channelName,
        password: pw,
        proximity: proximityMode(proximity),
        anonymous: anonymous == null ? false : bool(anonymous, "anonymous"),
        text: isText,
      },
    });
  },
  set_channel_password: ({ server, channelId, password }) =>
    need(server).sendControl({
      SetChannelPassword: { channel_id: u32(channelId, "channelId"), password: optStr(password, "password") },
    }),
  set_channel_proximity: ({ server, channelId, proximity }) =>
    need(server).sendControl({
      SetChannelProximity: {
        channel_id: u32(channelId, "channelId"),
        proximity: proximityMode(proximity),
      },
    }),
  // null leaves an option as it is, so the dialog only sends what changed
  // `options`: voipc_protocol ChannelOptions, the names as on the wire.
  set_channel_options: ({ server, channelId, options }) => {
    const o = (options ?? {}) as Record<string, unknown>;
    const flag = (name: string) => (o[name] == null ? null : bool(o[name], name));
    const secs = (name: string) => (o[name] == null ? null : u32(o[name], name));
    need(server).sendControl({
      SetChannelOptions: {
        channel_id: u32(channelId, "channelId"),
        options: {
          hidden: flag("hidden"),
          anonymous: flag("anonymous"),
          screen_share: flag("screen_share"),
          hide_members: flag("hide_members"),
          routed: flag("routed"),
          message_ttl_secs: secs("message_ttl_secs"),
          announce: flag("announce"),
          slow_mode_secs: secs("slow_mode_secs"),
          nsfw: flag("nsfw"),
          cameras: flag("cameras"),
        },
      },
    });
  },
  kick_user: ({ server, channelId, userId }) =>
    need(server).sendControl({ KickUser: { channel_id: u32(channelId, "channelId"), user_id: u32(userId, "userId") } }),
  profiles_get: ({ server, accounts }) =>
    need(server).sendControl({ ProfilesGet: { accounts } }),
  report_takers_get: ({ server }) => need(server).sendControl("ReportTakersGet"),
  profile_picture_get: ({ server, hash }) =>
    need(server).sendControl({ ProfilePictureGet: { hash } }),
  request_channel_users: ({ server, channelId }) =>
    need(server).sendControl({ RequestChannelUsers: { channel_id: u32(channelId, "channelId") } }),
  send_invite: ({ server, channelId, targetUserId }) =>
    need(server).sendControl({
      SendInvite: { channel_id: u32(channelId, "channelId"), target_user_id: u32(targetUserId, "targetUserId") },
    }),
  accept_invite: ({ server, channelId }) => {
    const s = need(server);
    s.askVoice();
    s.sendControl({ AcceptInvite: { channel_id: u32(channelId, "channelId") } });
  },
  decline_invite: ({ server, channelId }) =>
    need(server).sendControl({ DeclineInvite: { channel_id: u32(channelId, "channelId") } }),
};
