// Forgetting a remembered account on this device: the one way, for each place that offers it (the
// account's own dialog, a deleted account, Settings under Privacy).

import { invoke } from "@tauri-apps/api/core";
import { forgetBrowserMarks } from "./stores/chat-save.js";

/** The device's key to `name`'s account on `server` goes, and in a browser all it kept for it. What
 *  is still open there keeps nothing more: a later save or read wrote it back before. */
export async function forgetOnThisDevice(server: string, name: string): Promise<void> {
  forgetBrowserMarks(server, name);
  await invoke("forget_device", { server, name });
}
