// Keeping the chat on this device: the archive write a debounce after each change (flushed on
// quit), and in a browser the marks of what an account cleared.

import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { pruneConversations, toArchived } from "../chat-rules.js";
import { browserMarksKey } from "../dm-rules.js";
import { serverKey } from "./connection.js";
import { historyPrefix } from "./history-scope.js";
import { isWeb } from "./platform.js";
import { chatHistoryDisabled, maxConversations } from "./settings.js";
import type { ChatMessage } from "../types.js";
import { channelMessages, clearedBefore, dmMessages, chatUnlocked } from "./chat-state.js";

// ---------------------------------------------------------------------------
// Debounced save to Tauri backend
// ---------------------------------------------------------------------------

let saveTimeout: ReturnType<typeof setTimeout> | null = null;
/** When the save now waiting was first asked for. */
let saveAskedAt = 0;
/**
 * Debounced, but not for ever: a channel with a message every two seconds
 * restarted the wait with each one and was never saved until it went quiet.
 */
const SAVE_MAX_WAIT_MS = 10_000;
/** Past this much, the whole archive through IPC, sealed and on flash each few seconds would
 *  be the app's largest cost: it goes this often, and at quit. A crash loses what a log or a
 *  hand-off can bring back. */
const LARGE_ARCHIVE_BYTES = 5_000_000;
const LARGE_SAVE_EVERY_MS = 5 * 60_000;
let lastSaveBytes = 0;
let lastSaveAt = 0;
/** The last read of a stored log filed here (`log-read-upto`, desktop). Its posts came as
 *  events before it, so a save that takes the stores after it holds them: the backend puts
 *  that read's cursors on disk only with such a save, never ahead of the posts. */
let readUpto = 0;

/** A read of a stored log was filed. Its cursors reach disk with the next save. */
export function noteReadUpto(gen: number): void {
  if (!Number.isSafeInteger(gen) || gen <= readUpto) return;
  readUpto = gen;
  // History off keeps no posts to wait for: the cursors go as they are
  if (get(chatHistoryDisabled)) {
    if (get(chatUnlocked)) void invoke("log_read_saved", { upto: gen }).catch(() => {});
    return;
  }
  scheduleSave();
}

export function scheduleSave() {
  if (saveTimeout) {
    // Long enough waiting: let the one already set go off
    if (Date.now() - saveAskedAt >= SAVE_MAX_WAIT_MS || lastSaveBytes > LARGE_ARCHIVE_BYTES) return;
    clearTimeout(saveTimeout);
  } else {
    saveAskedAt = Date.now();
  }
  const wait = lastSaveBytes > LARGE_ARCHIVE_BYTES ? Math.max(2000, lastSaveAt + LARGE_SAVE_EVERY_MS - Date.now()) : 2000;
  saveTimeout = setTimeout(() => void saveNow(), wait);
}

/**
 * Save now whatever is waiting for the debounce. The app calls it before it
 * quits, and the page before it unloads: the backend writes the archive on
 * exit, but only what it has been handed (H4-09).
 */
export async function flushChatSave(): Promise<void> {
  if (!saveTimeout) return;
  clearTimeout(saveTimeout);
  await saveNow();
}

async function saveNow() {
  saveTimeout = null;

  // Each conversation is capped, but their number is not: every channel of
  // every server ever connected to, and one per person ever messaged. Pruned
  // here because this is the moment the whole map is walked anyway — and to
  // whatever the user set, including not at all, because what this drops is
  // somebody's oldest conversations off their own disk.
  const limit = get(maxConversations);
  const chMap = pruneConversations(get(channelMessages), limit);
  if (chMap !== get(channelMessages)) channelMessages.set(chMap);
  const dmMap = pruneConversations(get(dmMessages), limit);
  if (dmMap !== get(dmMessages)) dmMessages.set(dmMap);

  saveBrowserMarks();

  // Nothing keeps it: history off, the archive still locked, or the browser.
  // The pruning above still bounds memory; the copy of every conversation
  // over IPC that the backend throws away does not happen (H5-06).
  if (get(chatHistoryDisabled) || !get(chatUnlocked)) return;

  // Taken with the stores, below: what was filed by then is in them
  const upto = readUpto;
  // Convert Maps to plain objects for serde
  const channelObj: Record<string, ChatMessage[]> = {};
  chMap.forEach((msgs, name) => {
    channelObj[name] = msgs.map(toArchived);
  });
  const dmObj: Record<string, ChatMessage[]> = {};
  dmMap.forEach((msgs, key) => {
    dmObj[key] = msgs.map(toArchived);
  });

  const clearedObj: Record<string, number> = {};
  get(clearedBefore).forEach((at, key) => {
    clearedObj[key] = at;
  });

  // Each row's text, near enough: this runs no serializer of its own
  lastSaveBytes = 0;
  for (const msgs of chMap.values()) for (const m of msgs) lastSaveBytes += m.content.length + 100;
  lastSaveAt = Date.now();

  try {
    await invoke("save_chat_messages", {
      channelMessages: channelObj,
      dmMessages: dmObj,
      cleared: clearedObj,
      readUpto: upto,
    });
  } catch (e) {
    console.error("Failed to save chat history:", e);
  }
}

// ---------------------------------------------------------------------------
// What an account cleared, in the browser
// ---------------------------------------------------------------------------

/** Whose marks each server's are, while signed in there. */
const markOwners = new Map<string, string>();

/**
 * The browser keeps no chat, so the server's copies come back with every
 * reload. What this account cleared, closed or saw purged must not, and the
 * desktop's archive is where that lives otherwise. Guests keep nothing.
 * Merged: the map holds every server's marks.
 */
export function loadBrowserMarks(server: string, accountName: string): void {
  if (!isWeb) return;
  const key = browserMarksKey(server, accountName);
  markOwners.set(server, key);
  let stored: unknown;
  try {
    stored = JSON.parse(localStorage.getItem(key) ?? "{}");
  } catch {
    return;
  }
  if (!stored || typeof stored !== "object") return;
  // Kept per account already; saved before 1.12 under the server's bare key
  const [bare, mine] = [`${serverKey(server)}/`, historyPrefix(server)];
  clearedBefore.update((marks) => {
    const next = new Map(marks);
    for (const [saved, at] of Object.entries(stored)) {
      const mark = saved.startsWith(bare) && mine !== bare ? mine + saved.slice(bare.length) : saved;
      if (typeof at === "number" && at > (next.get(mark) ?? 0)) next.set(mark, at);
    }
    return next;
  });
}

/**
 * This account's marks stop being saved: the server was closed (saved first,
 * since the account is gone before the debounced save runs). A tab another
 * device took over must not write over what that one saves.
 */
export function releaseBrowserMarks(server: string): void {
  saveBrowserMarks();
  markOwners.delete(server);
}

/** The account was forgotten or deleted here (forget-account.ts): what it cleared is not saved
 *  any more, so a later save does not write back what goes with it. */
export function forgetBrowserMarks(server: string, accountName: string): void {
  const key = browserMarksKey(server, accountName);
  for (const [at, owner] of markOwners) if (owner === key) markOwners.delete(at);
}

function saveBrowserMarks(): void {
  for (const [server, key] of markOwners) {
    const prefix = historyPrefix(server);
    const own = [...get(clearedBefore)].filter(([mark]) => mark.startsWith(prefix));
    try {
      localStorage.setItem(key, JSON.stringify(Object.fromEntries(own)));
    } catch {
      // Storage off: it is asked again at the next save
    }
  }
}
