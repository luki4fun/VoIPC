// Why nobody hears us in the call, whatever our microphone does: a gate that lets us only listen,
// or a moderator's hold. The relay drops the voice either way; the talk buttons say so.

import { derived, type Readable } from "svelte/store";
import { heldLine } from "../restrict-rules.js";
import { voiceListenOnly } from "./channel-ui.js";
import { voiceChannel } from "./channels.js";
import { voiceRestriction } from "./restrictions.js";

export interface Unheard {
  /** On the button. */
  label: string;
  why: string;
}

export const unheard: Readable<Unheard | null> = derived(
  [voiceChannel, voiceListenOnly, voiceRestriction],
  ([channel, listenOnly, held]) => {
    if (channel && listenOnly.has(channel.channel_id))
      return { label: "You can only listen here", why: "This channel's groups say who speaks; nobody hears you here" };
    return held?.voice ? { label: "Nobody hears you", why: heldLine(held, "voice", Date.now()) } : null;
  },
);
