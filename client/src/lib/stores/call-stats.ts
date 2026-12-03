// The call's stats panel (1.15 T5.1): asked of the backend only while the panel is open,
// counted from when the call began. Counts only, all on this device.

import { derived, readable, type Readable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";

import { sinceJoin, type CallStats } from "../call-stats.js";
import { voiceChannel, voiceServer } from "./channels.js";

const POLL_MS = 2000;

/** The counts when the call in progress began; null until the first answer. */
let base: CallStats | null = null;

/** The call: its server and channel. A new one takes a new base. */
const call: Readable<string | null> = derived([voiceServer, voiceChannel], ([$server, $channel]) =>
  $server !== null && $channel ? `${$server}:${$channel.channel_id}` : null,
);

call.subscribe(($call) => {
  base = null;
  if ($call === null) return;
  invoke<CallStats>("get_call_stats")
    .then((s) => {
      if (base === null) base = s;
    })
    .catch(() => {});
});

/** The call's numbers, every 2 s while something reads them (the open panel); null until
 *  the first answer, and while there is no call. */
export const callStats: Readable<CallStats | null> = readable<CallStats | null>(null, (set) => {
  const poll = () => {
    invoke<CallStats>("get_call_stats")
      .then((s) => set(sinceJoin(s, base)))
      .catch(() => set(null));
  };
  poll();
  const timer = setInterval(poll, POLL_MS);
  return () => clearInterval(timer);
});
