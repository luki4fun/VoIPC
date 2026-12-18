<script lang="ts">
  // The watched share's figures in one pill (row 6.1), in the stream view and the pop-out: the
  // picture's size, the pictures drawn per second on this device (not the frames that came), the
  // rate, and the freezes of the last minute.

  import { rateLabel, type ShareFigures } from "../share-stats.js";

  let { figures }: { figures: ShareFigures } = $props();

  const v = $derived(figures.view);
  const freezeTitle = $derived(
    `Times the picture stood over 0.2 s while newer frames came or were lost, in the last minute; the longest ${(v.longestMs / 1000).toFixed(1)} s`,
  );
</script>

<span class="stats-pill num">
  <span class="stat">{figures.resolution}</span>
  <span class="stat-sep"></span>
  <span class="stat" title="Pictures drawn on this device each second">{v.fps} fps</span>
  <span class="stat-sep"></span>
  <span class="stat">{rateLabel(figures.recvKbps)}</span>
  {#if v.freezes > 0}
    <span class="stat-sep"></span>
    <span class="stat frozen" title={freezeTitle}>
      {v.freezes} {v.freezes === 1 ? "freeze" : "freezes"}, {(v.longestMs / 1000).toFixed(1)} s
    </span>
  {/if}
</span>

<style>
  .stats-pill {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 2px 8px;
    font-size: var(--fs-micro);
    color: var(--text-secondary);
    background: var(--bg-tertiary);
    border-radius: 10px;
    flex-shrink: 1;
    min-width: 0;
    overflow: hidden;
  }

  .stat {
    white-space: nowrap;
  }

  .stat-sep {
    width: 1px;
    height: 10px;
    background: var(--border);
  }

  .stat.frozen {
    color: var(--warning);
  }
</style>
