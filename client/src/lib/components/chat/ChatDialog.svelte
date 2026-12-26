<script lang="ts">
  import type { Snippet } from "svelte";
  import { backdrop, dialog } from "../../actions/dialog.js";
  // The frame of the chat panel's small dialogs (copy a link, forward, report): the dimmed
  // overlay, the box, and the look of what they share inside it (title, field, quote, list,
  // buttons). `kind` is a dialog's own class on the box: test-moderation finds them by it.

  let { label, kind = "", onclose, children }: { label: string; kind?: string; onclose: () => void; children: Snippet } = $props();
</script>

<div class="link-overlay" role="presentation" onclick={backdrop(onclose)}>
  <div class="link-dialog {kind}" aria-label={label} use:dialog={{ onclose }}>
    {@render children()}
  </div>
</div>

<style>
  .link-overlay {
    position: fixed;
    inset: 0;
    background: var(--scrim);
    display: flex;
    align-items: center;
    justify-content: center;
    z-index: var(--z-popover);
  }
  .link-dialog {
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 20px;
    width: 420px;
    /* The window, not %: on a phone the panes it stands in are wider than that */
    max-width: calc(var(--window-w, 100vw) * 0.9);
    display: flex;
    flex-direction: column;
    gap: 12px;
    /* The window can be 640×480: the dialog scrolls, its buttons stay reachable */
    max-height: calc(var(--window-h, 100dvh) - 32px);
    overflow-y: auto;
  }

  .link-dialog :global(.link-title) {
    font-size: var(--fs-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .link-dialog :global(.link-input) {
    width: 100%;
    font-size: var(--fs-body);
    padding: 8px;
    background: var(--bg-tertiary);
    border: 1px solid var(--border);
    border-radius: 4px;
    color: var(--text-primary);
  }

  .link-dialog :global(.link-actions) {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }

  .link-dialog :global(.link-copy-btn) {
    background: var(--accent);
    color: var(--on-accent);
    padding: 6px 16px;
    font-size: var(--fs-body);
    border-radius: 4px;
  }

  .link-dialog :global(.link-close-btn) {
    background: transparent;
    color: var(--text-secondary);
    border: 1px solid var(--border);
    padding: 6px 16px;
    font-size: var(--fs-body);
    border-radius: 4px;
  }

  .link-dialog :global(.forward-quote) {
    margin: 0;
    padding-left: 8px;
    border-left: 2px solid var(--border);
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .link-dialog :global(.forward-list) {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: calc(var(--window-h, 100vh) * 0.5);
    overflow-y: auto;
  }

  .link-dialog :global(.forward-why) {
    font-size: var(--fs-micro);
    color: var(--text-secondary);
  }

  /* The panel's own note look (ChatPanel `.ttl-note`), for a note inside a dialog */
  .link-dialog :global(.ttl-note) {
    margin: 4px 6px 8px;
    font-size: var(--fs-micro);
    line-height: 1.4;
    color: var(--text-muted);
  }
</style>
