// What a connection keeps for the next one of the same account here: its Signal sessions, its
// pins, its group-key state.

import type { KeptGk, KeptPins, KeptSessions } from "./wasm";
import { KeptByAccount } from "./live";
import { sessionOrSigningIn } from "./sessions";

/** What an account's last connection to a server kept for its next. */
export const keptSessions = new KeptByAccount<KeptSessions>();
export const keptPins = new KeptByAccount<KeptPins>();
/** The group key's floors, for the next connection to a relay in this page (plan 3d), by
 *  account ("" for a guest): kept for the page's life, signed in or not. */
export const keptGk = new KeptByAccount<KeptGk>();

/** What accounts kept here goes: a person's leave, or a device forgotten. */
export function forgetKept(server: string): void {
  keptSessions.forget(server);
  keptPins.forget(server);
}

/** A device forgotten (commands.ts `forget_device`): the connection to `server` signed in as
 *  `name` keeps no more of its group-key counters in this browser, and says under which row
 *  it kept them (gk-mirror.ts), which a sign-in with no device record has too. */
export function forgetMirrorOf(server: string, name: string): string | null {
  return sessionOrSigningIn(server)?.gk.mirrorForget(name) ?? null;
}

/** The same for how far it read and whom it named as readers (account.ts `forgetCursors`). */
export function forgetCursorsOf(server: string, name: string): string | null {
  return sessionOrSigningIn(server)?.account?.forgetCursors(name) ?? null;
}
