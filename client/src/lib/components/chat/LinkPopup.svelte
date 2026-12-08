<script lang="ts">
  import ChatDialog from "./ChatDialog.svelte";
  import { addNotification } from "../../stores/notifications.js";
  import { linkFacts } from "../../markdown.js";
  // Copying a link from a message: where it goes as a browser would read it, its host on a line
  // of its own, and a word for what is no web address (R2-12). Links never open a browser.

  let { url, onclose }: { url: string; onclose: () => void } = $props();

  let linkInputEl = $state<HTMLInputElement | null>(null);
  const link = $derived(linkFacts(url));

  $effect(() => {
    if (linkInputEl) {
      linkInputEl.focus();
      linkInputEl.select();
    }
  });

  async function copyLink() {
    if (link === null) return;
    let copied = false;
    try {
      await navigator.clipboard.writeText(link.shown);
      copied = true;
    } catch {
      linkInputEl?.focus();
      linkInputEl?.select();
      copied = document.execCommand("copy");
    }
    if (copied) {
      addNotification("Link copied", "info", 2500);
      onclose();
    }
    // Not copied: leave the popup open with the URL selected for manual Ctrl+C
  }
</script>

<ChatDialog label="Copy link" {onclose}>
    <span class="link-title">Copy link</span>
    <input
      class="link-input"
      readonly
      aria-label="Where the link goes"
      bind:this={linkInputEl}
      value={link?.shown ?? ""}
      onfocus={(e) => e.currentTarget.select()}
    />
    {#if link?.web}
      <p class="link-host">Goes to <strong>{link.host}</strong></p>
    {:else}
      <p class="link-host not-web">Not a web address: check it before you paste it anywhere</p>
    {/if}
    <div class="link-actions">
      <button class="link-copy-btn" onclick={copyLink}>Copy</button>
      <button class="link-close-btn" onclick={onclose}>Close</button>
    </div>
</ChatDialog>

<style>
  .link-host {
    margin: -4px 0 0;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .link-host strong {
    color: var(--text-primary);
  }

  .link-host.not-web {
    color: var(--danger);
  }
</style>
