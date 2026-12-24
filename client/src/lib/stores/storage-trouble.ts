// What this device cannot keep (chat history, settings), said in a toast that stays until it works
// again. The backends report it (`storage_trouble.rs`, and the browser's `config.ts`).

import type { Event } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { addNotification, removeNotification } from "./notifications.js";

/** Each a reason for people, or null where all is well (`storage_trouble.rs`). */
export interface StorageTrouble {
  history: string | null;
  settings: string | null;
  /** Settings that could not be read were replaced by new ones: where the old ones are. */
  replaced: string | null;
}

const LINES: Record<keyof StorageTrouble, (said: string) => string> = {
  history: (why) => `Your chat history is not being saved: ${why}. Until it is, new messages are gone when VoIPC closes.`,
  settings: (why) => `Your settings are not being saved: ${why}. Until they are, changes are gone when VoIPC closes.`,
  replaced: (path) => `Your settings could not be read, so VoIPC started with new ones. The old ones are kept as ${path}`,
};

/** What was said last of each, and its toast. */
const told: Partial<Record<keyof StorageTrouble, { said: string; toast: number }>> = {};

export function noteStorageTrouble(now: StorageTrouble): void {
  for (const what of Object.keys(LINES) as (keyof StorageTrouble)[]) {
    const said = now[what];
    if (said === (told[what]?.said ?? null)) continue;
    if (told[what]) removeNotification(told[what].toast);
    if (said === null) delete told[what];
    else told[what] = { said, toast: addNotification(LINES[what](said), "warning", 0) };
  }
}

/** The page starts: what went wrong before it could listen. */
export async function askStorageTrouble(): Promise<void> {
  const now = await invoke<StorageTrouble | undefined>("storage_trouble").catch(() => undefined);
  if (now) noteStorageTrouble(now);
}

/** The backends' word on it (`listenAppTable`). */
export const storageTroubleAppListeners = {
  "storage-trouble": (event: Event<StorageTrouble>) => noteStorageTrouble(event.payload),
};
