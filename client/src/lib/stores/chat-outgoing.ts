// What we wrote and nothing has shown to have left yet (K2): a row stands in the chat the moment
// this device handed it on, and a dead link is noticed only 30 seconds later. The latency ping, every
// 10 seconds, is the sign: an answer well after a post means the link still carried then. A post that
// waits for its keys waits here too. What is left when the connection drops is marked "may not have
// arrived" in its chat: a sign is no proof, and the last seconds before a drop may well have gone.

import { get } from "svelte/store";
import { MAY_NOT_HAVE_ARRIVED } from "../chat-rules.js";
import { addChannelMessage, addDmMessage, markDmNotSent, markNotSent } from "./chat.js";
import { userId } from "./connection.js";
import { scoped } from "./scoped.js";

/** One message of ours, or a change to one (an edit, a delete, a reaction, a pin, a hide). */
interface Sent {
  /** Where, by name, as the chat is kept: the ids are gone when it matters. */
  place: { channel: string } | { dm: string; peer: number };
  /** The message's id; none for a change, which has no row. */
  id: string | undefined;
  /** When it was handed on. */
  at: number;
  /** Until when it may wait for its keys or a session before it goes; 0 once it went. */
  waitsUntil: number;
}

/** How long a post waits for its keys, or a direct message for a session, before it is given up
 *  (`HOLD_MS` in timers.rs, `PENDING_MESSAGE_TTL_MS`). */
const WAIT_MS = 60_000;
/** An answer counts only for what was written this long before it, and this much before its
 *  ping: the row is shown a moment after the bytes went. */
const SETTLED_MS = 2_000;
const PING_SLACK_MS = 500;

const outgoing = scoped<Sent[]>(() => []);

/** We wrote this just now. `waits`: it is held for its keys, or for a session with them. */
export function noteOutgoing(server: string, place: Sent["place"], id: string | undefined, waits: boolean, now = Date.now()): void {
  outgoing.of(server).update((all) => [...all, { place, id, at: now, waitsUntil: waits ? now + WAIT_MS : 0 }]);
}

/** The latency ping came back after `ms`: what was written well before it went is taken as arrived. */
export function linkAnswered(server: string, ms: number, now = Date.now()): void {
  const left = (s: Sent) => s.waitsUntil > now || Math.max(s.at, s.waitsUntil) + Math.max(SETTLED_MS, ms + PING_SLACK_MS) > now;
  const all = get(outgoing.peek(server));
  if (!all.every(left)) outgoing.of(server).set(all.filter(left));
}

/** A channel's keys are here: what waited for them went out just now. */
export function channelReleased(server: string, channelName: string, now = Date.now()): void {
  const all = get(outgoing.peek(server));
  const freed = (s: Sent) => s.waitsUntil > 0 && "channel" in s.place && s.place.channel === channelName;
  if (all.some(freed)) outgoing.of(server).set(all.map((s) => (freed(s) ? { ...s, at: now, waitsUntil: 0 } : s)));
}

/** A post of ours was given up: its row says why, and nothing more becomes of it. */
export function postGivenUp(server: string, channelName: string, id: string, reason: string): void {
  outgoing.of(server).update((all) => all.filter((s) => s.id !== id));
  markNotSent(server, channelName, id, get(userId.peek(server)), reason);
}

/** The connection dropped: rows that may not have arrived say so, and a chat in which we changed
 *  a message says it once. Called while the server's stores still stand. */
export function connectionDropped(server: string): void {
  const all = get(outgoing.peek(server));
  outgoing.drop(server);
  const me = get(userId.peek(server));
  const said = new Set<string>();
  for (const { place, id } of all) {
    if (id !== undefined) {
      if ("channel" in place) markNotSent(server, place.channel, id, me, MAY_NOT_HAVE_ARRIVED);
      else markDmNotSent(server, place.dm, id, me, MAY_NOT_HAVE_ARRIVED);
      continue;
    }
    const chat = JSON.stringify(place);
    if (said.has(chat)) continue;
    said.add(chat);
    const line = {
      user_id: 0,
      username: "",
      content: "The connection dropped as you changed a message here. Others may still see it as it was.",
      timestamp: Date.now(),
      kind: "notice" as const,
    };
    if ("channel" in place) addChannelMessage(server, place.channel, line);
    else addDmMessage(server, me, me, "", place.peer, line);
  }
}
