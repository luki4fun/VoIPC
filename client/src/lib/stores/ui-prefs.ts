// The live appearance preferences, and the only writer of `set_ui_prefs`.
//
// The validation, the defaults and the shape live in lib/ui-prefs.ts, which is
// pure so it can be tested; this file is the store around them plus the save.

import { derived, get, writable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";

import {
  applyTheme,
  paletteById,
  resolveTokens,
  systemDefaultPaletteId,
} from "../theme.js";
import {
  defaultUiPrefs,
  sanitizeUiPrefs,
  type PanelPrefs,
  type StreamChatPrefs,
  type UiPrefs,
} from "../ui-prefs.js";
import { applyScale } from "../ui-scale.js";

export const uiPrefs = writable<UiPrefs>(defaultUiPrefs());

// Only the two the shells branch on get their own store; everything else is
// read off `uiPrefs` where it is used, and the document gets it as a custom
// property rather than through Svelte at all.
export const uiLayout = derived(uiPrefs, (p) => p.layout);
export const layoutAskedVersion = derived(uiPrefs, (p) => p.layout_asked_version);

/** The panel sizes belonging to the layout that is on screen. */
export const activePanels = derived(uiPrefs, (p): PanelPrefs => p.panels[p.layout]);

/** A phone held on its side. Asked of the screen, not of the window: a keyboard makes that one low
 *  and wide as well, and the chat being written in would go. */
const PHONE_ON_SIDE = "(pointer: coarse) and (min-device-aspect-ratio: 1/1) and (max-device-height: 520px)";

/** Whether the docked chat is open on a phone on its side, null while it is not on one. There it
 *  left the share nothing, so each turn starts with the picture alone, and nothing is kept. */
const sideChatOpen = writable<boolean | null>(null);
if (typeof matchMedia === "function") {
  const onSide = matchMedia(PHONE_ON_SIDE);
  const turned = () => sideChatOpen.set(onSide.matches ? false : null);
  turned();
  onSide.addEventListener?.("change", turned);
}

/** How the chat docks to a screen share in the layout on screen. */
export const activeStreamChat = derived(
  [uiPrefs, sideChatOpen],
  ([p, side]): StreamChatPrefs => {
    const chat = p.stream_chat[p.layout];
    return side === null ? chat : { ...chat, open: side };
  },
);

/**
 * Keys `sanitizeUiPrefs` did not recognise, kept aside and written back
 * untouched.
 *
 * A user who runs a newer build on one machine and an older one on another
 * would otherwise lose whatever the newer build remembers, every time the older
 * one saves. Nothing reads these; they are ballast we are careful with.
 */
let unknownKeys: Record<string, unknown> = {};

/**
 * What is already on disk, as it would be written.
 *
 * Subscribing to a Svelte store calls you once with the value it already has,
 * and hydration is itself a change — so without this every start would write
 * settings.json straight back with exactly the same bytes, and on Android that
 * is a flash write per launch for nothing. It doubles as the check that a
 * colour dragged back to where it started costs no write either.
 */
let lastSaved: string | null = null;

/**
 * Whether what is in the store came from disk yet.
 *
 * Nothing may be written before it has. `startTheming()` runs as soon as the
 * window opens, but hydration waits on `load_config` — so without this the
 * debounce could fire first and write the *defaults* over a real settings.json,
 * losing the layout somebody chose. The window between the two is normally a
 * few milliseconds and the timer is 400, which is exactly the kind of margin
 * that holds until the day a disk is busy.
 */
let hydrated = false;

/**
 * Whether the store holds the stored preferences, set the moment before they
 * go in: what `startTheming` waits for before it paints. The defaults the store
 * starts with painted VoIPC night over the palette main.ts had already painted
 * from the cache (theme-cache.ts) for the second until `load_config` answered,
 * and wrote it into that cache too.
 */
let adopted = false;

/**
 * Whether a layout may be painted yet.
 *
 * Deliberately not the same flag as `hydrated` above, which guards *writing*: a
 * config that failed to load must still render — with the defaults — but must
 * never be written back over the file it failed to read. Without this the first
 * painted frame is the default layout, which for anybody who chose the other
 * one is the wrong shell for as long as the config round trip takes.
 */
export const uiPrefsReady = writable(false);

/**
 * Adopt the `ui_prefs` blob from `load_config`. Called once, from App.svelte's
 * config hydration, before anything renders a layout.
 */
export function hydrateUiPrefs(raw: unknown): void {
  const clean = sanitizeUiPrefs(raw);
  // Nobody has chosen a palette on this install, so the machine's own
  // light/dark setting decides which of the two default palettes to open in —
  // at every start, until somebody picks one in Settings. Then it is theirs:
  // the OS switching to light at sunset must not repaint an app somebody set
  // to dark. (A file from before `palette_chosen` existed reads as chosen.)
  if (!clean.palette_chosen) {
    clean.palette = systemDefaultPaletteId();
  }
  unknownKeys = {};
  if (raw && typeof raw === "object" && !Array.isArray(raw)) {
    for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
      if (!(key in clean)) unknownKeys[key] = value;
    }
  }
  adopted = true;
  uiPrefs.set(clean);
  lastSaved = serialize(clean);
  hydrated = true;
  uiPrefsReady.set(true);
}

/** The exact object `set_ui_prefs` would be handed, as a comparable string. */
function serialize(prefs: UiPrefs): string {
  return JSON.stringify({ ...unknownKeys, ...prefs });
}

/** Change one or more preferences. The save is debounced; this is not. */
export function updateUiPrefs(change: (p: UiPrefs) => void): void {
  uiPrefs.update((p) => {
    const next = structuredClone(p);
    change(next);
    return next;
  });
}

/** Change the panel sizes of the layout currently on screen. */
export function updateActivePanels(change: (panels: PanelPrefs) => void): void {
  updateUiPrefs((p) => change(p.panels[p.layout]));
}

/** Change the stream view's chat of the layout currently on screen. */
export function updateActiveStreamChat(change: (chat: StreamChatPrefs) => void): void {
  updateUiPrefs((p) => {
    const chat = p.stream_chat[p.layout];
    const side = get(sideChatOpen);
    if (side === null) return change(chat);
    const upright = chat.open;
    chat.open = side;
    change(chat);
    sideChatOpen.set(chat.open);
    chat.open = upright;
  });
}

// ── Saving ─────────────────────────────────────────────────────────────────
//
// Debounced, because a colour picker fires on every pixel of its gradient and a
// resize drag would otherwise write settings.json sixty times a second. The
// flushes matter more than the delay: 400 ms is a long time if the window is
// closing.

const SAVE_DELAY_MS = 400;
let saveTimer: ReturnType<typeof setTimeout> | null = null;

function writeNow(): Promise<void> {
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  if (!hydrated) return Promise.resolve();
  const current = get(uiPrefs);
  const text = serialize(current);
  if (text === lastSaved) return Promise.resolve();
  lastSaved = text;
  return invoke("set_ui_prefs", { prefs: { ...unknownKeys, ...current } }).then(
    () => {},
    (e: unknown) => {
      // Let the next change try again rather than believing a failed write.
      lastSaved = null;
      console.warn("Could not save appearance settings:", e);
    },
  );
}

function scheduleSave(): void {
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(writeNow, SAVE_DELAY_MS);
}

/**
 * A pending save written now, for the app's quit (`quit-requested`): the desktop app's page
 * dies with the app and never goes hidden first, which is what saves it in a browser, so a
 * change in the last 400 ms before a quit was lost (the read marks `flushMarks` hands over
 * on the way out among them).
 */
export function flushUiPrefs(): Promise<void> {
  return saveTimer !== null ? writeNow() : Promise.resolve();
}

/**
 * Start applying preferences to the document and saving changes to them.
 *
 * Called from main.ts for every window that renders UI — the app itself and the
 * screen-share pop-out, which is a separate webview and would otherwise be the
 * one window still painted in the old palette. Not called for `?selftest`,
 * which renders no components at all.
 */
export function startTheming(): void {
  const paint = (p: UiPrefs) => {
    const palette = paletteById(p.palette);
    applyTheme(resolveTokens(p.palette, p.palette_overrides), palette.dark);

    if (typeof document !== "undefined") {
      const root = document.documentElement;
      applyScale(p.zoom);
      root.style.setProperty("--chat-font-size", `${p.chat_font_size}px`);
      root.dataset.density = p.density;
    }
  };

  uiPrefs.subscribe((p) => {
    // Not the store's starting defaults (see `adopted`)
    if (!adopted && !get(uiPrefsReady)) return;
    paint(p);
    scheduleSave();
  });
  // A config that would not load is known by this: the defaults it is, then
  uiPrefsReady.subscribe((ready) => {
    if (ready && !adopted) paint(get(uiPrefs));
  });

  if (typeof window !== "undefined") {
    // A pending save must not die with the window. `visibilitychange` is the
    // one that actually fires on Android and on a mobile browser being
    // backgrounded; `beforeunload` covers a desktop close.
    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "hidden" && saveTimer !== null) writeNow();
    });
    window.addEventListener("beforeunload", () => {
      if (saveTimer !== null) writeNow();
    });
  }
}
