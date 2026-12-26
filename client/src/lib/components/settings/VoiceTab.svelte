<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import {
    inputDevice,
    outputDevice,
    pttKey,
    muteKey,
    deafenKey,
    pttHoldMode,
    screenShareCodec,
    micMonitor,
    spatialAudio,
    screenAudioSpatial,
    audioSetupRequested,
  } from "../../stores/settings.js";
  import { voiceMode, setVoiceMode, type VoiceMode } from "../../stores/voice.js";
  import CameraSection from "./CameraSection.svelte";
  import { isDeafened } from "../../stores/connection.js";
  import { addNotification } from "../../stores/notifications.js";
  import { isMobile, isWeb, volumeKeyPtt } from "../../stores/platform.js";
  import {
    bluetoothHint,
    deviceChoice,
    deviceLabel,
    devicesLoaded,
    inputDevices,
    outputDevices,
    pickInput,
    pickOutput,
  } from "../../stores/audio-devices.js";
  import { micTestLevel, micTesting, startMicTest, stopMicTest } from "../../stores/mic-test.js";
  import { KeyCapture, TYPED_WITH_HINT, keyLabel, shadows, typedWith } from "../../keybind.js";
  import { globalKeysProblem } from "../../stores/global-keys.js";
  // Settings, Voice & video tab: devices, the mic test, how you talk (push-to-talk, voice
  // activity, keys), effects, screen share, other people's cameras and spatial sound. The
  // spatial test is the panel's: it runs on while other tabs are open and stops when the panel
  // closes.

  let {
    onclose,
    spatialTest,
    spatialTestWhere,
    spatialTestPos,
    canSpatialTest,
    startSpatialTest,
    stopSpatialTest,
  }: {
    onclose: () => void;
    spatialTest: { mode: "2d" | "3d"; started: number } | null;
    spatialTestWhere: string;
    spatialTestPos: [number, number, number];
    canSpatialTest: boolean;
    startSpatialTest: (mode: "2d" | "3d") => Promise<void>;
    stopSpatialTest: () => void;
  } = $props();

  async function changeScreenShareCodec(e: Event) {
    const codec = (e.target as HTMLSelectElement).value;
    screenShareCodec.set(codec);
    try {
      await invoke("set_screen_share_codec", { codec });
    } catch (err) {
      addNotification(`Failed to set the screen share codec: ${err}`, "error");
    }
  }

  /** Both spatial preferences take effect immediately and are persisted. */
  async function setSpatial(key: "spatial_audio" | "screen_audio_spatial", value: boolean) {
    if (key === "spatial_audio") spatialAudio.set(value);
    else screenAudioSpatial.set(value);
    try {
      await invoke("set_spatial_setting", { key, value });
    } catch (err) {
      addNotification(`Failed to save setting: ${err}`, "error");
    }
  }

  async function changeInputDevice(e: Event) {
    try {
      // A running test moves to the new device (stores/audio-devices.ts)
      await pickInput((e.target as HTMLSelectElement).value);
    } catch (err) {
      console.error("Failed to set input device:", err);
      addNotification(`Failed to set input device: ${err}`, "error");
    }
  }

  async function changeOutputDevice(e: Event) {
    try {
      await pickOutput((e.target as HTMLSelectElement).value);
    } catch (err) {
      console.error("Failed to set output device:", err);
      addNotification(`Failed to set output device: ${err}`, "error");
    }
  }

  // PTT key capture
  let isCapturingKey = $state(false);

  let captureHint = $state(KeyCapture.PROMPT);

  /** The rules live in lib/keybind.ts, shared with the first-run audio setup. */
  let capture: KeyCapture | null = null;

  // Which binding the capture UI is editing: PTT, global mute, or global deafen
  let captureTarget = $state<"ptt" | "mute" | "deafen">("ptt");

  function startKeyCapture(target: "ptt" | "mute" | "deafen" = "ptt") {
    captureTarget = target;
    isCapturingKey = true;
    capture = new KeyCapture();
    captureHint = KeyCapture.PROMPT;
  }

  function finishCapture(binding: string) {
    isCapturingKey = false;
    capture = null;
    const targets = {
      ptt: { store: pttKey, cmd: "set_ptt_key" },
      mute: { store: muteKey, cmd: "set_mute_key" },
      deafen: { store: deafenKey, cmd: "set_deafen_key" },
    } as const;
    const t = targets[captureTarget];
    invoke(t.cmd, { keyCode: binding })
      // Shown once it is the key: a refused one used to stand here as if it were set
      .then(() => t.store.set(binding))
      .catch((err) => {
        console.warn(`${t.cmd}:`, err);
        addNotification(`VoIPC cannot use ${keyLabel(binding)}. Choose another key.`, "warning");
      });
  }

  function clearToggleKey(target: "mute" | "deafen") {
    const t =
      target === "mute"
        ? { store: muteKey, cmd: "set_mute_key" }
        : { store: deafenKey, cmd: "set_deafen_key" };
    t.store.set("");
    invoke(t.cmd, { keyCode: "" }).catch(() => {});
  }

  function handleCaptureKeyDown(e: KeyboardEvent) {
    if (!capture) return;
    const step = capture.keydown(e);
    // Tab moves on (the blur cancels); everything else is the capture's
    if (step.kind === "pass") return;
    e.preventDefault();
    e.stopPropagation();
    if (step.kind === "cancel") cancelKeyCapture();
    else if (step.kind === "hint") captureHint = step.hint;
    else finishCapture(step.binding);
  }

  function handleCaptureKeyUp(e: KeyboardEvent) {
    e.preventDefault();
    e.stopPropagation();
    if (!isCapturingKey) return;
    const done = capture?.keyup(e);
    if (done) finishCapture(done.binding);
  }

  function cancelKeyCapture() {
    isCapturingKey = false;
    capture = null;
  }

  function autofocus(node: HTMLElement) {
    node.focus();
  }

  /** What a picker shows when nothing is saved: the system's own default. */
  /** Ask the four first-run questions again, from Settings. */
  function runAudioSetup() {
    audioSetupRequested.set(true);
    onclose();
  }

  function handleHoldModeChange(e: Event) {
    const checked = (e.target as HTMLInputElement).checked;
    pttHoldMode.set(checked);
    invoke("set_ptt_hold_mode", { holdMode: checked }).catch((err: any) => {
      console.error("Failed to set PTT hold mode:", err);
    });
  }

  function handleVolumeKeyPtt(e: Event) {
    const checked = (e.target as HTMLInputElement).checked;
    // Tell the Android native layer to intercept volume key, then update store
    const bridge = (window as any).__VoIPC;
    if (bridge) bridge.setVolumeKeyPtt(checked);
    volumeKeyPtt.set(checked);
  }

  // A saved device that is not connected is said, and shown in the box (`deviceChoice`): the
  // backend's own "is not connected" sends the user here to choose another one
  const mic = $derived(deviceChoice($inputDevices, $inputDevice, $devicesLoaded));

  const speakers = $derived(deviceChoice($outputDevices, $outputDevice, $devicesLoaded));

  let micLevelPercent = $derived(
    Math.max(0, Math.min(100, (($micTestLevel + 60) / 60) * 100)),
  );

  function toggleMicTest() {
    if ($micTesting) void stopMicTest();
    else void startMicTest($micMonitor);
  }
</script>

<!-- Before any call, on every platform: the voice bar's own copy of this
     only exists in a call, so a phone joined with whatever mode it had
     stored, an open microphone included, before it could be seen -->
<div class="section">
  <h4 id="voice-mode-heading">How your microphone opens</h4>
  <select
    value={$voiceMode}
    aria-labelledby="voice-mode-heading"
    aria-describedby="voice-mode-hint"
    onchange={(e) => setVoiceMode((e.currentTarget as HTMLSelectElement).value as VoiceMode)}
  >
    <option value="ptt">Push to talk</option>
    <option value="vad">Voice activation</option>
    <option value="always_on">Always on</option>
  </select>
  <span class="toggle-hint" id="voice-mode-hint">
    From the moment you join a voice channel.
    {$voiceMode === "ptt"
      ? "Nothing is sent until you hold the talk key or button."
      : $voiceMode === "vad"
        ? "Sent whenever your voice is louder than the threshold."
        : "Sent all the time you are in the channel, unless you mute."}
  </span>
</div>

{#if !$isMobile}
  <div class="section">
    <h4>Audio input</h4>
    <!-- Bound to what is saved, not to `is_default`: a device somebody
         chose on purpose was shown as unselected, so the panel claimed
         they were on the system default when they were not. -->
    {#if mic.missing}
      <span class="toggle-hint device-missing" role="note">“{mic.missing}” is not connected. Plug it in, or pick another one.</span>
    {/if}
    <select value={mic.value} aria-label="Microphone" onchange={changeInputDevice}>
      {#if mic.missing}
        <option value={mic.missing} disabled>{mic.missing} (not connected)</option>
      {/if}
      {#if $devicesLoaded && !mic.missing && !$inputDevices.length}
        <option value="" disabled>No microphone found</option>
      {/if}
      {#each $inputDevices as device}
        <option value={device.name}>{deviceLabel(device)}</option>
      {/each}
    </select>
    {#if bluetoothHint($inputDevices)}
      <span class="toggle-hint">{bluetoothHint($inputDevices)}</span>
    {/if}
    <div class="mic-test">
      <button class="mic-test-btn" onclick={toggleMicTest}>
        {$micTesting ? "Stop test" : "Test microphone"}
      </button>
      {#if $micTesting}
        <div class="level-track">
          <div class="level-fill" style="width: {micLevelPercent}%"></div>
        </div>
      {/if}
    </div>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={$micMonitor}
        disabled={$micTesting}
        onchange={(e) => micMonitor.set((e.target as HTMLInputElement).checked)}
      />
      <span class="toggle-label">Hear myself during the test (headphones only)</span>
      <span class="toggle-hint">
        Plays your microphone back to you through your own voice effect, so you can
        hear what the channel hears before anyone else does. On speakers it feeds
        back. Not saved: it is a deliberate act each session.
      </span>
    </label>
  </div>

  <div class="section">
    <h4>Audio output</h4>
    {#if speakers.missing}
      <span class="toggle-hint device-missing" role="note">“{speakers.missing}” is not connected. Plug it in, or pick another one.</span>
    {/if}
    <select value={speakers.value} aria-label="Speakers" onchange={changeOutputDevice}>
      {#if speakers.missing}
        <option value={speakers.missing} disabled>{speakers.missing} (not connected)</option>
      {/if}
      {#if $devicesLoaded && !speakers.missing && !$outputDevices.length}
        <option value="" disabled>No speakers found</option>
      {/if}
      {#each $outputDevices as device}
        <option value={device.name}>{deviceLabel(device)}</option>
      {/each}
    </select>
    <button class="mic-test-btn" onclick={runAudioSetup}>Run audio setup again</button>
    <span class="toggle-hint">
      Walks through the microphone, the speakers and how your microphone opens — the
      same four questions VoIPC asks the first time.
    </span>
  </div>

  <div class="section">
    <h4>Push-to-talk key</h4>
    <div class="ptt-config">
      {#if isCapturingKey && captureTarget === "ptt"}
        <span
          class="current-key capturing"
          tabindex="0"
          role="button"
          onkeydown={handleCaptureKeyDown}
          onkeyup={handleCaptureKeyUp}
          onblur={cancelKeyCapture}
          use:autofocus
        >
          {captureHint}
        </span>
      {:else}
        <span class="current-key">{keyLabel($pttKey)}</span>
        <button class="change-key-btn" onclick={() => startKeyCapture("ptt")} aria-label="Change the talk key">Change</button>
      {/if}
    </div>
    {#if shadows($pttKey)}
      <span class="toggle-hint">
        {keyLabel($pttKey)} also toggles {shadows($pttKey) === "mute" ? "mute" : "deafen"}. Push to talk
        wins, so that shortcut stops working while this is your key.
      </span>
    {/if}
    {#if !isWeb && typedWith($pttKey)}
      <span class="toggle-hint">{TYPED_WITH_HINT}</span>
    {/if}
    {#if $globalKeysProblem}
      <span class="toggle-hint">Works only while this window is in front. {$globalKeysProblem}</span>
    {/if}
    <label class="toggle-row">
      <input type="checkbox" checked={$pttHoldMode} onchange={handleHoldModeChange} />
      <span class="toggle-label">Hold modifier to talk</span>
      <span class="toggle-hint">
        {$pttHoldMode
          ? "Release the modifier key to stop (trigger key only activates)"
          : "Release the trigger key to stop immediately"}
      </span>
    </label>
  </div>

  {#if !isWeb}
  <div class="section">
    <h4>Global hotkeys</h4>
    <div class="ptt-config">
      <span class="hotkey-label">Toggle mute</span>
      {#if isCapturingKey && captureTarget === "mute"}
        <span
          class="current-key capturing"
          tabindex="0"
          role="button"
          onkeydown={handleCaptureKeyDown}
          onkeyup={handleCaptureKeyUp}
          onblur={cancelKeyCapture}
          use:autofocus
        >{captureHint}</span>
      {:else}
        <span class="current-key">{$muteKey ? keyLabel($muteKey) : "Not set"}</span>
        <button class="change-key-btn" onclick={() => startKeyCapture("mute")} aria-label="Change the mute key">Change</button>
        {#if $muteKey}
          <button class="change-key-btn" onclick={() => clearToggleKey("mute")} aria-label="Clear the mute key">Clear</button>
        {/if}
      {/if}
    </div>
    <div class="ptt-config">
      <span class="hotkey-label">Toggle deafen</span>
      {#if isCapturingKey && captureTarget === "deafen"}
        <span
          class="current-key capturing"
          tabindex="0"
          role="button"
          onkeydown={handleCaptureKeyDown}
          onkeyup={handleCaptureKeyUp}
          onblur={cancelKeyCapture}
          use:autofocus
        >{captureHint}</span>
      {:else}
        <span class="current-key">{$deafenKey ? keyLabel($deafenKey) : "Not set"}</span>
        <button class="change-key-btn" onclick={() => startKeyCapture("deafen")} aria-label="Change the deafen key">Change</button>
        {#if $deafenKey}
          <button class="change-key-btn" onclick={() => clearToggleKey("deafen")} aria-label="Clear the deafen key">Clear</button>
        {/if}
      {/if}
    </div>
    <span class="toggle-hint">
      {$globalKeysProblem
        ? "Work only while this window is in front, for the same reason as the talk key above."
        : "Work system-wide, even while the window is unfocused or in the tray"}
    </span>
  </div>
  {/if}
{:else}
  <div class="section">
    <h4>Push to talk</h4>
    <label class="toggle-row">
      <input type="checkbox" checked={$volumeKeyPtt} onchange={handleVolumeKeyPtt} />
      <span class="toggle-label">Use the volume button to talk</span>
      <span class="toggle-hint">Hold Volume Down to talk, in a call with push to talk. Everywhere else it changes the volume.</span>
    </label>
  </div>
{/if}

{#if !isWeb}
<div class="section">
  <h4>Screen share</h4>
  <select value={$screenShareCodec} aria-label="Screen share video format" onchange={changeScreenShareCodec}>
    <option value="h264">H.264 — every viewer can watch</option>
    <option value="h265">H.265 — less bandwidth, desktop viewers only</option>
  </select>
  <span class="toggle-hint">
    Browsers decode H.265 only on Windows and macOS, and Firefox nowhere. Applies to your next share.
  </span>
</div>
{/if}

<CameraSection />

<div class="section">
  <h4>Spatial audio</h4>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$spatialAudio}
      onchange={(e) => setSpatial("spatial_audio", (e.target as HTMLInputElement).checked)}
    />
    <span class="toggle-label">Hear people where they stand</span>
    <span class="toggle-hint">
      In a proximity channel, voices are placed left/right and get quieter with distance.
      Turn this off for one plain, centred mix — useful on a mono headset or with hearing in one ear.
    </span>
  </label>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={$screenAudioSpatial}
      onchange={(e) => setSpatial("screen_audio_spatial", (e.target as HTMLInputElement).checked)}
      disabled={!$spatialAudio}
    />
    <span class="toggle-label">Screen-share audio follows the sharer</span>
    <span class="toggle-hint">
      Off keeps a shared screen's sound centred while voices stay placed — better for music and video
    </span>
  </label>

  <div class="mic-test">
    {#if spatialTest}
      <button class="mic-test-btn" onclick={stopSpatialTest}>Stop test</button>
      <button
        class="mic-test-btn"
        onclick={() => startSpatialTest(spatialTest!.mode === "2d" ? "3d" : "2d")}
      >Switch to {spatialTest.mode === "2d" ? "3D" : "2D"}</button>
    {:else}
      <button
        class="mic-test-btn"
        disabled={!canSpatialTest || $isDeafened}
        onclick={() => startSpatialTest("2d")}
      >Test 2D</button>
      <button
        class="mic-test-btn"
        disabled={!canSpatialTest || $isDeafened}
        onclick={() => startSpatialTest("3d")}
      >Test 3D</button>
    {/if}
  </div>
  {#if spatialTest}
    <div class="spatial-test-readout">
      <svg viewBox="-4.5 -4.5 9 9" width="64" height="64" aria-hidden="true">
        <circle r="3" fill="none" stroke="currentColor" stroke-opacity="0.25" stroke-width="0.08" />
        <path d="M0,-0.7 L0.45,0.45 L-0.45,0.45 Z" fill="currentColor" opacity="0.6" />
        <circle
          cx={spatialTestPos[0]}
          cy={-spatialTestPos[1]}
          r={0.45 + spatialTestPos[2] / 20}
          fill="currentColor"
        />
      </svg>
      <span>The voice is <strong>{spatialTestWhere}</strong></span>
    </div>
  {/if}
  <span class="toggle-hint">
    {#if !canSpatialTest}
      Connect to a server first — the test plays through the live voice mixer.
    {:else if $isDeafened}
      You are deafened; undeafen to hear the test.
    {:else}
      A synthetic voice circles you 3 m away every 8 seconds: front, right, behind, left.
      In 3D it also climbs 4 m above you and sinks 4 m below, getting quieter with height.
      Turn "Hear people where they stand" off while it runs to compare with the plain mix.
      {#if $isMobile && !isWeb} This device plays a mono downmix: you hear the distance, not left/right.{/if}
    {/if}
  </span>
</div>

{#if !$isMobile}
  <div class="section">
    <h4>Keyboard shortcuts</h4>
    <dl class="shortcuts">
      <dt><kbd>{keyLabel($pttKey)}</kbd></dt><dd>Talk, while held (push to talk)</dd>
      <dt><kbd>Ctrl</kbd> <kbd>M</kbd></dt><dd>Mute or unmute your microphone</dd>
      <dt><kbd>Ctrl</kbd> <kbd>D</kbd></dt><dd>Deafen or undeafen{#if isWeb} (in a browser this replaces its bookmark key){/if}</dd>
      <dt><kbd>Esc</kbd></dt><dd>Close a dialog, a menu or the room and mixer view</dd>
      <dt><kbd>+</kbd> <kbd>−</kbd> <kbd>0</kbd></dt><dd>Zoom a shared screen in, out, or back to fit</dd>
    </dl>
  </div>
{/if}

<style>
  .shortcuts {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 8px 16px;
    align-items: baseline;
    font-size: var(--fs-body);
    color: var(--text-secondary);
  }

  .shortcuts dt {
    white-space: nowrap;
  }

  kbd {
    display: inline-block;
    min-width: 22px;
    padding: 1px 6px;
    border: 1px solid var(--border);
    border-bottom-width: 2px;
    border-radius: var(--r-sm);
    background: var(--bg-tertiary);
    color: var(--text-primary);
    font: inherit;
    font-size: var(--fs-sm);
    text-align: center;
  }

  .mic-test {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-top: 8px;
  }

  .level-track {
    flex: 1;
    height: 8px;
    background: var(--bg-tertiary);
    border-radius: 4px;
    overflow: hidden;
  }

  .level-fill {
    height: 100%;
    background: var(--success);
    border-radius: 4px;
    transition: width 60ms linear;
  }

  .spatial-test-readout {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
  }

  .current-key {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 4px;
    padding: 8px 16px;
    font-size: var(--fs-md);
    font-family: monospace;
  }

  .current-key.capturing {
    border-color: var(--accent);
    color: var(--text-secondary);
    animation: pulse 1s infinite;
    outline: none;
  }

  .change-key-btn {
    background: var(--bg-tertiary, var(--bg-primary));
    color: var(--text-secondary);
    border: 1px solid var(--border);
    padding: 8px 16px;
    font-size: var(--fs-body);
    border-radius: 4px;
    cursor: pointer;
  }

  .change-key-btn:hover {
    color: var(--text-primary);
    border-color: var(--text-secondary);
  }

  @keyframes pulse {
    0%, 100% { border-color: var(--accent); }
    50% { border-color: var(--border); }
  }
</style>
