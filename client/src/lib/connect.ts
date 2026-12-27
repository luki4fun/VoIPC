// Connecting to servers, keeping them, and letting them go: the sequence, in
// one place.
//
// Several servers can be open at once, each its own connection in the backend
// under the id `serverId` builds. What is here: opening one (the connect
// dialog, a bookmark in the rail, the servers that were open at the last
// start), closing one (a Disconnect, the server showing us out), losing one and
// getting it back (the reconnect loop), and the list the rail draws.
//
// Nothing here decides where voice is. The backend does, and channels.ts
// mirrors it; closing the server that carries voice only lets go of the mirror.

import { setHistoryScope } from "./stores/history-scope.js";
import { dropJoinWaits } from "./stores/join-wait.js";
import { hasNsfwConsent } from "./stores/channel-ui.js";
import { account as signedInAccount, dropPrompts, takeLook } from "./stores/account.js";
import { isWeb } from "./stores/platform.js";
import { derived, get, writable, type Readable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type UnlistenFn } from "@tauri-apps/api/event";

import {
  acceptSelfSigned,
  channelPassword,
  connectionState,
  serverAddress,
  userId,
  username,
} from "./stores/connection.js";
import { channels, voice, voiceServer } from "./stores/channels.js";
import { openDm } from "./stores/chat.js";
import { activeDmUserId, activeTextChannelId, dmConversations, unreadPerChannel } from "./stores/chat-state.js";
import { claimLegacyKeys } from "./stores/chat-legacy.js";
import { releaseBrowserMarks } from "./stores/chat-save.js";
import { clearServerUnread } from "./stores/chat-unread.js";
import { loadGuestBlocks } from "./stores/blocks.js";
import { draftsOf, giveBackDraft } from "./stores/chat-drafts.js";
import { pendingInvites } from "./stores/invites.js";
import { confirmAction } from "./stores/confirm.js";
import { failureOf, type FailureCode } from "./failure-rules.js";
import { parseHostPort } from "./invite.js";
import { addNotification, removeNotification, type ToastAction } from "./stores/notifications.js";
import { pendingPokes } from "./stores/pokes.js";
import { splitName, withTag } from "./username.js";
import { clearRosters } from "./stores/rosters.js";
import { clearSweeps } from "./stores/sweep.js";
import { clearNoticing } from "./stores/noticing.js";
import { clearQuiet } from "./stores/quiet.js";
import { clearProfiles } from "./stores/profiles.js";
import { forgetRings } from "./stores/marks.js";
import { reopenAfterDrop } from "./stores/handoff.js";
import { dropEmotes } from "./stores/emotes.js";
import { rememberNames } from "./stores/known-names.js";
import { dropKept, dropServer, dropShortKept, scoped } from "./stores/scoped.js";
import { lastOp, forgetAsks, removalWithCode } from "./stores/admin-ops.js";
import {
  buildEntries,
  openServers,
  serverId,
  serverName,
  triedServers,
  type ServerEntry,
} from "./stores/servers.js";
import {
  autoConnect,
  lastAcceptSelfSigned,
  lastHost,
  lastPort,
  lastUsername,
  rememberConnection,
  savedServers,
  type SavedServer,
} from "./stores/settings.js";
import { REJOIN_MS } from "./call-service-rules.js";
import {
  SESSIONS_KEPT_MS,
  SHORT_OUTAGE_MS,
  addUnfinished,
  connectionLostLine,
  isFinalRefusal,
  nextTry,
  rejoinsCall,
  rejoinsVoice,
  resolveRejoin,
  slept,
  type AtDrop,
  type RoomAtDrop,
} from "./rejoin-rules.js";
import { notifyUnfocused } from "./desktop-notify.js";
import { pageShown } from "./stores/page-shown.js";
import type { ChannelInfo } from "./types.js";

export { serverId };

// ── Another version ────────────────────────────────────────────────────────

/** A server refused us for speaking another protocol (`update-needed`):
 *  which side has to update, for ConnectDialog's panel. */
export interface UpdateNeeded {
  server: string;
  server_protocol: number;
  server_version: string;
  our_protocol: number;
  our_version: string;
}

export const updateNeeded = writable<UpdateNeeded | null>(null);

/** Where updates come from: the app's own constant, never a server's word. */
export const DOWNLOAD_PAGE = "https://github.com/luki4fun/voipc/releases/latest";

// ── Events ─────────────────────────────────────────────────────────────────

/**
 * Listen for an event one connection sent. Every such event arrives as
 * `{ server, data }`; the handler gets both.
 *
 * An event for a server that is not open is dropped here. One can still be on
 * its way when the server is closed — the teardown races the reader — and
 * handling it would write that server's stores back into existence after they
 * were forgotten.
 */
export function listenServer<T>(
  name: string,
  handler: (server: string, data: T) => void,
): Promise<UnlistenFn> {
  return listen<{ server: string; data: T }>(name, (event) => {
    const { server, data } = event.payload;
    if (!get(openServers).includes(server)) return;
    handler(server, data);
  });
}

/** An area's server events: each event's name and its handler (`lib/events/`). */
export type ServerListeners = Record<string, (server: string, data: any) => void>;
/** An area's app-wide events, which no connection sends: each event's name and its handler. */
export type AppListeners = Record<string, (event: Event<any>) => void>;

/** Listens to every event in a table, each through `listenServer`. */
export function listenTable(table: ServerListeners): Promise<UnlistenFn>[] {
  return Object.entries(table).map(([name, handler]) => listenServer(name, handler));
}

/** Listens to every app-wide event in a table. */
export function listenAppTable(table: AppListeners): Promise<UnlistenFn>[] {
  return Object.entries(table).map(([name, handler]) => listen(name, handler));
}

/** `"Name: "` for a server that is not on screen, so a toast from one in the
 *  background says where it is from; `""` for the one on screen. */
export function fromServer(server: string): string {
  return server === get(serverAddress) ? "" : `${serverName(server, get(savedServers))}: `;
}

// ── The list ───────────────────────────────────────────────────────────────

/** Everything the rail draws — see `buildEntries`. */
export const serverEntries: Readable<ServerEntry[]> = derived(
  [
    openServers,
    connectionState.all(),
    savedServers,
    unreadPerChannel,
    serverAddress,
    voiceServer,
    dmConversations.all(),
  ],
  ([$open, $states, $saved, $unread, $viewed, $voice, $dms]) =>
    buildEntries($open, $states, $saved, $unread, $viewed, $voice, $dms),
);

/** "+" in the rail asked for the connect dialog while servers are open. */
export const showConnectDialog = writable(false);

/** A server the connect dialog opens on, because it refused us in a way only the person can
 *  change: the password, a new certificate, a guest's name. `error` is what it said. */
export interface AskAgain {
  host: string;
  port: number;
  name: string;
  account: boolean;
  acceptSelfSigned: boolean;
  error: string;
}
export const signInAgain = writable<AskAgain | null>(null);

/** Servers that refused us while the dialog was open on something else. */
const asksWaiting: AskAgain[] = [];

/** Opens the connect dialog on that server, with what it said and the buttons for it: once it is
 *  free, so that nothing changes under the hands of somebody typing in it. */
export function askAgain(ask: AskAgain): void {
  if (get(showConnectDialog)) {
    asksWaiting.push(ask);
    return;
  }
  signInAgain.set(ask);
  showConnectDialog.set(true);
}
showConnectDialog.subscribe((shown) => {
  const next = shown ? undefined : asksWaiting.shift();
  if (!next) return;
  // After everybody else heard that it closed
  queueMicrotask(() => {
    // Opened by hand meanwhile: nothing left to ask
    if (!get(openServers).includes(serverId(next.host, next.port))) askAgain(next);
  });
});

/** How each open server was reached: what a reconnect retries, and what the
 *  open list is saved as. Not a scoped store: losing a connection forgets
 *  the scoped state, and this is what brings it back. */
interface OpenDetails {
  host: string;
  port: number;
  /** The name in use there, which a reconnect asks for again: while the
   *  server still holds it, that is our own dropped session. */
  username: string;
  /** The name the user chose, which is what is remembered. Not the same as
   *  `username` when its tag was taken and a random one stood in. */
  asked: string;
  acceptSelfSigned: boolean;
  /** Signed in to an account there: a reconnect signs in again with the key
   *  this device was given, never with a password. */
  account?: boolean;
}
const details = new Map<string, OpenDetails>();

/** This browser tab's open account servers, for its next reload. */
const RELOAD_KEY = "voipc.reload";

/**
 * Written for a reload of this tab: a remembered account signs back in by
 * itself, and a guest starts over. Beside `saveOpenServers`, not through it: that
 * list is kept only if the person asked, and a server that showed us out stays
 * on it, where signing back in would take the account from the other device
 * that ended this session. So this goes with `removeServer`, before anything
 * is awaited: a Disconnect followed by F5 stays disconnected.
 */
function saveReloadList(): void {
  if (!isWeb) return;
  const saved = get(savedServers);
  const servers: SavedServer[] = get(openServers).flatMap((id) => {
    const d = details.get(id);
    if (!d?.account) return [];
    return [{ name: serverName(id, saved), host: d.host, port: d.port, username: d.asked, accept_self_signed: d.acceptSelfSigned, account: true }];
  });
  try {
    sessionStorage.setItem(RELOAD_KEY, JSON.stringify(servers));
  } catch {
    // Storage off: the connect dialog it is
  }
}

/**
 * The servers a start with `auto_connect` opens: those open when the app was last left, and
 * none once the last was closed. Not the last server the connect dialog used, whatever
 * name it remembers: that took someone who pressed Disconnect back in at F5, as a guest
 * with their account's name (every config since 0.10 keeps the list, so none needs it).
 */
export function autoConnectList(config: { auto_connect: boolean; open_servers?: SavedServer[] | null }): SavedServer[] {
  return config.auto_connect ? [...(config.open_servers ?? [])] : [];
}

/**
 * The servers to open at the start: on a reload of this tab its account servers,
 * then `list`. Only on a reload: a new visit starts at the dialog, and a duplicated
 * or discarded tab has no business taking an account from wherever it went since.
 */
export function withReloadServers(list: SavedServer[]): SavedServer[] {
  if (!isWeb) return list;
  const nav = performance.getEntriesByType("navigation")[0] as PerformanceNavigationTiming | undefined;
  if (nav?.type !== "reload" || (document as Document & { wasDiscarded?: boolean }).wasDiscarded) {
    // This page starts at the dialog, so its own F5 must too
    try {
      sessionStorage.removeItem(RELOAD_KEY);
    } catch {
      // Storage off: there is nothing to remove
    }
    return list;
  }
  let reload: SavedServer[] = [];
  try {
    const stored: unknown = JSON.parse(sessionStorage.getItem(RELOAD_KEY) ?? "[]");
    if (Array.isArray(stored)) reload = stored;
  } catch {
    return list;
  }
  return [...reload, ...list.filter((s) => !reload.some((r) => r.host === s.host && r.port === s.port))];
}

// ── Opening ────────────────────────────────────────────────────────────────

/** How a connect signs in to a relay account (account.rs `AccountArgs`). */
export interface AccountSignIn {
  /** "device": with the key this device got at an earlier sign-in. "reset":
   *  a new password with the recovery key, which ends in `RESET_DONE`.
   *  "provider": back from a provider's page, with the relay's ticket. */
  mode: "login" | "register" | "device" | "reset" | "provider";
  ticket?: number[];
  password?: string;
  /** A sign-up invite code, where the relay wants one. */
  invite?: string | null;
  /** The recovery key as it was shown, for "reset". */
  recovery?: string;
}

/** What a provider's sign-in ends with when the person chose their password
 *  (account.rs `USE_PASSWORD`); the name follows. */
export const USE_PASSWORD = "Sign in with your password: ";

/** What a reset ends with (account.rs `RESET_DONE`): sign in with the new password. */
export const RESET_DONE = "Your password was reset. Sign in with the new one.";

export interface ConnectRequest {
  host: string;
  port: number;
  /** For an account, its name (no #tag). */
  username: string;
  acceptSelfSigned: boolean;
  /** Sign in to an account instead of coming as a guest. */
  account?: AccountSignIn;
  /** Save these details for next time. Leave out to keep the current setting. */
  remember?: boolean;
}

export interface ConnectOptions {
  /**
   * The user asked for this one (default). Such a connect is remembered — the
   * last-used details, and the list of open servers — and a failure is only
   * reported. An automatic one (startup) is neither remembered nor dropped on
   * failure: it goes to the reconnect loop, which keeps the server in the list.
   */
  manual?: boolean;
  /** Put it on screen once connected (default). */
  view?: boolean;
}

/** Whether a sign-in asks to be somebody else than the open connection is, or for what a new one
 *  alone can do. A guest under another name does not: a bookmark may hold an older one. */
function asksForAnother(open: OpenDetails, name: string, account?: AccountSignIn): boolean {
  if (!account) return open.account === true;
  if (account.mode === "provider" || account.mode === "reset") return true;
  return !open.account || name.toLowerCase() !== open.username.toLowerCase();
}

/** `error` is what was said, whole; `code` is what to decide by, and `failureOf(error).text` what
 *  to show (failure-rules.ts). */
export type ConnectResult =
  | { ok: true; server: string; userId: number }
  | { ok: false; code: FailureCode; error: string };

/**
 * Open a server, and leave its stores describing what happened.
 *
 * Never throws: every caller has somewhere better to put the message than a
 * console — a field under the form, a toast, a line in the rail.
 */
export async function connectTo(
  request: ConnectRequest,
  { manual = true, view = true }: ConnectOptions = {},
): Promise<ConnectResult> {
  const { acceptSelfSigned: selfSigned, account } = request;
  // A port typed into the host field ("example.com:1234") is the port: left
  // there, it became the host "[example.com:1234]" and a DNS error (H5-09)
  const { host, port } = parseHostPort(request.host.trim(), request.port) ?? request;
  // A name from before tags (a bookmark, the servers open at the last start)
  // takes the tag last used, or a new one, and keeps it. An account's name
  // has no tag: the account is what tells it apart.
  const { name, tag } = account ? { name: request.username.trim(), tag: "" } : splitName(request.username.trim());
  // A provider's sign-in has no name yet: its answer decides the account.
  if (!host.trim() || (!name.trim() && account?.mode !== "provider")) return { ok: false, code: "other", error: "Please fill in all fields" };
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    return { ok: false, code: "other", error: "Port must be between 1 and 65535" };
  }

  const server = serverId(host, port);
  triedServers.add(server);
  // Being got back with the details it had: what was typed now counts, so those tries end
  if (manual && reconnectRuns.has(server)) await disconnectServer(server, { save: false });
  const open = details.get(server);
  if (manual && open && get(openServers).includes(server) && asksForAnother(open, name.trim(), account)) {
    const inCall = get(voice)?.server === server;
    if (inCall || !account) {
      const go = await confirmAction({
        title: `Come in as ${name.trim() || "another account"}?`,
        body:
          `You are on ${serverName(server, get(savedServers))} as ${open.username}${inCall ? ", in a call" : ""}. ` +
          `Going on closes that connection${inCall ? " and ends the call" : ""}.`,
        confirm: account ? "Sign in" : "Join as a guest",
      });
      if (!go) return { ok: false, code: "cancelled", error: "" };
    }
    await disconnectServer(server, { save: false });
  }
  if (get(openServers).includes(server)) {
    // One connection per server: this one is open, or on its way. Show it.
    if (view) serverAddress.set(server);
    return { ok: true, server, userId: get(userId.peek(server)) };
  }

  let asked = account ? name : withTag(name, tag || splitName(get(lastUsername)).tag);
  let actual = asked;
  details.set(server, { host, port, username: actual, asked, acceptSelfSigned: selfSigned, account: !!account });
  // Open before the invoke, not after: the channel list arrives from the
  // reader task as soon as the server sends it, which can be before this call
  // returns, and `listenServer` drops events for servers that are not open.
  openServers.update((list) => [...list, server]);
  connectionState.of(server).set("connecting");
  loadGuestBlocks(server);
  // A guest's history is the server's guest history, whatever name and tag (1.12); an
  // account's is set at its sign-in (`account-signed-in`)
  if (!account) setHistoryScope(server, null);

  let id: number;
  for (let tries = 0; ; tries++) {
    try {
      id = await invoke<number>("connect", {
        address: server,
        username: actual,
        acceptInvalidCerts: selfSigned,
        account: account
          ? account.mode === "provider"
            ? { kind: "provider", ticket: account.ticket ?? [], invite: account.invite ?? null }
            : { kind: account.mode, password: account.password ?? "", invite: account.invite ?? null, recovery: account.recovery ?? null }
          : null,
      });
      break;
    } catch (e) {
      const { code, text, raw: error } = failureOf(e);
      // Closed while it was trying: that already was the answer
      if (!get(openServers).includes(server)) return { ok: false, code, error };
      // Somebody there goes by this name and tag already. Another tag is
      // another name, and nobody's name is proof of who they are yet.
      if (!account && code === "name_taken" && tries < 3) {
        actual = withTag(name, "");
        details.set(server, { host, port, username: actual, asked, acceptSelfSigned: selfSigned, account: false });
        continue;
      }
      if (manual) {
        removeServer(server);
      } else if (!stopsFor(server, e)) {
        addNotification(`${serverName(server, get(savedServers))}: could not connect. ${text}`, "warning");
        void startReconnect(server, { voice: null, text: [] }, text);
      }
      return { ok: false, code, error };
    }
  }

  if (!get(openServers).includes(server)) {
    // Closed while the connect was on its way: do not adopt it
    invoke("disconnect", { server }).catch(() => {});
    return { ok: false, code: "cancelled", error: "Disconnected" };
  }

  // A provider's sign-in only knows now who it is, and a reconnect goes by the name
  if (account?.mode === "provider") {
    asked = actual = get(signedInAccount.peek(server))?.name ?? actual;
    details.set(server, { host, port, username: actual, asked, acceptSelfSigned: selfSigned, account: true });
  }
  userId.of(server).set(id);
  username.of(server).set(actual);
  acceptSelfSigned.of(server).set(selfSigned);
  connectionState.of(server).set("connected");
  takeDownLost(server);
  claimLegacyKeys(server);
  if (actual !== asked) {
    addNotification(`${fromServer(server)}${asked} is taken there — you are ${actual}`, "info");
  }
  // Not asked to show it, but nothing else is on screen: better this one than
  // an empty window behind the connect dialog
  if (view || !get(serverAddress)) serverAddress.set(server);
  saveReloadList();

  if (manual) {
    // Remembering is a separate concern from connecting, and a failure to
    // write the config must not report the connection as failed — it is up.
    const remember = request.remember ?? get(rememberConnection);
    try {
      await invoke("save_connection_info", {
        host,
        port,
        username: asked,
        acceptSelfSigned: selfSigned,
        remember,
      });
      rememberConnection.set(remember);
      if (remember) {
        lastHost.set(host);
        lastPort.set(port);
        lastUsername.set(asked);
        lastAcceptSelfSigned.set(selfSigned);
      }
    } catch (e) {
      console.warn("Could not save connection details:", e);
    }
    await saveOpenServers();
  } else if (!tag) {
    // The tag just made up for a name from before tags, kept: otherwise every
    // start would make up another
    await saveOpenServers();
  }

  return { ok: true, server, userId: id };
}

/**
 * Open every server that was open when the app last closed. Only the first is
 * put on screen — from the start, so its pane can say it is connecting, or
 * retrying — and a failure goes to the reconnect loop rather than away.
 */
export function reconnectAll(list: SavedServer[]): void {
  for (const s of list) {
    void connectTo(
      {
        host: s.host,
        port: s.port,
        username: s.username,
        acceptSelfSigned: s.accept_self_signed,
        account: s.account ? { mode: "device" } : undefined,
      },
      { manual: false, view: false },
    );
  }
  const first = list
    .map((s) => serverId(s.host, s.port))
    .find((id) => get(openServers).includes(id));
  if (first) serverAddress.set(first);
}

/**
 * Write down which servers are open, for the next start.
 *
 * After a connect or a Disconnect the user chose, never when a connection
 * drops: a server that went away is still one they meant to be on. With
 * "remember connection details" and auto-connect both off nothing about where
 * they connect is kept, this list included.
 */
export async function saveOpenServers(): Promise<void> {
  const saved = get(savedServers);
  const servers: SavedServer[] = get(rememberConnection) || get(autoConnect)
    ? get(openServers).flatMap((id) => {
        const d = details.get(id);
        if (!d) return [];
        return [
          {
            name: serverName(id, saved),
            host: d.host,
            port: d.port,
            username: d.asked,
            accept_self_signed: d.acceptSelfSigned,
            account: d.account ?? false,
          },
        ];
      })
    : [];
  try {
    await invoke("save_open_servers", { servers });
  } catch (e) {
    console.warn("Could not save the open servers:", e);
  }
}

// ── Closing ────────────────────────────────────────────────────────────────

/**
 * Forget what a connection held, keeping the server open: everything in a
 * scoped store but one made `kept`, its unread counts, and the call if it was
 * this server's. Its names stay in memory, for a problem report to blank.
 *
 * A channel id or a user id is a slot in one server's run — a reconnect may
 * land on a restarted server where the numbers have been handed out again — so
 * nothing of it is kept for the next connection to inherit.
 */
export function resetServer(server: string): void {
  rememberNames(server);
  clearRosters(server);
  clearSweeps(server);
  dropJoinWaits(server);
  clearNoticing(server);
  clearQuiet(server);
  clearProfiles(server);
  dropEmotes(server);
  dropServer(server);
  // Not scoped, and as much the connection's: what they name gets no answer now, and a later
  // refusal must not bring it back
  lastOp.delete(server);
  forgetAsks(server);
  removalWithCode.delete(server);
  dropPrompts(server);
  if (takeLook(server)) {
    addNotification(
      `${fromServer(server)}the connection ended during a request for your key, so nothing was handed over. If that was not you, someone may be trying codes. If a new device now asks whether you typed the code, say no.`,
      "warning",
      0,
    );
  }
  clearServerUnread(server);
  if (get(voice)?.server === server) voice.set(null);
}

/** Take a server out of the list, and put the next one on screen if it was. `told`: the
 *  caller disconnects it itself. */
function removeServer(server: string, told = false): void {
  const run = reconnectRuns.get(server);
  if (run) {
    run.cancelled = true;
    run.wake?.();
  }
  reconnectRuns.delete(server);
  releaseBrowserMarks(server);
  resetServer(server);
  dropKept(server);
  forgetRings(server);
  openAtDrop.delete(server);
  puttingBack.delete(server);
  relayRuns.delete(server);
  lastHeard.delete(server);
  takeDownLost(server);
  // The bot's token goes with the wizard that holds it. A cut keeps both, for a run to go on
  invoke("import_forget", { server }).catch(() => {});
  // What its sessions kept for a reconnect goes too, ratchets and all: given up on, or refused
  // for good, nothing else wiped it until the app quit (R3 F10).
  if (!told) invoke("disconnect", { server }).catch(() => {});
  details.delete(server);
  // What it sent can no longer be answered: its connection is gone
  pendingInvites.update((list) => list.filter((i) => i.server !== server));
  pendingPokes.update((list) => list.filter((p) => p.server !== server));

  const before = get(openServers);
  const index = before.indexOf(server);
  const after = before.filter((s) => s !== server);
  openServers.set(after);
  if (get(serverAddress) === server) {
    serverAddress.set(after[Math.min(index, after.length - 1)] ?? "");
  }
  saveReloadList();
}

/**
 * Close one server. The others, and voice if it is on another one, stay.
 *
 * Forgotten *before* the backend is told, so nothing the connection says on
 * its way out — a `connection-lost` from the teardown — reaches a handler and
 * starts a reconnect or brings its stores back.
 *
 * `save: false` for a close the user did not choose (the server showed us
 * out), which leaves the open list as it was for the next start.
 */
export async function disconnectServer(
  server: string,
  { save = true }: { save?: boolean } = {},
): Promise<void> {
  removeServer(server, true);
  try {
    await invoke("disconnect", { server });
  } catch (e) {
    addNotification(`Failed to disconnect: ${e}`, "error");
  }
  if (save) await saveOpenServers();
}

// ── Losing one, and getting it back ────────────────────────────────────────

/** Where a reconnect loop is: shown by the overlay in that server's pane. `slow`: about one try
 *  a minute by now. `late`: the call it dropped is not rejoined any more. `elsewhere`: the server
 *  is there, and the account is in use on another device. */
export const reconnectInfo = scoped<{ attempt: number; error: string; slow: boolean; late: boolean; elsewhere: boolean }>(() => ({
  attempt: 0,
  error: "",
  slow: false,
  late: false,
  elsewhere: false,
}));

/** One reconnect loop. */
interface ReconnectRun {
  /** How it is told to stop. */
  cancelled: boolean;
  voiceTaken: boolean;
  /** While it waits: the next try goes now, at most one a second. */
  wake: (() => void) | null;
  /** Woken during a try: the wait after it is skipped. */
  woken: boolean;
  /** When the last try began. */
  tried: number;
  /** A person asked for the next try. The others say that nobody did (`auto`), and the relay
   *  refuses those while the account is in use on another device. */
  byHand: boolean;
}

/** The loop running for each server. */
const reconnectRuns = new Map<string, ReconnectRun>();

/** When each open server last answered a ping: a drop noticed late began then. */
const lastHeard = new Map<string, number>();

/** The `latency-update` handler (events/connection.ts) reports each answer here. */
export function noteAnswer(server: string): void {
  lastHeard.set(server, Date.now());
}

/**
 * Whoever is waiting for the channel list a fresh connection pushes, per
 * server.
 *
 * The list arrives as part of logging in, so it can land either side of
 * `invoke("connect")` resolving — which is why a caller registers the wait
 * *before* connecting rather than after.
 */
const channelListWaiters = new Map<string, Array<(list: ChannelInfo[]) => void>>();

/** The text channel on screen when a connection dropped, by name, for the next list. */
const openAtDrop = new Map<string, string>();

/** What each server's last reconnect set out to put back, and when it connected: a link that dies
 *  again before the relay answered leaves nothing else to know it by. */
const puttingBack = new Map<string, { previous: AtDrop; at: number }>();
// The call is back, or they took voice somewhere: a leave after that is their own
voice.subscribe((seat) => {
  if (seat) for (const on of puttingBack.values()) on.previous = { ...on.previous, voice: null };
});

/**
 * Each connection's relay run (`relay-run`, from `GroupKeys`), kept past `resetServer`: a
 * reconnect compares the run it finds with the one the call dropped on (dive 6 F6).
 */
const relayRuns = new Map<string, string>();

/** The `relay-run` handler (events/connection.ts) reports each connection's run here. */
export function noteRelayRun(server: string, run: string): void {
  relayRuns.set(server, run);
}

/** The run the server's connection said, "" when it said none (a relay below 26). */
export function relayRun(server: string): string {
  return relayRuns.get(server) ?? "";
}
/** The toast each drop put up, which has said its piece once the server is back. */
const lostToasts = new Map<string, number>();

/** Take that toast down: the server is back, given up on, or another line takes its place. */
function takeDownLost(server: string): void {
  const lost = lostToasts.get(server);
  if (lost !== undefined) removeNotification(lost);
  lostToasts.delete(server);
}

/** A connection dropped: said once, and taken down at the reconnect. */
export function sayConnectionLost(server: string, reason: string): void {
  // The relay's goodbye, then the end of its socket: the first says why
  if (lostToasts.has(server)) return;
  // A warning that stays: a server that stops is no error of the app's to report
  lostToasts.set(server, addNotification(`${fromServer(server)}${connectionLostLine(failureOf(reason).text)}`, "warning", 0));
}

/** The direct conversation on screen at the drop, back on screen, unless something else is. One
 *  that nothing was kept of has no row to open. */
function reopenDm(server: string, name: string): void {
  if (get(activeDmUserId.peek(server)) !== null || get(activeTextChannelId.peek(server)) !== null) return;
  const row = get(dmConversations.peek(server)).find((c) => c.username === name);
  if (row) openDm(server, row.user_id, name);
}

/** The account is in use on another device: said in place of the loss, with the way to take it back. */
function sayElsewhere(server: string): void {
  const line = "You are signed in on another device, so this one waits. It comes back when you leave there.";
  takeDownLost(server);
  lostToasts.set(server, addNotification(`${fromServer(server)}${line}`, "info", 0, { label: COME_BACK, run: () => tryNow(server) }));
  void notifyUnfocused(serverName(server, get(savedServers)), line);
}

/** The `channel-list` handler (events/roster.ts) reports every list here. */
export function channelListArrived(server: string, list: ChannelInfo[]): void {
  const open = openAtDrop.get(server);
  if (open !== undefined) {
    openAtDrop.delete(server);
    const [channel] = resolveRejoin([open], list, "text");
    // What a reconnect will not bring back it does not put on screen either
    const hasWayIn = !!channel && (!channel.nsfw || hasNsfwConsent(server)) && (!channel.has_password || channelPassword(server, channel.name) !== null);
    if (hasWayIn) reopenAfterDrop(server, channel);
  }
  const waiting = channelListWaiters.get(server) ?? [];
  channelListWaiters.delete(server);
  for (const waiter of waiting) waiter(list);
}

function nextChannelList(server: string, timeoutMs = 15_000): Promise<ChannelInfo[]> {
  return new Promise((resolve) => {
    const waiter = (list: ChannelInfo[]) => {
      clearTimeout(timer);
      resolve(list);
    };
    // No list, no rejoin: with nothing to resolve names against, the honest
    // answer is to leave the user where the server put them and let them
    // click. Guessing from a list we held before the drop is the bug.
    const timer = setTimeout(() => {
      const left = (channelListWaiters.get(server) ?? []).filter((w) => w !== waiter);
      if (left.length > 0) channelListWaiters.set(server, left);
      else channelListWaiters.delete(server);
      resolve([]);
    }, timeoutMs);
    channelListWaiters.set(server, [...(channelListWaiters.get(server) ?? []), waiter]);
  });
}

/**
 * Keep trying to get a lost server back: quickly for five minutes, then about once a minute, and
 * at once when the network or the window comes back or somebody presses "Try now". It ends with
 * Cancel, or with an answer no further try changes. The server stays in the list the whole time,
 * and its pane says so.
 */
export async function startReconnect(server: string, previous: AtDrop, initialError = ""): Promise<void> {
  const d = details.get(server);
  if (!d || reconnectRuns.has(server)) return;
  // A link that went on answering for longer than that had answered the joins too
  const before = puttingBack.get(server);
  if (before && (lastHeard.get(server) ?? 0) - before.at <= REJOIN_MS) previous = addUnfinished(previous, before.previous);
  puttingBack.delete(server);
  if (previous.open) openAtDrop.set(server, previous.open);
  reconnectInfo.of(server).set({ attempt: 0, error: failureOf(initialError).text, slow: false, late: false, elsewhere: false });
  const run: ReconnectRun = { cancelled: false, voiceTaken: false, wake: null, woken: false, tried: 0, byHand: false };
  reconnectRuns.set(server, run);
  // Voice taken anywhere while this runs — even if left again since — means
  // the user has moved on from the call this server dropped: no rejoin then.
  // `voice === null` at the end cannot tell that from "never moved".
  const unwatch = voice.subscribe((v) => {
    if (v) run.voiceTaken = true;
  });
  const wake = () => wakeRun(run);
  globalThis.window?.addEventListener("online", wake);
  // The first word is how things stand, no change
  let wasShown = true;
  const unshown = pageShown.subscribe((shown) => {
    if (shown && !wasShown) wake();
    wasShown = shown;
  });
  try {
    await reconnectLoop(server, previous, d, run);
  } finally {
    unwatch();
    unshown();
    globalThis.window?.removeEventListener("online", wake);
  }
}

/** The overlay's "Try now" and "Come back here": the next try goes now, and a person asked for it. */
export function tryNow(server: string): void {
  const run = reconnectRuns.get(server);
  if (!run) return;
  run.byHand = true;
  wakeRun(run);
}

const COME_BACK = "Come back here";

/**
 * The button for a server that showed us out because the account signed in on another device, read
 * while it is still open: a reconnect like any other, begun by hand. None for a guest.
 */
export function comeBack(server: string, previous: AtDrop): ToastAction | undefined {
  const d = details.get(server);
  if (!d?.account) return undefined;
  const since = Date.now();
  const drafts = draftsOf(server);
  return {
    label: COME_BACK,
    run: () => {
      if (!get(openServers).includes(server)) {
        details.set(server, d);
        openServers.update((all) => [...all, server]);
        saveReloadList();
        void saveOpenServers();
        for (const [key, words] of drafts) giveBackDraft(server, key, words);
        void startReconnect(server, { ...previous, since });
      }
      serverAddress.set(server);
      tryNow(server);
    },
  };
}

function wakeRun(run: ReconnectRun): void {
  if (run.wake) run.wake();
  else run.woken = true;
}

/** Waits `ms`, or less when woken; says whether it was. */
function pause(run: ReconnectRun, ms: number): Promise<boolean> {
  return new Promise((resolve) => {
    const end = (woken: boolean) => {
      run.wake = null;
      resolve(woken);
    };
    const timer = setTimeout(end, ms, false);
    run.wake = () => {
      run.wake = null;
      clearTimeout(timer);
      setTimeout(end, Math.max(0, run.tried + 1000 - Date.now()), true);
    };
    if (run.woken) run.wake();
    run.woken = false;
  });
}

/**
 * Whether what a server answered ends the tries, since no further one changes it: it leaves the
 * list, and the connect dialog opens on it with the reason and what can be done.
 */
function stopsFor(server: string, e: unknown): boolean {
  const d = details.get(server);
  const { code, text, raw } = failureOf(e);
  if (!d || (code !== "version" && !isFinalRefusal(code, d.account === true))) return false;
  // The dialog's panel says which side has to update; a relay before 1.0 sends only the text
  if (get(updateNeeded)?.server !== server) addNotification(`${fromServer(server)}${text}`, "error");
  void notifyUnfocused(serverName(server, get(savedServers)), text);
  removeServer(server);
  askAgain({ host: d.host, port: d.port, name: d.username, account: d.account === true, acceptSelfSigned: d.acceptSelfSigned, error: raw });
  return true;
}

/**
 * Back into the room they were in, in the list the new connection pushed, or the reason it is not
 * by itself. "" when the join went out: the relay says so itself if it refuses that.
 */
async function rejoinRoom(server: string, was: RoomAtDrop, list: ChannelInfo[]): Promise<string> {
  const [room] = resolveRejoin([was.name], list, "voice");
  if (list.length === 0) return "the server did not send its channels in time.";
  if (!room) {
    const ended = was.made && relayRun(server) !== was.run;
    return ended ? "it is gone. A server restart ends the rooms people make." : "it is not there any more.";
  }
  // A room that turned 18+ meanwhile waits for the user's own yes.
  if (room.nsfw && !hasNsfwConsent(server)) return "it is marked 18+ now. Join it yourself if you like.";
  // With the password, where this session knows one: a password room
  // is exactly the room a reconnect must not silently drop you out
  // of, and the text rejoin below has always carried it.
  const password = room.has_password ? channelPassword(server, room.name) : null;
  if (room.has_password && password === null) return "it asks for a password this app does not know. Join it yourself.";
  // Only the same room, not any room of that name: a relay restart frees the names of
  // the rooms people made, for anybody to take (dive 6 F6, rejoin-rules.ts)
  if (!rejoinsVoice(was, room, relayRun(server), password !== null)) {
    return "it may not be the room you were in (a server restart ends the rooms people make, and frees their names). Join it yourself if it is.";
  }
  try {
    await invoke("join_channel", { server, channelId: room.channel_id, password });
    return "";
  } catch (e) {
    return failureOf(e).text;
  }
}

async function reconnectLoop(server: string, previous: AtDrop, d: OpenDetails, run: ReconnectRun): Promise<void> {
  const info = reconnectInfo.of(server);
  connectionState.of(server).set("reconnecting");

  // From the last answer, not from the news of the drop: a computer opened in the morning hears
  // only then of a connection that ended in the evening
  const lostAt = previous.since ?? lastHeard.get(server) ?? Date.now();
  const outage = () => Date.now() - lostAt;
  // When the quick tries began
  let quickFrom = Date.now();
  // Over five minutes: what only a short cut keeps is gone, and it was said
  let forgotten = false;
  let said = false;
  // An answer was that the account is in use on another device: its person took the call along, so
  // none opens a microphone here unless they ask, and the tries stay slow. When it last was, and
  // whether that line stands
  let movedOn = false;
  let refusedAt = 0;
  let saidElsewhere = false;
  const nameAtDrop = d.username;
  // How many were online as it dropped: on a big relay the first try waits its turn. The
  // caller reads it before it drops the server's stores (dive 6 F5)
  const online =
    previous.online ?? get(channels.peek(server)).find((c) => c.channel_id === 0)?.user_count ?? 0;

  for (let attempt = 1; !run.cancelled; attempt++) {
    const waitFrom = Date.now();
    const trying = movedOn ? SHORT_OUTAGE_MS : waitFrom - quickFrom;
    const delay = nextTry(attempt, trying, Math.random, online);
    info.update((i) => ({ ...i, attempt, slow: trying >= SHORT_OUTAGE_MS, late: movedOn || !rejoinsCall(outage()) }));

    // Wait before retrying
    const woken = await pause(run, delay);
    if (run.cancelled) return;
    if (woken || slept(delay, Date.now() - waitFrom)) {
      quickFrom = Date.now();
      attempt = 1;
    }
    run.tried = Date.now();
    const byHand = run.byHand;
    run.byHand = false;

    if (!forgotten && !rejoinsCall(outage())) {
      forgotten = true;
      // The move from Discord waits out a short cut only, and the bot's token with it
      dropShortKept(server);
      invoke("import_forget", { server }).catch(() => {});
    }

    // Clean up stale connection state. Not a person leaving: what its sessions
    // were goes on to the connection this makes.
    try {
      await invoke("disconnect", { server, keepSessions: outage() < SESSIONS_KEPT_MS });
    } catch {
      // Ignore — may already be cleaned up
    }
    // Cancelled while that was on its way: a connect now could replace the
    // connection of a user who has just opened this server again by hand
    if (run.cancelled) return;

    try {
      // Registered before connecting: the server sends the channel list while
      // logging us in, so it can be here before `connect` has resolved.
      const listArrived = nextChannelList(server);
      // The run is this connection's to say: one from before must not pass for it (F6)
      relayRuns.delete(server);
      loadGuestBlocks(server);
      const id = await invoke<number>("connect", {
        address: server,
        username: d.username,
        acceptInvalidCerts: d.acceptSelfSigned,
        // An account comes back with this device's key; there is no password to ask for here.
        // `auto`: nobody asked for this one. A relay before 1.18.0-rc.8 does not look at it
        account: d.account ? { kind: "device", ...(byHand ? {} : { auto: true }) } : null,
      });
      if (run.cancelled) {
        // Cancelled while this attempt was in flight — don't adopt its result,
        // unless the server has been opened again since, which is now its own
        if (!get(openServers).includes(server)) invoke("disconnect", { server }).catch(() => {});
        return;
      }
      reconnectRuns.delete(server);
      userId.of(server).set(id);
      username.of(server).set(d.username);
      acceptSelfSigned.of(server).set(d.acceptSelfSigned);
      connectionState.of(server).set("connected");
      // Read here: the first try after a long sleep may be the one that works
      const late = !rejoinsCall(outage()) || (movedOn && !byHand);
      info.set({ attempt: 0, error: "", slow: false, late: false, elsewhere: false });
      noteAnswer(server);
      const was = previous.voice;
      const back = { previous: { ...previous, voice: late || run.voiceTaken ? null : was, since: lostAt }, at: Date.now() };
      puttingBack.set(server, back);
      claimLegacyKeys(server);
      if (previous.dm) reopenDm(server, previous.dm);
      takeDownLost(server);
      // After a long cut the call is gone, and the camera and the share with it
      const left = !was || run.voiceTaken ? "" : late ? `. You were in ${was.name}: join it again if you like` : (previous.off ?? "");
      // What is not got back stays on screen: the phone may be in a pocket, a presenter in another window
      addNotification(`${fromServer(server)}Reconnected to server${left}`, "info", left ? 0 : undefined);
      if (left) void notifyUnfocused(serverName(server, get(savedServers)), `Reconnected${left}`);
      if (d.username !== nameAtDrop) {
        addNotification(`${fromServer(server)}${nameAtDrop} is taken there — you are ${d.username}`, "info");
      }

      // Where to go back to is decided against the list *this* connection
      // pushed, by name and by kind — see rejoin-rules.ts. Resolving a
      // remembered name against the ids we held before the drop is how a
      // reconnect ends up walking somebody into a voice channel.
      const list = await listArrived;
      // Closed since, or cut again: the next connection puts it all back
      if (puttingBack.get(server) !== back) return;

      // The room they were standing in — unless voice has gone somewhere
      // else in the meantime. They took it there themselves, and pulling it
      // back here would end that call. And not after a long outage: nobody
      // expects a microphone to open then.
      if (was && !late && !run.voiceTaken) {
        const why = await rejoinRoom(server, was, list);
        if (why) {
          back.previous = { ...back.previous, voice: null };
          const line = `You are not back in ${was.name}: ${why}`;
          addNotification(`${fromServer(server)}${line}`, "warning", 0);
          void notifyUnfocused(serverName(server, get(savedServers)), line);
        }
      }
      // ...and the text channels that were open. An auto-join one comes back
      // on its own with the channel list; this is for the ones joined by
      // hand, which nothing else would bring back.
      for (const ch of resolveRejoin(previous.text, list, "text")) {
        // An `auto_join` one without a password is the effect's to re-join
        // (channel-ui.ts autoJoinTextChannels), which fires on the channel
        // list this connection just pushed. Asking for it here as well spends
        // two of the server's join tokens on one channel, and a connect that
        // runs out of them is a text channel that silently never opens. A
        // password one the effect skips, so it stays ours.
        if (ch.auto_join && !ch.has_password) continue;
        if (ch.nsfw && !hasNsfwConsent(server)) continue;
        // A password one comes back too, when this session knows the password
        const password = ch.has_password ? channelPassword(server, ch.name) : null;
        if (ch.has_password && password === null) continue;
        invoke("join_channel", { server, channelId: ch.channel_id, password }).catch(() => {
          // Gone with the server restart — the user can join it again
        });
      }
      return;
    } catch (e) {
      if (run.cancelled) return;
      if (stopsFor(server, e)) return;
      const { code, text } = failureOf(e);
      const elsewhere = code === "signed_in_elsewhere";
      info.update((i) => ({ ...i, elsewhere }));
      if (elsewhere) {
        movedOn = true;
        refusedAt = Date.now();
        // The words are the overlay's own
        info.update((i) => ({ ...i, error: "", late: true }));
        if (!saidElsewhere) sayElsewhere(server);
        saidElsewhere = true;
      } else if (code === "name_taken") {
        info.update((i) => ({ ...i, error: "The server still holds your name. Waiting for it…" }));
        // Our own dropped session is gone by now, so it is somebody else's
        if (!d.account && !rejoinsCall(outage())) d.username = withTag(splitName(d.username).name, "");
      } else {
        info.update((i) => ({ ...i, error: text }));
      }
      // A refusal is an answer: the five minutes count from the last one
      if (!said && !rejoinsCall(Date.now() - Math.max(lostAt, refusedAt))) {
        said = true;
        saidElsewhere = false;
        const line = "No connection for 5 minutes. VoIPC keeps trying.";
        takeDownLost(server);
        lostToasts.set(server, addNotification(`${fromServer(server)}${line}`, "warning", 0));
        void notifyUnfocused(serverName(server, get(savedServers)), line);
      }
    }
  }
}

/** The overlay's Cancel: give up on that server, as a Disconnect would. */
export function cancelReconnect(server: string): void {
  void disconnectServer(server);
}
