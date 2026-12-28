// Relay accounts for one browser session: the wasm `AccountSignIn` (the steps
// the desktop client runs too, voipc_crypto::account), the code the person
// types in mid-way, and then the wasm `AccountSession`
// (voipc_crypto::account_session), whose rules the desktop shares as well.
// This file only carries their messages and keeps what they hand over. The
// desktop's counterpart is client/src-tauri/src/account.rs; both emit the
// same events, so one front end serves both.

import { toHex } from "../../lib/hex";
import { getConfig } from "./config";
import { cursorStorageKey, findDevice, listDevices, saveDevice, type DeviceRecord } from "./devices";
import { loadMirrors, mirrorKey } from "./gk-mirror";
import { freshPage, keepMemory, markReplay, wholeMemory, type PageMemory } from "./log-memory";
import { loadNamed, namedOf, saveNamed } from "./log-named";
import { wasm, type AccountActions, type AccountMethod, type AccountSession, type AccountSignIn, type KeptPins, type SignInStep, type SignalClient } from "./wasm";

/** How the front end wants a connection to sign in. */
export type AccountArgs =
  | { kind: "login"; password: string }
  | { kind: "register"; password: string; invite?: string | null }
  /** `auto`: the app's own reconnect, which leaves another device in use alone. */
  | { kind: "device"; auto?: boolean }
  | { kind: "reset"; recovery: string; password: string }
  | { kind: "provider"; ticket: number[]; invite?: string | null };

/** What a sign-in through a provider asks the person (account.rs `ProviderAnswer`). */
export type ProviderAnswer =
  | { kind: "name"; name: string }
  | { kind: "claim" }
  | { kind: "recovery"; key: string }
  | { kind: "pair" }
  | { kind: "password" }
  | { kind: "same"; yes: boolean }
  | { kind: "keysaved" };

/** What this ends with when the person chose their password; the name follows. */
const USE_PASSWORD = "Sign in with your password: ";

/** What a reset ends with (account.rs RESET_DONE): the relay closes that
 *  connection, and the front end signs in with the new password. */
export const RESET_DONE = "Your password was reset. Sign in with the new one.";

/** The relay id (hex) each address named at its last account sign-in, as the
 *  desktop keeps `relay_ids` in its settings (1.0 audit H5-01): a server
 *  claiming another's id never gets a password stretched for that one. */
const RELAY_IDS = "voipc.relay_ids";

function relayIds(): Record<string, string> {
  try {
    const o = JSON.parse(localStorage.getItem(RELAY_IDS) ?? "{}");
    return o && typeof o === "object" ? o : {};
  } catch {
    return {};
  }
}

function setRelayId(server: string, id: string | null): boolean {
  const ids = relayIds();
  const had = server in ids;
  if (id === null) delete ids[server];
  else ids[server] = id;
  try {
    localStorage.setItem(RELAY_IDS, JSON.stringify(ids));
  } catch {
    // Asked again at the next sign-in
  }
  return had;
}

/** Forget the relay id remembered for `server` (it moved, or was set up again). */
export function forgetRelayId(server: string): boolean {
  return setRelayId(server, null);
}

/** PBKDF2-SHA256 of a password (NFC, as the front end hands it) with `salt`:
 *  voipc_crypto::account::stretch in WebCrypto, which is about eight times
 *  faster than in wasm on a phone (1.0 audit H5-18). */
async function stretch(password: string, salt: string): Promise<Uint8Array> {
  const enc = new TextEncoder();
  const key = await crypto.subtle.importKey("raw", enc.encode(password), "PBKDF2", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits({ name: "PBKDF2", hash: "SHA-256", salt: enc.encode(salt), iterations: wasm().kdfRounds() }, key, 256);
  return new Uint8Array(bits);
}

/** What the driver needs from its session. */
export interface AccountHost {
  readonly server: string;
  sendRaw(payload: Uint8Array): void;
  sendControl(msg: unknown): void;
  emit(name: string, data?: unknown): void;
  /** The account's identity replaces the placeholder the session was made with. */
  replaceSignal(client: SignalClient): void;
  failAuth(e: Error): void;
  /** Starts the sign-in's clock over, with this long to go. */
  authWait(ms: number): void;
}

/** What this browser keeps of an account's stored log (how far it read, who
 *  it named as readers), under a key with the relay id and the account
 *  (`cursorStorageKey`): one page's localStorage serves every server opened
 *  in it, not only the one that served it. */
function readCursors(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeCursors(key: string, json: string): void {
  try {
    localStorage.setItem(key, json);
  } catch {
    // Read again next time; the merge drops what is already there.
  }
}

/** Each account's log as this page holds it: a reconnect goes on from here, a
 *  reload starts over (log-memory.ts). Survives the driver, not the page. */
const pageMemory = new Map<string, PageMemory>();

type TotpAnswer = { code: string; recovery: boolean } | null;
type ProviderChoice = { name: string; claim: boolean; has_password: boolean; known_as: string; problem: string };
type Body = Record<string, unknown>;

const TOTP_WAIT_MS = 115_000;
/** The relay waits five minutes for a person; this a little less. */
const PROVIDER_WAIT_MS = 290_000;
/** How long the relay may stay quiet at one step of a sign-in: it waits up to two minutes
 *  for a person, at a code or at the other device. Per step, as a whole sign-in with a
 *  pairing takes far longer. While a prompt is up, its own wait counts. */
export const ACCOUNT_STEP_MS = 150_000;
/** `AccountSession.tick`. */
const TICK_MS = 2_000;

/** What a sign-in reads. */
const SIGN_IN_FRAMES = ["Authenticated", "AuthError", "Refused", "AuthStep"];

/** Whether a frame goes on to the session's handler, past what the sign-in read of it. A
 *  relay can run its own side of a pairing, so it knows the code the old device wants, and
 *  each handler puts its words on screen. So before Authenticated only the sign-in's own
 *  frames count, as on the desktop, and during a pairing not a refusal either: its version
 *  text would reach the update panel, and the machine has ended the sign-in in its own words. */
export function frameGoesOn(msg: unknown, signedIn: boolean, midPairing: boolean): boolean {
  if (signedIn) return true;
  const tag = typeof msg === "string" ? msg : Object.keys(msg as object)[0];
  if (tag === "Refused" && midPairing) return false;
  return SIGN_IN_FRAMES.includes(tag);
}

export class AccountDriver {
  private signIn: AccountSignIn | null;
  private totpWaiter: ((a: TotpAnswer) => void) | null = null;
  private providerWaiter: ((a: ProviderAnswer | null) => void) | null = null;
  /** Ends a sign-in waiting for the other device: no prompt is up to answer then. */
  private pairWait: (() => void) | null = null;
  /** What the person is asked at a provider's sign-in, kept for asking again. */
  private choice: ProviderChoice | null = null;
  private asked = 0;
  /** The person gave up on the sign-in, or it is over: a question ends without an answer. */
  private cancelled = false;
  /** What follows the sign-in (voipc_crypto::account_session, as on the desktop). */
  private session: AccountSession | null = null;
  private memory: PageMemory | null = null;
  /** This browser was told to forget the account while it is signed in: how far it read and whom
   *  it named stay in this page, until it is remembered again. */
  private forgotten = false;
  private ticker: ReturnType<typeof setInterval> | null = null;
  /** The last step that waits for a device key to be kept, or for a step that does (`run`). */
  private keeping: Promise<void> | null = null;

  private readonly passwordBased: boolean;
  /** For the `stretch` step; none for a device-key sign-in. */
  private readonly password: string | null;
  /** What this browser holds on this server: remembered again, it drops the key its record
   *  named (`AccountSession.setHeldDevice`). */
  private held: DeviceRecord[] = [];
  /** The relay and account name this signed in to: the row its group-key counters are kept
   *  under (gk-mirror.ts). */
  private whose: string | null = null;

  private constructor(signIn: AccountSignIn, passwordBased: boolean, password: string | null) {
    this.signIn = signIn;
    this.passwordBased = passwordBased;
    this.password = password;
  }

  /** Throws why it cannot start (a bad name, no remembered device). */
  static async create(server: string, username: string, args: AccountArgs): Promise<AccountDriver> {
    // Both before the sign-in, so what follows it finds them at once
    await Promise.all([loadNamed(), loadMirrors()]);
    const api = wasm();
    // A provider's answer decides the account
    const name = args.kind === "provider" ? "" : api.normalizeAccountName(username);
    let method: AccountMethod;
    if (args.kind === "device") {
      const d = await findDevice(server, name);
      if (!d) throw new Error("This browser is not remembered on this server. Sign in with your password.");
      // Plain arrays: serde-wasm-bindgen reads a Uint8Array as bytes, which a
      // Vec<u8> field refuses ("expected a sequence").
      method = { kind: "device", auto: args.auto ?? false, device_id: d.device_id, device_key: d.device_key, relay_id: d.relay_id, dek: d.dek };
    } else {
      method = args;
    }
    const signIn = api.newAccountSignIn(name, method);
    const ids = relayIds();
    signIn.expectRelay(
      ids[server],
      Object.entries(ids)
        .filter(([s]) => s !== server)
        .map(([s, id]) => [id, s]),
    );
    const held = args.kind === "device" ? [] : (await listDevices()).filter((d) => d.server === server);
    if (args.kind === "provider") {
      signIn.rememberedHere(held.map((d) => [d.name, d.dek]));
    }
    const driver = new AccountDriver(signIn, args.kind !== "device", args.kind === "device" || args.kind === "provider" ? null : args.password);
    driver.held = held;
    return driver;
  }

  /** `AccountSignIn.midPairing`, and false once the sign-in is over. */
  get midPairing(): boolean {
    return this.signIn?.midPairing() ?? false;
  }

  /** The Authenticate payload. */
  first(): Uint8Array {
    if (!this.signIn) throw new Error("the sign-in is over");
    return this.signIn.first();
  }

  /** Every control payload, before it is decoded for anything else. */
  onPayload(host: AccountHost, payload: Uint8Array): void {
    const signIn = this.signIn;
    if (!signIn) return;
    host.authWait(ACCOUNT_STEP_MS);
    try {
      this.steps(host, signIn, signIn.step(payload));
    } catch (e) {
      host.failAuth(e instanceof Error ? e : new Error(String(e)));
    }
  }

  private steps(host: AccountHost, signIn: AccountSignIn, steps: SignInStep[]): void {
    for (const s of steps) {
      if (s.send) {
        host.sendRaw(s.send);
      } else if (s.keys) {
        const client = signIn.signalClient();
        host.replaceSignal(client);
        host.sendRaw(signIn.keys(client.bundle().prekey_bundle));
      } else if (s.needTotp) {
        void this.askTotp(host, signIn);
      } else if (s.stretch !== undefined) {
        void this.stretchThen(host, signIn, s.stretch);
      } else if (s.resetDone) {
        host.failAuth(new Error(RESET_DONE));
      } else if (s.providerPending) {
        host.failAuth(new Error("Not finished in the browser yet."));
      } else if (s.providerSignup) {
        void this.askName(host, signIn, s.providerSignup);
      } else if (s.providerChoice) {
        this.choice = { ...s.providerChoice, problem: "" };
        void this.askChoice(host, signIn);
      } else if (s.pairCode) {
        host.emit("account-pair-code", s.pairCode);
      } else if (s.pairSame) {
        this.pairWait = null;
        void this.askSame(host, signIn, s.pairSame);
      } else if (s.pairRefused) {
        this.pairWait = null;
        if (this.choice) this.choice.problem = s.pairRefused;
        void this.askChoice(host, signIn);
      }
    }
  }

  /** Asks the front end and waits for `answerProvider`. */
  private askProvider(host: AccountHost, event: string, payload: unknown): Promise<ProviderAnswer | null> {
    return new Promise((resolve) => {
      host.authWait(PROVIDER_WAIT_MS + 1_000);
      const timer = setTimeout(() => resolve(null), PROVIDER_WAIT_MS);
      this.providerWaiter = (a) => {
        clearTimeout(timer);
        this.providerWaiter = null;
        host.authWait(ACCOUNT_STEP_MS);
        resolve(a);
      };
      host.emit(event, payload);
    });
  }

  /** A question that got no answer, in the desktop's words (account.rs `ask_provider`). */
  private unanswered(host: AccountHost, late: string): void {
    host.failAuth(new Error(this.cancelled ? "Sign-in cancelled." : late));
  }

  private async askName(host: AccountHost, signIn: AccountSignIn, ask: { suggestion: string; problem: string }): Promise<void> {
    const answer = await this.askProvider(host, "account-provider-signup", ask);
    if (this.signIn !== signIn) return;
    if (answer?.kind !== "name") {
      this.unanswered(host, "Nothing was chosen in time.");
      return;
    }
    try {
      host.sendRaw(signIn.providerSignup(answer.name));
    } catch (e) {
      host.failAuth(e instanceof Error ? e : new Error(String(e)));
    }
  }

  /** The other device's answer opens: did they type the code there? Only a yes opens it. */
  private async askSame(host: AccountHost, signIn: AccountSignIn, ask: { code: string; known_as: string }): Promise<void> {
    const answer = await this.askProvider(host, "account-pair-same", ask);
    if (this.signIn !== signIn) return;
    if (answer?.kind !== "same") {
      this.unanswered(host, "Nothing was chosen in time.");
      return;
    }
    try {
      this.steps(host, signIn, signIn.pairSame(answer.yes));
    } catch (e) {
      host.failAuth(e instanceof Error ? e : new Error(String(e)));
    }
  }

  /** What opens the account, as the person says (account.rs `choose`). */
  private async askChoice(host: AccountHost, signIn: AccountSignIn): Promise<void> {
    for (;;) {
      const answer = await this.askProvider(host, "account-provider-choice", this.choice);
      if (this.signIn !== signIn) return;
      try {
        switch (answer?.kind) {
          case "claim": {
            const saved = await this.askProvider(host, "account-provider-key", { key: signIn.providerClaimKey() });
            if (this.signIn !== signIn) return;
            if (saved?.kind !== "keysaved") {
              this.unanswered(host, "Nothing was chosen in time.");
              return;
            }
            this.steps(host, signIn, signIn.providerClaim());
            return;
          }
          case "pair":
            host.sendRaw(signIn.pairStart());
            this.pairWait = () => host.failAuth(new Error("Sign-in cancelled."));
            return;
          case "password":
            host.failAuth(new Error(`${USE_PASSWORD}${this.choice?.name ?? ""}`));
            return;
          case "recovery":
            break;
          default:
            this.unanswered(host, "Nothing was chosen in time.");
            return;
        }
      } catch (e) {
        host.failAuth(e instanceof Error ? e : new Error(String(e)));
        return;
      }
      try {
        this.steps(host, signIn, signIn.providerRecovery(answer.key));
        return;
      } catch (e) {
        // A mistyped key costs nothing: ask again
        if (this.choice) this.choice.problem = e instanceof Error ? e.message : String(e);
      }
    }
  }

  /** The person's answer to what a provider's sign-in asks: `account-provider-signup`,
   *  `account-provider-choice`, `account-provider-key` or `account-pair-same`. */
  answerProvider(answer: ProviderAnswer): void {
    if (!this.providerWaiter) throw new Error("No sign-in is waiting for that.");
    this.providerWaiter(answer);
  }

  /** The person agreed to look at `account-pair-look`. */
  pairLook(host: AccountHost, pair: number): void {
    if (this.session) this.run(host, this.session.pairLook(pair));
  }

  /** What the person typed at `account-pair-ask`: the session compares it. */
  pairAnswer(host: AccountHost, pair: number, code: string): void {
    if (this.session) this.run(host, this.session.pairAnswer(pair, code));
  }

  /** The person said no, at either question. */
  pairDecline(host: AccountHost, pair: number): void {
    if (this.session) this.run(host, this.session.pairDecline(pair));
  }

  /** A password stretched, or null for an account without one. */
  private async master(session: AccountSession, password: string): Promise<Uint8Array | null> {
    if (!password) return null;
    const master = await stretch(password, session.kdfSalt());
    if (this.session !== session) throw new Error("The connection ended.");
    return master;
  }

  /** Link a provider, or prove it's you with one (account.rs `account_provider_start`). */
  async providerStart(host: AccountHost, kind: string, link: boolean, password: string, totp: string | null, recovery: string | null): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    this.run(host, session.providerStart(kind, link, await this.master(session, password), totp, recovery));
  }

  async providerUnlink(host: AccountHost, kind: string, password: string, totp: string | null, recovery: string | null): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    this.run(host, session.providerUnlink(kind, await this.master(session, password), totp, recovery));
  }

  /** The password's stretching, off the page's thread, then the machine's next steps. */
  private async stretchThen(host: AccountHost, signIn: AccountSignIn, salt: string): Promise<void> {
    try {
      const master = await stretch(this.password ?? "", salt);
      // The sign-in may have ended meanwhile
      if (this.signIn === signIn) this.steps(host, signIn, signIn.stretched(master));
    } catch (e) {
      host.failAuth(e instanceof Error ? e : new Error(String(e)));
    }
  }

  private async askTotp(host: AccountHost, signIn: AccountSignIn): Promise<void> {
    const answer = await new Promise<TotpAnswer>((resolve) => {
      const timer = setTimeout(() => resolve(null), TOTP_WAIT_MS);
      this.totpWaiter = (a) => {
        clearTimeout(timer);
        this.totpWaiter = null;
        resolve(a);
      };
      host.emit("account-need-totp", this.asked > 0);
      this.asked++;
    });
    if (!answer) {
      this.unanswered(host, "No code was entered in time.");
      return;
    }
    host.sendRaw(answer.recovery ? signIn.recovery(answer.code) : signIn.totp(answer.code));
  }

  /** The code (or a recovery code) the person typed. */
  answerTotp(code: string, recovery: boolean): void {
    if (!this.totpWaiter) throw new Error("No sign-in is waiting for a code.");
    this.totpWaiter({ code, recovery });
  }

  cancel(): void {
    this.cancelled = true;
    this.totpWaiter?.(null);
    this.providerWaiter?.(null);
    this.pairWait?.();
  }

  /** After Authenticated, with its `account` (AccountInfo). */
  onAuthenticated(host: AccountHost, info: Body): void {
    if (!this.signIn) return;
    const signIn = this.signIn;
    const done = signIn.finish();
    if (relayIds()[host.server] !== toHex(done.relay_id)) setRelayId(host.server, toHex(done.relay_id));
    this.whose = mirrorKey(done.relay_id, done.name);
    const key = cursorStorageKey(done.relay_id, done.name);
    const memory = pageMemory.get(key) ?? freshPage(readCursors(key), namedOf(key));
    if (memory.named && !namedOf(key)) saveNamed(key, memory.named);
    pageMemory.set(key, memory);
    this.memory = memory;
    const { session, actions } = signIn.startSession(info, wholeMemory(memory), getConfig().share_channel_history, this.passwordBased);
    signIn.free();
    this.signIn = null;
    const held = this.held.find((d) => d.name === done.name && toHex(d.relay_id) === toHex(done.relay_id));
    if (held) session.setHeldDevice(held.device_id);
    this.held = [];
    this.session = session;
    this.run(host, actions);
  }

  /** Once the session is listed (commands find it): the sync's first asks,
   *  and the second-factor setup a role waits for, or remembering this browser. */
  afterConnect(host: AccountHost): void {
    if (!this.session) return;
    this.run(host, this.session.afterConnect());
    this.ticker = setInterval(() => {
      if (this.session) this.run(host, this.session.tick());
    }, TICK_MS);
  }

  /** The session is over: the wasm objects go, and a prompt waiting for a code ends. */
  dispose(): void {
    if (this.ticker !== null) clearInterval(this.ticker);
    this.ticker = null;
    this.cancelled = true;
    this.totpWaiter?.(null);
    this.providerWaiter?.(null);
    this.pairWait = null;
    this.signIn?.free();
    this.signIn = null;
    this.session?.free();
    this.session = null;
  }

  /** What the session asked for, in the order it did. A step with a new device key waits
   *  until this browser has kept it, and what comes meanwhile waits behind it: the page calls
   *  the device remembered, and the relay forgets the older key, only then. */
  private run(host: AccountHost, a: AccountActions): void {
    if (!a.remember && !this.keeping) {
      this.carryOut(host, a);
      return;
    }
    const { session, keeping } = this;
    const step = (async () => {
      await keeping;
      const kept = !a.remember || (await this.keep(host, a.remember));
      // The connection ended meanwhile: nobody is there to hear it
      if (this.session !== session) return;
      const told = (e: AccountActions["emit"][number]) => (e.payload === "DeviceAdded" ? { name: "device-not-kept", payload: null } : e);
      this.carryOut(host, kept ? a : { ...a, emit: a.emit.map(told) });
    })()
      .catch((e) => console.error("could not carry out what the account session asked for:", e))
      .finally(() => {
        if (this.keeping === step) this.keeping = null;
      });
    this.keeping = step;
  }

  /** Whether this browser has kept the key of the device it is now. */
  private async keep(host: AccountHost, key: NonNullable<AccountActions["remember"]>): Promise<boolean> {
    try {
      await saveDevice({ server: host.server, ...key });
      this.forgotten = false;
      return true;
    } catch (e) {
      console.warn("could not remember this browser:", e);
      return false;
    }
  }

  /** Messages out, events to the front end, and the log's read cursors kept. */
  private carryOut(host: AccountHost, a: AccountActions): void {
    for (const p of a.send) host.sendRaw(p);
    for (const e of a.emit) host.emit(e.name, markReplay(e.name, e.payload, this.memory?.seen ?? {}));
    if (a.memory && this.memory) {
      this.memory.json = a.memory.json;
      const key = `voipc.cursors.${a.memory.key}`;
      if (!this.forgotten) writeCursors(key, keepMemory(a.memory.json, this.memory.seen));
      if (a.memory.named) {
        this.memory.named = a.memory.named;
        if (!this.forgotten) saveNamed(key, a.memory.named);
      }
    }
  }

  /** A device forgotten (commands.ts `forget_device`), signed in here as `name`: nothing more is
   *  written of what it read, and where that stood is said, which a sign-in with no device record
   *  has too. Null when somebody else is signed in. */
  forgetCursors(name: string): string | null {
    // `whose` is `relay|name`, and a relay's id is hex: what follows the first "|" is the name
    const at = this.whose?.indexOf("|") ?? -1;
    if (!this.whose || this.whose.slice(at + 1) !== name) return null;
    this.forgotten = true;
    return `voipc.cursors.${this.whose}`;
  }

  /** A decoded AccountReply. */
  onReply(host: AccountHost, reply: unknown): void {
    if (this.session) this.run(host, this.session.onReply(reply));
  }

  /** The users of a UserList or UserJoined, for the pins. Never throws: the
   *  roster itself must still be shown. */
  noteRoster(host: AccountHost, users: unknown[]): void {
    try {
      if (this.session) this.run(host, this.session.noteRoster(users));
    } catch (e) {
      console.warn("could not read the roster's accounts:", e);
    }
  }

  /** The people of a `ReportTakers`, for the pins. Never throws: the answer
   *  itself must still be shown. */
  noteTakers(takers: unknown[]): void {
    try {
      this.session?.noteTakers(takers);
    } catch (e) {
      console.warn("could not read who takes reports:", e);
    }
  }

  /** One person a live frame named, as a row of a roster does. Never throws, for the same
   *  reason: what the frame carries must still be shown. */
  notePerson(host: AccountHost, userId: number, account: ArrayLike<number> | null, name: string): void {
    try {
      if (this.session) this.run(host, this.session.notePerson(userId, account ? Uint8Array.from(account) : undefined, name));
    } catch (e) {
      console.warn("could not note who that was:", e);
    }
  }

  /** An identity `userId` showed: in a pre-key bundle, or a session they opened. Whether
   *  it disagrees with their pin. */
  checkIdentity(host: AccountHost, userId: number, key: ArrayLike<number>): boolean {
    if (!this.session) return false;
    const a = this.session.checkIdentity(userId, Uint8Array.from(key));
    const warned = a.emit.some((e) => e.name === "identity-key-changed");
    this.run(host, a);
    return warned;
  }

  /** Once signed in: the row this browser keeps the account's group-key counters under
   *  (gk-mirror.ts `mirrorKey`). */
  mirrorKey(): string | null {
    return this.session ? this.whose : null;
  }

  /** The account this is, once signed in: what kept sessions go by. */
  accountHex(): string | null {
    return this.session ? toHex(this.session.accountId()) : null;
  }

  /** A direct message to `userId`, kept for them too when cloud copies are on. */
  outgoingDm(host: AccountHost, userId: number, envelope: Uint8Array, ttlSecs?: number | null): void {
    if (this.session) this.run(host, this.session.outgoingDm(userId, envelope, Date.now(), ttlSecs ?? null));
  }

  /** A direct message for an account that is away (hex id); throws why not. */
  keptDm(host: AccountHost, accountHex: string, envelope: Uint8Array, ttlSecs: number | null | undefined, once: boolean): void {
    if (!this.session) throw new Error("Not signed in to an account on that server");
    this.run(host, this.session.keptDm(accountHex, envelope, Date.now(), ttlSecs ?? null, once));
  }

  /** A message written in a channel with log `log` ("" for none), kept for its members too. */
  outgoingChannel(host: AccountHost, log: string, envelope: Uint8Array, ttlSecs?: number | null): void {
    if (this.session) this.run(host, this.session.outgoingChannel(log, envelope, Date.now(), ttlSecs ?? null));
  }

  /** In a channel with log `conv`: keep it, and read what it kept. */
  readNow(host: AccountHost, conv: string): void {
    if (this.session) this.run(host, this.session.readNow(conv));
  }

  enter(host: AccountHost, conv: string): void {
    if (this.session) this.run(host, this.session.enter(conv));
  }

  /** In these channels' logs, newly followed: keep them in one frame, and read them. */
  enterMany(host: AccountHost, convs: string[]): void {
    if (this.session && convs.length > 0) this.run(host, this.session.enterMany(convs));
  }

  /** `userId` left channel log `conv`, or was put out of it: our chain there ends at our next post. */
  memberGone(conv: string, userId: number): void {
    this.session?.memberGone(conv, userId);
  }

  adoptPins(kept: KeptPins): void {
    this.session?.adoptPins(kept);
  }

  keepPins(): KeptPins | undefined {
    return this.session?.keepPins();
  }

  pinsIn(): boolean {
    return this.session?.pinsIn() ?? true;
  }

  takePinsIn(): boolean {
    return this.session?.takePinsIn() ?? false;
  }

  /** A person is leaving: what pins were not saved yet go, and a moment for their answers,
   *  since the index follows the pages (network.rs `save_pins`). */
  async savePins(host: AccountHost): Promise<void> {
    if (!this.session) return;
    this.run(host, this.session.flushPins());
    for (let i = 0; i < 20 && this.session && !this.session.pinsSaved(); i++) {
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  }

  noteDirect(userId: number): void {
    this.session?.noteDirect(userId);
  }

  noteGatedPeople(accounts: number[][]): void {
    if (accounts.length > 0) this.session?.noteGatedPeople(accounts);
  }

  noteGatedLog(conv: string): void {
    this.session?.noteGatedLog(conv);
  }

  /** The person opened their safety number: their pin is kept, and goes now. */
  verified(host: AccountHost, userId: number): void {
    if (this.session) this.run(host, this.session.verified(userId));
  }

  /** Delete what this account wrote to the stored logs, in `conv` or everywhere. */
  purge(host: AccountHost, conv: string | null): void {
    if (!this.session) throw new Error("Not signed in to an account on that server");
    this.run(host, this.session.purge(conv));
  }

  /** Delete this account; `AccountDeleted` answers as `account-reply`. */
  async deleteAccount(host: AccountHost, password: string, totp: string | null, recovery: string | null): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    this.run(host, session.deleteAccount(await this.master(session, password), totp, recovery));
  }

  /** Out of channel log `conv`; with `tell`, the relay is asked to take us out. */
  leave(host: AccountHost, conv: string, tell: boolean): void {
    if (this.session) this.run(host, this.session.leave(conv, tell));
  }

  keptFor(userId: number): boolean {
    return this.session?.keptFor(userId) ?? false;
  }

  /** Whether a list has said which account `userId` is. */
  isAccount(userId: number): boolean {
    return this.session?.isAccount(userId) ?? false;
  }

  /** The safety number with `userId`; `live` is the key the session with them runs on. */
  safetyNumber(userId: number, ownKey: number[], live?: Uint8Array): string {
    if (!this.session) throw new Error("Sign in to an account to verify people");
    return this.session.safetyNumber(userId, Uint8Array.from(ownKey), live);
  }

  setShare(on: boolean): void {
    this.session?.setShare(on);
  }

  mayShare(): boolean {
    return this.session?.mayShare() ?? false;
  }

  /** A new password: the current one, and a code where the account has codes
   *  on. The answer comes as `account-reply` (`PasswordChanged`, or an Error
   *  for `PasswordChange`). */
  async passwordChange(host: AccountHost, old: string, next: string, totp: string | null, recovery: string | null): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    if ([...next].length < 10) throw new Error("Use a password of at least 10 characters.");
    const salt = session.kdfSalt();
    const [o, n] = await Promise.all([stretch(old, salt), stretch(next, salt)]);
    if (this.session !== session) throw new Error("The connection ended.");
    this.run(host, session.passwordChange(o, n, totp, recovery));
  }

  /** Turns codes on (account.rs `account_totp_enable`): the password where this device
   *  signed in with its own key, and "" where it need not be proven again. */
  async totpEnable(host: AccountHost, sealed: string, code: string, password: string): Promise<void> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    this.run(host, session.totpEnable(sealed, code, await this.master(session, password)));
  }

  /** A new recovery key (account.rs `account_recovery_key_new`): the
   *  password, and a code where the account has codes on. Resolves to the
   *  key's text, for the page to show once `RecoveryKeyChanged` answers as
   *  `account-reply` (an Error for `RecoveryKeyNew` means it is not in force). */
  async recoveryKeyNew(host: AccountHost, password: string, totp: string | null, recovery: string | null): Promise<string> {
    const session = this.session;
    if (!session) throw new Error("Not signed in to an account on that server");
    const out = session.recoveryKeyNew(await this.master(session, password), totp, recovery);
    this.run(host, out);
    return out.key;
  }

  setPrefs(host: AccountHost, cloud: boolean, asked: boolean): void {
    if (!this.session) throw new Error("Not signed in to an account on that server");
    this.run(host, this.session.setPrefs(cloud, asked));
  }

  setBlocked(host: AccountHost, key: string, label: string, on: boolean): void {
    if (!this.session) throw new Error("Not signed in to an account on that server");
    this.run(host, this.session.setBlocked(key, label, on));
  }
}
