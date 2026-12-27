<script lang="ts">
  // What a `svelte:boundary` in App.svelte shows for a part of the window that could not be
  // drawn: what happened, a way back, and a way to say so.

  import { onMount } from "svelte";
  import { tellDeveloper } from "../stores/notifications.js";

  interface Props {
    error: unknown;
    /** Draws the part again. */
    again: () => void;
    /** What that button says. */
    label: string;
  }
  let { error, again, label }: Props = $props();

  const words = $derived(error instanceof Error ? error.message : String(error));
  let box = $state<HTMLElement | null>(null);
  // What had the keyboard is gone with the part
  onMount(() => box?.focus());
</script>

<div class="cover">
  <div class="card" role="alertdialog" aria-labelledby="failed-title" tabindex="-1" bind:this={box}>
    <h2 id="failed-title">This part of VoIPC stopped working</h2>
    <p>A call you are in goes on.</p>
    <p class="words">{words}</p>
    <div class="actions">
      <button class="btn btn-primary" onclick={again}>{label}</button>
      <button class="btn btn-secondary" onclick={() => tellDeveloper.set(`This part of VoIPC stopped working: ${words}`)}>
        Tell the developer
      </button>
      <button class="btn btn-secondary" onclick={() => location.reload()}>Reload (ends your call)</button>
    </div>
  </div>
</div>

<style>
  .cover {
    position: fixed;
    inset: 0;
    z-index: var(--z-dialog);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sp-4);
    background: var(--scrim);
  }

  .card {
    width: min(460px, 100%);
    padding: var(--sp-6);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    box-shadow: var(--shadow-dialog);
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
    font-size: var(--fs-md);
    line-height: 1.5;
  }

  h2 {
    font-size: var(--fs-xl);
  }

  .words {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
</style>
