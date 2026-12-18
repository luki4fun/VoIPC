<script lang="ts">
  import { isWeb } from "../../stores/platform.js";
  // Settings, Games tab (desktop): the local port a game mod connects to, what a game may do,
  // and whether one is connected. The panel holds the SDK's status: it reads it when it opens,
  // keeps it current while open, and its tab list asks whether the SDK is there at all.

  let {
    sdkEnabled,
    sdkPort,
    sdkOrigins,
    sdkBeacon,
    sdkTransmit,
    sdkMumble,
    sdkConnected,
    sdkGame,
    sdkAvailable,
    sdkError,
    setSdk,
  }: {
    sdkEnabled: boolean;
    sdkPort: number;
    sdkOrigins: string;
    sdkBeacon: boolean;
    sdkTransmit: boolean;
    sdkMumble: boolean;
    sdkConnected: boolean;
    sdkGame: string;
    sdkAvailable: boolean;
    sdkError: string;
    setSdk: (change: { enabled?: boolean; port?: number; origins?: string; beaconAllowed?: boolean; transmitAllowed?: boolean; mumblelink?: boolean }) => Promise<void>;
  } = $props();
</script>

{#if !isWeb && sdkAvailable}
<div class="section">
  <h4>Game integration</h4>
  <label class="toggle-row">
    <input
      type="checkbox"
      checked={sdkEnabled}
      onchange={(e) => setSdk({ enabled: (e.target as HTMLInputElement).checked })}
    />
    <span class="toggle-label">Let a game place people for me</span>
    <span class="toggle-hint">
      Opens a local port only this machine can reach, so a game mod can tell VoIPC where
      every player stands. {sdkConnected ? `Connected: ${sdkGame}.` : "No game connected."}
      See docs/SDK.md.
    </span>
  </label>
  {#if sdkEnabled && sdkError}
    <span class="toggle-hint sdk-error">{sdkError}</span>
  {/if}
  {#if sdkEnabled}
    <div class="ptt-config">
      <span class="hotkey-label">Port</span>
      <input
        class="sdk-input"
        type="number"
        min="1024"
        max="65535"
        value={sdkPort}
        onchange={(e) => setSdk({ port: Number((e.target as HTMLInputElement).value) })}
      />
    </div>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={sdkBeacon}
        onchange={(e) => setSdk({ beaconAllowed: (e.target as HTMLInputElement).checked })}
      />
      <span class="toggle-label">Let a game broadcast my position to the channel</span>
      <span class="toggle-hint">
        For games whose mods can only see where you are, not where everyone else is. Your
        position is encrypted with the channel key like your voice — the server cannot read
        it, but everyone in the channel can. Off by default; without it, positions a game
        feeds in never leave this machine. Unticking it stops a broadcast that is running,
        this instant; ticking it applies the next time a game says hello.
      </span>
    </label>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={sdkMumble}
        onchange={(e) => setSdk({ mumblelink: (e.target as HTMLInputElement).checked })}
      />
      <span class="toggle-label">Follow MumbleLink</span>
      <span class="toggle-hint">
        Some games — Guild Wars 2 among them — write your own position into shared memory
        instead of letting a mod talk to VoIPC. This reads that, and nothing else in it:
        not your account name, not which server you are on. It places people for you
        locally; they see you only if you also allow the setting above.
      </span>
    </label>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={sdkTransmit}
        onchange={(e) => setSdk({ transmitAllowed: (e.target as HTMLInputElement).checked })}
      />
      <span class="toggle-label">Let a game press my push-to-talk</span>
      <span class="toggle-hint">
        So the in-game radio key is the only key you hold. It can never talk over your mute,
        it shows in the voice bar like any other transmission, and it lets go as soon as the
        game stops driving. Off by default. Unticking it lets go of the microphone at once,
        even mid-word.
      </span>
    </label>
    <span class="toggle-hint">
      Extra allowed origins, one per line. Game runtimes are allowed already;
      add <code>null</code> only to test from a local file.
    </span>
    <textarea
      class="sdk-input"
      rows="2"
      value={sdkOrigins}
      onchange={(e) => setSdk({ origins: (e.target as HTMLTextAreaElement).value })}
    ></textarea>
  {/if}
</div>
{/if}

<style>
  .sdk-error {
    color: var(--danger);
  }
</style>
