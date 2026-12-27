// What the Android app's call service is up for (App.svelte starts and stops it by this): the
// call, and the call that dropped while its server is being got back. Android lets no app start
// such a service from the background, so one stopped at the drop would leave a phone in a pocket
// asleep, out of the call, with no way to start it again.

/** `lost`: the connection went and the rejoin is pending. */
export interface CallService {
  server: string;
  name: string;
  lost: boolean;
}

/** How long a call's server may be back with nobody in the room yet: the channel list has 15 s
 *  to come (connect.ts), and the join goes after it. */
export const REJOIN_MS = 20_000;

/** `call`: the room we are in now, null for none. `state`: the connection of the service's server. */
export function callService(was: CallService | null, call: { server: string; name: string } | null, state: string | undefined): CallService | null {
  if (call) return { ...call, lost: false };
  if (!was) return null;
  if (state === "reconnecting") return { ...was, lost: true };
  // Back, and the join is on its way. Without a drop first it is a call somebody left
  return was.lost && state === "connected" ? was : null;
}
