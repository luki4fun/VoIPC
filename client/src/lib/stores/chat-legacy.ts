// Chat history from before per-server keys (1.12): whose it is, adopting it, claiming it.

import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { joinHistories } from "../chat-rules.js";
import { account, accountHex } from "./account.js";
import { serverKey } from "./connection.js";
import { isWeb } from "./platform.js";
import { uiPrefs, updateUiPrefs } from "./ui-prefs.js";
import type { ChatMessage } from "../types.js";
import { seedArchivedDms } from "./chat.js";
import { channelMessages, clearedBefore, dmMessages, chatUnlocked } from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";

/** The shape of a scoped key, a guest's or an account's. A channel name may itself contain a
 *  slash. */
const SCOPED_KEY = /^[^/]+:\d+(?:~[0-9a-f]{32})?\//;

/**
 * The server legacy history is filed under: the first one this run connected
 * to. Set once — with several servers open, "the server we are on" is no
 * longer one answer, and an archive must not be split between them.
 */
let legacyOwner: string | null = null;

/**
 * Take history stored under a bare channel name — everything written before
 * 0.9, when there was one bucket per name and no server in the key — as
 * belonging to the first server this run connected to.
 *
 * A single-server user keeps everything. Somebody who used two servers keeps it
 * on whichever they connect to first, which is the best an unlabelled archive
 * allows; the alternative is throwing it away.
 *
 * Idempotent, and runs at both moments a legacy key can appear: connecting
 * (the archive was already open) and unlocking (we were already connected).
 */
export function adoptLegacyKeys(): void {
  const owner = serverKey(legacyOwner ?? "");
  if (!owner) return;
  let moved = 0;
  channelMessages.update((map) => {
    for (const [key, msgs] of [...map]) {
      if (SCOPED_KEY.test(key)) continue;
      const scopedKey = `${owner}/${key}`;
      if (!map.has(scopedKey)) map.set(scopedKey, msgs);
      map.delete(key);
      moved++;
    }
    return moved > 0 ? new Map(map) : map;
  });
  if (moved > 0) scheduleSave();
}

/**
 * A server finished connecting — the first of the two moments a bare key can
 * be sitting there. Only once the connection is up, never at the attempt:
 * history must not be filed under a server we never reached.
 */
export function claimLegacyKeys(server: string): void {
  if (legacyOwner === null) legacyOwner = server;
  adoptLegacyKeys();
  seedArchivedDms(server);
  void decideLegacyHistory(server, signedInAs(server));
}

// ---------------------------------------------------------------------------
// Whose history from before 1.12 is (history-scope.ts)
// ---------------------------------------------------------------------------

/**
 * History from before 1.12 says nobody's: it was a server's, filed as a guest's is now. On
 * this device's first 1.12 connection to a server with the archive open, it goes to the account
 * the device remembers there, if that is the one that signed in, and stays a guest's
 * otherwise; either way once (`history_split`). Each later guest's history is a guest's.
 */
export async function decideLegacyHistory(server: string, who: { name: string; hex: string } | null): Promise<void> {
  const key = serverKey(server);
  if (!key || get(uiPrefs).history_split.includes(key)) return;
  const split = () =>
    updateUiPrefs((p) => {
      if (!p.history_split.includes(key)) p.history_split.push(key);
    });
  // The browser keeps no history, and its marks are each account's already
  if (isWeb) return split();
  // The archive is shut: nothing to give yet, decided when it opens (`populateFromArchive`)
  if (!get(chatUnlocked)) return;
  let remembered: string[] = [];
  if (who) {
    try {
      const devices = await invoke<{ server: string; name: string }[]>("account_devices");
      remembered = devices.filter((d) => d.server === server).map((d) => d.name);
    } catch {
      return;
    }
  }
  if (get(uiPrefs).history_split.includes(key)) return;
  split();
  if (who && remembered.length === 1 && remembered[0] === who.name) adoptGuestHistory(server, who.hex);
}

/** The account signed in on `server` now, for `decideLegacyHistory`. */
export function signedInAs(server: string): { name: string; hex: string } | null {
  const a = get(account.peek(server));
  return a ? { name: a.name, hex: accountHex(a.info.id) } : null;
}

/**
 * A server's guest history becomes `account`'s: messages, deletion marks and a log's names
 * (`clearedBefore`), where they read and whom they named. Joined with what the account has
 * there already, which a sign-in may have filed before this ran.
 */
export function adoptGuestHistory(server: string, account: string): void {
  const sk = serverKey(server);
  if (!sk || !/^[0-9a-f]{32}$/.test(account)) return;
  const [from, to] = [`${sk}/`, `${sk}~${account}/`];
  let moved = 0;
  const move = (map: Map<string, ChatMessage[]>) => {
    let next = map;
    for (const [key, list] of map) {
      if (!key.startsWith(from)) continue;
      if (next === map) next = new Map(map);
      const target = to + key.slice(from.length);
      const there = next.get(target);
      next.set(target, there ? joinHistories(there, list) : list);
      next.delete(key);
      moved++;
    }
    return next;
  };
  channelMessages.update(move);
  dmMessages.update(move);
  clearedBefore.update((marks) => {
    let next = marks;
    for (const [key, at] of marks) {
      if (!key.startsWith(from)) continue;
      if (next === marks) next = new Map(marks);
      const target = to + key.slice(from.length);
      next.set(target, Math.max(at, next.get(target) ?? 0));
      next.delete(key);
      moved++;
    }
    return next;
  });
  updateUiPrefs((p) => {
    const ak = `${sk}~${account}`;
    if (p.read_marks[sk]) {
      const mine = { ...p.read_marks[ak] };
      for (const [name, at] of Object.entries(p.read_marks[sk])) mine[name] = Math.max(at, mine[name] ?? 0);
      p.read_marks[ak] = mine;
      delete p.read_marks[sk];
    }
    if (p.readers_named[sk]) {
      const mine = { ...p.readers_named[ak] };
      for (const [name, ids] of Object.entries(p.readers_named[sk])) mine[name] = [...new Set([...(mine[name] ?? []), ...ids])];
      p.readers_named[ak] = mine;
      delete p.readers_named[sk];
    }
  });
  if (moved > 0) {
    seedArchivedDms(server);
    scheduleSave();
  }
}
