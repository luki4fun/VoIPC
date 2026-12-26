<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { rememberConnection, autoConnect } from "../../stores/settings.js";
  import { isWeb } from "../../stores/platform.js";
  import {
    availableUpdate,
    checkForUpdate,
    checkUpdates,
    installUpdate,
    setCheckUpdates,
    updateBusy,
    updatesSupported,
    updating,
  } from "../../stores/updates.js";
  import { protocolWarning, updateOffer } from "../../update-rules.js";
  import { saveOpenServers } from "../../connect.js";
  import { voice } from "../../stores/channels.js";
  import { savedServers } from "../../stores/settings.js";
  import { connectionState } from "../../stores/connection.js";
  import { olderRelay } from "../../stores/relay.js";
  import { serverName } from "../../stores/servers.js";
  import { isAndroidApp, isWindowsApp } from "../../stores/platform.js";
  import { tellDeveloper } from "../../stores/notifications.js";
  import PerfCheckDialog from "./PerfCheckDialog.svelte";
  // Settings, About tab: connecting at start-up, updates, problems and testing, and the third-party licences.

  const updateStates = connectionState.all();
  const olderRelays = olderRelay.all();
  /** The servers connected now, each with its protocol (null: ours). */
  const connectedNow = $derived(
    [...$updateStates]
      .filter(([, s]) => s === "connected")
      .map(([id]) => ({ name: serverName(id, $savedServers), protocol: $olderRelays.get(id)?.protocol ?? null })),
  );

  function handleAutoConnectChange(e: Event) {
    const checked = (e.target as HTMLInputElement).checked;
    autoConnect.set(checked);
    invoke("set_config_bool", { key: "auto_connect", value: checked }).catch((err: any) => {
      console.error("Failed to save auto-connect setting:", err);
    });
    // The list it reopens: written now, or dropped when nothing else keeps it
    void saveOpenServers();
  }

  /** The performance check's dialog is open. */
  let perfOpen = $state(false);

  // Updates (B6): what the last "Check now" or install said
  let upToDate = $state(false);

  let updateError = $state("");

  /** An update on another protocol takes a second press: the first one only
   *  arms it (design input 5). Armed for that version only. */
  let updateArmed = $state<string | null>(null);

  /** What Settings says about an update some of them would refuse. */
  const updateWarning = $derived(
    $availableUpdate && updateOffer($availableUpdate, connectedNow) === "protocol"
      ? protocolWarning($availableUpdate, connectedNow)
      : null,
  );

  async function pressUpdate(version: string) {
    if (updateWarning && updateArmed !== version) {
      updateArmed = version;
      return;
    }
    updateArmed = null;
    updateError = await installUpdate();
  }

  /** THIRD-PARTY-NOTICES.txt, which every bundle carries beside index.html
   *  (tools/tasks/notices.mjs, R4-09): read when it is first opened.
   *  undefined: not read yet; null: not in this build. */
  let notices = $state<string | null | undefined>(undefined);

  async function loadNotices() {
    if (notices !== undefined) return;
    notices = await invoke<string | null>("third_party_notices").catch(() => null);
  }

</script>

<div class="section">
  <h4>Connection</h4>
  <label class="toggle-row">
    <input type="checkbox" checked={$autoConnect} onchange={handleAutoConnectChange} />
    <span class="toggle-label">Auto-connect to last server on startup</span>
    {#if !$rememberConnection}
      <span class="toggle-hint">Keeps the list of servers you have open, to reopen them.</span>
    {/if}
  </label>
  {#if isAndroidApp}
    <span class="toggle-hint">
      A call goes on when you leave the app. Outside a call, Android may close the connection then: messages wait until you open VoIPC again.
    </span>
  {/if}
</div>

{#if !isWeb && $updatesSupported}
  <div class="section">
    <h4>Updates</h4>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={$checkUpdates}
        onchange={(e) => void setCheckUpdates(e.currentTarget.checked)}
      />
      <span class="toggle-label">Check for updates once a day</span>
      <span class="toggle-hint">Each check asks GitHub for the newest release, so GitHub sees your address and this version.</span>
    </label>
    {#if $availableUpdate}
      {@const version = $availableUpdate.version}
      {#if updateWarning}
        <span class="toggle-hint update-warning" role="note">{updateWarning} Installing it restarts VoIPC.</span>
      {:else}
        <span class="toggle-hint">VoIPC {version} is available. Installing it restarts VoIPC.</span>
      {/if}
      <button
        class="mic-test-btn"
        class:armed={updateArmed === version}
        onclick={() => pressUpdate(version)}
        disabled={$updateBusy !== null || $voice !== null}
      >
        {$updateBusy === "installing"
          ? $updating
          : $voice !== null
            ? "Update after the call"
            : updateArmed === version
              ? `Press again to update to ${version}`
              : `Update to ${version}`}
      </button>
    {:else if $checkUpdates}
      <button
        class="mic-test-btn"
        onclick={async () => {
          updateError = await checkForUpdate();
          upToDate = !updateError && $availableUpdate === null;
        }}
        disabled={$updateBusy !== null}
      >
        {$updateBusy === "checking" ? "Checking…" : "Check now"}
      </button>
      {#if upToDate}<span class="toggle-hint">No newer VoIPC.</span>{/if}
    {/if}
    {#if updateError}<span class="toggle-hint">{updateError}</span>{/if}
  </div>
{/if}

<div class="section">
  <h4>Problems and testing</h4>
  <span class="toggle-hint">
    Something wrong, or missing? Say it in your own words. You see all of it first, and nothing leaves this
    device until you say so.
  </span>
  <button class="mic-test-btn" onclick={() => tellDeveloper.set("")}>Tell the developer…</button>
  {#if !isAndroidApp}
    <span class="toggle-hint">
      {#if isWindowsApp}
        Cameras and screen sharing have not been measured on a Windows PC with a graphics card yet. The performance
        check takes about two minutes, needs no server and sends nothing: its result, attached to an issue, helps.
      {:else}
        How well this device draws a 1080p60 share with four camera tiles beside it, and how fast it encodes. About
        two minutes, no server, nothing sent.
      {/if}
    </span>
    <button class="mic-test-btn" onclick={() => (perfOpen = true)}>Performance check…</button>
  {/if}
</div>

{#if perfOpen}<PerfCheckDialog onclose={() => (perfOpen = false)} />{/if}

<div class="section">
  <h4>Licences</h4>
  <span class="toggle-hint">VoIPC's own code is MIT. What it is built from comes with its own licences.</span>
  <details class="notices" ontoggle={(e) => e.currentTarget.open && loadNotices()}>
    <summary>Third-party notices</summary>
    {#if notices === undefined}
      <span class="toggle-hint">Reading…</span>
    {:else if notices === null}
      <span class="toggle-hint">This build carries no notices file. The licences are listed in VoIPC's README, under "License".</span>
    {:else}
      <pre class="notices-text">{notices}</pre>
    {/if}
  </details>
</div>

<style>
  .update-warning {
    color: var(--warning);
  }

  .armed {
    outline: 2px solid var(--warning);
    outline-offset: 1px;
  }

  .notices summary {
    cursor: pointer;
    font-size: 13px;
    color: var(--text-secondary);
  }

  .notices-text {
    max-height: 320px;
    overflow: auto;
    margin: 8px 0 0;
    padding: 8px;
    font-size: 11px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    background: var(--bg-tertiary);
    border-radius: 4px;
    user-select: text;
  }
</style>
