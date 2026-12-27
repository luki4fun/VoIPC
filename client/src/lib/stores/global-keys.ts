// Whether the talk, mute and deafen keys work while another program has the keyboard, and the
// one word about it when they do not (the desktop app; a browser never hears them).

import { invoke } from "@tauri-apps/api/core";
import { get, writable } from "svelte/store";

import { addNotification } from "./notifications.js";

/** Why they do not work, as the backend says it; null while they do. Settings shows it. */
export const globalKeysProblem = writable<string | null>(null);

/** The backend's reason, from its event or its answer: a toast that stays, once per run. */
export function keysDoNotWork(reason: string): void {
  if (get(globalKeysProblem) !== null) return;
  globalKeysProblem.set(reason);
  addNotification(`Push-to-talk outside the window: ${reason}`, "warning", 0);
}

/** The backend finds out seconds before this page can hear its event. */
export async function askGlobalKeys(): Promise<void> {
  const reason = await invoke<string | null>("global_keys_problem").catch(() => null);
  if (reason) keysDoNotWork(reason);
}
