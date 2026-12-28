// Filling the chat from the device's archive once it is unlocked.

import { get } from "svelte/store";
import { dropExpired, fromArchived, isLegacyDmKey, joinArchived } from "../chat-rules.js";
import { openServers } from "./servers.js";
import type { ChatMessage } from "../types.js";
import { seedArchivedDms } from "./chat.js";
import { channelMessages, clearedBefore, dmMessages } from "./chat-state.js";
import { purged } from "./chat-purged.js";
import { adoptLegacyKeys, decideLegacyHistory, signedInAs } from "./chat-legacy.js";
import { hidesSeen, rehide, postsMarks, markChannels } from "./chat-hides.js";
import { scheduleSave } from "./chat-save.js";
import { afterArchive } from "./chat-unread.js";

// ---------------------------------------------------------------------------
// Populate stores from decrypted archive
// ---------------------------------------------------------------------------

/** What came in before the archive was opened (history turned on in the middle of a session)
 *  joins it: the logs' read cursors go to disk with the next save, so nothing would bring it
 *  back. What was cleared on either side stays away. */
function joinSession(archived: Map<string, ChatMessage[]>, session: Map<string, ChatMessage[]>): Map<string, ChatMessage[]> {
  const joined = new Map<string, ChatMessage[]>();
  for (const key of new Set([...archived.keys(), ...session.keys()])) {
    const cleared = get(clearedBefore).get(key) ?? 0;
    const kept = (rows: ChatMessage[] = []) => rows.filter((m) => m.timestamp > cleared && !purged(key, m));
    const rows = joinArchived(kept(archived.get(key)), kept(session.get(key)));
    if (rows.length > 0) joined.set(key, rows);
  }
  return joined;
}

export function populateFromArchive(archive: {
  channels: Record<string, Array<ChatMessage>>;
  dms: Record<string, Array<ChatMessage>>;
  cleared?: Record<string, number>;
}) {
  // Anything whose destruction timer ran out while the app was closed never
  // reaches the screen. The backend drops the same messages from the file it
  // hands over; this is the copy in memory.
  const now = Date.now();
  const session = [channelMessages, dmMessages, clearedBefore].some((store) => get<Map<string, unknown>>(store).size > 0);
  // First: both joins below go by it
  clearedBefore.update((here) => {
    const marks = new Map(Object.entries(archive.cleared ?? {}));
    for (const [key, at] of here) marks.set(key, Math.max(at, marks.get(key) ?? 0));
    return marks;
  });
  const chMap = new Map<string, ChatMessage[]>();
  for (const [key, msgs] of Object.entries(archive.channels)) {
    const live = dropExpired(msgs.map(fromArchived), now);
    if (live.length > 0) chMap.set(key, live);
  }
  channelMessages.set(joinSession(chMap, get(channelMessages)));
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
  dmMessages.set(joinSession(dmMap, get(dmMessages)));

  // Unlocking while already connected is the other moment a bare key appears
  adoptLegacyKeys();
  // It replaced the store: what is in it now has not seen what was said of it
  for (const [server, marks] of postsMarks) markChannels(server, marks);
  for (const server of get(openServers)) {
    seedArchivedDms(server);
    afterArchive?.(server);
    void decideLegacyHistory(server, signedInAs(server));
  }
  if (session) scheduleSave();
}
