// Chat history: what is kept (in memory: the browser has no vault), and what is shared
// with others who join.
// Each entry mirrors the Tauri command of the same name.

import { onShareMoved, updateConfig } from "../config";
import { emit as emitEvent } from "../events";
import * as session from "../session";
import { bool, fail, ids, need, u32 } from "./args";
import type { Handler } from "./args";

const WEB_NO_CHAT_HISTORY = "Chat history is not available in the web client";

/** The switch moved: every open server. None is not a failure: the flag goes out again on
 *  the next connect, from the config already written. */
function moveShare(on: boolean): void {
  for (const s of session.allSessions()) {
    // A switch that does not count here is no news to this relay
    if (!on || s.mayShare()) s.sendControl({ SetHistorySharing: { enabled: on } });
    // The same consent hands our older keys to who joins a channel's log.
    s.account?.setShare(on);
  }
}

onShareMoved((on) => {
  moveShare(on);
  emitEvent("share-switch", on);
});

export const historyCommands: Record<string, Handler> = {
  send_channel_history: ({ server, channelId, targetUserId, messages, sealed }) => {
    if (!Array.isArray(messages)) fail("invalid messages");
    need(server).messaging.sendChannelHistory(u32(channelId, "channelId"), u32(targetUserId, "targetUserId"), messages, sealed === true);
  },
  request_channel_history: ({ server, channelId, targetUserIds }) =>
    need(server).messaging.requestChannelHistory(u32(channelId, "channelId"), ids(targetUserIds, "targetUserIds")),
  set_history_sharing: ({ enabled }) => {
    moveShare(bool(enabled, "enabled"));
  },

  save_chat_messages: () => {},
  log_read_saved: () => {},
  clear_chat_history: () => {},
  get_chat_history_status: () => ({ path_configured: false, current_path: "", file_exists: false }),
  browse_chat_history_directory: () => null,
  unlock_chat_history: () => fail(WEB_NO_CHAT_HISTORY),
  create_chat_history: () => fail(WEB_NO_CHAT_HISTORY),
  delete_chat_history: () => fail(WEB_NO_CHAT_HISTORY),
  set_chat_history_path: () => fail(WEB_NO_CHAT_HISTORY),
  check_path_status: () => fail(WEB_NO_CHAT_HISTORY),
  set_chat_history_disabled: ({ disabled }) => {
    const value = bool(disabled, "disabled");
    updateConfig((c) => {
      c.chat_history_disabled = value;
    });
  },
};
