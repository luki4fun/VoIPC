// Messages and mentions written while this app was away, read back from the server: told once,
// with one sound, when the read has gone quiet. Whoever files them says which are news.

import type { NotePlace } from "../notify-rules.js";
import { notifyUnfocused } from "../desktop-notify.js";
import { playDirectMessageSound } from "../sounds.js";
import { shortName } from "../username.js";

/** A read comes conversation by conversation; this long without one more, and it is over. */
const QUIET_MS = 2000;
const NAMES = 3;

/** What the read brought so far, by its writer and id. */
const news = new Map<string, { place: NotePlace; from: string }>();
let timer: ReturnType<typeof setTimeout> | undefined;

const keyOf = (username: string, id: string | null) => `${username} ${id ?? `#${news.size}`}`;

/** A stored message that is news: a direct one, or one that calls on us, by `username`. */
export function noteAwayNews(place: NotePlace, username: string, id: string | null): void {
  news.set(keyOf(username, id), { place, from: shortName(username) });
  clearTimeout(timer);
  timer = setTimeout(tell, QUIET_MS);
}

/** The direct message `id` of `username` came live after all, and is told as that. The stored
 *  copy can win the race to somebody who is here. */
export function cameLive(username: string, id: string): void {
  news.delete(keyOf(username, id));
}

/** We answered there from another device: what came before is no news. */
export function answered(place: NotePlace): void {
  for (const [key, n] of news) {
    if (n.place.server === place.server && n.place.kind === place.kind && n.place.name === place.name) news.delete(key);
  }
}

function tell(): void {
  const all = [...news.values()];
  news.clear();
  if (all.length === 0) return;
  const count = all.length;
  const names = [...new Set(all.map((n) => n.from))];
  const rest = names.length - NAMES;
  const who = rest > 0 ? `${names.slice(0, NAMES).join(", ")} and ${rest} ${rest === 1 ? "other" : "others"}` : names.join(", ");
  const line = `${count} ${count === 1 ? "message" : "messages"} from ${who}`;
  playDirectMessageSound();
  void notifyUnfocused("While you were away", line, all.at(-1)!.place);
}
