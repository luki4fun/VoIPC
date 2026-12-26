<script lang="ts">
  // A screen share in the call view (1.18), as Discord's: what one person shares, a tile beside
  // the people's. The one we watch plays in it (ScreenShareViewer: the picture alone while small,
  // its bar of controls once big); ours shows our preview (SharePreview) while the preview is on,
  // and otherwise says we share; one watched in its own window says so; any other offers "Watch
  // stream". A click on a playing tile shows it big, on a poster it does what the poster offers.
  // A share starts big when we start to watch it (stores/call-view.ts). The same viewer stays
  // through small and big, so its canvas and zoom are never made again. The buttons are not the
  // same: the focus goes from the one that leaves the page to the one that takes its place.

  import { untrack, type Snippet } from "svelte";
  import { shortName } from "../../username.js";
  import { userId } from "../../stores/connection.js";
  import { voiceUsers } from "../../stores/channels.js";
  import {
    activeScreenShares,
    poppedOut,
    previewShown,
    setOwnPreview,
    showOwnShareBig,
    watchingUserId,
  } from "../../stores/screenshare.js";
  import { openShare } from "../../stores/user-menu.js";
  import ScreenShareViewer from "../ScreenShareViewer.svelte";
  import SharePreview from "../SharePreview.svelte";
  import Icon from "../Icons.svelte";

  interface Props {
    /** Whose share. */
    sharer: number;
    /** The big tile of the call view. */
    focused?: boolean;
    /** Shows this tile big, or the grid again. */
    ontogglefocus: () => void;
    /** The stream view's own controls (the chat toggles), on the bar while big. */
    controls?: Snippet;
  }
  let { sharer, focused = false, ontogglefocus, controls }: Props = $props();

  const self = $derived(sharer === $userId);
  // A share that started before we joined is known from the user list only
  const name = $derived(
    shortName(
      $activeScreenShares.find((s) => s.user_id === sharer)?.username ??
        $voiceUsers.find((u) => u.user_id === sharer)?.username ??
        "Someone",
    ),
  );
  const watched = $derived(!self && $watchingUserId === sharer);
  const playing = $derived(watched && !$poppedOut);
  const previewing = $derived(self && $previewShown);
  const label = $derived(self ? "Your screen" : `${name}'s screen`);

  let tileEl = $state<HTMLDivElement>();
  // Read before the page changes, while the pressed button is still on it
  let hadFocus = false;
  $effect.pre(() => {
    void focused;
    hadFocus = untrack(() => tileEl)?.contains(document.activeElement) ?? false;
  });
  $effect(() => {
    void focused;
    if (hadFocus) untrack(() => tileEl)?.querySelector<HTMLElement>("[data-tile-focus]")?.focus();
  });

  /** What a click on the poster does: watch it, or show ours. */
  function open() {
    if (self) {
      setOwnPreview(true);
      showOwnShareBig();
    } else if (!watched) openShare(sharer);
  }
</script>

<div class="share-tile" class:focused class:live={playing || previewing} data-share-tile={sharer} bind:this={tileEl}>
  {#if playing}
    <ScreenShareViewer compact={!focused} headerExtra={focused ? bar : undefined} />
  {:else if previewing}
    <SharePreview stage={focused} tile={!focused} headerExtra={focused ? controls : undefined} />
  {:else}
    <div class="poster">
      <Icon name="monitor" size={28} />
      <span class="poster-title">{self ? "You are sharing your screen" : `${name} is sharing their screen`}</span>
      {#if watched}
        <span class="poster-hint">Watching in its own window</span>
      {:else}
        <button class="watch" onclick={open} data-share-watch>
          <span class="live-dot" aria-hidden="true"></span>
          {self ? "Show preview" : "Watch stream"}
        </button>
      {/if}
    </div>
    {#if focused}
      <button class="corner" onclick={ontogglefocus} aria-label="Show everyone" title="Show everyone" data-tile-focus>
        <Icon name="minimize" size={16} />
      </button>
    {/if}
  {/if}
  {#if !focused && (playing || previewing)}
    <!-- Small: the picture is the button that shows it big -->
    <button class="cover" onclick={ontogglefocus} aria-label="Show {label} big" data-tile-focus>
      <span class="name"><span class="live-dot" aria-hidden="true"></span>{label}</span>
    </button>
  {/if}
</div>

{#snippet bar()}
  {#if controls}{@render controls()}{/if}
  <button class="bar-btn" onclick={ontogglefocus} aria-label="Show everyone" title="Show everyone" data-tile-focus>
    <Icon name="members" size={16} />
  </button>
{/snippet}

<style>
  .share-tile {
    position: relative;
    display: flex;
    height: 100%;
    min-width: 0;
    min-height: 0;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
    color: var(--text-primary);
  }

  .share-tile.live {
    background: #000;
  }

  /* Big, it has the stream view's corners */
  .share-tile.focused {
    border-radius: var(--r-md);
  }

  .share-tile > :global(.viewer),
  .share-tile > :global(.share-preview) {
    flex: 1;
    min-width: 0;
    min-height: 0;
  }

  .poster {
    flex: 1;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sp-2);
    padding: var(--sp-2);
    min-width: 0;
    text-align: center;
    color: var(--text-secondary);
    container-type: size;
  }

  .poster-title {
    flex-shrink: 0;
    max-width: 100%;
    font-size: var(--fs-md);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .poster-hint {
    font-size: var(--fs-sm);
  }

  .watch {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 28px;
    padding: 2px 12px;
    border-radius: var(--r-pill);
    background: var(--accent);
    color: var(--on-accent);
    font-size: var(--fs-sm);
    font-weight: 600;
    flex-shrink: 0;
    white-space: nowrap;
  }

  /* In the strip under a big tile there is room for whose it is and the button, no more */
  @container (max-height: 110px) {
    .poster > :global(.icon) {
      display: none;
    }

    .poster-title {
      font-size: var(--fs-sm);
    }

    .watch {
      min-height: 24px;
      padding: 2px 8px;
    }
  }

  .live-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
    flex-shrink: 0;
  }

  /* The whole small picture is one button; its name sits on its corner */
  .cover {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: flex-end;
    justify-content: flex-start;
    padding: var(--sp-2);
    background: none;
    border-radius: inherit;
  }

  .cover:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }

  .name {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 100%;
    padding: 2px 8px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
    color: var(--text-primary);
    font-size: var(--fs-sm);
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .name .live-dot {
    color: var(--danger);
  }

  .corner {
    position: absolute;
    right: var(--sp-2);
    bottom: var(--sp-2);
    display: inline-grid;
    place-items: center;
    width: 32px;
    height: 32px;
    padding: 0;
    border-radius: var(--r-sm);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
    color: var(--text-primary);
  }

  .bar-btn {
    display: inline-grid;
    place-items: center;
    width: 28px;
    height: 28px;
    padding: 0;
    border-radius: var(--r-sm);
    background: transparent;
    color: var(--text-secondary);
  }

  .bar-btn:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  @media (pointer: coarse) {
    .watch,
    .corner,
    .bar-btn {
      min-width: var(--hit);
      min-height: var(--hit);
    }
  }
</style>
