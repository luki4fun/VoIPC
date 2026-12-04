// The browser's open connections, by server: listed once signed in, and the ones still signing in.

import type { Session } from "./session";

/** Live sessions by server id: the exact `address` the UI connected with. */
export const sessions = new Map<string, Session>();

/** The session for a server id, or null when not connected to it. */
export function sessionFor(server: string): Session | null {
  return sessions.get(server) ?? null;
}

/** Sessions still signing in (not in `sessions` until Authenticated): an
 *  account's code prompt answers to one of these. */
export const signingIn = new Map<string, Session>();

/** The session that is listed, or still signing in, for `server`. */
export function sessionOrSigningIn(server: string): Session | null {
  return sessions.get(server) ?? signingIn.get(server) ?? null;
}

export function allSessions(): Session[] {
  return [...sessions.values()];
}
