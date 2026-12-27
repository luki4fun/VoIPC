import { get, writable } from 'svelte/store';
import { addNotification } from './notifications';
import { micNotOpened, tryMicAgain } from './mic-failed';
import {
  deviceTrouble,
  headsetRoute,
  leaveVoice,
  muteForPhoneCall,
  speakerMode,
  startTransmit,
  stopTransmit,
  toggleDeafen,
  toggleMute,
  voiceMode,
} from './voice';
import { back } from './back-stack';

/** true in the browser build (web client), false in the Tauri app (desktop/Android). */
export const isWeb: boolean = __WEB__;

/** The Android app (not a browser on Android): its IPC carries no raw request
 *  body, so file bytes are staged first (`lib/files.ts`, D2-03). */
export const isAndroidApp: boolean =
  !isWeb && typeof navigator !== "undefined" && /android/i.test(navigator.userAgent);

/** The desktop app on Windows, whose cameras and share were never measured on a PC with a graphics card: its
 *  About tab says so and it asks once for the performance check (1.17). */
export const isWindowsApp: boolean =
  !isWeb && typeof navigator !== "undefined" && /windows/i.test(navigator.userAgent);

/** Whether this build reads Discord servers: the desktop app only, since a page would
 *  hand the bot's token to whatever served it. A test build's page has the wizard with
 *  `?wizard`, answered from a fixture, so its own screens get clicked. */
export const hasImporter: boolean =
  (!isWeb && !isAndroidApp) || (__SELFTEST__ && typeof location !== "undefined" && new URLSearchParams(location.search).has("wizard"));

/** true when running on Android (Tauri mobile) or, on the web client, in a
 *  mobile browser — both get the phone layout. */
export const isMobile = writable(false);

/** Whether volume key PTT is enabled. The app keeps it across starts (MainActivity), as it does
 *  the speaker pick, so the page starts from the app's answer. */
export const volumeKeyPtt = writable(keptVolumeKey());

function keptVolumeKey(): boolean {
  try {
    return (globalThis as any).__VoIPC?.getVolumeKeyPtt?.() === true;
  } catch {
    return false;
  }
}

/**
 * "Show the chat", for whichever shell is on screen. Picking a channel has to
 * do it: on a phone the channel list covers what you just asked to read, so a
 * tap that changes nothing visible reads as a tap that did nothing. A counter
 * rather than a flag because it is an event: asking twice has to arrive twice.
 */
export const showChatRequested = writable(0);

export function showChatPane(): void {
  showChatRequested.update((n) => n + 1);
}

/** "Show the share", asked again: a click on LIVE or Watch when it is on the stage already, which
 *  changes nothing else. A drawer over the stage closes. An event, so a counter too. */
export const showShareRequested = writable(0);

export function showSharePane(): void {
  showShareRequested.update((n) => n + 1);
}

/**
 * Whether the shell shows the chat now, set by the shell: the call, the mixer or the room can be
 * where it is, and the Stage's is a drawer. False, and the open conversation is not being read:
 * what arrives in it counts and sounds as in any other. True with no shell to say.
 */
export const chatOnScreen = writable(true);

/** Whether a share covers the whole window, chat and all (its viewer's fullscreen or full
 *  window, ScreenShareViewer.svelte): the shells' `chatOnScreen` is false then. */
export const shareCoversWindow = writable(false);

// Detect platform on init.
// Primary: check user agent for "Android" (always present in Android WebView).
// Secondary: check for our Kotlin JS bridge (__VoIPC) injected by MainActivity.kt.
if (typeof window !== 'undefined') {
  const isAndroid = /android/i.test(navigator.userAgent)
    || typeof (window as any).__VoIPC !== 'undefined';
  // Web: any phone gets the phone layout (iPhone Safari has no "Android" in
  // its UA; iPadOS masquerades as a Mac, hence the coarse-pointer fallback)
  const isPhoneBrowser = isWeb && (
    /iPhone|iPad|iPod|Mobile/i.test(navigator.userAgent)
    || (window.matchMedia?.('(pointer: coarse)').matches && window.innerWidth < 900)
  );
  isMobile.set(isAndroid || isPhoneBrowser);

  // A test build's page has Back as well: a browser lane presses it (test-ui.mjs)
  if (__SELFTEST__) (window as any).__voipc_back = () => back();

  // Register global JS bridge functions for Android native → WebView communication.
  // These are called from MainActivity.kt via evaluateJavascript(). The web
  // client has no native side, so an Android browser gets none of them.
  if (isAndroid && !isWeb) {
    // System Back (MainActivity.kt): close the topmost open layer. True when
    // something took the press; false sends the app to the background.
    (window as any).__voipc_back = () => back();

    // Volume key PTT press/release.
    //
    // Through the shared actions, which also set `isTransmitting` — invoking
    // the commands directly opened the microphone without anything in the UI
    // knowing, so the voice bar showed nothing and the voice-activation
    // auto-start could not tell the mic was already open.
    //
    // Only where a press talks: a release in the other modes would close the
    // microphone they hold open.
    (window as any).__voipc_ptt_press = () => {
      if (get(voiceMode) === 'ptt') void startTransmit();
    };
    (window as any).__voipc_ptt_release = () => {
      if (get(voiceMode) === 'ptt') void stopTransmit();
    };

    // Notification action: the call notification's button. It is the call's,
    // so it ends the call — leaving voice, not the server, and not the other
    // servers that are open.
    (window as any).__voipc_disconnect = () => {
      void leaveVoice();
    };

    // Notification actions: toggle mute / deafen. The result has to be fed back
    // into the stores — the button and our own row in the member list both read
    // them, and nothing else in the app learns about a toggle made from the
    // notification shade.
    (window as any).__voipc_toggle_mute = () => {
      void toggleMute();
    };

    (window as any).__voipc_toggle_deafen = () => {
      void toggleDeafen();
    };

    // A phone call was answered or dialled while in voice (MainActivity's
    // focus watch). Mute only: never the toggle above, which would unmute
    // somebody who had already muted.
    (window as any).__voipc_mute_for_call = () => {
      void muteForPhoneCall();
    };

    // Where the call is heard, after every route pick: "headset", "speaker"
    // or "earpiece". The speaker button follows it.
    (window as any).__voipc_audio_route = (route: string) => {
      headsetRoute.set(route === 'headset');
      if (route === 'speaker' || route === 'earpiece') speakerMode.set(route === 'speaker');
    };

    // The microphone was granted on joining (MainActivity asks then, not at
    // start). The capture the join opened before the answer failed: voice
    // activation opens it again now (VoiceKeys.svelte), push to talk at the
    // next press, which one still held from before the question is not.
    (window as any).__voipc_mic_granted = () => {
      void stopTransmit().then(tryMicAgain);
    };

    // Permission denial feedback from MainActivity
    (window as any).__voipc_permission_denied = (permission: string) => {
      if (permission === 'RECORD_AUDIO') {
        // In the one toast the failed open has: nothing opens it until it is allowed
        const error = "Android is blocking the microphone: allow VoIPC to use it in Settings \u2192 Apps \u2192 VoIPC";
        deviceTrouble({ device: "mic", error });
        micNotOpened(error);
      } else if (permission === 'POST_NOTIFICATIONS') {
        addNotification("Notifications are off for VoIPC, so a call or a new message shows none. Turn them on in Settings \u2192 Apps \u2192 VoIPC.", "warning");
      }
    };
  }
}
