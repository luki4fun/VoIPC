<script module lang="ts">
  import type { OlderRelay } from "../../stores/relay.js";
  // Closed until that server connects again: each connect brings a new `olderRelay` value
  let closed = $state.raw(new Set<OlderRelay>());
</script>

<script lang="ts">
  // The note under the server's name that it is older than this app, and what is off there.
  import { olderRelay } from "../../stores/relay.js";
  import { relayBanner } from "../../relay-rules.js";
  import Icon from "../Icons.svelte";

  const note = $derived($olderRelay && !closed.has($olderRelay) ? relayBanner($olderRelay) : null);
</script>

{#if note && $olderRelay}
  {@const shown = $olderRelay}
  <div class="relay-banner" role="status" title="Protocol {shown.protocol}; this app talks to it in that one">
    <span><strong>{note.head}</strong>{#if note.off}<br /><small>{note.off}</small>{/if}</span>
    <button class="icon-btn" type="button" title="Close" aria-label="Close this note" onclick={() => (closed = new Set([...closed, shown]))}
      ><Icon name="close" size={12} /></button
    >
  </div>
{/if}

<style>
  .relay-banner {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    padding: 6px 8px 6px 12px;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border);
    border-left: 3px solid var(--warning);
  }

  .relay-banner span {
    flex: 1;
    min-width: 0;
  }

  .relay-banner strong {
    font-weight: 600;
    color: var(--text-primary);
  }

  .relay-banner small {
    font-size: var(--fs-micro);
  }
</style>
