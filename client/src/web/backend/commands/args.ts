// The browser backend's argument checks: for a web build these are the trust boundary, not
// a mirror of the Rust commands' (which check the same things for the native app).

import * as session from "../session";
import { voiceSession } from "../call";
import { sessionFor } from "../sessions";
import type { ProximityMode } from "../../../lib/spatial";
import { fileRef } from "../../../lib/chat-rules";
import type { ChatEvent, Forwarded } from "../../../lib/types";

export type Args = Record<string, unknown>;
export type Handler = (args: Args) => unknown;

/** Rust commands fail with Err(String); components format rejections with String(e). */
export function fail(msg: string): never {
  throw msg;
}

/** A server-scoped command's connection: `server` is the id connect was given. */
export function need(server: unknown): session.Session {
  const id = str(server, "server");
  return sessionFor(id) ?? fail(`Not connected to ${id}`);
}

/** A voice-scoped command's connection: the one whose voice channel we are in. */
export function voice(): session.Session {
  return voiceSession() ?? fail("Not in a voice channel");
}

export function str(v: unknown, name: string): string {
  return typeof v === "string" ? v : fail(`invalid ${name}`);
}

export function optStr(v: unknown, name: string): string | null {
  return v == null ? null : str(v, name);
}

/** What a message answers, its thread, its file, where it was forwarded
 *  from, or the event it is, as the front end names them. One that would
 *  arrive as something else is refused (commands.rs `checked_extras`): the
 *  wasm envelope checks a label and an event as a reader will, and throws. */
export function refs(replyTo: unknown, thread: unknown, file: unknown, fwd?: unknown, event?: unknown) {
  return {
    replyTo: optStr(replyTo, "replyTo"),
    thread: optStr(thread, "thread"),
    file: file == null ? null : (fileRef(file) ?? fail("invalid file")),
    fwd: fwd == null ? null : (fwd as Forwarded),
    event: event == null ? null : (event as ChatEvent),
  };
}

/** The id a message goes under again (messaging.rs `id_to_send`); none for a new one. */
export function messageId(v: unknown): string | undefined {
  if (v == null) return undefined;
  return typeof v === "string" && /^[0-9a-f]{32}$/.test(v) ? v : fail("not a message id");
}

export function num(v: unknown, name: string): number {
  return typeof v === "number" && Number.isFinite(v) ? v : fail(`invalid ${name}`);
}

export function u32(v: unknown, name: string): number {
  return typeof v === "number" && Number.isInteger(v) && v >= 0 && v <= 0xffff_ffff ? v : fail(`invalid ${name}`);
}

export function ids(v: unknown, name: string): number[] {
  return Array.isArray(v) ? v.map((id) => u32(id, name)) : fail(`invalid ${name}`);
}

export function bool(v: unknown, name: string): boolean {
  return typeof v === "boolean" ? v : fail(`invalid ${name}`);
}

/** Proximity mode as the protocol spells it; absent or "off" means non-positional. */
export function proximityMode(v: unknown): ProximityMode {
  if (v == null) return "off";
  const s = str(v, "proximity");
  return s === "off" || s === "2d" || s === "3d" ? s : fail(`unknown proximity mode: ${s}`);
}

export const byteLength = (s: string) => new TextEncoder().encode(s).length;
