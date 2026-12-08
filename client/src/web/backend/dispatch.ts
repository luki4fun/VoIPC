// Routes each server message to the part of the session that handles it. The ones the UI
// takes as they are go through passthrough.ts first; network.rs routes the same on the desktop.

import { audio } from "./audio";
import { share } from "./share";
import type { Session } from "./session";

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;
const toBytes = (v: number[] | Uint8Array): Uint8Array => (v instanceof Uint8Array ? v : Uint8Array.from(v));
type Handler = (s: Session, b: Body, payload: Uint8Array, tag: string) => void;

/** Each message's handler, by its tag. */
export const handlers: Record<string, Handler> = {
  Authenticated: (s, b) => s.handleAuthenticated(b),
  GroupKeys: (s, b) => s.gk.handleGroupKeys(b),
  AuthStep: (s, b) => s.handleAuthStep(b),
  Account: (s, b) => s.handleAccount(b),
  AuthError: (s, b) => s.auth?.reject(new Error(`Authentication failed: ${b.reason}`)),
  Refused: (s, b) => s.handleRefused(b),
  Restrictions: (s, b) => s.handleRestrictions(b),
  ReportTakers: (s, b) => s.handleReportTakers(b),
  ChannelList: (s, b) => s.roster.handleChannelList(b),
  ChannelListMore: (s, b) => s.roster.handleChannelListMore(b),
  UserList: (s, b) => s.roster.handleUserList(b),
  UserJoined: (s, b) => s.roster.handleUserJoined(b),
  UserUpdated: (s, b) => s.roster.handleUserUpdated(b),
  UserLeft: (s, b) => s.roster.handleUserLeft(b),
  // Reply to the server keepalive to prevent the idle disconnect
  Ping: (s, b) => s.sendControl({ Ping: { timestamp: b.timestamp } }),
  Pong: (s, b) => s.handlePong(b),
  ServerShutdown: (s, b) => s.handleServerShutdown(b),
  MovedToChannel: () => {},
  ChannelCreated: (s, b) => s.roster.handleChannelCreated(b),
  ChannelDeleted: (s, b) => s.roster.handleChannelDeleted(b),
  ChannelError: (s, b) => s.roster.handleChannelError(b),
  ChannelUpdated: (s, b) => s.roster.handleChannelUpdated(b),
  ChannelUsers: (s, b) => s.roster.handleChannelUsers(b),
  LobbyPage: (s, b) => s.roster.handleLobbyPage(b),
  Users: (s, b) => s.roster.handleUsers(b),
  PokeReceived: (s, b) => s.messaging.onPokeReceived(b.from_user_id, b.from_username, toBytes(b.ciphertext), b.message_type, b.account ?? null),
  ScreenShareStarted: (s, b) => s.handleScreenShareStarted(b),
  WatchingScreenShare: (s, b) => s.watch.handleWatchingScreenShare(b),
  StoppedWatchingScreenShare: (s, b) => s.watch.handleStoppedWatchingScreenShare(b),
  WatchAt: (s, b) => s.watch.onWatchAt(b.sharer_user_id, b.placement, b.edge),
  // A viewer needs an IDR now
  KeyframeRequested: (s) => {
    if (s.carriesVoice()) share.requestKeyframe();
  },
  // A viewer of our share lost frames: a majority of them steps the encoder down
  VideoLossReported: (s, b) => {
    if (s.carriesVoice()) share.onLossReport(b.viewer_user_id, b.frames_dropped);
  },
  // How many watch our share: the UI shows it, the ladder counts reports against it
  ViewerCountChanged: (s, b) => s.handleViewerCountChanged(b),
  // Above 8 viewers, in place of each one's report: a majority steps it down
  VideoLossSummary: (s, b) => {
    if (s.carriesVoice()) share.onLossSummary(b.reporters, b.viewers);
  },
  // The relay's count of our voice's last second (protocol 27): the uplink figure and
  // the lossy listeners (the stats panel). The browser cannot send DRED, so nothing
  // switches here.
  VoiceLossSummary: (s, b) => {
    if (s.carriesVoice()) audio.mixer.onVoiceLossSummary(b.uplink_permille, b.listeners, b.lossy_listeners);
  },
  // The relay's counts of our viewers' links (protocol 28): most of them dropped for or behind
  // steps the encoder down
  ShareLinkSummary: (s, b) => {
    if (s.carriesVoice()) share.onLinkSummary(b.viewers, b.dropped, b.behind);
  },
  // Protocol 28's codec set: this page picks no codec by its viewers yet
  ShareViewerCodecs: () => {},
  // Cameras (1.17): whose is on in our room (camera-view.ts), and what the relay says of ours
  // (camera.ts). Only the connection that carries the call has a camera, or watches one
  CameraStarted: (s, b) => s.cameras.handleCameraStarted(b),
  CameraStopped: (s, b) => s.cameras.handleCameraStopped(b),
  CameraViewerCount: (s, b) => s.camera.onViewerCount(b.count),
  CameraKeyframeRequested: (s) => s.camera.onKeyframeRequested(),
  CameraLinkSummary: (s, b) => s.camera.onLinkSummary(b.viewers, b.reporters, b.dropped, b.behind),
  CameraRefused: (s, b) => s.camera.onRefused(b.reason),
  ScreenShareError: (s, b) => s.handleScreenShareError(b),
  PreKeyBundle: (s, b) => s.e2e.handlePreKeyBundle(b),
  TextJoined: (s, b, payload) => s.handleTextJoined(b, payload),
  PreKeysLow: (s, _b, payload) => s.live.frame(payload),
  KeysOwed: (s, _b, payload) => s.live.frame(payload),
  SessionAsked: (s, _b, payload) => s.live.frame(payload),
  SessionHello: (s, _b, payload) => s.live.frame(payload),
  TextKeyReceived: (s, _b, payload) => s.live.frame(payload),
  KeyWanted: (s, _b, payload) => s.live.frame(payload),
  ChannelPage: (s, _b, payload) => s.live.frame(payload),
  ChannelMarks: (s, _b, payload) => s.live.frame(payload),
  Evicted: (s, _b, payload) => s.live.frame(payload),
  ChannelExits: (s, _b, payload) => s.live.frame(payload),
  TextPost: (s, _b, payload) => s.live.frame(payload),
  MemberGone: (s, b, payload) => s.handleMemberGone(b, payload),
  PreKeyBundleUnavailable: (s, b) => s.e2e.handlePreKeyBundleUnavailable(b),
  DirectMessageUndelivered: (s, b) => s.messaging.handleDirectMessageUndelivered(b),
  EncryptedDirectChatMessage: (s, b) => s.messaging.onEncryptedDirectMessage(
    b.from_user_id,
    b.from_username,
    b.to_user_id,
    toBytes(b.ciphertext),
    b.message_type,
    Number(b.timestamp),
    b.account ?? null,
  ),
  EncryptedChannelChatMessage: (s, b) => s.messaging.onEncryptedChannelMessage(
    b.channel_id,
    b.user_id,
    b.username,
    toBytes(b.ciphertext),
    Number(b.timestamp),
  ),
  SenderKeyReceived: (s, b) => s.e2e.onSenderKeyReceived(b.channel_id, b.from_user_id, toBytes(b.distribution_message), b.message_type),
  MediaKeyReceived: (s, b) => s.e2e.onMediaKeyReceived(b.channel_id, b.from_user_id, toBytes(b.encrypted_media_key), b.message_type),
  AdminStatus: (s, b) => s.handleAdminStatus(b),
  ChannelHistoryReceived: (s, b) => s.messaging.onChannelHistoryReceived(
    b.channel_id,
    b.from_user_id,
    b.from_username,
    toBytes(b.ciphertext),
    b.message_type,
  ),
  FileUploadReady: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileStored: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileReady: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileRefused: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileWanted: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileSeeking: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  FileUnavailable: (s, b, _payload, tag) => s.files?.onMessage(tag, b),
  EmoteList: (s, b, _payload, tag) => s.emotes?.onMessage(tag, b),
  EmoteTicket: (s, b, _payload, tag) => s.emotes?.onMessage(tag, b),
  EmoteError: (s, b, _payload, tag) => s.emotes?.onMessage(tag, b),
};
