// The server messages the UI takes as they are: each one's event, and what of the message it carries.
// network.rs emits the same events; the messages with rules of their own stay in session.ts.

import { postsMarks } from "./posts-marks";

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;

/** A list of bans: u64s may arrive as BigInt, plain numbers for the UI (types.ts BanInfo). */
function banRows(bans: unknown): unknown[] {
  return (
    bans as {
      id: bigint | number;
      account: boolean;
      label: string;
      reason: string;
      by: string;
      created_at: bigint | number;
      expires_in_secs?: bigint | number | null;
    }[]
  ).map((x) => ({
    id: Number(x.id),
    account: x.account,
    label: x.label,
    reason: x.reason,
    by: x.by,
    created_at: Number(x.created_at),
    expires_in_secs: x.expires_in_secs == null ? null : Number(x.expires_in_secs),
  }));
}

/**
 * A LoadReport for the Load tab, which does sums with it: its u64s arrive as
 * BigInt (decodeServerMsg), and BigInt does not mix with numbers.
 */
function loadReport(report: Body): unknown {
  const plain = (o: Body): Body =>
    Object.fromEntries(Object.entries(o).map(([k, v]) => [k, typeof v === "bigint" ? Number(v) : v]));
  return {
    ...plain(report),
    shares: (report.shares ?? []).map(plain),
    edges: (report.edges ?? []).map(plain),
    groups: (report.groups ?? []).map(plain),
  };
}

/** Each message's event, and what of the message that event carries. */
export const passthrough: Record<string, [event: string, carry: (b: Body) => unknown]> = {
  Profiles: ["profiles", (b) => b.profiles],
  ProfilePicture: ["profile-picture", (b) => ({ hash: b.hash, image: b.image })],
  ServerProfile: ["server-profile", (b) => ({ name: b.name, description: b.description, icon: b.icon })],
  MentionPower: ["mention-power", (b) => ({ user_ids: b.user_ids, on: b.on })],
  MyBadges: ["my-badges", (b) => b.badges],
  ChatMods: ["chat-mods", (b) => ({ mods: b.mods })],
  PostsHidden: ["posts-hidden", (b) => ({ marks: postsMarks(b.marks) })],
  GroupStyles: ["group-styles", (b) => b.groups],
  ChannelLayout: ["channel-layout", (b) => ({ categories: b.categories, channels: b.channels })],
  ListenOnly: ["listen-only", (b) => ({ channel_id: b.channel_id, on: b.on })],
  UserMuted: ["user-muted", (b) => ({ user_id: b.user_id, muted: b.muted })],
  UserDeafened: ["user-deafened", (b) => ({ user_id: b.user_id, deafened: b.deafened })],
  UserHistorySharing: ["user-history-sharing", (b) => ({ user_id: b.user_id, enabled: b.enabled })],
  Kicked: ["kicked", (b) => ({ channel_id: b.channel_id, reason: b.reason })],
  // The lobby on a big relay (protocol 25): counts, pages and lookups, never whole
  ChannelCounts: ["channel-counts", (b) => ({ counts: b.counts })],
  AdminLoad: ["admin-load", (b) => loadReport(b.report)],
  WatchRefused: ["watch-refused", (b) => ({ sharer_user_id: b.sharer_user_id, reason: b.reason })],
  InviteReceived: ["invite-received", (b) => ({
    channel_id: b.channel_id,
    channel_name: b.channel_name,
    invited_by: b.invited_by,
  })],
  InviteAccepted: ["invite-accepted", (b) => ({ channel_id: b.channel_id, user_id: b.user_id })],
  InviteDeclined: ["invite-declined", (b) => ({ channel_id: b.channel_id, user_id: b.user_id })],
  ScreenShareStarted: [
    "screenshare-started",
    (b) => ({ user_id: b.user_id, username: b.username, resolution: b.resolution }),
  ],
  ScreenShareStopped: ["screenshare-stopped", (b) => ({ user_id: b.user_id })],
  // The page ends our share on it (events/share.ts), capture and all
  ScreenShareError: ["screenshare-error", (b) => ({ reason: b.reason })],
  IdentityKeyChanged: ["identity-key-changed", (b) => ({ user_id: b.user_id, new_identity_key: b.new_identity_key })],
  AdminError: ["admin-error", (b) => ({ reason: b.reason })],
  AdminBans: ["admin-bans", (b) => ({ bans: banRows(b.bans) })],
  AdminBansPaged: ["admin-bans-page", (b) => ({ search: b.search, offset: b.offset, total: b.total, bans: banRows(b.bans) })],
  // The server closes the session right after; the UI must not auto-reconnect
  Disconnected: ["server-disconnected", (b) => ({ reason: b.reason })],
  ChannelHistoryRequested: ["channel-history-requested", (b) => ({ channel_id: b.channel_id, from_user_id: b.from_user_id })],
};
