// What was cleared or purged, by name: the marks that keep a merge or a late copy from bringing
// it back.

import { get } from "svelte/store";
import type { ChatMessage } from "../types.js";
import { clearedBefore } from "./chat-state.js";

/** Where a writer's tombstone is remembered: beside the chat's own mark. */
export function purgeMarkKey(key: string, account: string): string {
  return `${key}\u0001${account}`;
}

/** The mark for hand-off copies that name a writer (`purgeWritten`): they
 *  carry no account, only the name. */
export function namedMark(key: string, writerName: string): string {
  return purgeMarkKey(key, `n:${writerName}`);
}

/** Whether `msg`'s writer deleted it (`purgeWritten`): by its account, or for
 *  a member's copy, which carries none, by the name it gives. */
export function purged(key: string, msg: ChatMessage): boolean {
  const mark = msg.account
    ? purgeMarkKey(key, msg.account)
    : msg.kind === "shared"
      ? namedMark(key, msg.username)
      : undefined;
  return mark !== undefined && msg.timestamp <= (get(clearedBefore).get(mark) ?? 0);
}
