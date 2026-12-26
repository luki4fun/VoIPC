// The names of the people and channels this device has seen, which a problem report blanks
// (problem-report.ts `knownThings`): a server's own while it is connected, and in memory for the
// rest of the run after that, since a line about a lost connection names them all the same.

import { get } from "svelte/store";
import type { KnownThing } from "../problem-report-rules.js";
import { shortName } from "../username.js";
import { account } from "./account.js";
import { channels, previewUsers } from "./channels.js";
import { dmConversations } from "./chat-state.js";
import { username } from "./connection.js";
import { profiles } from "./profiles.js";
import { channelRosters } from "./rosters.js";
import { users } from "./users.js";

/** What one connection after another may add up to; the oldest go first. */
const MAX_REMEMBERED = 20_000;
const remembered = new Map<string, KnownThing>();

export const person = (name: string): KnownThing => ({ kind: "user", values: [name, shortName(name)] });

/** The names `server`'s connection holds right now. */
export function namesOn(server: string): KnownThing[] {
  const people = [
    get(username.peek(server)),
    get(account.peek(server))?.name,
    ...[get(users.peek(server)), get(previewUsers.peek(server)), ...get(channelRosters.peek(server)).values(), get(dmConversations.peek(server))]
      .flat()
      .map((u) => u.username),
    ...[...get(profiles.peek(server)).values()].map((p) => p.name),
  ];
  return [
    ...people.filter((name): name is string => !!name).map(person),
    ...get(channels.peek(server))
      .filter((c) => c.name)
      .map((c): KnownThing => ({ kind: "channel", values: [c.name] })),
  ];
}

/** `server`'s connection is about to be forgotten: its names stay. */
export function rememberNames(server: string): void {
  for (const thing of namesOn(server)) remembered.set(`${thing.kind} ${thing.values[0]}`, thing);
  for (const key of remembered.keys()) {
    if (remembered.size <= MAX_REMEMBERED) break;
    remembered.delete(key);
  }
}

/** The names of this run's connections that are gone. */
export function rememberedNames(): KnownThing[] {
  return [...remembered.values()];
}
