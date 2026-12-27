import { invoke } from "@tauri-apps/api/core";
import { derived, get, writable } from "svelte/store";
import { addNotification } from "./notifications.js";
import { uiPrefs, updateUiPrefs } from "./ui-prefs.js";
import { userId } from "./connection.js";
import { callFocus } from "./call-focus.js";
import { shareKey } from "../call-view-rules.js";
import type { ShareFigures } from "../share-stats.js";
import { stopPull } from "../native-view.js";

export interface ScreenShareInfo {
  user_id: number;
  username: string;
  resolution: number;
}

// Active screen shares in the current channel
export const activeScreenShares = writable<ScreenShareInfo[]>([]);

// Who we're currently watching (null = not watching)
export const watchingUserId = writable<number | null>(null);

// Whether the screen share viewer is popped out into a separate window
export const poppedOut = writable<boolean>(false);

// Module-level reference to the pop-out window (not reactive)
let popoutWindowRef: any = null;
export function setPopoutWindow(win: any) { popoutWindowRef = win; }
export function getPopoutWindow(): any { return popoutWindowRef; }

// Whether we are sharing our screen
export const isSharingScreen = writable<boolean>(false);

// Our viewer count (when sharing)
export const viewerCount = writable<number>(0);

// Current frame as data URL (base64 JPEG)
export const currentFrame = writable<string | null>(null);

// ── Our own share, as we send it ───────────────────────────────────────────

/** The native preview of our own share, a JPEG data URL (`screenshare-preview`).
 *  The browser shows its MediaStream instead and never sets this. */
export const previewFrame = writable<string | null>(null);

/** Our own share is the call view's big tile (stores/call-focus.ts). */
const ownShareBig = derived(
  [isSharingScreen, callFocus, userId],
  ([$sharing, $focus, $own]) => $sharing && $focus === shareKey($own),
);

/**
 * What the stream view shows: a share we watch, our own preview shown big, or nothing.
 *
 * The one answer every layout reads — the modern overlay, its swipe guard, the stage's back
 * layer — so none of them can disagree about whether the view is open. Watching wins: one share
 * is watched at a time, and it stays in the call view (stores/call-view.ts) whichever tile is big.
 */
export const streamStage = derived(
  [watchingUserId, poppedOut, ownShareBig],
  ([$watching, $popped, $ownBig]): "watch" | "preview" | null =>
    $watching !== null && !$popped ? "watch" : $ownBig ? "preview" : null,
);

/** Is our own preview on screen anywhere — the floating card, our share's tile, or that tile
 *  big? Native capture runs for it and renders it only then. */
export const previewShown = derived(
  [isSharingScreen, ownShareBig, uiPrefs],
  ([$sharing, $ownBig, $prefs]) => $sharing && ($ownBig || $prefs.share_preview),
);

/** How wide our own preview is shown, in device pixels (0: not on screen, or not measured yet):
 *  the desktop app draws it no wider (`set_share_preview`; the card is 280 px, a tile a few
 *  hundred, and a full-size JPEG ten times a second for either was most of the page's IPC). */
export const previewWidth = writable(0);

/** Our own share's tile, big in the call view: what we send, as large as it goes. */
export function showOwnShareBig(): void {
  callFocus.set(shareKey(get(userId)));
}

/** Our own preview on or off (the eye by Stop, the card's buttons): off also takes our share's
 *  tile out of big, which shows the picture. */
export function setOwnPreview(show: boolean): void {
  if (!show && get(ownShareBig)) callFocus.set(null);
  updateUiPrefs((p) => (p.share_preview = show));
}

/** The last picture of our last share in this run, for the Linux picker's "Share again"
 *  tile. Memory only: never written anywhere. */
export const lastShareFrame = writable<string | null>(null);

// A share's preview ends with it
isSharingScreen.subscribe((sharing) => {
  if (!sharing) {
    const last = get(previewFrame);
    if (last) lastShareFrame.set(last);
    previewFrame.set(null);
  }
});

/**
 * The share's size tier unless the sharer picks another (owner, 1.16): 1080p. Its pixels are a
 * budget, not a box: the desktop sharer keeps the source's shape and never scales it up
 * (voipc-share size.rs), so a 1080p or smaller screen or window goes out 1:1. 720p and 480p stay
 * choices.
 */
export const DEFAULT_SHARE_RESOLUTION = 1080;

// Settings chosen when starting share (needed for start_screen_capture later)
export const shareResolution = writable<number>(DEFAULT_SHARE_RESOLUTION);
export const shareFps = writable<number>(30);
/** What the share shows (the dialog's "Text & slides" or "Video & games", share-rules.ts ShareContent): what its quality ladder gives up on a small link. On this device only. */
export const shareContent = writable<"text" | "video">("text");

const SHARE_VOLUME_KEY = "voipc.shareSoundVolume";

/** The share sound's volume this device last chose (1: as sent). */
function storedShareVolume(): number {
  if (typeof localStorage === "undefined") return 1;
  try {
    const raw = localStorage.getItem(SHARE_VOLUME_KEY);
    const v = raw === null ? NaN : Number(raw);
    return Number.isFinite(v) && v >= 0 && v <= 2 ? v : 1;
  } catch {
    return 1;
  }
}

/**
 * A watched share's sound's own volume, 0-2 (row 5.7): it used to play at its sharer's voice
 * volume. Remembered on this device; the share viewer hands it to the backend.
 */
export const shareSoundVolume = writable<number>(storedShareVolume());
shareSoundVolume.subscribe((v) => {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(SHARE_VOLUME_KEY, String(v));
  } catch {
    // None here, or full: it is only a preference
  }
});

// Whether the source picker modal is open
export const showSourcePicker = writable<boolean>(false);

// Whether the picker is in "switch" mode (already sharing, switching source)
export const pickerSwitchMode = writable<boolean>(false);

// Current capture source tracking
export const currentSourceType = writable<string>("display");
export const currentSourceId = writable<string>("0");

// Whether our share's sound goes out with it; each share's start says so (ScreenShareSourcePicker)
export const screenAudioEnabled = writable<boolean>(true);

// Screen audio activity indicators
export const screenAudioSending = writable<boolean>(false);
export const screenAudioReceiving = writable<boolean>(false);

/** What the share's stats show now (row 6.1), while a share is sent or watched; null otherwise.
 *  Read every 500 ms by stores/share-stats.ts. */
export const shareFigures = writable<ShareFigures | null>(null);

export function addScreenShare(info: ScreenShareInfo) {
  activeScreenShares.update((shares) => {
    // Replace if already exists (shouldn't happen, but be safe)
    const filtered = shares.filter((s) => s.user_id !== info.user_id);
    return [...filtered, info];
  });
}

export function removeScreenShare(userId: number) {
  activeScreenShares.update((shares) =>
    shares.filter((s) => s.user_id !== userId)
  );
}

export function resetScreenShareState() {
  // Close pop-out window if open
  if (popoutWindowRef) {
    popoutWindowRef.close().catch(() => {});
    popoutWindowRef = null;
  }
  poppedOut.set(false);
  stopPull();
  activeScreenShares.set([]);
  watchingUserId.set(null);
  isSharingScreen.set(false);
  viewerCount.set(0);
  currentFrame.set(null);
  previewFrame.set(null);
  shareResolution.set(DEFAULT_SHARE_RESOLUTION);
  shareFps.set(30);
  showSourcePicker.set(false);
  pickerSwitchMode.set(false);
  currentSourceType.set("display");
  currentSourceId.set("0");
  screenAudioSending.set(false);
  screenAudioReceiving.set(false);
  shareFigures.set(null);
}

/**
 * Stop watching the share on screen: the server first, so it stops sending,
 * then the frame. The viewer's Stop button and Android's Back both end here.
 */
export async function stopWatching(): Promise<void> {
  try {
    await invoke("stop_watching_screen_share");
    watchingUserId.set(null);
    currentFrame.set(null);
  } catch (e) {
    console.error("Failed to stop watching:", e);
    addNotification(`Failed to stop watching: ${e}`, "error");
  }
}
