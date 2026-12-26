// Invites to a channel: one arriving, and the answer to one we sent.

import { get } from "svelte/store";
import { users } from "../stores/users.js";
import { blocked } from "../stores/blocks.js";
import { isBlocked } from "../block-rules.js";
import { addNotification } from "../stores/notifications.js";
import { pendingInvites } from "../stores/invites.js";
import { fromServer } from "../connect.js";
import { shortName } from "../username.js";
import { notifyUnfocused } from "../desktop-notify.js";
import { playPokeSound } from "../sounds.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const invitesListeners = {
  // Invite events
  "invite-received": (server: string, data: { channel_id: number; channel_name: string; invited_by: string }) => {
    // Dropped, never declined: a decline would tell them. An invite has
    // only the name to go by.
    if (isBlocked(get(blocked.peek(server)), { username: data.invited_by }, false)) return;
    const again = get(pendingInvites).some((i) => i.server === server && i.channel_id === data.channel_id);
    pendingInvites.update((inv) => [
      ...inv.filter((i) => !(i.server === server && i.channel_id === data.channel_id)),
      {
        server,
        channel_id: data.channel_id,
        channel_name: data.channel_name,
        invited_by: data.invited_by,
      },
    ]);
    if (again) return;
    playPokeSound();
    notifyUnfocused(
      `${fromServer(server)}${shortName(data.invited_by)} invites you`,
      `#${data.channel_name}`,
      { server, kind: "channel", name: data.channel_name },
    );
  },
  "invite-accepted": (server: string, data: { channel_id: number; user_id: number }) => {
    const userName =
      get(users.peek(server)).find((u) => u.user_id === data.user_id)?.username ?? "User";
    addNotification(`${fromServer(server)}${shortName(userName)} accepted your invite`, "info");
  },
  "invite-declined": (server: string) => {
    addNotification(`${fromServer(server)}Your invite was declined`, "warning");
  },
};
