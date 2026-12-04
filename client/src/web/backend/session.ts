// The connection: a port of client/src-tauri/src/network.rs (connect,
// server message dispatch, Signal Protocol orchestration, RTT keepalive)
// and of the chat/poke commands that need the Signal state, minus native
// I/O. Media packets are handed to audio.ts / video.ts, which see this
// session through the SessionContext interface.
//
// One Session per server, keyed by the id the UI connected with. The media
// modules are single (one mic, one mixer, one viewer), so they serve exactly
// one of them: the voice session, the one whose voice channel we are in.

import { emit as emitEvent } from "./events";
import { getConfig } from "./config";
import {
  loadWasm,
  wasm,
  type GkOut,
  type KeptGk,
  type KeptPins,
  type KeptSessions,
  type LiveOut,
  type MediaKeys,
  type SignalClient,
} from "./wasm";
import { ACCOUNT_STEP_MS, AccountDriver, frameGoesOn, type AccountArgs, type AccountHost } from "./account";
import { connect as openTransport, type Transport } from "./transport";
import { entryAsksHistory, gkVoiceRoom, roomAsksBundles, seatNeedsAsk, type SessionContext } from "./types";
import type { ChannelInfo } from "../../lib/types";
import { parseHostPort } from "../../lib/invite";
import type { ProximityMode } from "../../lib/spatial";
import { audio } from "./audio";
import { video } from "./video";
import { share } from "./share";
import { Files, originOf, sanitizeImage } from "./files";
import { Emotes, emoteLimitsOf } from "./emotes";
import { motionOf } from "./media";
import { passthrough } from "./passthrough";
import { traceVoice } from "./share-trace";
import { asksBundles, ChannelListParts, GkPump, gkPathAfter, gkPosts, gkRuns, KeptByAccount, LivePump, ReadyClock, yieldTask, type GkPath } from "./live";
import { mirrorOf, saveMirror } from "./gk-mirror";
import { E2e } from "./e2e";
import { Messaging } from "./messaging";
import { ShareWatch } from "./share-watch";
import { handlers } from "./dispatch";

/** Bound for the authentication response (network.rs CONNECT_TIMEOUT). */
const AUTH_TIMEOUT_MS = 10_000;
/** Datagram keepalive period: measures RTT (a dead QUIC path closes the transport). */
const KEEPALIVE_MS = 10_000;
/** The live path's clock (`ChannelKeying::live_tick`). */
const LIVE_TICK_MS = 1_000;
/** A keyholder's build runs in steps this long, shorter in a call: the page thread
 *  paints and feeds the mic (plan 3b). Hidden too, where it holds text keys only as the
 *  fallback (choice 31). */
const GK_STEP_MS = 8;
const GK_STEP_CALL_MS = 2;
/** How often a keyholder's waiting upload looks at its transport (live.ts `DRAIN_POLL_MS`). */
const GK_UPLOAD_LOOK_MS = 5;
/** An account's group-key counters go to this browser's store this long after they moved
 *  (gk-mirror.ts): one write for a burst of frames. Sooner when the page goes or hides. */
const GK_MIRROR_MS = 1_000;
/** voipc_protocol::voice::VOICE_HEADER_SIZE */
const VOICE_HEADER_SIZE = 9;

// The message envelope, the history payload and how many members are asked
// for recent chat all come from the WASM bridge now. They used to be written
// out again here, and the two copies had already drifted on the payload's
// version tag without anybody noticing, because nothing read it.

/** Fields of a decoded ServerMessage variant. */
type Body = Record<string, any>;


/** Milliseconds since the Unix epoch truncated to u32: the ping sequence. */
const nowU32 = () => Date.now() >>> 0;
/** How long an ask for a voice seat stays good (network.rs VOICE_ASK_TTL_MS). */
const VOICE_ASK_TTL_MS = 10_000;

/** Live sessions by server id: the exact `address` the UI connected with. */
const sessions = new Map<string, Session>();
/** What an account's last connection to a server kept for its next. */
const keptSessions = new KeptByAccount<KeptSessions>();
const keptPins = new KeptByAccount<KeptPins>();
/** The group key's floors, for the next connection to a relay in this page (plan 3d), by
 *  account ("" for a guest): kept for the page's life, signed in or not. */
const keptGk = new KeptByAccount<KeptGk>();
// The page going (a reload, a closed tab) or hidden: each account's counters that moved go to
// this browser's store now, not at a timer the page may not live to see (dive 1 F1)
function gkMirrorsNow(): void {
  for (const s of sessions.values()) s.gkMirrorSave();
}
globalThis.addEventListener?.("pagehide", gkMirrorsNow);
globalThis.document?.addEventListener("visibilitychange", () => {
  if (globalThis.document?.visibilityState === "hidden") gkMirrorsNow();
});
/** The page's one clock for keyholders' uploads, a worker's: a hidden tab clamps its own
 *  timers to a second or more, and a voice keyholder keeps its duty there (plan 3g). */
let uploadTicks: Worker | undefined;
const uploadClock = new ReadyClock((tick) => {
  uploadTicks ??= new Worker(new URL("./worklets/tick-worker.js", import.meta.url), { type: "module" });
  uploadTicks.onmessage = tick;
  uploadTicks.postMessage({ type: "start", intervalMs: GK_UPLOAD_LOOK_MS });
  return () => uploadTicks?.postMessage({ type: "stop" });
});
/** On mobile data, as the front end last said. */
let metered = false;
/**
 * Connects to one server run one after another (network.rs connect_lock);
 * per id, so a server that takes its full auth timeout holds up no other.
 */
const connectQueues = new Map<string, Promise<unknown>>();
/**
 * The session the media modules are attached to, or null when we are in no
 * voice channel anywhere. Stored rather than derived from `channelId !== 0`:
 * during a switch the old server keeps its channel id until its own UserList
 * arrives, and for that round trip both would claim voice.
 */
let voiceOwner: Session | null = null;

/** The session for a server id, or null when not connected to it. */
export function sessionFor(server: string): Session | null {
  return sessions.get(server) ?? null;
}

/** Sessions still signing in (not in `sessions` until Authenticated): an
 *  account's code prompt answers to one of these. */
const signingIn = new Map<string, Session>();

/** The session that is listed, or still signing in, for `server`. */
export function sessionOrSigningIn(server: string): Session | null {
  return sessions.get(server) ?? signingIn.get(server) ?? null;
}

// A test build's way to hand a session a frame no honest relay sends (test-provider.mjs),
// to see which frames came and what went, and to cut a link (test-community.mjs).
const heard: [string, number | string | undefined, number][] = [];
const said: unknown[] = [];
/** A test build's record of what the group key told the page (`gk-*`), and of posts marked not
 *  sent: [when, event, its data], the latest few hundred. */
const told: [number, string, unknown][] = [];
/** A test build's barriers: a Ping's timestamp, and what its Pong resolves. */
const barriers = new Map<number, () => void>();
let barrierNext = 1;
if (__SELFTEST__) {
  const page = window as unknown as {
    __voipc_frame: unknown;
    __voipc_heard: unknown;
    __voipc_said: unknown;
    __voipc_told: unknown;
    __voipc_cut: unknown;
    __voipc_barrier: unknown;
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
}

/** The session whose voice channel we are in, or null. */
export function voiceSession(): Session | null {
  return voiceOwner;
}

export function allSessions(): Session[] {
  return [...sessions.values()];
}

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

/** What accounts kept here goes: a person's leave, or a device forgotten. */
export function forgetKept(server: string): void {
  keptSessions.forget(server);
  keptPins.forget(server);
}

/** A device forgotten (commands.ts `forget_device`): the connection to `server` signed in as
 *  `name` keeps no more of its group-key counters in this browser, and says under which row
 *  it kept them (gk-mirror.ts), which a sign-in with no device record has too. */
export function forgetMirrorOf(server: string, name: string): string | null {
  return sessionOrSigningIn(server)?.gkMirrorForget(name) ?? null;
}

/** On mobile data or not: a large key job asks first, and fewer sessions open at once. */
export function setMetered(on: boolean): void {
  metered = on;
  for (const s of sessions.values()) s.signal.liveSetMetered(on);
}

/** Whether the page is shown. */
function pageVisible(): boolean {
  return globalThis.document?.visibilityState !== "hidden";
}

/** The page shown or hidden, a call begun or ended: every connection's offer to hold text
 *  keys follows (plan 3g, choice 31). */
function gkPageState(): void {
  for (const s of sessions.values()) s.gkPageState();
}
globalThis.document?.addEventListener("visibilitychange", gkPageState);

/** Hand the media modules to `s`, detaching them from the previous owner. */
function attachVoice(s: Session): void {
  detachVoice();
  voiceOwner = s;
  audio.attach(s);
  video.attach(s);
  share.attach(s);
}

function detachVoice(): void {
  if (!voiceOwner) return;
  // Its frames go to the media modules, which move or stop now
  voiceOwner.watch.closeEdge();
  voiceOwner = null;
  audio.detach();
  video.detach();
  share.detach();
}

/**
 * `s` confirmed a voice channel: it is the voice session now, whoever held
 * voice before. The latest confirmation wins, so a join the UI did not start
 * (create-channel auto-join, an accepted invite) moves voice too. This is the
 * only place the backend leaves voice on its own.
 */
function takeVoice(s: Session): void {
  const previous = voiceOwner;
  if (previous === s) return;
  // No await inside: the capture closes and the EOT goes out to the old room
  // before the media modules move.
  void audio.stopTransmit();
  // Moved before the leave: detaching stops a share of ours there, and a
  // StopScreenShare that arrives after the leave is answered with an error.
  attachVoice(s);
  gkPageState();
  // ponytail: sent once, no retry. A server that refuses the leave keeps us
  // listed in its room, but our audio there is already closed here; the join
  // budget (channel_budget + 4, refilling 2/s) makes a refusal unlikely.
  previous?.sendControl({ JoinChannel: { channel_id: 0, password: null } });
}

async function doConnect(address: string, username: string, account?: AccountArgs): Promise<number> {
  // Replaces only this server's connection (e.g. after a page reload race);
  // every other server stays as it is.
  await sessions.get(address)?.end(true);

  const { host, port } = parseAddress(address);
  const api = await loadWasm();
  const driver = account ? await AccountDriver.create(address, username, account) : null;
  // Fresh Signal identity per connection: ephemeral by design, and the
  // server reassigns user ids on restart (network.rs connect_to_server). An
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

/** network.rs parse_address's rules: the port defaults to 9987. */
function parseAddress(address: string): { host: string; port: number } {
  const parsed = parseHostPort(address);
  if (!parsed) throw new Error("Invalid address, expected host:port or [IPv6]:port");
  return parsed;
}

export class Session implements SessionContext, AccountHost {
  /** Keying: pairwise sessions, sender keys, the media key, and what waits for a session. */
  readonly e2e = new E2e(this);
  /** Chat: posts, direct messages, pokes and channel history, sent and received. */
  readonly messaging = new Messaging(this);
  /** Watching a share: whose, from where (the relay or an edge), and its frames. */
  readonly watch = new ShareWatch(this);

  sessionId = 0;
  /** Current voice channel (0 = none: the server parks us there). Confirmed by UserList. */
  channelId = 0;
  /** The channel's media keys: what we encrypt with, and the generation
   *  before it so a re-key does not silence packets already in flight. */
  readonly mediaKeys: MediaKeys;
  userId = 0;
  /** Whether a guest's switch counts here. An account's session keeps its own. */
  private guestMayShare = false;
  transport: Transport | null = null;
  /** The channel list as last received — the source of each channel's proximity mode. */
  channels: ChannelInfo[] = [];
  /** A list too long for one frame, until its last. */
  private readonly channelParts = new ChannelListParts<ChannelInfo>();
  /** Frames that wait for the pages of pins (`voipc_crypto::waits_for_pins`), in order. */
  private pinHeld: { msg: unknown; payload: Uint8Array }[] = [];

  // Everything per-channel — who is in it, who holds our sender key, which
  // channels owe a rotation, who still owes us history — lives in the Signal
  // client, which is the same `voipc_crypto::ChannelKeying` the native client
  // keeps. It used to be written out again here, and the two disagreed about
  // when a rotation happens.

  /** Voice sequence: never restarts within a connection (AES-GCM nonce = session_id ‖ sequence). */
  private voiceSequence = 0;
  /** Same rule for our own share's frames and screen audio (SHARE_FRAME_ID / SHARE_AUDIO_SEQ). */
  private videoFrameId = 0;
  private screenAudioSequence = 0;
  auth: { resolve(): void; reject(e: Error): void; wait(ms: number): void } | null = null;
  /** Authenticated came and was taken: until then only the sign-in's frames count (`frameGoesOn`). */
  private signedIn = false;
  /** The account this connection signs in to; null for a guest. */
  account: AccountDriver | null = null;
  /** This connection's file transfers, from Authenticated on (files.ts). */
  files: Files | null = null;
  emotes: Emotes | null = null;

  private keepalive: ReturnType<typeof setInterval> | undefined;
  private liveClock: ReturnType<typeof setInterval> | undefined;
  /** Key frames, one in the queue at a time (live.ts). */
  readonly live = new LivePump({
    nextFrame: (inCall) => this.signal.liveNextFrame(inCall),
    send: (frame) => this.sendRaw(frame),
    queued: () => this.controlQueue.length + (this.transport?.controlBacklog() ?? 0),
    inCall: () => this.inCall(),
    // A wrap in a session kept from before names its peer's identity only now
    checked: () => this.e2e.checkSeen(),
    over: () => this.ended,
  });
  /** Whether this relay uses the group key, as far as it said (live.ts `gkPathAfter`). */
  gkPath: GkPath = "none";
  /** Text channels we follow (`TextJoined`), and the channels the group key tracks. */
  private readonly gkFollowed = new Set<number>();
  private readonly gkTracked = new Set<number>();
  /** We are an admin here: names in a room that hides its members are shown to us. */
  private isAdmin = false;
  private gkBuilding = false;
  /** A signed-in connection's row in this browser's store of group-key counters
   *  (gk-mirror.ts), and the timer of its next write. */
  private gkMirrorKey: string | null = null;
  private gkMirrorTimer: ReturnType<typeof setTimeout> | undefined;
  /** A keyholder's uploads (live.ts). */
  private readonly gkPump = new GkPump({
    nextFrame: (inCall) => this.signal.gkNextFrame(inCall),
    send: (frame) => this.sendRaw(frame),
    writable: () => uploadClock.until(() => this.controlWritten()),
    inCall: () => this.inCall(),
    over: () => this.ended,
  });
  /** The new-member wait holds our direct messages, so a sealed ask would be refused:
   *  history is asked by the plain frames meanwhile. */
  directHeld = false;
  /** Control messages waiting for the budget; see `drainControl`. */
  private readonly controlQueue: Uint8Array[] = [];
  /**
   * Four fifths of what the server accepts. The fifth is for the difference
   * between two clocks and for the keepalives not counted here.
   */
  private readonly controlRate = wasm().controlMsgsPerSec() * 0.8;
  private controlTokens = this.controlRate;
  private controlLast = Date.now();
  private controlTimer: ReturnType<typeof setTimeout> | undefined;
  private ended = false;
  /**
   * When we asked this server for a voice seat lately (Date.now()): a join, a
   * voice channel's creation, an accepted invite. Only such an ask lets this
   * server take voice, or move the call to another room (network.rs
   * `take_voice_ask`). Each ask is kept, not only the last: since a move inside
   * the call needs one too (dive 6 F7), two joins clicked in quick succession
   * are two seats to pay for.
   */
  private voiceAsks: number[] = [];

  constructor(
    /** The server id: the address the UI connected with, verbatim. */
    readonly server: string,
    public signal: SignalClient,
    public username: string,
  ) {
    this.mediaKeys = wasm().newMediaKeys();
  }

  get isEnded(): boolean {
    return this.ended;
  }

  /** Voice is on, on any server (files.ts paces transfers then). */
  inCall(): boolean {
    return voiceOwner !== null;
  }

  /** `SessionContext`: the media modules stop a watch they cannot show (share-watch.ts). */
  stopWatching(): void {
    this.watch.stopWatching();
  }

  /** This connection carries the call. */
  carriesVoice(): boolean {
    return this === voiceOwner;
  }

  /** Whether the switch to share history counts on this connection. */
  mayShare(): boolean {
    return this.account ? this.account.mayShare() : this.guestMayShare;
  }

  /** A per-connection event: the payload it always had, tagged with its server. */
  emit(name: string, data: unknown = null): void {
    if (__SELFTEST__ && (name.startsWith("gk-") || name === "channel-not-sent")) {
      told.push([Date.now(), name, data]);
      if (told.length > 500) told.splice(0, told.length - 500);
    }
    emitEvent(name, { server: this.server, data });
  }

  /** A channel's proximity mode, "off" for one we have never seen. */
  proximityOf(channelId: number): ProximityMode {
    return this.channels.find((c) => c.channel_id === channelId)?.proximity ?? "off";
  }

  /** Never mutates in place: the array must not be shared with anything emitted. */
  private upsertChannel(channel: ChannelInfo): void {
    const known = this.channels.some((c) => c.channel_id === channel.channel_id);
    this.channels = known
      ? this.channels.map((c) => (c.channel_id === channel.channel_id ? channel : c))
      : [...this.channels, channel];
  }

  // ── SessionContext ──

  nextVoiceSequence(): number {
    const seq = this.voiceSequence;
    this.voiceSequence = (seq + 1) >>> 0;
    return seq;
  }

  nextVideoFrameId(): number {
    const id = this.videoFrameId;
    this.videoFrameId = (id + 1) >>> 0;
    return id;
  }

  nextScreenAudioSequence(): number {
    const seq = this.screenAudioSequence;
    this.screenAudioSequence = (seq + 1) >>> 0;
    return seq;
  }

  sendDatagram(bytes: Uint8Array): void {
    if (__SELFTEST__) traceVoice(bytes, true);
    this.transport?.sendDatagram(bytes);
  }

  sendVideoFrame(body: Uint8Array, key: boolean): boolean {
    return this.transport?.sendVideoFrame(body, key) ?? false;
  }

  videoBacklog(): number {
    return this.transport?.videoBacklog() ?? 0;
  }

  videoQueuedMs(): number {
    return this.transport?.videoQueuedMs() ?? 0;
  }

  uplinkQueuedAt(): number {
    return this.transport?.uplinkQueuedAt() ?? 0;
  }

  uplinkReset(): void {
    this.transport?.uplinkReset();
  }

  uplinkTick(): void {
    const transport = this.transport;
    if (!transport?.uplinkTick()) return;
    // A Ping like the keepalive's: its sequence is the time, and the relay echoes it
    const stamp = nowU32();
    transport.sendProbe(wasm().buildPingPacket(this.sessionId, stamp), stamp);
  }

  uplinkFinds(): number[][] {
    return this.transport?.uplinkFinds() ?? [];
  }

  /** An already encoded control payload (the account sign-in makes its own). */
  sendRaw(payload: Uint8Array): void {
    if (!this.transport) return;
    // A test build names a raw frame by its variant's index (a live post is "#27"), as
    // `said` names the rest by their variant
    if (__SELFTEST__) said.push({ [`#${payload[0]}`]: null });
    this.controlQueue.push(payload);
    this.drainControl();
  }

  /** Whether the control queue is out and written, past what voice still goes behind (the
   *  transport's `controlBacklog`), or never will be. Looked at on the upload clock, which
   *  lets the pacer out too: its own timer is clamped in a hidden tab. */
  private controlWritten(): boolean {
    if (this.ended || !this.transport) return true;
    this.drainControl();
    return this.controlQueue.length === 0 && this.transport.controlBacklog() === 0;
  }

  replaceSignal(client: SignalClient): void {
    this.signal.free();
    this.signal = client;
  }

  failAuth(e: Error): void {
    this.auth?.reject(e);
  }

  authWait(ms: number): void {
    this.auth?.wait(ms);
    // A moment past that clock, whose reason is the one to show
    this.transport?.allowQuiet(ms + 1_000);
  }

  sendControl(msg: unknown): void {
    if (!this.transport) return;
    if (__SELFTEST__) said.push(msg);
    let payload: Uint8Array;
    try {
      payload = wasm().encodeClientMsg(msg);
    } catch (e) {
      console.error("failed to encode client message:", e);
      return;
    }
    this.controlQueue.push(payload);
    this.drainControl();
  }

  /**
   * Let out as many queued control messages as the budget allows, and arrange
   * to be called again for the rest (network.rs ControlPacer).
   *
   * The server charges a token per frame before it decodes one and drops a
   * frame that cannot pay, without saying so. An honest client reaches that
   * rate on a busy connect — a pre-key bundle request per person, then a
   * sender key per person per channel — and what it would lose there is the
   * one thing it cannot afford to: a key that never arrives is a member who
   * cannot read the channel, with nothing on screen to say why.
   */
  private drainControl(): void {
    if (!this.transport) {
      this.controlQueue.length = 0;
      return;
    }
    const now = Date.now();
    this.controlTokens = Math.min(
      this.controlRate,
      this.controlTokens + ((now - this.controlLast) / 1000) * this.controlRate,
    );
    this.controlLast = now;
    while (this.controlQueue.length > 0 && this.controlTokens >= 1) {
      this.controlTokens -= 1;
      this.transport.sendControl(this.controlQueue.shift()!);
    }
    if (this.controlQueue.length > 0 && this.controlTimer === undefined) {
      const waitMs = Math.ceil(((1 - this.controlTokens) / this.controlRate) * 1000);
      this.controlTimer = setTimeout(() => {
        this.controlTimer = undefined;
        this.drainControl();
      }, waitMs);
    }
  }

  // ── lifecycle ──

  awaitAuthentication(timeoutMs = AUTH_TIMEOUT_MS): Promise<void> {
    return new Promise((resolve, reject) => {
      const expired = () => {
        this.auth = null;
        this.account?.cancel();
        reject(new Error("Timed out waiting for the authentication response"));
      };
      let timer = setTimeout(expired, timeoutMs);
      this.auth = {
        wait: (ms) => {
          clearTimeout(timer);
          timer = setTimeout(expired, ms);
        },
        resolve: () => {
          clearTimeout(timer);
          this.auth = null;
          this.transport?.allowQuiet(0);
          resolve();
        },
        reject: (e) => {
          clearTimeout(timer);
          this.auth = null;
          reject(e);
        },
      };
    });
  }

  /**
   * After Authenticated (network.rs:263-330, 540-565). Media attaches later,
   * when this server confirms a voice channel (onUserList).
   */
  start(): void {
    // First ping: gives the UI an RTT reading right away.
    this.sendPing();

    // Notify the server of persisted mute/deafen state
    if (audio.muted) this.sendControl({ SetMuted: { muted: true } });
    if (audio.deafened) this.sendControl({ SetDeafened: { deafened: true } });
    // ...and whether we answer requests for recent chat, so the people here
    // can see who asking would reach. A switch that does not count here reads as
    // off: the relay is not told it is on.
    this.sendControl({ SetHistorySharing: { enabled: getConfig().share_channel_history && this.mayShare() } });
    this.liveClock = setInterval(() => this.liveTick(), LIVE_TICK_MS);

    // RTT probe only: media and control share one QUIC connection, so a dead
    // path surfaces as connection-lost instead of a separate watchdog.
    this.keepalive = setInterval(() => this.sendPing(), KEEPALIVE_MS);
  }

  /** Ping datagram whose sequence carries the send time (echoed in the Pong). */
  private sendPing(): void {
    this.sendDatagram(wasm().buildPingPacket(this.sessionId, nowU32()));
  }

  /** Tear down: stop media, optionally send Disconnect, close, drop Signal state. */
  async end(sendDisconnect: boolean): Promise<void> {
    if (this.ended) return;
    this.ended = true;
    if (sessions.get(this.server) === this) sessions.delete(this.server);
    clearInterval(this.keepalive);
    clearInterval(this.liveClock);
    this.watch.closeEdge();
    this.files?.close();
    this.emotes?.close();
    if (voiceOwner === this) {
      detachVoice();
      gkPageState();
    }
    if (sendDisconnect && this.transport) {
      // Whatever was still waiting for the pacer is moot now, and the goodbye
      // is not: it goes out ahead of the queue, and past the pacer too — over
      // budget it was queued, and the queue is cleared just below.
      this.controlQueue.length = 0;
      try {
        this.transport.sendControl(wasm().encodeClientMsg("Disconnect"));
      } catch (e) {
        console.warn("could not send the goodbye:", e);
      }
    }
    // After the goodbye, so a queue that was over budget cannot leave a timer
    // running against a transport that is about to close.
    clearTimeout(this.controlTimer);
    this.controlTimer = undefined;
    this.controlQueue.length = 0;
    if (this.transport) await this.transport.close();
    // Held posts are given up, and the floors stay for the next connection to this relay
    if (gkRuns(this.gkPath)) this.gkRun(() => this.signal.gkEnd());
    const floors = this.signedIn ? this.signal.gkKeep() : undefined;
    if (floors) keptGk.put(this.server, this.account?.accountHex() ?? "", floors);
    this.gkMirrorSave();
    this.gkMirrorKey = null;
    this.mediaKeys.free();
    // Posts that waited showed as sent. By name: the page has forgotten this connection's ids
    for (const { channel_id, expired } of this.signal.liveEnd()) {
      const name = this.channels.find((c) => c.channel_id === channel_id)?.name;
      this.emit("channel-undelivered", { channel_id, expired, name });
    }
    // An account's sessions, for its next connection to this server (network.rs
    // `keep_sessions`). A guest has nothing to go by, and nothing goes on.
    const account = this.signedIn ? this.account?.accountHex() : null;
    if (account) {
      keptSessions.put(this.server, account, this.signal.liveKeepSessions());
      const pins = this.account?.keepPins();
      if (pins) keptPins.put(this.server, account, pins);
    }
    this.signal.free();
    this.account?.dispose();
  }

  /** What pins were not saved yet, before a person's leave ends this. */
  async savePins(): Promise<void> {
    await this.account?.savePins(this);
  }

  onTransportClosed(reason: string): void {
    if (this.auth) {
      // doConnect ends the session
      this.auth.reject(new Error(reason));
      return;
    }
    if (this.ended) return;
    this.emit("connection-lost", { reason });
    void this.end(false);
  }

  // ── inbound ──

  onControl(payload: Uint8Array): void {
    this.account?.onPayload(this, payload);
    // The group key's frames go to it undecoded: a part of 56 KiB is never a JS array
    if (this.signedIn && gkRuns(this.gkPath) && wasm().isGkFrame(payload)) {
      this.gkRun(() => this.signal.gkFrame(payload));
      return;
    }
    let msg: unknown;
    try {
      msg = wasm().decodeServerMsg(payload);
    } catch (e) {
      console.warn("failed to decode server message:", e);
      return;
    }
    if (!frameGoesOn(msg, this.signedIn, this.account?.midPairing ?? false)) return;
    if (__SELFTEST__) {
      const [tag, b] = typeof msg === "string" ? [msg, null] : Object.entries(msg as Record<string, Body>)[0];
      // `GroupKeys` with whether the relay runs the key: a lane run with GK=0 checks it took.
      // When it came last, for a lane's dump of what reached a page in which order
      heard.push([tag, tag === "GroupKeys" ? (b?.on ? "on" : "off") : (b?.channel_id ?? b?.user?.channel_id), Date.now()]);
    }
    if (this.signedIn && this.signal.liveHoldsFrame(payload)) {
      if (this.pinHeld.length >= wasm().pinHeldMost()) this.pinHeld.shift();
      this.pinHeld.push({ msg, payload });
      return;
    }
    try {
      this.handleServerMessage(msg, payload);
    } catch (e) {
      console.error("server message handler failed:", e);
    }
    this.e2e.checkSeen();
    // A session a queued ask waited for may have come up
    if (!this.ended && this.signal.liveHasWork()) this.live.wake();
  }

  onVideoPacket(bytes: Uint8Array): void {
    if (this === voiceOwner) video.onVideoPacket(bytes);
  }

  /**
   * network.rs udp_receiver_task dispatch by packet type. Plaintext media
   * types are never accepted, and media only from the voice session: the
   * media modules decrypt with *its* keys and mix by *its* session ids.
   */
  onDatagram(bytes: Uint8Array): void {
    if (__SELFTEST__) traceVoice(bytes, false);
    switch (bytes[0]) {
      case 0x05:
        if (this === voiceOwner) audio.onVoicePacket(bytes);
        break;
      case 0x02:
        if (this === voiceOwner) audio.onEotPacket(bytes);
        break;
      case 0x15:
        if (this === voiceOwner) audio.onScreenAudioPacket(bytes);
        break;
      case 0x06:
        if (this === voiceOwner) audio.spatial.onPositionPacket(bytes);
        break;
      case 0x04:
        this.onPong(bytes);
        break;
      case 0x03: {
        // Ping from the server: reply with a Pong
        if (bytes.length < VOICE_HEADER_SIZE) break;
        const pong = bytes.slice();
        pong[0] = 0x04;
        this.sendDatagram(pong);
        break;
      }
      default:
        break;
    }
  }

  /** Echo of our keepalive ping: the sequence field carries our send time. */
  private onPong(bytes: Uint8Array): void {
    let sent: number;
    try {
      sent = wasm().parseVoiceHeader(bytes).sequence;
    } catch {
      return;
    }
    const rtt = (nowU32() - sent) >>> 0;
    // Guard against clock weirdness producing huge values
    if (rtt >= 60_000) return;
    // A probe of a share's uplink (uplinkTick) is the sharer's, not the latency shown
    if (this.transport?.uplinkPong(sent, rtt)) return;
    this.emit("latency-update", { ms: rtt, tcp: this.transport?.tcp ?? false });
  }

  /** network.rs handle_server_message. */
  private handleServerMessage(msg: unknown, payload: Uint8Array): void {
    let tag: string;
    let b: Body = {};
    if (typeof msg === "string") {
      tag = msg;
    } else {
      const entries = Object.entries(msg as Record<string, Body>);
      if (entries.length !== 1) return;
      [tag, b] = entries[0];
    }
    this.gkPath = gkPathAfter(this.gkPath, tag, b.on);

    // Taken as they are: the event and what of the message it carries (passthrough.ts)
    // Own keys only, as the switch was: `constructor` names no message
    if (Object.hasOwn(passthrough, tag)) {
      const [event, carry] = passthrough[tag];
      this.emit(event, carry(b));
      return;
    }
    if (Object.hasOwn(handlers, tag)) handlers[tag](this, b, payload, tag);
    else console.warn("unhandled server message:", tag);
  }

  handleAuthenticated(b: Body): void {
    this.userId = b.user_id;
    this.sessionId = b.session_id;
    // libsignal binds both parties' ids into every pairwise message
    this.signal.setOwnUserId(b.user_id);
    this.signal.liveStart();
    this.signal.liveSetMetered(metered);
    this.files = new Files(this, originOf(this.server), b.files ? Number(b.files.max_bytes) : null, b.files ? motionOf(b.files) : null);
    this.emotes = new Emotes(
      this,
      originOf(this.server),
      b.emotes ? { token: String(b.emotes.token), ...emoteLimitsOf(b.emotes) } : null,
      sanitizeImage,
    );
    // network.rs emits the same, for the composer
    this.emit("file-limits", b.files ? { max_bytes: Number(b.files.max_bytes) } : null);
    this.emit(
      "emote-limits",
      b.emotes ? emoteLimitsOf(b.emotes) : null,
    );
    if (!this.account) {
      // A guest holds no privileges, so where there are accounts their switch does not count
      this.guestMayShare = wasm().guestMayShare(!!b.accounts);
      this.emit("share-right", { may: this.guestMayShare });
    }
    if (b.accounts) this.emit("relay-accounts", b.accounts);
    // An account sign-in ends signed in to that account, or not at all
    // (account.rs sign_in waits for exactly this).
    if (this.account) {
      if (!b.account) {
        this.failAuth(new Error("The server did not sign this account in."));
        return;
      }
      try {
        this.account.onAuthenticated(this, b.account);
        // A provider's sign-in only knows now who it is
        this.username = b.account.name;
        // What the last connection of this account here kept. A guest keeps nothing.
        const hex = this.account.accountHex() ?? "";
        const kept = keptSessions.take(this.server, hex);
        if (kept) this.signal.liveAdoptKept(kept);
        const pins = keptPins.take(this.server, hex);
        if (pins) this.account.adoptPins(pins);
        // No key job until what it checks against is here
        if (!this.account.pinsIn()) this.signal.liveWaitForPins();
      } catch (e) {
        this.failAuth(e instanceof Error ? e : new Error(String(e)));
        return;
      }
    }
    this.signedIn = true;
    this.auth?.resolve();
  }

  handleGroupKeys(b: Body): void {
    // The relay's run, for the front end's reconnect: a room is the same room only on the
    // same run (dive 6 F6, lib/rejoin-rules.ts `rejoinsVoice`). Said whatever the key does
    this.emit("relay-run", { run: Array.from(b.run as number[], (x) => x.toString(16).padStart(2, "0")).join("") });
    // Right after Authenticated: whether this relay uses the group key (plan 3i)
    if (!gkRuns(this.gkPath)) return;
    const kept = keptGk.take(this.server, this.account?.accountHex() ?? "");
    const help = getConfig().help_hold_keys ?? true;
    // What this browser kept of the account's counters past its pages, read before the
    // sign-in (account.ts): a relay that withholds the vault's pages does not take them
    this.gkMirrorKey = this.account?.mirrorKey() ?? null;
    const mirror = this.gkMirrorKey ? mirrorOf(this.gkMirrorKey) : undefined;
    this.gkRun(() =>
      this.signal.gkStart(b.on, Uint8Array.from(b.run), Number(b.clock), help, pageVisible(), this.inCall(), kept, mirror),
    );
    this.gkTrackAll();
  }

  handleAuthStep(b: Body): void {
    // The account sign-in reads these from the raw payload (onControl);
    // a guest only ever gets this one. connect.ts looks for the words.
    if (!this.account && typeof b === "object" && "AccountRequired" in b) {
      this.failAuth(new Error("This server needs an account: sign in or create one."));
    }
  }

  handleAccount(b: Body): void {
    this.account?.onReply(this, b);
    this.gkNews();
    // The pages of pins came in: the key jobs that waited for them, then the rest
    if (this.account?.takePinsIn()) {
      this.runLive(this.signal.livePinsIn(this.channelId));
      for (const held of this.pinHeld.splice(0)) {
        try {
          this.handleServerMessage(held.msg, held.payload);
        } catch (e) {
          console.error("a frame that waited for the pins failed:", e);
        }
        this.e2e.checkSeen();
      }
    }
  }

  handleRefused(b: Body): void {
    // Another protocol: the facts for the "update" panel, and the text,
    // which says "version mismatch" (connect.ts stops reconnecting on it)
    this.emit("update-needed", {
      code: b.code,
      server_protocol: b.server_protocol,
      server_version: b.server_version,
      our_protocol: wasm().protocolVersion(),
      our_version: wasm().appVersion(),
    });
    this.auth?.reject(new Error(b.text));
  }

  handleRestrictions(b: Body): void {
    const own = (b.list as { user_id: number; direct: boolean }[]).find((row) => row.user_id === this.userId);
    if (own) this.directHeld = own.direct;
    this.emit("restrictions", { list: b.list });
  }

  handleReportTakers(b: Body): void {
    this.account?.noteTakers(b.takers);
    this.emit("report-takers", { takers: b.takers });
  }

  handleChannelList(b: Body): void {
    // Our own copy: the emitted array ends up in the UI's store
    this.channels = [...b.channels];
    this.emit("channel-list", b.channels);
    this.gkTrackAll();
  }

  // A list too long for one frame. The front end hears it at its end, whole, so a reader
  // of `channel-list` needs to know of no frames.
  handleChannelListMore(b: Body): void {
    const whole = this.channelParts.take(b.channels as ChannelInfo[], b.more);
    if (whole) {
      this.channels = [...whole];
      this.emit("channel-list", whole);
      this.gkTrackAll();
    }
  }

  handleUserList(b: Body): void {
    this.noteRows(b.users);
    // In a channel with a log: keep it (with cloud copies on), and read
    // what it kept since last time.
    const log = this.channels.find((c) => c.channel_id === b.channel_id)?.log;
    if (log) this.account?.enter(this, log);
    this.onUserList(b.channel_id, b.users);
  }

  handleUserJoined(b: Body): void {
    this.noteRows([b.user]);
    // Somebody joined the room we stand in: a key dance to do. A text channel's key
    // goes to who a check named, never because a relay said someone joined.
    if (b.user.user_id !== this.userId && asksBundles(b.user.channel_id, this.channelId)) {
      if (roomAsksBundles(true, this.gkRoom(b.user.channel_id))) this.e2e.requestPrekeyBundlesForUsers([b.user]);
      this.signal.addMember(b.user.channel_id, b.user.user_id);
      if (this.e2e.establishedSessions.has(b.user.user_id)) {
        this.e2e.distributeSenderKeyToUser(b.user.channel_id, b.user.user_id);
      }
    }
    this.emit("user-joined", b.user);
  }

  handleUserUpdated(b: Body): void {
    this.noteRows([b.user]);
    this.emit("user-updated", b.user);
  }

  handleUserLeft(b: Body): void {
    const uid: number = b.user_id;
    this.signal.gkUserLeft(uid, b.channel_id);
    // Leaving a text channel is not leaving the server: the person is
    // still online and still someone we DM. Only that channel's keys go.
    if (this.isTextChannel(b.channel_id)) {
      this.signal.dropMember(b.channel_id, uid);
      if (uid === this.userId) {
        // Our own chain there goes with the subscription: leaving it
        // behind is what let a re-join write on the key every former
        // member still had.
        this.signal.forgetChannel(this.userId, b.channel_id);
        // Out of the channel's log too: the relay took us out of it
        // (1.0, D10), and a rejoin keeps it again
        const log = this.channels.find((c) => c.channel_id === b.channel_id)?.log;
        if (log) this.account?.leave(this, log, false);
        this.gkFollowed.delete(b.channel_id);
        this.gkTrackAll();
      }
      this.emit("user-left", { user_id: uid, channel_id: b.channel_id });
      return;
    }
    // The pairwise session stays: it is per person and per connection, not
    // per room. They are still someone we DM and may still be in text
    // channels with us. Dropping it made their next appearance anywhere
    // run X3DH a second time — two session states for one person — and
    // made us skip handing them our sender key next door.
    // Only the channel they left: walking out of a voice room says nothing
    // about the text channels we still share with them, and forgetting
    // those keys leaves both sides unreadable with nothing left to re-key.
    this.signal.dropMember(b.channel_id, uid);
    // Channel 0 has no key to rotate: nobody there is in voice
    if (uid !== this.userId && b.channel_id === this.channelId && b.channel_id !== 0) {
      this.signal.noteStale(b.channel_id);
      // Their copy of the room's media key stops working from the next
      // generation on, if we are the one elected to mint it.
      this.e2e.rotateMediaKeyIfMinter(b.channel_id);
    }
    // Only the voice session's ids are the mixer's: another server's user
    // with the same number is somebody else.
    if (this.carriesVoice()) audio.onUserLeft(uid);
    this.emit("user-left", { user_id: uid, channel_id: b.channel_id });
  }

  handlePong(b: Body): void {
    // Displayed latency comes from the UDP keepalive RTT (see network.rs)
    if (__SELFTEST__) {
      const done = barriers.get(Number(b.timestamp));
      barriers.delete(Number(b.timestamp));
      done?.();
    }
  }

  handleServerShutdown(b: Body): void {
    // The UI shows the call gone at once: so does the capture, without waiting for the
    // link to close or the reconnect's first step (dive 6 F4)
    if (this.carriesVoice()) {
      detachVoice();
      gkPageState();
    }
    this.emit("connection-lost", { reason: `Server shutdown: ${b.reason}` });
  }

  handleChannelCreated(b: Body): void {
    this.upsertChannel(b.channel);
    this.emit("channel-created", b.channel);
  }

  handleChannelDeleted(b: Body): void {
    this.channels = this.channels.filter((c) => c.channel_id !== b.channel_id);
    this.signal.forgetChannel(this.userId, b.channel_id);
    this.gkFollowed.delete(b.channel_id);
    this.gkTrackAll();
    this.emit("channel-deleted", { channel_id: b.channel_id });
  }

  handleChannelError(b: Body): void {
    // A leave the relay refused (its join budget, 2 a second) still seats us while the
    // microphone stays shut for it (dive 6 F10): asked again once a token is back, until
    // it is taken (review R2)
    if (this.carriesVoice() && audio.leavePending) {
      setTimeout(() => {
        if (this.carriesVoice() && audio.leavePending) {
          this.sendControl({ JoinChannel: { channel_id: 0, password: null } });
        }
      }, 800);
    }
    this.emit("channel-error", { reason: b.reason });
  }

  handleChannelUpdated(b: Body): void {
    this.upsertChannel(b.channel);
    // The mode of the channel we are in may have just changed. Only for
    // the voice session: a background server would switch off the spatial
    // audio of the call we are actually in.
    if (this.carriesVoice()) audio.spatial.setProximityMode(this.proximityOf(this.channelId));
    this.gkTrackAll();
    this.emit("channel-updated", b.channel);
  }

  handleChannelUsers(b: Body): void {
    // Who is which account, also of people in rooms we are not in: a
    // direct message to them is kept only if we know.
    this.noteRows(b.users);
    this.emit("channel-users", { channel_id: b.channel_id, users: b.users });
  }

  // The lobby on a big relay (protocol 25): counts (passthrough.ts), pages and lookups, never whole
  handleLobbyPage(b: Body): void {
    this.noteRows(b.rows);
    this.emit("lobby-page", { rows: b.rows, next: b.next ?? null, total: b.total, sections: b.sections, prefix: b.prefix });
  }

  handleUsers(b: Body): void {
    this.noteRows(b.rows);
    this.emit("users", { rows: b.rows, gone: b.gone });
  }

  // The share and the viewer below are the voice session's; anything
  // another server says about them is late news for a share it no longer has.
  handleScreenShareStarted(b: Body): void {
    // Our own share was accepted; anyone else's is news for the UI
    if (b.user_id === this.userId && this.carriesVoice()) share.onStarted();
    this.emit("screenshare-started", { user_id: b.user_id, username: b.username, resolution: b.resolution });
  }

  handleScreenShareError(b: Body): void {
    // A refused StartScreenShare (already sharing, not in voice) must also
    // tear down the capture the browser already granted us.
    if (this.carriesVoice()) share.onServerError();
    this.emit("screenshare-error", { reason: b.reason });
  }

  // The live path's frames: `ChannelKeying` says what each comes to. During a key job
  // `PreKeysLow` waits for its end: a refill per 50 hellos is a fifth on top of its upload.
  handleTextJoined(b: Body, payload: Uint8Array): void {
    // The text channels we follow: the group key tracks them
    for (const [channelId] of b.joined as [number, ...unknown[]][]) this.gkFollowed.add(channelId);
    for (const channelId of b.refused as number[]) {
      this.gkFollowed.delete(channelId);
      // Posts that waited for it to be tracked are dropped, told why
      if (gkPosts(this.gkPath)) this.gkRun(() => this.signal.gkJoinRefused(channelId));
    }
    this.liveFrame(payload);
    this.gkTrackAll();
  }

  handleMemberGone(b: Body, payload: Uint8Array): void {
    // Our chain there ends at our next post, whatever the relay says after this.
    const log = this.channels.find((c) => c.channel_id === b.channel_id)?.log;
    if (log) this.account?.memberGone(log, b.user_id);
    this.liveFrame(payload);
  }

  handleAdminStatus(b: Body): void {
    this.emit("admin-status", { user_id: b.user_id, is_admin: b.is_admin, own: b.user_id === this.userId });
    if (b.user_id === this.userId && b.is_admin !== this.isAdmin) {
      this.isAdmin = b.is_admin;
      this.gkTrackAll();
    }
  }

  /** The rows of a list: who is which account, for the pins, and a bare id in `KeysOwed`
   *  goes by these. A first sight is checked against the pins. */
  private noteRows(users: unknown[]): void {
    this.account?.noteRoster(this, users);
    try {
      for (const row of this.signal.liveNoteRows(users)) {
        if (row.identity) this.account?.checkIdentity(this, row.user_id, row.identity);
      }
      // A keyholder line told before any list named its holders (after a relay restart) is
      // told again, named (A-1)
      for (const { name, payload } of this.signal.gkAgain()) this.emit(name, payload);
    } catch (e) {
      console.warn("could not read a list's rows:", e);
    }
  }

  /** One frame of the live path, through `ChannelKeying`, and whatever it says to do. */
  liveFrame(payload: Uint8Array): void {
    const out = this.signal.liveFrame(this.channelId, payload);
    // Channels newly followed: keep their logs, all in one frame, and read what they kept.
    const logOf = (channelId: number) => this.channels.find((c) => c.channel_id === channelId)?.log;
    for (const channelId of out.gated) {
      const log = logOf(channelId);
      if (log) this.account?.noteGatedLog(log);
    }
    const logs = [...out.entered].map(logOf);
    this.account?.enterMany(this, logs.filter((log): log is string => !!log));
    this.runLive(out);
  }

  /** What the live path asked for: the pins checked first, then its frames and events
   *  (network.rs run_live). */
  runLive(out: LiveOut): void {
    this.account?.noteGatedPeople(out.gated_people);
    for (const seen of out.seen) {
      this.account?.notePerson(this, seen.user_id, seen.account, seen.name);
      if (seen.identity) this.account?.checkIdentity(this, seen.user_id, seen.identity);
    }
    for (const { user_id, key } of out.check) this.account?.checkIdentity(this, user_id, key);
    for (const frame of out.send) this.sendRaw(frame);
    for (const { name, payload } of out.emit) this.emit(name, payload);
    for (const userId of out.made) this.e2e.markEstablished(userId);
    for (const userId of out.gone) this.e2e.establishedSessions.delete(userId);
    if (out.work) this.live.wake();
  }

  /** A second's work: posts and rounds that ran out, and old session keys going. */
  private liveTick(): void {
    if (this.ended) return;
    try {
      this.runLive(this.signal.liveTick());
    } catch (e) {
      console.warn("the live path's tick failed:", e);
    }
    if (gkRuns(this.gkPath)) this.gkRun(() => this.signal.gkTick());
  }

  // ── The group epoch key (plan 3i): `voipc_crypto::group_state` through gk.rs ──

  /** What a call of the group key asked for (network.rs `run_gk_frame`): its frames and
   *  events, the voice keys into this connection's ring, a keyholder's build and uploads. */
  gkRun(call: () => GkOut | undefined): void {
    let out: GkOut | undefined;
    try {
      out = call();
    } catch (e) {
      console.warn("the group key:", e);
      return;
    }
    if (!out) return;
    // Who posted, against the pins first (`runLive`)
    for (const s of out.seen) this.account?.notePerson(this, s.user_id, s.account, s.name);
    for (const frame of out.send) this.sendRaw(frame);
    for (const { name, payload } of out.emit) this.emit(name, payload);
    // A kept read's stored messages and the read cursors go through the account's own run,
    // which marks a replay and writes the cursors: any call of it carries them (account.rs
    // `out`), and an empty roster is the one that says nothing else
    if (out.held) this.account?.noteRoster(this, []);
    // The room's keys, from its epoch key: `media-key-installed` as for a key a member handed
    // over, so the UI's "waiting for the key" line goes
    if (out.voice && this.signal.gkVoiceInto(this.mediaKeys, this.channelId)) {
      this.emit("media-key-installed", { channel_id: this.channelId, key_id: this.mediaKeys.keyId ?? 0 });
    }
    if (out.build) void this.gkBuild();
    if (out.kept) this.gkMirrorSoon();
    this.gkPump.wake();
  }

  /** The account's counters moved: to this browser's store in a moment (`GK_MIRROR_MS`). */
  private gkMirrorSoon(): void {
    if (this.gkMirrorTimer !== undefined || !this.gkMirrorKey || this.ended) return;
    this.gkMirrorTimer = setTimeout(() => this.gkMirrorSave(), GK_MIRROR_MS);
  }

  /** The account's counters to this browser's store now, where they moved since the last
   *  (`gkMirror`): sealing and writing them run after this returns, and hold up no frame. */
  gkMirrorSave(): void {
    clearTimeout(this.gkMirrorTimer);
    this.gkMirrorTimer = undefined;
    const key = this.gkMirrorKey;
    if (!key) return;
    let bytes: Uint8Array | undefined;
    try {
      bytes = this.signal.gkMirror();
    } catch (e) {
      console.warn("the group key's counters:", e);
      return;
    }
    if (bytes) void saveMirror(key, bytes, (stored, ours) => wasm().gkMirrorMerge(stored, ours));
  }

  /** This connection is `name`'s and its device is forgotten: its counters go to this
   *  browser's store no more (a write already asked still lands, and `forgetMirror` waits for
   *  it). The row it wrote them under, or null when it is another's or keeps none. */
  gkMirrorForget(name: string): string | null {
    const key = this.gkMirrorKey;
    // The row is `relay|name`, and a relay's id is hex: what follows the first "|" is the name
    if (!key || key.slice(key.indexOf("|") + 1) !== name) return null;
    clearTimeout(this.gkMirrorTimer);
    this.gkMirrorTimer = undefined;
    this.gkMirrorKey = null;
    return key;
  }

  /** A keyholder's build, in steps with the page yielded between them (plan 3b). */
  private async gkBuild(): Promise<void> {
    if (this.gkBuilding) return;
    this.gkBuilding = true;
    try {
      while (!this.ended) {
        const out = this.signal.gkBuildStep(this.inCall() || !pageVisible() ? GK_STEP_CALL_MS : GK_STEP_MS);
        if (!out) return;
        this.gkRun(() => out);
        await yieldTask();
      }
    } catch (e) {
      console.warn("a keyholder's build stopped:", e);
    } finally {
      this.gkBuilding = false;
    }
  }

  /** The channels the group key tracks: the text channels we follow and the room we stand
   *  in, each as the list last said. The same channel again keeps its keys. */
  private gkTrackAll(): void {
    if (!gkRuns(this.gkPath)) return;
    const want = new Set(this.gkFollowed);
    if (this.channelId !== 0) want.add(this.channelId);
    for (const channelId of [...this.gkTracked]) {
      if (want.has(channelId) && this.channels.some((c) => c.channel_id === channelId)) continue;
      this.gkTracked.delete(channelId);
      this.gkRun(() => this.signal.gkUntrack(channelId));
    }
    for (const c of this.channels) {
      if (!want.has(c.channel_id)) continue;
      this.gkTracked.add(c.channel_id);
      this.gkRun(() => this.signal.gkTrack(c.channel_id, c.text, c.log ?? "", c.anonymous, c.hide_members, this.isAdmin));
    }
  }

  /** A voice room whose keys come from the group key: none of the old key paths runs for it,
   *  out or in (types.ts `gkVoiceRoom`). */
  gkRoom(channelId: number): boolean {
    return gkVoiceRoom(gkPosts(this.gkPath), this.isTextChannel(channelId));
  }

  /** What the account's own calls said for the group key. */
  private gkNews(): void {
    if (this.account && gkRuns(this.gkPath)) this.gkRun(() => this.signal.gkNews());
  }

  /** The page shown or hidden, a call begun or ended (plan 3g). */
  gkPageState(): void {
    if (gkRuns(this.gkPath)) this.gkRun(() => this.signal.gkVisibility(pageVisible(), this.inCall()));
  }

  /** "Help hold keys", switched while connected. */
  gkSetVolunteer(on: boolean): void {
    if (gkRuns(this.gkPath)) this.gkRun(() => this.signal.gkSetVolunteer(on));
  }

  /** Whether a channel id names a text channel, per the list the server sent. */
  isTextChannel(channelId: number): boolean {
    return this.channels.some((c) => c.channel_id === channelId && c.text);
  }

  private onUserList(channelId: number, users: { user_id: number; shares_history?: boolean }[]): void {
    // A text channel is a subscription, not a move: nothing below applies —
    // no media key, no room, no share, and we stay where we stand. No key work
    // starts from a list either: only who it names, and only so it can be drawn.
    if (this.isTextChannel(channelId)) {
      this.emit("user-list", { channel_id: channelId, users });
      return;
    }

    // A voice seat we did not ask this server for is refused, before anything
    // here changes: taking voice ends the call on whichever server had it and
    // opens the microphone into a room whose members, and so whose media key,
    // this server chooses. A move to another room by the server that carries the
    // call is refused the same way (dive 6 F7, types.ts `seatNeedsAsk`), and the
    // microphone closes at once rather than at the server's answer to the leave.
    if (seatNeedsAsk(channelId, voiceOwner === this, this.channelId) && !this.takeVoiceAsk()) {
      console.warn(`${this.server} seated us in voice channel ${channelId} unasked; leaving it`);
      if (voiceOwner === this) void audio.closeForLeave();
      this.sendControl({ JoinChannel: { channel_id: 0, password: null } });
      this.emit("channel-error", {
        reason: "The server put you in a voice channel you did not join — you were taken out of it again",
      });
      return;
    }

    // Moves we asked for (a join, a room we made, an invite we took) and kicks land here
    const oldChannel = this.channelId;
    this.channelId = channelId;
    // Before the move below, so what it does to the media lands on this
    // session's freshly attached modules.
    const tookVoice = channelId !== 0 && voiceOwner !== this;
    if (tookVoice) takeVoice(this);
    // The room we left is not ours to key any more; the one we joined is
    // The room we left is not ours to key any more: roster, the record of who
    // holds our chain there, and the chain itself — the same as walking out of
    // a text channel.
    if (oldChannel !== channelId) this.signal.forgetChannel(this.userId, oldChannel);
    this.signal.setMembers(channelId, Uint32Array.from(users.map((u) => u.user_id)));
    if (oldChannel !== channelId) {
      // The new channel's key comes from an existing member over Signal,
      // or we generate one if alone (below, once the user list is known)
      this.mediaKeys.clear();
      this.signal.resetChannel(this.userId, channelId);
      const anonymous = this.channels.find((c) => c.channel_id === channelId)?.anonymous;
      const sources = anonymous ? new Uint32Array() : this.messaging.historySources(users);
      // The old path asks each sharer once its sender key arrives; under the group key none
      // does, so the ask goes now, the DM way (`askHistory`)
      if (entryAsksHistory(this.gkRoom(channelId), channelId)) this.messaging.askHistory(channelId, [...sources]);
      else this.signal.wantHistoryFrom(channelId, sources);
      if (this.watch.watchingUserId !== 0) {
        this.watch.watchingUserId = 0;
        this.watch.closeEdge();
        this.sendControl("StopWatchingScreenShare");
        this.emit("screen-share-force-stopped");
        if (this === voiceOwner) video.stopWatching();
      }
      // Our own share belonged to the old channel's members and its media key
      if (this === voiceOwner && share.sharing) share.stop();
    }
    // A fresh attach starts flat, so the room's mode is set even when the
    // channel id itself did not change.
    if (this === voiceOwner && (tookVoice || oldChannel !== channelId)) {
      audio.onChannelChanged(this.proximityOf(channelId));
    }
    // Out of voice, a kick included: close the mic. VAD and always-on would
    // otherwise keep capturing in a channel that carries no media.
    if (channelId === 0 && this === voiceOwner) {
      void audio.stopTransmit();
      detachVoice();
      gkPageState();
    }
    // The room's group key from the confirmed change on, whoever started it (plan part 5)
    this.gkTrackAll();

    // Only a room has a key dance to do; General's list costs nothing, and anyone in it
    // gets a session when there is something to say to them.
    if (roomAsksBundles(asksBundles(channelId, channelId), this.gkRoom(channelId))) this.e2e.requestPrekeyBundlesForUsers(users);

    // Media keys never touch the server: the first member generates one,
    // everyone else receives it from a member over a pairwise Signal session
    // Which member mints it is the same election that picks who re-keys after
    // somebody leaves: the lowest user id in the roster. "Whoever is alone
    // here" was the old rule, but two people arriving in the same instant each
    // see the other in their first roster, so neither is alone and the channel
    // ends up with no key at all. Ids only increase, so a newcomer never mints
    // over a key that already exists.
    if (
      channelId !== 0 &&
      !this.mediaKeys.hasChannel(channelId) &&
      this.signal.mediaKeyMinter(channelId) === this.userId
    ) {
      this.e2e.mintMediaKey(channelId, 0);
    }

    this.emit("user-list", { channel_id: channelId, users });
  }

  // ── E2E helpers (network.rs request_prekey_bundles_for_users .. drain_pending_channel_messages) ──

  // ── commands that need the Signal state (commands.rs) ──

  /** We are about to ask this server for a voice seat; before the request, so its answer cannot beat it. */
  askVoice(): void {
    this.voiceAsks.push(Date.now());
    // A handful is all a person clicks in ten seconds
    if (this.voiceAsks.length > 8) this.voiceAsks.shift();
  }

  /** Whether the seat just given was asked for lately; one ask pays for one seat. */
  private takeVoiceAsk(): boolean {
    const now = Date.now();
    this.voiceAsks = this.voiceAsks.filter((at) => now - at < VOICE_ASK_TTL_MS);
    return this.voiceAsks.shift() !== undefined;
  }

  /** Follow these text channels, whole or quiet, in one frame. It tells nobody, and a gate or
   *  a channel that is not there comes back in `TextJoined`'s `refused`, in the same words. */
  joinTextChannels(channels: number[], quiet: number[]): void {
    const sorted = (ids: number[]) => [...new Set(ids)].sort((a, b) => a - b);
    this.signal.liveSetQuiet(Uint32Array.from(quiet), true);
    this.sendControl({ JoinTextChannels: { channels: sorted(channels), quiet: sorted(quiet) } });
  }

  /** Take followed channels whole or quiet: going quiet is no exit, and whole again is
   *  answered like a join. */
  setQuiet(channels: number[], quiet: boolean): void {
    this.signal.liveSetQuiet(Uint32Array.from(channels), quiet);
    this.sendControl({ SetQuiet: { channels, quiet } });
  }

  /** A person's answer to `key-job-ask`: go on with it, or drop what waits behind it. */
  keyJobAnswer(channelId: number, go: boolean): void {
    this.runLive(this.signal.liveAnswerJob(channelId, go));
  }

}
