// A test build's taps on the sessions: frames heard and said, what the group key told the page,
// barriers, cutting a link, and a control message sent as it is (test-provider.mjs,
// test-community.mjs, test-ui.mjs).

import { wasm } from "./wasm";
import { sessionFor, sessionOrSigningIn } from "./sessions";

// A test build's way to hand a session a frame no honest relay sends (test-provider.mjs),
// to see which frames came and what went, and to cut a link (test-community.mjs).
export const heard: [string, number | string | undefined, number][] = [];
export const said: unknown[] = [];
/** A test build's record of what the group key told the page (`gk-*`), and of posts marked not
 *  sent: [when, event, its data], the latest few hundred. */
export const told: [number, string, unknown][] = [];
/** A test build's barriers: a Ping's timestamp, and what its Pong resolves. */
export const barriers = new Map<number, () => void>();
let barrierNext = 1;
if (__SELFTEST__) {
  const page = window as unknown as {
    __voipc_frame: unknown;
    __voipc_heard: unknown;
    __voipc_said: unknown;
    __voipc_told: unknown;
    __voipc_cut: unknown;
    __voipc_barrier: unknown;
    __voipc_send: unknown;
  };
  // Resolves once the relay answered a Ping sent now: it handled everything this page
  // sent before, and whatever it passed on is in the other side's queue (the lanes' rule 5).
  // Not what it sends on its own ticks (ChannelExits, ChannelCounts): a lane waits for those
  // where they matter (soak 45269825608)
  page.__voipc_barrier = (server: string) =>
    new Promise<boolean>((resolve) => {
      const session = sessionFor(server);
      if (!session) return resolve(false);
      // Far past any real Ping's milliseconds, and never twice
      const stamp = 2 ** 52 + barrierNext++;
      barriers.set(stamp, () => resolve(true));
      session.sendControl({ Ping: { timestamp: stamp } });
    });
  page.__voipc_said = said;
  page.__voipc_frame = (server: string, payload: number[]) => {
    const bytes = Uint8Array.from(payload);
    sessionOrSigningIn(server)?.onControl(bytes);
    return wasm().decodeServerMsg(bytes);
  };
  page.__voipc_heard = heard;
  page.__voipc_told = told;
  page.__voipc_cut = (server: string) => sessionFor(server)?.onTransportClosed("a test cut the link");
  // A control message as an older app sent it, past this app's own rules: a join of the room
  // one stands in (commands/channels.ts sends none), which a relay before 1.18.0-rc.2 took as
  // a leave and a join
  page.__voipc_send = (server: string, msg: unknown) => sessionFor(server)?.sendControl(msg);
}
