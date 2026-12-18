// Kicks, evictions and our admin state, as the backend reports them.

import { isAdmin } from "../stores/connection.js";
import { previewUsers, channelNameById } from "../stores/channels.js";
import { users } from "../stores/users.js";
import { addNotification } from "../stores/notifications.js";
import type { UserInfo } from "../types.js";
import { fromServer } from "../connect.js";
import { requestAllRosters } from "../stores/rosters.js";
import { adminLoad, type LoadReport } from "../stores/load.js";
import { isTextChannel, markKicked } from "../stores/channel-ui.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const moderationListeners = {
  // ── Moderation ──
  "admin-status": (server: string, data: { user_id: number; is_admin: boolean; own: boolean }) => {
    const { user_id: uid, is_admin } = data;
    // The backend says whether it is ours: a role admin's comes before
    // `connect` has answered with our id here
    if (data.own) {
      isAdmin.of(server).set(is_admin);
      if (is_admin) {
        addNotification(`${fromServer(server)}You are now a server admin`, "info");
        // An admin is answered about channels that refused us a moment ago,
        // and gets real names where we were given pseudonyms.
        requestAllRosters(server);
      }
    }
    const mark = (list: UserInfo[]) =>
      list.map((u) => (u.user_id === uid ? { ...u, is_admin } : u));
    users.of(server).update(mark);
    previewUsers.of(server).update(mark);
  },
  "admin-error": (server: string, data: { reason: string }) => {
    addNotification(`${fromServer(server)}Admin: ${data.reason}`, "error");
  },
  "kicked": (server: string, data: { channel_id: number; reason: string }) => {
    // From a voice channel the server moves us to its lobby, which is no
    // voice channel at all, and the user-list for it follows — that is
    // what ends voice here. From a text channel we only lose it.
    const name = channelNameById(server, data.channel_id);
    const from =
      name && isTextChannel(server, data.channel_id) ? `#${name}` : "the voice channel";
    addNotification(
      `${fromServer(server)}You were removed from ${from}: ${data.reason}`,
      "warning",
    );
    markKicked(server, data.channel_id);
  },
  // Out of a channel we may not enter any more: no mark, we follow it again if we may
  "evicted": (server: string, data: { channel_id: number; reason: string }) => {
    const name = channelNameById(server, data.channel_id);
    if (name) addNotification(`${fromServer(server)}You were removed from #${name}: ${data.reason}`, "warning");
  },
  // What the relay carries now, for the admin's Load tab (protocol 25)
  "admin-load": (server: string, report: LoadReport) => adminLoad.of(server).set(report),
};
