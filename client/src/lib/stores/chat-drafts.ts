// What is written in a message box and not sent yet, per conversation: it is there again after a
// look at another chat, and after a connection drop. In memory only, and gone with the server
// (closed by hand) or with the conversation's chat.
//
// By the conversation's NAME, as the chat itself is kept (chat-state.ts `chatKey`): a restarted
// relay numbers its channels anew, and a draft must never come up in another one. A channel and
// a person of one name are two conversations here.

import { get, writable } from "svelte/store";
import { scoped } from "./scoped.js";

export type DraftKind = "channel" | "dm";

const drafts = scoped<Map<string, string>>(() => new Map(), { kept: true });

/** One message box's draft on a server. A thread's (`thread`, its first message's id) is beside
 *  its conversation's own. */
export function draftKey(kind: DraftKind, name: string, thread?: string): string {
  return JSON.stringify(thread === undefined ? [kind, name] : [kind, name, thread]);
}

/** The box of the thread `root` in the conversation whose own box is `key`. */
export function threadKey(key: string, root: string): string {
  return JSON.stringify([...(JSON.parse(key) as string[]).slice(0, 2), root]);
}

export function draftOf(server: string, key: string): string {
  return get(drafts.peek(server)).get(key) ?? "";
}

/** Everything not sent yet on `server`, for a way back after the server is gone from the list. */
export function draftsOf(server: string): Map<string, string> {
  return new Map(get(drafts.peek(server)));
}

/** What stands in the box now; nothing left in it is no draft. */
export function keepDraft(server: string, key: string, text: string): void {
  if (draftOf(server, key) === text) return;
  drafts.of(server).update((all) => {
    if (text) all.set(key, text);
    else all.delete(key);
    return all;
  });
}

/** The box whose words came back (`giveBackDraft`): the one on screen for it shows them. */
export const givenBack = writable<{ server: string; key: string } | null>(null);

/** Words that did not go, back where they were written, whichever box is on screen, unless
 *  something new stands there. Whether they are. */
export function giveBackDraft(server: string, key: string, words: string): boolean {
  if (!words || draftOf(server, key)) return false;
  keepDraft(server, key, words);
  givenBack.set({ server, key });
  return true;
}

/** The conversation's chat was deleted here: what was being written in it and its threads too. */
export function dropDrafts(server: string, kind: DraftKind, name: string): void {
  drafts.of(server).update((all) => {
    for (const key of [...all.keys()]) if (isIn(key, kind, name)) all.delete(key);
    return all;
  });
}

/** Every conversation's chat was deleted here. */
export function dropAllDrafts(): void {
  for (const server of get(drafts.all()).keys()) drafts.drop(server);
}

/** A channel was renamed: its drafts go with its chat. */
export function moveDrafts(server: string, from: string, to: string): void {
  drafts.of(server).update((all) => {
    for (const [key, text] of [...all]) {
      if (!isIn(key, "channel", from)) continue;
      all.delete(key);
      all.set(JSON.stringify(["channel", to, ...(JSON.parse(key) as string[]).slice(2)]), text);
    }
    return all;
  });
}

function isIn(key: string, kind: DraftKind, name: string): boolean {
  const [k, n] = JSON.parse(key) as string[];
  return k === kind && n === name;
}
