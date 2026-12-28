// Account commands: sign-in, devices, providers, the vault (client/src-tauri/src/account.rs).
// Each entry mirrors the Tauri command of the same name.

import { openProviderPage } from "../provider-page";
import * as session from "../session";
import { askRelay, disconnect } from "../connecting";
import { forgetKept, forgetCursorsOf, forgetMirrorOf } from "../kept";
import { allSessions, sessionFor, sessionOrSigningIn } from "../sessions";
import { forgetDevice, listDevices } from "../devices";
import { forgetMirror, mirrorKey } from "../gk-mirror";
import { wasm } from "../wasm";
import { forgetRelayId, type ProviderAnswer } from "../account";
import { toHex } from "../../../lib/hex";
import { bool, fail, messageId, need, refs, str, u32 } from "./args";
import type { Args, Handler } from "./args";

/** An account command's connection and its account (account.rs `signed_in`). */
function needAccount(server: unknown): { s: session.Session; account: NonNullable<session.Session["account"]> } {
  const s = sessionFor(str(server, "server")) ?? fail("Not connected to that server");
  return { s, account: s.account ?? fail("Not signed in to an account on that server") };
}

/** `fail` for a release: it knows no fixture, and says where the importer is. */
function importer(cmd: string, args: Args): Promise<unknown> {
  return __SELFTEST__
    ? import("../import-selftest").then((m) => m.answer(cmd, args, need(args.server)))
    : fail("Reading a Discord server runs in the desktop app.");
}

export const accountsCommands: Record<string, Handler> = {
  // Asked mid-sign-in, before the session is listed.
  account_totp: ({ server, code, recovery }) => {
    const s = sessionOrSigningIn(str(server, "server"));
    if (!s?.account) fail("No sign-in is waiting for a code.");
    s.account.answerTotp(str(code, "code"), recovery === true);
  },
  account_cancel: ({ server }) => {
    sessionOrSigningIn(str(server, "server"))?.account?.cancel();
  },
  account_provider_ask: ({ address, ask }) => {
    const a = ask as Record<string, unknown>;
    const question =
      a.kind === "providers" ? "providers"
      : a.kind === "open" ? { open: a.provider }
      : { status: a.ticket };
    return askRelay(str(address, "address"), question);
  },
  account_open_page: ({ url }) => {
    const page = str(url, "url");
    openProviderPage(page, (u) => wasm().providerPageOk(u), (u) => window.open(u, "_blank", "noopener"));
  },
  account_provider_answer: ({ server, answer }) => {
    const s = sessionOrSigningIn(str(server, "server"));
    if (!s?.account) fail("No sign-in is waiting for that.");
    s.account.answerProvider(answer as ProviderAnswer);
  },
  account_pair_look: ({ server, pair }) => {
    const { s, account } = needAccount(server);
    account.pairLook(s, pair as number);
  },
  account_pair_answer: ({ server, pair, code }) => {
    const { s, account } = needAccount(server);
    account.pairAnswer(s, pair as number, str(code, "code"));
  },
  account_pair_decline: ({ server, pair }) => {
    const { s, account } = needAccount(server);
    account.pairDecline(s, pair as number);
  },
  account_provider_start: ({ server, provider, link, password, totp, recovery }) => {
    const { s, account } = needAccount(server);
    const opt = (v: unknown, name: string) => (v == null ? null : str(v, name));
    return account.providerStart(s, str(provider, "provider"), link === true, str(password, "password"), opt(totp, "totp"), opt(recovery, "recovery"));
  },
  account_provider_unlink: ({ server, provider, password, totp, recovery }) => {
    const { s, account } = needAccount(server);
    const opt = (v: unknown, name: string) => (v == null ? null : str(v, name));
    return account.providerUnlink(s, str(provider, "provider"), str(password, "password"), opt(totp, "totp"), opt(recovery, "recovery"));
  },
  account_request: ({ server, request }) => needAccount(server).s.sendControl({ Account: request }),
  // Reading a Discord server is the desktop app's (import.rs): a page would hand the bot's
  // token to whatever served it. A test build answers from a fixture, so that the wizard's
  // own screens get clicked. In a release the import below is gone with its branch.
  import_open: (a) => importer("import_open", a),
  import_look: (a) => importer("import_look", a),
  import_plan: (a) => importer("import_plan", a),
  import_run: (a) => importer("import_run", a),
  import_stop: (a) => importer("import_stop", a),
  import_forget: (a) => importer("import_forget", a),
  import_move_post: (a) => importer("import_move_post", a),
  account_password_change: ({ server, old, new: next, totp, recovery }) => {
    const { s, account } = needAccount(server);
    const opt = (v: unknown, name: string) => (v == null ? null : str(v, name));
    return account.passwordChange(s, str(old, "old"), str(next, "new"), opt(totp, "totp"), opt(recovery, "recovery"));
  },
  // updater.rs `third_party_notices`: the bundle carries it beside index.html
  third_party_notices: async () => {
    try {
      const r = await fetch("/THIRD-PARTY-NOTICES.txt");
      // A server that answers every path with the page is no notices file
      if (!r.ok || (r.headers.get("content-type") ?? "").includes("html")) return null;
      const text = await r.text();
      return text.trim() ? text : null;
    } catch {
      return null;
    }
  },
  account_totp_enable: ({ server, sealed, code, password }) => {
    const { s, account } = needAccount(server);
    return account.totpEnable(s, str(sealed, "sealed"), str(code, "code"), str(password, "password"));
  },
  account_recovery_key_new: ({ server, password, totp, recovery }) => {
    const { s, account } = needAccount(server);
    const opt = (v: unknown, name: string) => (v == null ? null : str(v, name));
    return account.recoveryKeyNew(s, str(password, "password"), opt(totp, "totp"), opt(recovery, "recovery"));
  },
  forget_relay_id: ({ server }) => forgetRelayId(str(server, "server")),
  account_devices: async () =>
    (await listDevices()).map((d) => ({
      server: d.server,
      name: d.name,
      relay_id: toHex(d.relay_id),
    })),
  forget_device: async ({ server, name }) => {
    const at = str(server, "server");
    const who = str(name, "name");
    forgetKept(at);
    // The group key's counters kept for the account go with it, as its read cursors do: the
    // row the record names, and the row of a connection signed in as it now (a password
    // sign-in has no record), which writes there no more, so the row stays gone
    const live = forgetMirrorOf(at, who);
    const known = await forgetDevice(at, who, forgetCursorsOf(at, who));
    for (const key of new Set([live, known && mirrorKey(known.relay_id, known.name)])) {
      if (key) await forgetMirror(key);
    }
  },
  send_kept_dm: ({ server, account, content, ttlSecs, replyTo, thread, file, fwd, event, messageId: id }) =>
    need(server).messaging.sendKeptDm(
      str(account, "account"),
      str(content, "content"),
      ttlSecs == null ? undefined : u32(ttlSecs, "ttlSecs"),
      refs(replyTo, thread, file, fwd, event),
      messageId(id),
    ),
  account_enter: ({ server, conv }) => {
    const { s, account } = needAccount(server);
    account.enter(s, str(conv, "conv"));
  },
  account_read_now: ({ server, conv }) => {
    const { s, account } = needAccount(server);
    account.readNow(s, str(conv, "conv"));
  },
  account_purge: ({ server, conv }) => {
    const { s, account } = needAccount(server);
    account.purge(s, conv == null ? null : str(conv, "conv"));
  },
  account_delete: ({ server, password, totp, recovery }) => {
    const { s, account } = needAccount(server);
    const opt = (v: unknown, name: string) => (v == null ? null : str(v, name));
    return account.deleteAccount(s, str(password, "password"), opt(totp, "totp"), opt(recovery, "recovery"));
  },
  account_leave: ({ server, conv }) => {
    const { s, account } = needAccount(server);
    account.leave(s, str(conv, "conv"), true);
  },
  account_set_prefs: ({ server, prefs }) => {
    const { s, account } = needAccount(server);
    const p = prefs as Record<string, unknown>;
    account.setPrefs(s, bool(p?.cloud, "cloud"), bool(p?.asked, "asked"));
  },
  account_block: ({ server, key, label, on }) => {
    const { s, account } = needAccount(server);
    account.setBlocked(s, str(key, "key"), str(label, "label"), bool(on, "on"));
  },
  safety_number: ({ server, userId }) => need(server).e2e.safetyNumber(u32(userId, "userId")),
  qr_svg: ({ text }) => {
    const t = str(text, "text");
    if (!t.startsWith("otpauth://") || t.length > 512) fail("not an authenticator link");
    return wasm().qrSvg(t) ?? fail("could not draw the code");
  },
  // A reconnect clearing the way, not a person leaving: what it kept is for what comes next.
  disconnect: ({ server, keepSessions }) => disconnect(str(server, "server"), keepSessions === true),
  // A page load starts with no sessions anyway; this is here for the desktop
  // backend's sake, where a reloaded page can find connections still open.
  disconnect_all: async () => {
    await Promise.all(allSessions().map((s) => s.end(true)));
  },
  ping: ({ server }) => need(server).sendControl({ Ping: { timestamp: Date.now() } }),
  get_platform: () => "web",
};
