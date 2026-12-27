// The app's own life: a quit asked for, and an update found.

import type { Event } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { connectionState } from "../stores/connection.js";
import { addNotification } from "../stores/notifications.js";
import { availableUpdate } from "../stores/updates.js";
import { updateToast, type UpdateInfo } from "../update-rules.js";
import { flushChatSave } from "../stores/chat-save.js";
import { olderRelay } from "../stores/relay.js";
import { flushMarks } from "../stores/marks.js";
import { flushUiPrefs } from "../stores/ui-prefs.js";

/** The update a toast already announced: the daily check finds it again. */
let announcedUpdate = "";

/** Every server's state, for what the update toast says. */
const connectionStates = connectionState.all();

/** The app-wide events of this area, by name (`listenAppTable`). */
export const lifecycleAppListeners = {
  // Quitting (the tray, or closing the window without one): hand the
  // backend the chat and the preferences (the read marks among them) the
  // debounces still hold, then let it exit and write the archive. It does not
  // wait for us for long.
  "quit-requested": async () => {
    await flushChatSave();
    flushMarks();
    await flushUiPrefs();
    await invoke("quit_app");
  },
  // The window's X in a call, on a desktop with no tray icon to come back by (tray.rs)
  "close-kept-open": () => {
    addNotification("You are in a call, so VoIPC stays open. Leave the call first to close it.", "info", 10000);
  },
  // A newer VoIPC (updater.rs looks once a day): said once, and Settings
  // has the button
  "update-available": (event: Event<UpdateInfo>) => {
    availableUpdate.set(event.payload);
    // An update on another protocol gets no toast: Settings says what it
    // would cost (design input 5)
    const connected = [...get(connectionStates)]
      .filter(([, s]) => s === "connected")
      .map(([id]) => ({ name: id, protocol: get(olderRelay.peek(id))?.protocol ?? null }));
    const toast = updateToast(event.payload, connected);
    if (toast && announcedUpdate !== event.payload.version) {
      announcedUpdate = event.payload.version;
      addNotification(toast, "info", 10000);
    }
  },
};
