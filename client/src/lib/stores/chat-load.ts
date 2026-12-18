// Filling the chat from the device's archive once it is unlocked.

import { get } from "svelte/store";
import { dropExpired, fromArchived, isLegacyDmKey } from "../chat-rules.js";
import { openServers } from "./servers.js";
import type { ChatMessage } from "../types.js";
import { seedArchivedDms } from "./chat.js";
import { channelMessages, clearedBefore, dmMessages } from "./chat-state.js";
import { adoptLegacyKeys, decideLegacyHistory, signedInAs } from "./chat-legacy.js";
import { hidesSeen, rehide, postsMarks, markChannels } from "./chat-hides.js";
import { afterArchive } from "./chat-unread.js";

// ---------------------------------------------------------------------------
// Populate stores from decrypted archive
// ---------------------------------------------------------------------------

export function populateFromArchive(archive: {
  channels: Record<string, Array<ChatMessage>>;
  dms: Record<string, Array<ChatMessage>>;
  cleared?: Record<string, number>;
}) {
  // Anything whose destruction timer ran out while the app was closed never
  // reaches the screen. The backend drops the same messages from the file it
  // hands over; this is the copy in memory.
  const now = Date.now();
  const chMap = new Map<string, ChatMessage[]>();
  for (const [key, msgs] of Object.entries(archive.channels)) {
    const live = dropExpired(msgs.map(fromArchived), now);
    if (live.length > 0) chMap.set(key, live);
  }
  channelMessages.set(chMap);
  // Connected before the archive was unlocked: what it holds has not seen these
  for (const [key, seen] of hidesSeen) {
    for (const id of new Set(seen.map((h) => h.ev.event.target))) rehide(key, id);
  }

  const dmMap = new Map<string, ChatMessage[]>();
  let droppedLegacyDms = 0;
  for (const [key, msgs] of Object.entries(archive.dms)) {
    // Written before 0.9 under two user ids; there is nothing in the file to
    // say who they were. See `isLegacyDmKey`.
    if (isLegacyDmKey(key)) {
      droppedLegacyDms++;
      continue;
    }
    const live = dropExpired(msgs.map(fromArchived), now);
    if (live.length > 0) dmMap.set(key, live);
  }
  if (droppedLegacyDms > 0) {
    console.info(`dropped ${droppedLegacyDms} conversation(s) filed under user ids`);
  }
  dmMessages.set(dmMap);

  clearedBefore.set(new Map(Object.entries(archive.cleared ?? {})));

  // Unlocking while already connected is the other moment a bare key appears
  adoptLegacyKeys();
  // It replaced the store: what is in it now has not seen what was said of it
  for (const [server, marks] of postsMarks) markChannels(server, marks);
  for (const server of get(openServers)) {
    seedArchivedDms(server);
    afterArchive?.(server);
    void decideLegacyHistory(server, signedInAs(server));
  }
}
