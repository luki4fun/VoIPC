// Opening and closing connections: one connect per server at a time, the sign-in it waits for,
// and asking a relay something before any session (askRelay).

import { loadWasm } from "./wasm";
import { ACCOUNT_STEP_MS, AccountDriver, type AccountArgs } from "./account";
import { connect as openTransport, type Transport } from "./transport";
import { parseHostPort } from "../../lib/invite";
import { AUTH_TIMEOUT_MS, Session } from "./session";
import { sessions, signingIn } from "./sessions";
import { forgetKept } from "./kept";

/**
 * Connects to one server run one after another (network.rs connect_lock);
 * per id, so a server that takes its full auth timeout holds up no other.
 */
const connectQueues = new Map<string, Promise<unknown>>();

/** Connect and authenticate (as a guest, or to `account`). Resolves with our user id. */
export function connect(address: string, username: string, account?: AccountArgs): Promise<number> {
  const run = (connectQueues.get(address) ?? Promise.resolve()).then(() => doConnect(address, username, account));
  const tail = run.catch(() => {});
  connectQueues.set(address, tail);
  void tail.then(() => {
    if (connectQueues.get(address) === tail) connectQueues.delete(address);
  });
  return run;
}

/** Idempotent, and an id we are not connected to is fine: sends Disconnect,
 *  closes the transport and drops all Signal state of that one server.
 *  `keepSessions`: a reconnect clearing the way, not a person leaving. */
export async function disconnect(server: string, keepSessions = false): Promise<void> {
  // A person leaving: new pins go now, or they would be new again next time
  if (!keepSessions) await sessions.get(server)?.savePins();
  await sessions.get(server)?.end(true);
  if (!keepSessions) forgetKept(server);
}

async function doConnect(address: string, username: string, account?: AccountArgs): Promise<number> {
  // Replaces only this server's connection (e.g. after a page reload race);
  // every other server stays as it is.
  await sessions.get(address)?.end(true);

  const { host, port } = parseAddress(address);
  const api = await loadWasm();
  const driver = account ? await AccountDriver.create(address, username, account) : null;
  // Fresh Signal identity per connection: ephemeral by design, and the
  // server reassigns user ids on restart (network/connect.rs connect_to_server). An
  // account's identity replaces this one during its sign-in.
  const session = new Session(address, api.newSignalClient(), username);
  session.account = driver;
  signingIn.set(address, session);
  try {
    session.transport = await openTransport(host, port, {
      onControl: (payload) => session.onControl(payload),
      onDatagram: (bytes) => session.onDatagram(bytes),
      onVideoPacket: (bytes) => session.onVideoPacket(bytes),
      onClosed: (reason) => session.onTransportClosed(reason),
    });
    const authenticated = session.awaitAuthentication(driver ? ACCOUNT_STEP_MS : AUTH_TIMEOUT_MS);
    if (driver) {
      session.sendRaw(driver.first());
    } else {
      const { identity_key, prekey_bundle } = session.signal.bundle();
      session.sendControl({
        Authenticate: {
          username,
          protocol_version: api.protocolVersion(),
          app_version: api.appVersion(),
          identity_key,
          prekey_bundle,
        },
      });
    }
    await authenticated;
    // The transport can close between Authenticated and this continuation
    if (session.isEnded) throw new Error("Server closed connection during authentication");
  } catch (e) {
    await session.end(false);
    throw e;
  } finally {
    if (signingIn.get(address) === session) signingIn.delete(address);
  }
  sessions.set(address, session);
  session.start();
  session.account?.afterConnect(session);
  return session.userId;
}

/** A question for the relay at `address` that ends with its answer, on a
 *  connection of its own (account.rs `account_provider_ask`). */
export async function askRelay(address: string, ask: unknown): Promise<unknown> {
  const { host, port } = parseAddress(address);
  const api = await loadWasm();
  return new Promise((resolve, reject) => {
    let transport: Transport | undefined;
    let over = false;
    const end = (go: () => void) => {
      if (over) return;
      over = true;
      clearTimeout(timer);
      transport?.close();
      go();
    };
    const timer = setTimeout(() => end(() => reject(new Error("The server did not answer."))), AUTH_TIMEOUT_MS);
    openTransport(host, port, {
      onControl: (payload) => {
        const [tag, body] = Object.entries(api.decodeServerMsg(payload) as Record<string, any>)[0] ?? ["", null];
        if (tag === "AuthError") return end(() => reject(new Error(body.reason)));
        // Another protocol: an older relay has no providers
        if (tag === "Refused") return end(() => resolve({ providers: [] }));
        if (tag !== "AuthStep") return;
        const [step, b] = typeof body === "string" ? [body, null] : (Object.entries(body)[0] as [string, any]);
        if (step === "Providers") end(() => resolve({ providers: b.kinds }));
        else if (step === "OpenBrowser") end(() => resolve({ url: b.url, code: b.code, ticket: Array.from(b.ticket as number[]) }));
        else if (step === "ProviderReady") end(() => resolve({ ready: true }));
        else if (step === "ProviderPending") end(() => resolve({ ready: false }));
      },
      onDatagram: () => {},
      onVideoPacket: () => {},
      onClosed: (reason) => end(() => reject(new Error(reason))),
    }).then(
      (t) => {
        if (over) return t.close();
        transport = t;
        t.sendControl(api.providerAsk(ask));
      },
      (e) => end(() => reject(e)),
    );
  });
}

/** network/connect.rs parse_address's rules: the port defaults to 9987. */
function parseAddress(address: string): { host: string; port: number } {
  const parsed = parseHostPort(address);
  if (!parsed) throw new Error("Invalid address, expected host:port or [IPv6]:port");
  return parsed;
}
