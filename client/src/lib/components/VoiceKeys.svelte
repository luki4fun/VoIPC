<script lang="ts">
  // Everything that opens the microphone without anybody clicking: the
  // push-to-talk key, the mute and deafen keys, the tray menu, the OS-wide hotkeys,
  // and voice activation and always on, which open it with the call. Our own
  // speaking light runs for as long as this does (stores/self-heard.ts).
  //
  // No markup. It lives in App.svelte, *outside* whichever layout is on screen,
  // and that placement is the whole point: switching layout destroys and rebuilds
  // the shell, so a user who changes it mid-call would otherwise either lose
  // push-to-talk or end up with two keydown handlers racing start_transmit
  // against stop_transmit. This was part of VoiceControls until the second
  // layout, which has no voice bar to hang it on.

  import { listen } from "@tauri-apps/api/event";
  import { onMount, onDestroy } from "svelte";

  import { connectionState, isMuted, isTransmitting } from "../stores/connection.js";
  import { voice, voiceServer } from "../stores/channels.js";
  import { voiceRestriction } from "../stores/restrictions.js";
  import { micFailed, micRetryIn, micSeatChanged } from "../stores/mic-failed.js";
  import { followOwnVoice } from "../stores/self-heard.js";
  import { askGlobalKeys } from "../stores/global-keys.js";
  import { audioSetupOpen, deafenKey, muteKey, pttKey, pttHoldMode } from "../stores/settings.js";
  import { keyOwner, matchesBinding, onePress, parseBinding, pressesControl, shortcutOf } from "../keybind.js";
  import {
    startTransmit,
    stopTransmit,
    toggleDeafen,
    toggleMute,
    voiceMode,
  } from "../stores/voice.js";

  // All of this is about the call, on whichever server carries it — not the
  // server on screen, which may be one we are only reading.
  const voiceState = connectionState.at(voiceServer);

  // In no voice channel on any server there is nothing to talk into
  let voiceDisabled = $derived($voice === null);

  // VAD/AlwaysOn: auto-start transmit when in a voice channel.
  //
  // Not while the audio setup is up: it is using the capture device for its
  // own meter, and `start_mic_test` refuses to run while we transmit — so
  // without this guard the wizard's microphone step would be dead exactly
  // for the people who most need it to work.
  //
  // A new connection starts with no capture task, and voice moving to another
  // server stops the old one: `isTransmitting` goes false with it (voice.ts),
  // which is what re-arms this.
  const wantsMic = $derived(
    $voiceMode !== "ptt" &&
      !voiceDisabled &&
      $voiceState === "connected" &&
      !$isMuted &&
      !$voiceRestriction?.voice &&
      !$audioSetupOpen,
  );
  // One that did not open (busy, absent) is tried again every few seconds, but
  // only while all of the above holds: a refused one waits for the person, and
  // leaving, muting or another mode ends the trying (stores/mic-failed.ts).
  $effect(() => {
    if (!wantsMic || $isTransmitting) return;
    const wait = micRetryIn($micFailed);
    if (wait === null) return;
    if (wait === 0) {
      startTransmit();
      return;
    }
    const timer = setTimeout(startTransmit, wait);
    return () => clearTimeout(timer);
  });
  // The call, or the mute or audio setup it failed before, is over: its failure
  // is no longer what is so. (Another mode: `setVoiceMode`.)
  const seat = $derived($voice && `${$voice.server} ${$voice.channelId}`);
  const paused = $derived(seat === null || $audioSetupOpen || ($isMuted && !$isTransmitting));
  $effect(() => {
    void seat;
    void paused;
    micSeatChanged();
  });

  // Check if a keyup event should stop PTT.
  // In trigger mode: stop when the trigger key is released.
  // In hold mode with modifiers: stop when a required modifier is released.
  // In hold mode without modifiers: stop when the trigger key is released.
  function shouldStopPtt(e: KeyboardEvent): boolean {
    const { ctrl, alt, shift, code } = parseBinding($pttKey);
    if ($pttHoldMode && (ctrl || alt || shift)) {
      // Hold mode with modifiers — stop when any required modifier is released
      if (ctrl && e.key === "Control") return true;
      if (alt && e.key === "Alt") return true;
      if (shift && e.key === "Shift") return true;
      return false;
    }
    // Trigger mode, or no modifiers — stop when the trigger key is released
    return e.code === code;
  }

  // Mute and deafen by key, from this window or the system-wide keys: one press, one toggle
  const isNewPress = onePress();
  function toggleByKey(which: "mute" | "deafen") {
    if (!isNewPress(which, performance.now())) return;
    if (which === "mute") toggleMute();
    else toggleDeafen();
  }

  /** The browser's Ctrl+D in a text field edits the text on a Mac (`shortcutOf`). */
  const mac = __WEB__ && /mac/i.test(navigator.platform);

  // Window-level keyboard PTT and shortcuts (fallback when app is focused)
  let keydownHandler: ((e: KeyboardEvent) => void) | null = null;
  let keyupHandler: ((e: KeyboardEvent) => void) | null = null;
  let toggleUnlisten: Array<() => void> = [];

  onMount(() => {
    void askGlobalKeys();
    const stopFollowing = followOwnVoice();
    toggleUnlisten.push(stopFollowing);

    keydownHandler = (e: KeyboardEvent) => {
      const owner = keyOwner(e.target instanceof HTMLElement ? e.target : null);

      // Mute and deafen, which types nothing: before the text field's own keys. The talk key
      // wins over them: Ctrl+M would otherwise mute the microphone the same press opened
      const talk = $voiceMode === "ptt" ? $pttKey : null;
      const shortcut = shortcutOf(e, owner, { talk, mute: $muteKey, deafen: $deafenKey }, mac);
      if (shortcut) {
        e.preventDefault();
        if (shortcut !== "held") toggleByKey(shortcut);
        return;
      }

      // Typing is the field's; Space and Enter on a control the keyboard
      // moved to are that control's (lib/keybind.ts keyOwner)
      if (owner === "text") return;

      // PTT key — only in PTT mode, and only in a call: outside one there is
      // nothing to open, and the key goes back to being Space
      if ($voiceMode === "ptt" && $voice !== null && !pressesControl(e, owner) && matchesBinding(e, $pttKey) && !e.repeat) {
        e.preventDefault();
        startTransmit();
      }
    };

    keyupHandler = (e: KeyboardEvent) => {
      // No input/textarea guard here (unlike keydown): releasing the PTT
      // key must always stop the mic, even if focus moved into the chat
      // box while it was held. Not gated on $isTransmitting either: a start
      // still opening the device is not transmitting yet, and has to be
      // told (stores/voice.ts).

      // Stop transmit when the released key breaks the PTT binding. A
      // button activates on Space's *keyup*, so a control the keyboard is on
      // keeps the event — stopping is still right either way.
      if ($voiceMode === "ptt" && shouldStopPtt(e)) {
        const owner = keyOwner(e.target instanceof HTMLElement ? e.target : null);
        if (owner === "none") e.preventDefault();
        stopTransmit();
      }
    };

    window.addEventListener("keydown", keydownHandler);
    window.addEventListener("keyup", keyupHandler);
    // In a browser the window keys are the only keys: switch away while
    // holding push-to-talk and the release goes to another window, leaving
    // the mic open. The desktop app lets go in its backend when the window
    // loses focus, unless its OS-wide hook saw the press and so sees the
    // release (global_keys.rs `window_lost_focus`, dive 6 F2).
    if (__WEB__) window.addEventListener("blur", releaseOnBlur);

    // Tray menu and global hotkeys request toggles via these events —
    // routed through the same functions so UI + server stay in sync
    listen("toggle-mute-request", () => toggleByKey("mute")).then((fn) =>
      toggleUnlisten.push(fn),
    );
    listen("toggle-deafen-request", () => toggleByKey("deafen")).then((fn) =>
      toggleUnlisten.push(fn),
    );
  });

  function releaseOnBlur() {
    if ($voiceMode === "ptt") stopTransmit();
  }

  onDestroy(() => {
    if (keydownHandler) window.removeEventListener("keydown", keydownHandler);
    if (keyupHandler) window.removeEventListener("keyup", keyupHandler);
    window.removeEventListener("blur", releaseOnBlur);
    toggleUnlisten.forEach((fn) => fn());
  });
</script>
