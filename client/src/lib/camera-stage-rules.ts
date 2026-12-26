// What the page shows of cameras (1.17), pure: whether the camera button is there and why it is
// off, what its device menu lists, whose camera a tile shows, which tiles a page asks to watch, a
// camera's trouble in plain words. The stores and components (stores/camera.ts, CameraButton,
// SpeakerTile, the call view) read them; the sender's and viewer's own rules are camera-rules.ts.

import { camerasToWatch } from "./camera-rules.ts";

/** What a host can do with a camera (`camera_support`): every host both, unless it says otherwise. */
export interface CameraSupport {
  send: boolean;
  view: boolean;
}

/** Until the backend answers, or where it has no such command: nothing. */
export const NO_CAMERA_SUPPORT: CameraSupport = { send: false, view: false };

/** The answer of `camera_support`, read defensively: anything but `true` is no. */
export function cameraSupportOf(v: unknown): CameraSupport {
  const o = (v ?? {}) as Record<string, unknown>;
  return { send: o.send === true, view: o.view === true };
}

/** The first protocol whose relays carry cameras' messages (a 1.16 relay refuses them). */
export const CAMERA_PROTOCOL = 28;

/** Cameras on a relay of protocol `p` (null: our own). */
export function relayCarriesCameras(p: number | null): boolean {
  return p === null || p >= CAMERA_PROTOCOL;
}

export interface CameraButtonInput {
  /** In a voice channel (on whichever server). */
  inVoice: boolean;
  /** This host can send a camera (`camera_support`). */
  canSend: boolean;
  /** The voice server's protocol when it is older than ours, else null. */
  relayProtocol: number | null;
  /** The voice server said it carries no camera at all (a 1.16 relay's refusal). */
  noCameras: boolean;
  /** The channel's `cameras` option; undefined where the list did not say. */
  channelCameras: boolean | undefined;
  /** The channel's gate leaves us listening only. */
  listenOnly: boolean;
  /** A moderator or the wait holds our voice on this server. */
  voiceHeld: boolean;
  /** Our camera is on (or its preview open): Turn off is always there. */
  active: boolean;
}

/** The camera button: not there, or there and maybe off with why (in plain words). */
export type CameraButtonState = { shown: false } | { shown: true; off: string | null };

/** Whether the camera button shows, and whether it can be pressed (the relay refuses the same). */
export function cameraButton(i: CameraButtonInput): CameraButtonState {
  if (!i.inVoice || !i.canSend || !relayCarriesCameras(i.relayProtocol) || i.noCameras) {
    // A camera already on keeps its Turn off: nothing may strand it
    return i.active && i.inVoice ? { shown: true, off: null } : { shown: false };
  }
  if (i.active) return { shown: true, off: null };
  if (i.channelCameras === false) return { shown: true, off: "Cameras are off in this channel" };
  if (i.listenOnly) return { shown: true, off: "You can only listen in this channel" };
  if (i.voiceHeld) return { shown: true, off: "The server holds your voice for now, so your camera stays off" };
  return { shown: true, off: null };
}

export interface ShownInput {
  /** Whose camera is on in our voice room (`CameraStarted`), ours included. */
  on: ReadonlySet<number>;
  /** Our own user id there. */
  own: number;
  /** Our own camera is on: our tile shows our preview (visible while on, privacy rule 3). */
  ownOn: boolean;
  /** This device shows other people's cameras (the data saver is off). */
  incoming: boolean;
  /** This host can draw a camera (`camera_support`). */
  canView: boolean;
}

/**
 * Whose tile shows a camera: ours while it is on, others' while on unless this device keeps
 * incoming cameras off or cannot draw them. A tile not in this set shows the avatar, and is never
 * asked for.
 */
export function camerasShown(i: ShownInput): Set<number> {
  const out = new Set<number>();
  if (i.ownOn) out.add(i.own);
  if (!i.incoming || !i.canView) return out;
  for (const id of i.on) if (id !== i.own) out.add(id);
  return out;
}

/**
 * Whose camera mark shows (the member list, the sidebar, a tile without its picture): others' as
 * the relay says (`CameraStarted`), ours from this device's own camera and never the relay's
 * word, as our own mute and deafen marks are (roster-rules.ts `shownMarks`; EB E6).
 */
export function camerasMarked(on: ReadonlySet<number>, own: number, ownOn: boolean): Set<number> {
  const out = new Set<number>();
  for (const id of on) if (id !== own) out.add(id);
  if (ownOn) out.add(own);
  return out;
}

/** The tile shown big in the call view (call-view-rules.ts), and what decides whether the cap on
 *  watched cameras would leave its person out. */
export interface BigTile {
  user: number | null;
  /** Whose camera is on in the call. */
  on: ReadonlySet<number>;
  /** Our own user id there. */
  own: number;
}

/** The people a tile list asks for (`watch_cameras`): the tiles on screen, in their order, each
 *  once; none while incoming cameras are off, and none while the page is on no screen (the phone
 *  app in the background, a tab not shown, the desktop window minimized or in the tray:
 *  stores/page-shown.ts; its tiles are on no screen, and a camera has no sound to keep playing).
 *  The backend keeps those whose camera is on, nine at most (camera-rules.ts camerasToWatch). The
 *  person whose tile is big goes first only when that cap would leave them out: otherwise the
 *  order is the page's, and the relay, which sees it, learns nothing of which tile is big. */
export function tilesToWatch(
  onScreen: readonly number[],
  incoming: boolean,
  canView: boolean,
  pageShown: boolean,
  big: BigTile | null = null,
): number[] {
  if (!incoming || !canView || !pageShown) return [];
  const ordered = [...new Set(onScreen)];
  const user = big?.user ?? null;
  if (big === null || user === null || !ordered.includes(user) || !big.on.has(user)) return ordered;
  if (camerasToWatch(ordered, big.on, big.own).includes(user)) return ordered;
  return [user, ...ordered.filter((id) => id !== user)];
}

/** Why a camera did not open or turn on, in plain words: in the `browser`, its own refusals
 *  (which reach the page as their message only) in words about the page; anything else as it is,
 *  the relay's words and every word of the desktop app's own backend, which says its own reasons
 *  (the system's privacy settings, a portal's answer) and has no page to allow anything on. */
export function cameraErrorWords(e: unknown, browser: boolean): string {
  const s = e instanceof Error ? `${e.name}: ${e.message}` : String(e);
  const own = e instanceof Error ? e.message : s;
  // A browser error without a message crosses the bridge as nothing (web/backend/commands.ts)
  if (!own.trim()) return "The camera did not open, and no reason was given.";
  if (!browser) return own;
  if (/NotAllowedError|SecurityError|Permission (denied|dismissed)|not allowed/i.test(s)) {
    return "The camera was not allowed. Allow it for this page and try again.";
  }
  if (/NotFoundError|OverconstrainedError|device not found|can not be found/i.test(s)) return "No camera was found.";
  if (/NotReadableError|Could not start video source|in use/i.test(s)) {
    return "The camera is busy: another app may be using it.";
  }
  return own;
}

/** The words both backends give for a camera picked that is not there (unplugged since it was
 *  picked): the desktop app's camera_capture.rs GONE, and the browser's (web/backend/camera.ts,
 *  for its refusal of an `exact` device id, whose error has no message). */
export const CAMERA_GONE = "That camera is not there any more.";

/** Whether a camera's open failed because the camera picked is not there: the button then opens
 *  the system's choice instead. */
export function cameraDeviceGone(e: unknown): boolean {
  return (e instanceof Error ? e.message : String(e)).includes(CAMERA_GONE);
}

/** A camera that is on and watched always sends, a still face too: with no frame for this long, the
 *  picture on its tile is an old one. */
export const CAMERA_STALLED_MS = 3_000;

/** Whether a camera whose latest frame came at `last` (or its tile, before the first) has stalled. */
export function cameraStalled(last: number, now: number): boolean {
  return now - last >= CAMERA_STALLED_MS;
}

/** Which way a phone's camera looks, in the browser's words: at the person, or away from them. */
export type Facing = "user" | "environment";

/** A backend's word on it; null where it does not say (a desktop's camera). */
export function facingOf(v: unknown): Facing | null {
  return v === "user" || v === "environment" ? v : null;
}

/** One entry of the camera button's device menu: a camera (null: the system's choice). */
export interface CameraMenuItem {
  id: string | null;
  label: string;
  checked: boolean;
}

/** The device menu: the system's choice first, then each camera the backend named, the one
 *  picked on this device checked (the system's choice when none was, or when the one picked is not
 *  listed: the button would open the system's then). A camera the browser has not named yet (no
 *  permission yet) is numbered. */
export function cameraMenuItems(
  devices: readonly { deviceId: string; label: string }[],
  picked: string | null,
): CameraMenuItem[] {
  const listed = devices.filter((d) => d.deviceId !== "");
  const pickedListed = picked !== null && listed.some((d) => d.deviceId === picked);
  return [
    { id: null, label: "Default camera", checked: !pickedListed },
    ...listed.map((d, i) => ({ id: d.deviceId, label: d.label || `Camera ${i + 1}`, checked: d.deviceId === picked })),
  ];
}
