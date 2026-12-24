<script lang="ts">
  import { backdrop, dialog } from "../actions/dialog.js";
  import { roving } from "../actions/roving.js";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { onDestroy } from "svelte";
  import { connectionState } from "../stores/connection.js";
  import { testLabel, testSource } from "../spatial.js";
  import { addNotification } from "../stores/notifications.js";
  import { isMobile, isWeb } from "../stores/platform.js";
  import { loadDevices as loadDeviceLists } from "../stores/audio-devices.js";
  import { micTesting, stopMicTest } from "../stores/mic-test.js";
  import Icon from "./Icons.svelte";
  import { settingsAsk } from "../stores/channel-ui.js";
  import { get } from "svelte/store";
  import { buildHash, buildLine, buildTime } from "../build-info.js";
  import FilesTab from "./settings/FilesTab.svelte";
  import AppearanceTab from "./settings/AppearanceTab.svelte";
  import AboutTab from "./settings/AboutTab.svelte";
  import SoundsTab from "./settings/SoundsTab.svelte";
  import PrivacyTab from "./settings/PrivacyTab.svelte";
  import GamesTab from "./settings/GamesTab.svelte";
  import VoiceTab from "./settings/VoiceTab.svelte";

  let { onclose }: { onclose: () => void } = $props();

  // What used to be one General tab of 25-30 controls and some twenty hints,
  // split by what somebody comes to Settings to do
  type Tab = "voice" | "appearance" | "sounds" | "privacy" | "files" | "games" | "about";
  let activeTab = $state<Tab>(get(settingsAsk)?.tab ?? "voice");
  let panelBody = $state<HTMLElement | null>(null);
  // Asked for again while it is open; a tab without a place has nobody else to clear it
  $effect(() => {
    const ask = $settingsAsk;
    if (!ask) return;
    activeTab = ask.tab;
    if (ask.tab === "voice" && !ask.place) settingsAsk.set(null);
  });

  // Game SDK (desktop only): the local port a game mod connects to
  let sdkEnabled = $state(false);
  let sdkPort = $state(39987);
  let sdkOrigins = $state("");
  /** The two things a game may do *to* the player rather than for them. */
  let sdkBeacon = $state(false);
  let sdkTransmit = $state(false);
  let sdkMumble = $state(false);
  let sdkConnected = $state(false);
  let sdkGame = $state("");
  /** False where the SDK is compiled out (Android), so the section stays hidden. */
  let sdkAvailable = $state(false);
  /** Why the port could not be taken; empty while the listener is fine. */
  let sdkError = $state("");

  async function loadSdkStatus() {
    if (isWeb) return;
    try {
      const status = await invoke<{
        available: boolean;
        enabled: boolean;
        port: number;
        origins: string[];
        beaconAllowed: boolean;
        transmitAllowed: boolean;
        mumblelink: boolean;
        connected: boolean;
        game: string;
        error: string | null;
      }>("get_sdk_status");
      sdkAvailable = status.available;
      sdkEnabled = status.enabled;
      sdkPort = status.port;
      sdkOrigins = status.origins.join("\n");
      sdkBeacon = status.beaconAllowed ?? false;
      sdkTransmit = status.transmitAllowed ?? false;
      sdkMumble = status.mumblelink ?? false;
      // A game that connected before this panel opened sent its event to nobody
      sdkConnected = status.connected;
      sdkGame = status.game;
      sdkError = status.error ?? "";
    } catch (e) {
      console.error("Failed to read the game SDK status:", e);
    }
  }

  async function setSdk(change: {
    enabled?: boolean;
    port?: number;
    origins?: string;
    beaconAllowed?: boolean;
    transmitAllowed?: boolean;
    mumblelink?: boolean;
  }) {
    if (change.enabled !== undefined) sdkEnabled = change.enabled;
    if (change.port !== undefined) sdkPort = change.port;
    if (change.origins !== undefined) sdkOrigins = change.origins;
    if (change.beaconAllowed !== undefined) sdkBeacon = change.beaconAllowed;
    if (change.transmitAllowed !== undefined) sdkTransmit = change.transmitAllowed;
    if (change.mumblelink !== undefined) sdkMumble = change.mumblelink;
    try {
      await invoke("set_sdk_config", {
        enabled: change.enabled ?? null,
        port: change.port ?? null,
        beaconAllowed: change.beaconAllowed ?? null,
        transmitAllowed: change.transmitAllowed ?? null,
        mumblelink: change.mumblelink ?? null,
        origins:
          change.origins === undefined
            ? null
            : change.origins
                .split("\n")
                .map((o) => o.trim())
                .filter((o) => o.length > 0),
      });
    } catch (e) {
      addNotification(`Failed to save the game integration settings: ${e}`, "error");
      loadSdkStatus();
    }
  }

  async function loadDevices() {
    try {
      await loadDeviceLists();
    } catch (e) {
      console.error("Failed to load devices:", e);
      addNotification(`Failed to load audio devices: ${e}`, "error");
    }
  }

  // --- Sound settings helpers ---

  // A browser grants notifications only from a click (H5-13)
  let notifyPermission = $state(
    typeof Notification === "undefined" ? "denied" : Notification.permission,
  );
  async function askNotifyPermission() {
    notifyPermission = await Notification.requestPermission();
  }

  // --- Mic test (settings-panel level meter, independent of VAD/calls) ---

  // --- Spatial test: a synthetic voice orbits you through the real mixer ---

  let spatialTest = $state<{ mode: "2d" | "3d"; started: number } | null>(null);
  let spatialTestWhere = $state("");
  let spatialTestPos = $state<[number, number, number]>([0, 3, 0]);
  let spatialTestTimer: ReturnType<typeof setInterval> | null = null;
  // On the desktop the test is mixed into a connection's voice mixer — the
  // call's, else any open one's; the browser's audio graph stands on its own.
  const connectionStates = connectionState.all();
  let canSpatialTest = $derived(
    isWeb || [...$connectionStates.values()].some((s) => s === "connected"),
  );

  function tickSpatialTest() {
    if (!spatialTest) return;
    const t = (performance.now() - spatialTest.started) / 1000;
    spatialTestWhere = testLabel(spatialTest.mode, t);
    spatialTestPos = testSource(spatialTest.mode, t).pos;
  }

  async function startSpatialTest(mode: "2d" | "3d") {
    try {
      await invoke("start_spatial_test", { mode });
      if (destroyed) {
        invoke("stop_spatial_test").catch(() => {});
        return;
      }
      spatialTest = { mode, started: performance.now() };
      if (!spatialTestTimer) spatialTestTimer = setInterval(tickSpatialTest, 100);
      tickSpatialTest();
    } catch (e) {
      addNotification(`Spatial test failed: ${e}`, "error");
    }
  }

  function stopSpatialTest() {
    if (spatialTestTimer) clearInterval(spatialTestTimer);
    spatialTestTimer = null;
    spatialTest = null;
    invoke("stop_spatial_test").catch(() => {});
  }

  // Losing the connection takes the desktop mixer with it
  $effect(() => {
    if (!canSpatialTest && spatialTest) stopSpatialTest();
  });

  /** A test still starting when the panel closes stops itself on arrival. */
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    if ($micTesting) void stopMicTest();
    if (spatialTest) stopSpatialTest();
  });

  // Load devices on mount (skip on mobile — only default device available)
  if (!$isMobile) loadDevices();
  loadSdkStatus();

  // A game connecting or leaving shows up live in the panel
  // Two kinds of update share this event: a game connecting or leaving, and
  // the listener failing (or managing) to bind. Merge by what is present.
  const sdkUnlisten = listen<{
    connected?: boolean;
    game?: string;
    error?: string | null;
  }>("sdk-status", (event) => {
    if (event.payload.connected !== undefined) {
      sdkConnected = event.payload.connected;
      sdkGame = event.payload.game ?? "";
    }
    if ("error" in event.payload) sdkError = event.payload.error ?? "";
  });
  onDestroy(() => {
    sdkUnlisten.then((off) => off()).catch(() => {});
  });
  /**
   * Hand the build line over for a bug report. If the clipboard is blocked —
   * it is, in a webview without a user gesture on some platforms — put it in a
   * notification instead, where it can at least be read off the screen.
   */
  async function copyBuildLine() {
    try {
      await navigator.clipboard.writeText(buildLine());
      addNotification("Build copied", "info", 2000);
    } catch {
      addNotification(buildLine(), "info", 10000);
    }
  }

  const tabs = $derived<{ id: Tab; label: string }[]>([
    { id: "voice", label: "Voice & video" },
    { id: "appearance", label: "Appearance" },
    ...(!$isMobile || (isWeb && notifyPermission === "default")
      ? [{ id: "sounds" as Tab, label: "Sounds & alerts" }]
      : []),
    { id: "privacy", label: "Privacy & data" },
    { id: "files", label: "Files" },
    ...(!isWeb && sdkAvailable ? [{ id: "games" as Tab, label: "Games" }] : []),
    { id: "about", label: "About" },
  ]);
</script>

<div class="overlay" role="presentation" onclick={backdrop(onclose)}>
  <div class="panel" use:dialog={{ onclose }}>
    <div class="panel-header">
      <h3>Settings</h3>
      <button class="close-btn" onclick={onclose} title="Close" aria-label="Close settings"><Icon name="close" size={18} /></button>
    </div>

    <div class="tabs" role="tablist" aria-label="Settings" use:roving>
      {#each tabs as t (t.id)}
        <button
          class="tab"
          class:active={activeTab === t.id}
          role="tab"
          aria-selected={activeTab === t.id}
          onclick={() => {
            activeTab = t.id;
            // Each tab from its top, not where the last one was scrolled to
            panelBody?.scrollTo({ top: 0 });
          }}
        >{t.label}</button>
      {/each}
    </div>

    <!-- Only this part scrolls: the title, the close button and the tabs stay
         on screen however long a tab is -->
    <div class="panel-body" bind:this={panelBody}>
    {#if activeTab === "voice"}
      <VoiceTab {onclose} {spatialTest} {spatialTestWhere} {spatialTestPos} {canSpatialTest} {startSpatialTest} {stopSpatialTest} />
    {/if}

    {#if activeTab === "games"}
      <GamesTab
        {sdkEnabled}
        {sdkPort}
        {sdkOrigins}
        {sdkBeacon}
        {sdkTransmit}
        {sdkMumble}
        {sdkConnected}
        {sdkGame}
        {sdkAvailable}
        {sdkError}
        {setSdk}
      />
    {/if}

    {#if activeTab === "about"}
      <AboutTab />
    {/if}

    {#if activeTab === "sounds"}
      <SoundsTab {notifyPermission} {askNotifyPermission} />
    {/if}

    {#if activeTab === "privacy"}
      <PrivacyTab />
    {/if}

    {#if activeTab === "files"}
      <FilesTab {onclose} />
    {/if}

    {#if activeTab === "appearance"}
      <AppearanceTab />
    {/if}

    <!-- Outside every tab on purpose: which build this is has to be readable
         without knowing which tab to look under. -->
    <button
      class="build-stamp"
      onclick={copyBuildLine}
      title={`Built from ${buildHash} at ${buildTime}. Click to copy.`}
    >{buildLine()}</button>
    </div>
  </div>
</div>

<style>
  .panel :global(.toggle-hint.device-missing) {
    padding-left: 0;
    margin-bottom: 6px;
    color: var(--warning);
  }

  .overlay {
    position: fixed;
    inset: 0;
    background: var(--scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: var(--z-settings);
  }

  .panel {
    display: flex;
    flex-direction: column;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 24px 24px 0;
    width: min(640px, 92vw);
    max-height: min(80vh, calc(100dvh - 32px));
    overflow: hidden;
  }

  .panel-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding-bottom: 24px;
  }

  .panel-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    margin-bottom: 16px;
  }

  h3 {
    font-size: var(--fs-xl);
    color: var(--text-primary);
  }

  .close-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    background: transparent;
    color: var(--text-secondary);
    padding: 4px;
    border-radius: 4px;
  }

  .close-btn:hover {
    color: var(--text-primary);
  }

  /* Tabs */
  /* Six tabs do not fit a phone: the row scrolls sideways instead of wrapping */
  /* Every tab on screen: a row that scrolled hid About (the version and the
     updates) past the edge with nothing to say it was there. Where six do
     not fit in one row they take two. */
  .tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 0;
    margin-bottom: 20px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .tab {
    background: transparent;
    color: var(--text-secondary);
    font-size: var(--fs-body);
    padding: 8px 12px;
    white-space: nowrap;
    flex-shrink: 0;
    border: none;
    border-bottom: 2px solid transparent;
    cursor: pointer;
    transition: color var(--dur-fast), border-color var(--dur-fast);
  }

  .tab:hover {
    color: var(--text-primary);
  }

  .tab.active {
    color: var(--text-primary);
    border-bottom-color: var(--text-primary);
  }

  .panel :global(.section) {
    margin-bottom: 20px;
  }

  .panel :global(.mic-test-btn) {
    background: transparent;
    color: var(--text-secondary);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 4px 10px;
    font-size: var(--fs-sm);
    cursor: pointer;
    white-space: nowrap;
  }

  .panel :global(.mic-test-btn:hover) {
    color: var(--text-primary);
    border-color: var(--text-secondary);
  }

  .panel :global(h4) {
    font-size: var(--fs-sm);
    text-transform: uppercase;
    letter-spacing: 0.5px;
    color: var(--text-secondary);
    margin-bottom: 8px;
  }
  /* A second heading inside one section: room above it, so the hint before
     does not read as part of it */
  .panel :global(h4.sub-heading) {
    margin-top: var(--sp-4);
  }
  /* A finger's size for the panel's own controls (its close, its tabs) */
  @media (pointer: coarse) {
    .close-btn {
      min-width: var(--hit);
      min-height: var(--hit);
    }
    .tab {
      min-height: var(--hit);
    }
  }

  /* Every select in Settings, its tabs' own components' too (Files) */
  .panel-body :global(select) {
    width: 100%;
    padding: 8px 28px 8px 12px;
    background-color: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-radius: 4px;
    font-size: var(--fs-md);
  }

  .panel-body :global(select:focus) {
    border-color: var(--focus-ring);
  }

  .panel :global(.toggle-row) {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    margin-top: 8px;
    cursor: pointer;
    flex-wrap: wrap;
  }

  .panel :global(.toggle-row input[type="checkbox"]) {
    margin-top: 2px;
    accent-color: var(--control-fill);
  }

  .panel :global(.toggle-label) {
    font-size: var(--fs-body);
    color: var(--text-primary);
  }

  /* Its own block, indented as a whole under the control it explains (a
     margin on an inline span moved only the first line), at the 12 px floor */
  .panel :global(.toggle-hint) {
    display: block;
    box-sizing: border-box;
    width: 100%;
    padding-left: 22px;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
  }

  .panel :global(.ptt-config) {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .panel :global(.ptt-config + .ptt-config) {
    margin-top: 8px;
  }

  .panel :global(.hotkey-label) {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    min-width: 90px;
  }

  .panel :global(.sdk-input) {
    font-size: var(--fs-body);
    padding: 6px 8px;
    background: var(--bg-primary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    border-radius: 4px;
    outline: none;
    width: 100%;
    font-family: inherit;
    resize: vertical;
  }

  .panel :global(.sdk-input:focus) {
    border-color: var(--focus-ring);
  }

  .panel :global(.danger-btn) {
    padding: 8px 16px;
    font-size: var(--fs-body);
  }

  /* Deliberately quiet: it is reference material, not a control. */
  .build-stamp {
    display: block;
    width: 100%;
    margin-top: 20px;
    padding: 8px 0 0;
    border: none;
    border-top: 1px solid var(--border);
    background: none;
    color: var(--text-secondary);
    font-family: inherit;
    font-size: var(--fs-micro);
    text-align: center;
    cursor: pointer;
  }

  .build-stamp:hover {
    color: var(--text-primary);
  }

  .panel :global(.slider-row input[type="range"]) {
    width: 100%;
    accent-color: var(--control-fill);
  }

  .panel :global(.sound-toggle input[type="checkbox"]) {
    accent-color: var(--control-fill);
  }

  
</style>
