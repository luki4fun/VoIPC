<script lang="ts">
  // The green "Voice Connected" strip above the user panel: where you are,
  // how the line is, and the way out. Same numbers the classic status bar shows.
  //
  // The call's, whichever server is on screen: it names the server too when
  // the call is on another one, and its leave button leaves the call there.

  import { connectionState, latency, viaTcp, TCP_HINT } from "../../stores/connection.js";
  import { lossPercent, quality, uplinkLossPercent } from "../../stores/connection-quality.js";
  import { viewingVoice, voiceChannel, voiceServer } from "../../stores/channels.js";
  import { isMobile } from "../../stores/platform.js";
  import { leaveVoice } from "../../stores/voice.js";
  import { voiceListenOnly } from "../../stores/channel-ui.js";
  import { voiceRestriction } from "../../stores/restrictions.js";
  import { heldLine } from "../../restrict-rules.js";
  import { serverEntries } from "../../connect.js";
  import ScreenShareControls from "../ScreenShareControls.svelte";
  import CameraButton from "../CameraButton.svelte";
  import CallStatsPanel from "./CallStatsPanel.svelte";
  import Icon from "../Icons.svelte";

  // The colour is what you hear, the number what the network lost (2 s windows)
  const QUALITY_HINT =
    "Colour: voice the call had to patch over. Number: voice packets lost on the way to you, " +
    "most of them rebuilt from the next packet (last 2 s). Click for the call's numbers";

  const voiceState = connectionState.at(voiceServer);
  const voiceLatency = latency.at(voiceServer);
  const voiceTcp = viaTcp.at(voiceServer);

  const channelName = $derived($voiceChannel?.name ?? "");
  const serverName = $derived($serverEntries.find((e) => e.inVoice)?.name ?? "");

  // Nothing to report while we are in no voice channel.
  const inVoice = $derived($voiceState === "connected" && $voiceServer !== null);
  // The channel's gate names who speaks, and we are not one: nobody hears us
  const listening = $derived(!!$voiceChannel && $voiceListenOnly.has($voiceChannel.channel_id));
  // The call's numbers, under the ping while open (1.15 T5.1)
  let showStats = $state(false);
</script>

{#if inVoice}
  <div class="voice-panel">
    <div class="voice-line">
      <span class="voice-state quality-{$quality}">
        <Icon name="speaker" size={16} />
        <span>Voice connected</span>
      </span>
      <button aria-label="Leave voice" class="leave-btn" onclick={leaveVoice} title="Leave voice">
        <Icon name="disconnect" size={16} />
      </button>
    </div>
    <div class="voice-meta">
      <span class="channel"
        >{channelName}{#if !$viewingVoice}&nbsp;· {serverName}{/if}</span
      >
      <button
        type="button"
        class="ping quality-{$quality}"
        aria-expanded={showStats}
        title={$voiceTcp ? `${TCP_HINT} ${QUALITY_HINT}` : QUALITY_HINT}
        onclick={() => (showStats = !showStats)}
      >
        {$voiceLatency}ms{#if $voiceTcp}&nbsp;· TCP{/if}{#if $lossPercent > 0}&nbsp;· {$lossPercent}%{/if}{#if $uplinkLossPercent !== null && $uplinkLossPercent > 0}&nbsp;· ↑{$uplinkLossPercent}%{/if}
      </button>
    </div>
    {#if showStats}
      <CallStatsPanel />
    {/if}
    {#if listening}
      <div class="listen-only" role="status" title="This channel's groups say who speaks; nobody hears you here">
        <Icon name="lock" size={14} /> Listening only
      </div>
    {/if}
    {#if $voiceRestriction?.voice}
      <div class="listen-only held-voice" role="status" title="The server drops your voice for now, whatever your microphone does">
        <Icon name="hourglass" size={14} /> {heldLine($voiceRestriction, "voice", Date.now())}
      </div>
    {/if}
    <!-- A phone has its camera beside the talk button (ModernShell.svelte) -->
    {#if !$isMobile}
      <div class="share-row">
        <ScreenShareControls />
        <CameraButton />
      </div>
    {/if}
  </div>
{/if}

<style>
  .voice-panel {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 8px 10px;
    background: var(--bg-secondary);
    border-top: 1px solid var(--border);
    flex-shrink: 0;
  }

  .listen-only {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-sm);
    color: var(--warning);
  }

  .voice-line {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .voice-state {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-body);
    font-weight: 600;
    color: var(--success);
  }

  .voice-state.quality-warn {
    color: var(--warning);
  }

  .voice-state.quality-bad {
    color: var(--danger);
  }

  .leave-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 28px;
    height: 28px;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: none;
    border-radius: 4px;
  }

  .leave-btn:hover {
    background: var(--bg-hover);
    color: var(--danger);
  }

  .voice-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: var(--fs-micro);
    color: var(--text-secondary);
  }

  .channel {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ping {
    flex-shrink: 0;
    padding: 0;
    border: none;
    background: none;
    font: inherit;
    color: inherit;
    cursor: pointer;
  }

  .ping:hover {
    text-decoration: underline;
  }

  .ping.quality-warn {
    color: var(--warning);
  }

  .ping.quality-bad {
    color: var(--danger);
  }

  .share-row {
    display: flex;
    min-width: 0;
  }

  /* ScreenShareControls renders a fragment, not a wrapper element — it starts
     with its own `.divider`, which belongs in a wide bar and not in a panel. */
  .share-row {
    flex-wrap: wrap;
    gap: 4px;
    align-items: center;
  }

  .share-row > :global(.divider) {
    display: none;
  }

  .share-row > :global(.share-btn) {
    flex: 1;
    justify-content: center;
    min-width: 0;
  }

  .share-row > :global(.stats-pill) {
    flex-basis: 100%;
  }

  @media (pointer: coarse) {
    .leave-btn {
      width: var(--hit);
      height: var(--hit);
    }
  }
</style>
