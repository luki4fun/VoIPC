// What the page shows of cameras (1.17), pure: whether the camera button is there and why it is
// off, whose camera a tile shows, which people a share's camera strip holds, a camera's trouble in
// plain words. The stores and components (stores/camera.ts, CameraButton, SpeakerTile, the shells)
// read them; the sender's and viewer's own rules are camera-rules.ts.

/** What a host can do with a camera (`camera_support`): the browser both, the desktop app views
 *  until its own capture (C3b), the Android app neither until it views in its WebView (C4). */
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

/**
 * The people beside a share: those whose tile shows a camera go to the camera strip, the rest stay
 * in the row of small tiles, each once and in the call's order.
 */
export function splitByCamera<T extends { user_id: number }>(
  members: readonly T[],
  shown: ReadonlySet<number>,
): { cameras: T[]; rest: T[] } {
  const cameras: T[] = [];
  const rest: T[] = [];
  for (const m of members) (shown.has(m.user_id) ? cameras : rest).push(m);
  return { cameras, rest };
}

/** The people a tile list asks for (`watch_cameras`): the tiles on screen, in their order, each
 *  once; none while incoming cameras are off, and none while the page is on no screen (the phone
 *  app in the background, a tab not shown, the desktop window minimized or in the tray:
 *  stores/page-shown.ts; its tiles are on no screen, and a camera has no sound to keep playing).
 *  The backend keeps those whose camera is on, nine at most (camera-rules.ts camerasToWatch). */
export function tilesToWatch(onScreen: readonly number[], incoming: boolean, canView: boolean, pageShown: boolean): number[] {
  if (!incoming || !canView || !pageShown) return [];
  return [...new Set(onScreen)];
}

/** Why a camera did not open or turn on, in plain words: the browser's own refusals (which reach
 *  the page as their message only), anything else (the backend's and the relay's words) as it is. */
export function cameraErrorWords(e: unknown): string {
  const s = e instanceof Error ? `${e.name}: ${e.message}` : String(e);
  if (/NotAllowedError|SecurityError|Permission (denied|dismissed)|not allowed/i.test(s)) {
    return "The camera was not allowed. Allow it for this page and try again.";
  }
  if (/NotFoundError|OverconstrainedError|device not found|can not be found/i.test(s)) return "No camera was found.";
  if (/NotReadableError|Could not start video source|in use/i.test(s)) {
    return "The camera is busy: another app may be using it.";
  }
  return e instanceof Error ? e.message : s;
}
