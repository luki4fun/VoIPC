// Chat posts and pokes.
// Each entry mirrors the Tauri command of the same name.

import { messageId, need, refs, str, u32 } from "./args";
import type { Handler } from "./args";

export const chatCommands: Record<string, Handler> = {
  send_poke: ({ server, targetUserId, message }) =>
    need(server).messaging.sendPoke(u32(targetUserId, "targetUserId"), str(message, "message")),
  send_channel_message: ({ server, content, channelId, ttlSecs, replyTo, thread, file, fwd, event, messageId: id }) =>
    need(server).messaging.sendChannelMessage(
      str(content, "content"),
      channelId == null ? undefined : u32(channelId, "channelId"),
      ttlSecs == null ? undefined : u32(ttlSecs, "ttlSecs"),
      refs(replyTo, thread, file, fwd, event),
      messageId(id),
    ),
  send_direct_message: ({ server, targetUserId, content, ttlSecs, replyTo, thread, file, fwd, event, messageId: id }) =>
    need(server).messaging.sendDirectMessage(
      u32(targetUserId, "targetUserId"),
      str(content, "content"),
      ttlSecs == null ? undefined : u32(ttlSecs, "ttlSecs"),
      refs(replyTo, thread, file, fwd, event),
      messageId(id),
    ),
};
