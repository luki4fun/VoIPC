// The relay's stored files and emotes: limits, progress, a re-seed ask, the emote set.

import { answerFileWanted, fileLimits, noteProgress, type FileProgress } from "../files.js";
import type { FileConv } from "../types.js";
import { addNotification } from "../stores/notifications.js";
import { fromServer } from "../connect.js";
import { emoteLimits, setEmotes, type EmoteLimits, type EmoteSet } from "../stores/emotes.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const filesListeners = {
  // The relay asks for a file this device holds (a re-seed): silent
  "file-wanted": (server: string, d: { conv: FileConv; hash: string }) => answerFileWanted(server, d.conv, d.hash),
  "file-limits": (server: string, d: { max_bytes: number } | null) => fileLimits.of(server).set(d),
  "emote-list": (server: string, d: EmoteSet) => setEmotes(server, d),
  "emote-limits": (server: string, d: EmoteLimits | null) => emoteLimits.of(server).set(d),
  "emote-error": (server: string, d: { name: string; reason: string }) =>
    addNotification(`${fromServer(server)}${d.name ? `:${d.name}: — ` : ""}${d.reason}`, "error"),
  "file-progress": (_server: string, d: FileProgress) => noteProgress(d),
};
