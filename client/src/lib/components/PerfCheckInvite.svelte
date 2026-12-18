<script lang="ts">
  // The Windows app asks once whether to run the performance check (1.17): cameras and the
  // share were never measured on a Windows PC with a graphics card, and a volunteer's result is
  // how they will be. A bar under every dialog, a while after start, never during a call and
  // never while the connect dialog covers the window (the bar would sit under it, unanswerable);
  // either answer is final (`perf_check_asked`), and Settings > About has the check any time.
  import { onDestroy } from "svelte";
  import { isWindowsApp } from "../stores/platform.js";
  import { uiPrefs, uiPrefsReady, updateUiPrefs } from "../stores/ui-prefs.js";
  import { voice } from "../stores/channels.js";
  import { serverAddress } from "../stores/connection.js";
  import { showConnectDialog } from "../connect.js";
  import PerfCheckDialog from "./settings/PerfCheckDialog.svelte";

  /** How long after start the bar may show: past the first-run screens and the first connect. */
  const AFTER_START_MS = 20_000;

  let settled = $state(false);
  const timer = setTimeout(() => (settled = true), AFTER_START_MS);
  onDestroy(() => clearTimeout(timer));

  let checkOpen = $state(false);

  const ask = $derived(
    isWindowsApp &&
      settled &&
      $uiPrefsReady &&
      !$uiPrefs.perf_check_asked &&
      $voice === null &&
      // The connect dialog's own condition (App.svelte): while it is up, the bar waits
      !!$serverAddress &&
      !$showConnectDialog &&
      !checkOpen,
  );

  function answer(run: boolean): void {
    updateUiPrefs((p) => {
      p.perf_check_asked = true;
    });
    checkOpen = run;
  }
</script>

{#if ask}
  <div class="perf-invite" role="note">
    <span>
      Help test VoIPC on Windows: a two-minute performance check measures cameras and screen sharing on this PC. Nothing
      is sent unless you attach its result to an issue.
    </span>
    <span class="actions">
      <button type="button" class="btn-primary" onclick={() => answer(true)}>Run the check</button>
      <button type="button" class="btn-secondary" onclick={() => answer(false)}>Not now</button>
    </span>
  </div>
{/if}

{#if checkOpen}<PerfCheckDialog onclose={() => (checkOpen = false)} />{/if}

<style>
  .perf-invite {
    position: fixed;
    bottom: calc(env(safe-area-inset-bottom, 0px) + 12px);
    left: 50%;
    transform: translateX(-50%);
    max-width: min(640px, calc(100vw - 32px));
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 8px 12px;
    padding: 8px 12px;
    border-radius: 8px;
    border-left: 3px solid var(--accent);
    background: var(--bg-secondary);
    color: var(--text-primary);
    font-size: var(--fs-sm);
    box-shadow: var(--shadow-menu);
    z-index: var(--z-floating);
  }

  .actions {
    display: flex;
    gap: 8px;
  }
</style>
