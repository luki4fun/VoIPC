import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { CUES, type Note } from "./cues.js";
import { pageInFront } from "./stores/page-shown.js";
import { isAndroidApp } from "./stores/platform.js";
import { soundSettings, type SoundSettings } from "./stores/settings.js";

/** When each cue last played (performance.now()). */
const lastPlayed = new Map<string, number>();

/**
 * Play a notification sound by event name: the backend plays the chosen file, else this tone,
 * and nothing for an event switched off. On Android MainActivity makes the tone.
 *
 * At most once a second per cue: every chat message, DM and poke asks for
 * one, and the desktop backend opens a fresh output stream on the call's own
 * device for each — a peer posting at the relay's 50 messages a second would
 * otherwise have fifty of them open at once.
 *
 * `notified`: a system notification comes with it while the app is not in front, which on Android
 * has a sound of its own.
 */
function playSound(name: keyof SoundSettings, notified = false) {
  if (isAndroidApp && notified && !get(pageInFront)) return;
  const now = performance.now();
  if (now - (lastPlayed.get(name) ?? -Infinity) < 1000) return;
  lastPlayed.set(name, now);
  if (isAndroidApp) {
    if (get(soundSettings)[name].enabled) androidTone(CUES[name]);
    return;
  }
  invoke("play_notification_sound", { name, tone: CUES[name] }).catch(() => {});
}

/** Play the built-in tone of an event, on or off, for Settings. */
export async function previewTone(name: keyof SoundSettings): Promise<void> {
  if (isAndroidApp) androidTone(CUES[name]);
  else await invoke("preview_tone", { tone: CUES[name] });
}

function androidTone(tone: Note[]): void {
  (globalThis as { __VoIPC?: { playTone?: (notes: string) => void } }).__VoIPC?.playTone?.(JSON.stringify(tone));
}

export function playChannelSwitchSound() { playSound("channel_switch"); }
export function playUserJoinedSound() { playSound("user_joined"); }
export function playUserLeftSound() { playSound("user_left"); }
export function playDisconnectedSound() { playSound("disconnected"); }
export function playDirectMessageSound() { playSound("direct_message", true); }
/** `notified`: it is for us, and notifies too (notify-rules.ts `arrival`). */
export function playChannelMessageSound(notified: boolean) { playSound("channel_message", notified); }
export function playPokeSound() { playSound("poke", true); }
