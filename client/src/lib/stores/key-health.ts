// Whose media does not open on this device (`media-unreadable`, the backends' key health): per
// server who, and the one line about the call while it lasts, as media-key-wait.ts keeps its own.

import { get, type Readable } from "svelte/store";
import { scoped } from "./scoped.js";
import { voiceServer } from "./channels.js";
import { users } from "./users.js";
import { addNotification, removeNotification } from "./notifications.js";
import { shortName } from "../username.js";
import { unreadableLine } from "../key-health-rules.js";

/** Whose sound and picture do not open here, on that server. */
export const unreadableOf = scoped<ReadonlySet<number>>(() => new Set());
/** Whose do not, in the call. */
export const unreadable: Readable<ReadonlySet<number>> = unreadableOf.at(voiceServer);

/** The line about the call, the server it is about and what it says. */
let line: { server: string; id: number; text: string } | null = null;

function dropLine(): void {
  if (line === null) return;
  removeNotification(line.id);
  line = null;
}

/** `media-unreadable`: the whole list of `server`'s, each time it moves. */
export function setUnreadable(server: string, ids: readonly number[]): void {
  unreadableOf.of(server).set(new Set(ids));
  if (line !== null && line.server !== server) return; // one line, about one call
  const listed = get(users.peek(server));
  const names = ids.flatMap((id) => {
    const u = listed.find((x) => x.user_id === id);
    return u ? [shortName(u.username)] : [];
  });
  const text = unreadableLine(names, ids.length - names.length);
  if (text === line?.text) return;
  dropLine();
  if (text !== null) line = { server, id: addNotification(text, "error", 0), text };
}

/** `server`'s connection ended, or its call did: nothing of it is unreadable any more. */
export function dropUnreadable(server: string): void {
  unreadableOf.of(server).set(new Set());
  if (line?.server === server) dropLine();
}
