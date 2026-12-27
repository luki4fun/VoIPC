// Keys as the backend reports them: the media key, identity changes, who reads a channel, key warnings.

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { channels, channelNameById } from "../stores/channels.js";
import { users } from "../stores/users.js";
import { account } from "../stores/account.js";
import { addNotification } from "../stores/notifications.js";
import { addChannelMessage } from "../stores/chat.js";
import { fromServer } from "../connect.js";
import { exchangedKey, textSeats } from "../stores/rosters.js";
import { goesByList } from "../follow-rules.js";
import { noteReaders, type NamedReader } from "../stores/noticing.js";
import { confirmAction } from "../stores/confirm.js";
import { shortName } from "../username.js";
import { dropMediaKeyWait, showMediaKeyWait } from "../stores/media-key-wait.js";
import { setUnreadable } from "../stores/key-health.js";
import { bareRow } from "../stores/chat-arrival.js";

/** Channels already told nobody else is there, this run. */
const nobodyHereSaid = new Set<string>();

/** What each of this area's server events does, by name (`listenTable`). */
export const e2eListeners = {
  "media-key-missing": (server: string) => showMediaKeyWait(server),
  "media-key-installed": (server: string) => dropMediaKeyWait(server),
  // Whose media does not open here (the whole list each time): their tiles are marked, and
  // the call says so once
  "media-unreadable": (server: string, data: { users?: number[] }) => setUnreadable(server, data.users ?? []),
  // `name` comes with an account's change, which may be somebody away.
  // `as_guest`: a name first met as an account turned up without one.
  "identity-key-changed": (server: string, data: { user_id?: number | null; name?: string; as_guest?: boolean; replaced?: boolean }) => {
    const uid = data.user_id;
    const name =
      (uid != null ? get(users.peek(server)).find((u) => u.user_id === uid)?.username : undefined) ??
      data.name ??
      `User ${uid}`;
    addNotification(
      data.as_guest
        ? `${fromServer(server)}Security warning: ${name} is not signed in as the account you know by that name. ` +
            `Ask them by phone or in person before you trust it.`
        : data.replaced
        ? `${fromServer(server)}${name} is another account now: the one you knew by that name was deleted, or this ` +
            `server gave the name to someone else. Ask them by phone or in person before you trust its messages.`
        : `${fromServer(server)}Security warning: ${name} has a new encryption key. A new device or a new install does that, and so ` +
            `does somebody else who uses the name. Ask them by phone or in person if it was them.`,
      "error",
      0,
    );
  },
  // This device just handed these its key: said where who reads is what matters
  "key-readers": (server: string, data: { channel_id: number; readers: NamedReader[] }) => {
    noteReaders(server, data.channel_id, data.readers);
    const channel = get(channels.peek(server)).find((c) => c.channel_id === data.channel_id);
    if (!goesByList(channel, get(textSeats.peek(server)).get(data.channel_id)?.gated)) return;
    for (const r of data.readers) {
      if (r.user_id) exchangedKey(server, data.channel_id, bareRow(data.channel_id, r.user_id, r.name, r.account));
    }
  },
  // On mobile data past what is fair to spend unasked: a person says whether it goes
  "key-job-ask": async (server: string, data: { channel_id: number; people: number; bytes: number }) => {
    const where = channelNameById(server, data.channel_id);
    const megabytes = (data.bytes / 1_000_000).toFixed(1);
    const go = await confirmAction({
      title: "Use mobile data?",
      body: `${data.people} people are online in #${where}, so sending this uses about ${megabytes} MB of mobile data.`,
      confirm: "Send",
    });
    invoke("key_job_answer", { server, channelId: data.channel_id, go }).catch((e: unknown) =>
      console.warn("could not answer about the key job:", e),
    );
  },
  // A first post with nobody to hand a key to: once a connection, and only if it is true
  "nobody-here": (server: string, data: { channel_id: number }) => {
    const channel = get(channels.peek(server)).find((c) => c.channel_id === data.channel_id);
    if (!channel || (channel.log && get(account.peek(server))?.cloud)) return;
    const said = `${server}/${data.channel_id}`;
    if (nobodyHereSaid.has(said)) return;
    nobodyHereSaid.add(said);
    addChannelMessage(server, channel.name, {
      user_id: 0,
      username: "",
      content: "Nobody else is here now, and no copy is kept: only you hold this.",
      timestamp: Date.now(),
      kind: "notice",
    });
  },
  // What a writer's device would not do, or could not: said once each. A gate gone is said
  // by `gateNoted`, which remembers it across connections.
  "key-warning": (server: string, data: { kind: "gate-gone" | "guest-in-gate" | "unlisted"; channel_id: number }) => {
    const where = channelNameById(server, data.channel_id);
    const channel = where ? `#${where}` : "this channel";
    const said = {
      "gate-gone": null,
      "guest-in-gate": `The server named a guest as a reader of ${channel}, which has a gate. They got no key.`,
      unlisted: `The server named someone as a reader of ${channel} whom it has never listed. They got no key.`,
    }[data.kind];
    if (said) addNotification(`${fromServer(server)}${said}`, "warning");
  },
  // Who can read what we write in a channel's stored log, said where it
  // happens: nobody gets our keys without the user seeing their name.
  "log-readers": (server: string, d: { conv: string; names: string[]; history: boolean }) => {
    const ch = get(channels.peek(server)).find((c) => c.log === d.conv);
    if (!ch || d.names.length === 0) return;
    const names = d.names.map((n) => shortName(n) || "someone").join(", ");
    addChannelMessage(server, ch.name, {
      user_id: 0,
      username: "",
      content: d.history
        ? `${names} can now read your kept messages here, earlier ones included`
        : `Your kept messages here can be read by ${names}`,
      timestamp: Date.now(),
      kind: "notice",
    });
  },
};
