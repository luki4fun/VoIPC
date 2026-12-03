<script lang="ts">
  // The browser stopped the call's sound and will not start it again without
  // a click (1.15 T5.2): another app took the audio, a Bluetooth headset
  // reconnected, a phone browser went to the background, or a reload rejoined
  // the call before any click. The web backend says so with
  // "audio-context-blocked" (web/backend/audio-lifecycle.ts) and has armed
  // its resume on the next click or key anywhere, this button's included; the
  // bar goes when the sound runs again. The desktop app never sends it.
  import { onDestroy } from "svelte";
  import { listen } from "@tauri-apps/api/event";

  let blocked = $state(false);
  const unlisten = listen<{ blocked: boolean }>("audio-context-blocked", (e) => {
    blocked = !!e.payload?.blocked;
  });
  onDestroy(() => void unlisten.then((u) => u()));
</script>

{#if blocked}
  <div class="audio-resume" role="alert">
    <span>The browser paused the call's sound.</span>
    <!-- No handler of its own: the click is the gesture the browser waits
         for, and the backend's handler, armed on the window, resumes on it -->
    <button type="button" class="btn-primary">Turn sound back on</button>
  </div>
{/if}

<style>
  .audio-resume {
    position: fixed;
    top: calc(env(safe-area-inset-top, 0px) + 8px);
    left: 50%;
    transform: translateX(-50%);
    max-width: calc(100vw - 32px);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 8px 12px;
    padding: 8px 12px;
    border-radius: 8px;
    border-left: 3px solid var(--warning);
    background: var(--bg-secondary);
    color: var(--text-primary);
    font-size: var(--fs-sm);
    box-shadow: var(--shadow-menu);
    z-index: var(--z-toast);
  }
</style>
