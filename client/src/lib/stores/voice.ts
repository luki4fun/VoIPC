import { get, writable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";

import { voice, voiceServer } from "./channels.js";
import { isDeafened, isMuted, isTransmitting, setSelfDeafened, setSelfMuted } from "./connection.js";
import type { DeviceTrouble } from "../device-notice-rules.js";
import { failureOf } from "../failure-rules.js";
import { deviceFailed } from "./device-notice.js";
import { micFailed, micLost, micNotOpened, micOpened, micSeatChanged, tryMicAgain } from "./mic-failed.js";
import { clearMixer } from "./mixer.js";
import { addNotification, removeNotification } from "./notifications.js";
import { resetRoom } from "./room.js";
import { resetScreenShareState } from "./screenshare.js";
import { voiceRestriction } from "./restrictions.js";
import { noiseSuppression, type AppConfig } from "./settings.js";
import { playChannelSwitchSound } from "../sounds.js";
import { speakingUsers } from "./users.js";
import { transmitOrder } from "../transmit-order.js";

export type VoiceMode = "ptt" | "vad" | "always_on";

/** Current voice activation mode. */
export const voiceMode = writable<VoiceMode>("ptt");

// The Android app's volume key is the talk key only where a press talks (MainActivity)
voiceMode.subscribe((mode) => (globalThis as any).__VoIPC?.setPushToTalk?.(mode === "ptt"));

/** VAD threshold in dB (typically -60 to 0). */
export const vadThreshold = writable<number>(-40);

/** Current audio input level in dB. Updated periodically from backend. */
export const audioLevel = writable<number>(-96);

/**
 * Android: the user's pick between the loudspeaker (true, the default) and the
 * earpiece. The app keeps it across starts (MainActivity), so the page starts
 * from the app's answer.
 */
export const speakerMode = writable<boolean>(rememberedSpeaker());

/** Android: a headset (wired, USB or Bluetooth) carries the call, whatever the pick above says. */
export const headsetRoute = writable<boolean>(false);

function rememberedSpeaker(): boolean {
  try {
    const on = (globalThis as any).__VoIPC?.getSpeakerphone?.();
    return typeof on === "boolean" ? on : true;
  } catch {
    return true;
  }
}

// ── Actions ────────────────────────────────────────────────────────────────
//
// Opening the microphone, muting and deafening, from one place.
//
// These lived in VoiceControls until a second layout needed them: its voice
// buttons are in a user panel in the corner, and there is no bar. Copying the
// four functions into it would have been two writers for the same four pieces
// of state, which is the bug class the mixer had — so they moved here instead,
// the way stores/mixer.ts is the single writer for volume and effects.
//
// Everything that opens a microphone now goes through here: the voice bar, the
// phone's push-to-talk button, the window key handlers in VoiceKeys.svelte, the
// tray menu and the OS-wide hotkeys.

/** In no voice channel on any server, nothing may open the microphone. */
function voiceDisabled(): boolean {
  return get(voice) === null;
}

/**
 * Leave the voice channel and stay on the server: the lobby, channel 0, is
 * where the server keeps everyone who is in no voice channel.
 *
 * The one writer of that join. Every "leave voice" there is — the voice panel,
 * the classic voice bar, the phone's call notification — comes here, so none
 * of them can forget the guard: joining the lobby from the lobby is not a
 * no-op on the server, which announces a leave and a join again and spends a
 * join token on it.
 *
 * Once the leave is sent the call is over here, as the backend's is (it closed the
 * microphone and the speakers before the server's answer, dive 6 F10): the voice panel and
 * the phone's call notification go now, not when the relay confirms the lobby, which one
 * that does not answer never does (A-2). The lobby's list, when it comes, finds no call
 * here and changes nothing about voice (App.svelte `user-list`).
 */
export async function leaveVoice(): Promise<void> {
  const seat = get(voice);
  if (!seat) return;
  try {
    await invoke("join_channel", { server: seat.server, channelId: 0, password: null });
  } catch (e) {
    addNotification(`Could not leave the voice channel: ${e}`, "error");
    return;
  }
  // Unless the call moved meanwhile: a seat confirmed since is the user's next call
  const now = get(voice);
  if (now?.server !== seat.server || now.channelId !== seat.channelId) return;
  voice.set(null);
  dropPhoneCallNote();
  // The cue the lobby's confirmation used to play: that one now finds no call to end
  playChannelSwitchSound();
}

// Everything that belongs to the call rather than to a server goes when the
// call ends or moves to another server: the room, the mixer's lanes (keyed by
// that server's user ids), the screen shares, who is speaking. The microphone
// too — the backend stopped the capture, and `isTransmitting` going false is
// also what lets VoiceKeys re-open it on the new server in voice-activation
// or always-open mode. Recent speakers are roster.ts's, on the same store.
let lastVoiceServer: string | null = null;
voiceServer.subscribe((server) => {
  if (server === lastVoiceServer) return;
  lastVoiceServer = server;
  isTransmitting.set(false);
  tryMicAgain();
  resetRoom();
  clearMixer();
  resetScreenShareState();
  speakingUsers.set(new Set());
});

// Opens and closes in the order asked (see transmit-order.ts): a key released
// while the device is still opening closes it once it is open.
const transmit = transmitOrder(
  async () => {
    try {
      await invoke("start_transmit");
      isTransmitting.set(true);
      micOpened();
    } catch (e) {
      console.error("Failed to start transmit:", e);
      // Push to talk asks again by itself, at the next press
      if (get(voiceMode) !== "ptt") micNotOpened(e);
    }
  },
  async () => {
    if (!get(isTransmitting)) return;
    try {
      await invoke("stop_transmit");
      // With it ends the opening of a lost one again, so nobody would say that it is back.
      // Only the desktop app holds the microphone, and goes on, between two presses
      const holds = !__WEB__ && !(globalThis as any).__VoIPC && get(voiceMode) === "ptt";
      if (get(micFailed)?.why === "lost" && !holds) tryMicAgain();
      isTransmitting.set(false);
    } catch (e) {
      console.error("Failed to stop transmit:", e);
    }
  },
);

/** A microphone or speaker in trouble, as the backend or the phone says it. */
export function deviceTrouble(trouble: DeviceTrouble): void {
  deviceFailed(trouble, get(voiceMode) === "ptt", tryMicAgain);
  if (trouble.device !== "mic") return;
  if (trouble.retrying) micLost();
  else if (get(micFailed)?.why === "lost" && failureOf(trouble.error).code === "mic_refused") {
    // Taken back in the middle of the call: the backend has given up. Said before the stop,
    // or voice activation would ask again at once
    micNotOpened(trouble.error);
    void stopTransmit();
  }
}

export async function startTransmit(): Promise<void> {
  // Muted, both backends treat a start as done without opening anything, and
  // `isTransmitting` would then claim a microphone nobody opened — so voice
  // activation, which waits for it to go false, never opened it after unmute.
  // A restriction is not a mute (that one goes across servers, is kept and is
  // announced), and the relay would drop what we sent.
  if (voiceDisabled() || get(isMuted) || get(voiceRestriction)?.voice) return;
  return transmit.start();
}

export function stopTransmit(): Promise<void> {
  return transmit.stop();
}

export async function toggleMute(): Promise<void> {
  try {
    // setSelfMuted, not isMuted.set: the server deliberately skips echoing a
    // mute back to the session that caused it, so our own row in the member
    // list has to be patched here or it stays stale until the next UserList.
    setSelfMuted(await invoke<boolean>("toggle_mute"));
  } catch (e) {
    console.error("Failed to toggle mute:", e);
  }
}

/** The phone's talk button while a mute or a deafen keeps the microphone shut: both go off. */
export async function unsilence(): Promise<void> {
  if (get(isDeafened)) await toggleDeafen();
  if (get(isMuted)) await toggleMute();
}

/** The word that a phone call muted us. It waits for the person, who is on the phone as it comes,
 *  until they unmute or leave the call; not for the connection, which the phone call may cut. */
let phoneCallNote: number | null = null;

function dropPhoneCallNote(): void {
  if (phoneCallNote !== null) removeNotification(phoneCallNote);
  phoneCallNote = null;
}
isMuted.subscribe((muted) => {
  if (!muted) dropPhoneCallNote();
});

/**
 * Android: a phone call took the microphone. Mutes, and only ever mutes: no
 * path from here unmutes, the user does that when they are back. Through the
 * `set_mute` command (1.15), which sets and never toggles.
 */
export async function muteForPhoneCall(): Promise<void> {
  try {
    // Sets, never toggles: a tap of the user's own racing it cannot unmute
    const now = await invoke<boolean>("set_mute", { muted: true });
    const was = get(isMuted);
    setSelfMuted(now);
    if (now && !was) phoneCallNote = addNotification("Muted for the phone call. Unmute when you are back.", "info", 0);
  } catch (e) {
    console.error("Failed to mute for the phone call:", e);
  }
}

export async function toggleDeafen(): Promise<void> {
  try {
    setSelfDeafened(await invoke<boolean>("toggle_deafen"));
  } catch (e) {
    console.error("Failed to toggle deafen:", e);
  }
}

export async function toggleNoiseSuppression(): Promise<void> {
  try {
    noiseSuppression.set(await invoke<boolean>("toggle_noise_suppression"));
    // The desktop moves a voice threshold still at one setting's default to
    // the other's (W4R-3): show the one it now uses. Desktop only: the
    // browser's gate is level-only at -40 either way, and its load_config
    // re-applies every setting
    if (!__WEB__) {
      vadThreshold.set((await invoke<AppConfig>("load_config")).vad_threshold_db);
    }
  } catch (e) {
    console.error("Failed to toggle noise suppression:", e);
  }
}

/** Android only: route playback to the loudspeaker instead of the earpiece. */
export function toggleSpeaker(): void {
  // A headset has the call: the pick would change nothing that is heard
  if (get(headsetRoute)) return;
  const next = !get(speakerMode);
  try {
    (window as any).__VoIPC?.setSpeakerphone(next);
    speakerMode.set(next);
  } catch (e) {
    console.error("Failed to toggle speaker:", e);
  }
}

export async function setVoiceMode(mode: VoiceMode): Promise<void> {
  voiceMode.set(mode);
  try {
    await invoke("set_voice_mode", { mode });
  } catch (e) {
    console.error("Failed to set voice mode:", e);
  }
  // A microphone that failed in the mode before starts afresh in this one
  micSeatChanged();
  // Reset transmit state on a mode change: if the key was held across the
  // switch its release event never arrives, because the handler it would have
  // reached is no longer registered.
  await stopTransmit();
}
