// What a screen reader is told of the open conversation: the lines others write in it now.
// ChatPanel.svelte has them in a hidden live region.

import { get, writable } from "svelte/store";
import { notificationBody } from "../chat-rules.js";
import type { ChatMessage } from "../types.js";
import { shortName } from "../username.js";

/** How long lines stay, and how long the next ones wait for them. Then they go: a message with
 *  a timer must not outlive it here. */
const HEARD_MS = 3000;
/** More than this at once is a busy channel, and only counted. */
const READ_OUT = 3;
/** Long enough for nearly every message; nobody listens to a pasted log. */
const LONGEST = 500;

export const spokenLines = writable<readonly string[]>([]);

let waiting: { onScreen: () => boolean; who: string; line: string }[] = [];
let timer: ReturnType<typeof setTimeout> | undefined;

/** `m` of `from` came just now, in the conversation that `onScreen` asks about. */
export function sayNew(onScreen: () => boolean, from: string, m: Pick<ChatMessage, "content" | "file" | "fwd">): void {
  if (!onScreen()) return;
  const who = shortName(from);
  // `plainText` hides a spoiler behind blocks, which would be read out one by one
  waiting.push({ onScreen, who, line: `${who}: ${notificationBody(m, LONGEST).replaceAll("▒▒▒", "spoiler")}` });
  if (timer === undefined) next();
}

function next(): void {
  timer = undefined;
  // They may have gone to another conversation since
  const now = waiting.filter((w) => w.onScreen());
  waiting = [];
  if (now.length === 0) {
    if (get(spokenLines).length > 0) spokenLines.set([]);
    return;
  }
  const lines = now.map((w) => w.line);
  spokenLines.set(now.length > READ_OUT ? [`${now.length} new messages, the last from ${now.at(-1)!.who}`] : lines);
  timer = setTimeout(next, HEARD_MS);
}
