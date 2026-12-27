// Whether the call hears us right now: the one owner of our own speaking light, in every voice
// mode. The relay never sends our voice back, so it is read from our own microphone's level.

import { invoke } from "@tauri-apps/api/core";
import { derived, get, readonly, writable } from "svelte/store";

import { heardFrom, heardNow } from "../self-heard-rules.js";
import { isMuted, isTransmitting, voiceUserId } from "./connection.js";
import { speakingUsers } from "./users.js";
import { audioLevel, vadThreshold, voiceMode } from "./voice.js";

const NO_SOUND_DB = -96;
/** ~15 Hz: the voice bar's meter shows the same level. */
const POLL_MS = 66;

const heard = writable(false);
/** The call hears us. Our own light everywhere follows it, through `speakingUsers` where a list
 *  shows us by id. */
export const selfHeard = readonly(heard);

const open = derived([isTransmitting, isMuted], ([$on, $muted]) => $on && !$muted);

function show(on: boolean): void {
  heard.set(on);
  const id = get(voiceUserId);
  // Only on a change: a new set each time would re-render every member list on screen
  if (id <= 0 || get(speakingUsers).has(id) === on) return;
  speakingUsers.update((set) => {
    const next = new Set(set);
    if (on) next.add(id);
    else next.delete(id);
    return next;
  });
}

/** Follow the microphone for as long as the app runs (VoiceKeys.svelte); returns the end of it. */
export function followOwnVoice(): () => void {
  let timer: ReturnType<typeof setInterval> | null = null;
  const stopOpen = open.subscribe((on) => {
    if (timer) clearInterval(timer);
    timer = null;
    if (!on) {
      audioLevel.set(NO_SOUND_DB);
      show(false);
      return;
    }
    let lastSound = -Infinity;
    const mine = setInterval(async () => {
      const level = await invoke<number>("get_audio_level").catch(() => NO_SOUND_DB);
      // Closed while the answer was on its way: the light is off already
      if (timer !== mine) return;
      audioLevel.set(level);
      const now = heardNow(level, heardFrom(get(voiceMode), get(vadThreshold)), lastSound, Date.now());
      lastSound = now.lastSound;
      show(now.heard);
    }, POLL_MS);
    timer = mine;
  });
  return () => {
    stopOpen();
    if (timer) clearInterval(timer);
    timer = null;
  };
}
