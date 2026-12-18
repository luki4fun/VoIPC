<script lang="ts">
  // The call's numbers under the voice panel's ping (1.15 T5.1): how deep the jitter
  // buffer runs, how lost voice was repaired, whether the speakers ran short, and the
  // relay's count of our own voice; a share's own below them (ShareStatsSection, row 6.1).
  // Mounted only while open, so the backend is asked only then. Counted on this device since
  // the call began; nothing of it is sent anywhere.

  import { callStats } from "../../stores/call-stats.js";
  import { percentOf } from "../../call-stats.js";
  import ShareStatsSection from "./ShareStatsSection.svelte";

  const s = $derived($callStats);
</script>

<div class="call-stats" role="region" aria-label="Call statistics">
  {#if s}
    <dl>
      <dt title="How far behind live the voice plays, to ride out late packets">Jitter buffer</dt>
      <dd>{s.jitter_ms > 0 ? `${s.jitter_ms} ms` : "–"}</dd>

      <dt title="Voice packets that never reached you, of the voice played">Lost on the way</dt>
      <dd>{s.network_lost} ({percentOf(s.network_lost, s.frames)} %)</dd>

      <dt title="Lost voice rebuilt in full from a later packet: not heard">Rebuilt</dt>
      <dd>FEC {s.fec}{#if s.dred > 0}&nbsp;· DRED {s.dred}{/if}</dd>

      <dt title="Voice patched over: lost with nothing to rebuild it from, or late">Concealed</dt>
      <dd>
        {s.plc} lost&nbsp;· {s.stall} late{#if s.rebuffers !== null && s.rebuffers > 0}&nbsp;· {s.rebuffers} pauses{/if}
      </dd>

      <dt title="Times your speakers ran out of sound: each one is a crack">Playback gaps</dt>
      <dd>{s.underruns ?? "not reported"}</dd>

      {#if s.uplink_percent !== null}
        <dt title="Your voice lost on the way to the server, as the server counts it">Your voice, uplink</dt>
        <dd>{s.uplink_percent} % lost</dd>
      {/if}
      {#if s.listeners !== null && s.lossy_listeners !== null}
        <dt title="Listeners whose line from the server loses your voice">Lossy listeners</dt>
        <dd>{s.lossy_listeners} of {s.listeners}</dd>
      {/if}
    </dl>
  {:else}
    <span class="empty">No numbers yet</span>
  {/if}
  <ShareStatsSection />
</div>

<style>
  .call-stats {
    font-size: var(--fs-micro);
    color: var(--text-secondary);
    padding: 4px 0 2px;
  }

  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 2px 10px;
    margin: 0;
  }

  dt {
    color: var(--text-muted);
  }

  dd {
    margin: 0;
    text-align: right;
    font-variant-numeric: tabular-nums;
    color: var(--text-primary);
  }
</style>
