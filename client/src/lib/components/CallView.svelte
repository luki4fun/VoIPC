<script lang="ts">
  // The call view (1.18): the call's screen shares (stage/ShareTile.svelte) and its people
  // (stage/SpeakerTile.svelte) as tiles, in a grid that fits them biggest into the room it has, or
  // one of them big with the rest in a strip under it, as Discord's (the focus:
  // stores/call-focus.ts; the tiles: stores/call-view.ts; the fit: call-view-rules.ts). One keyed
  // list in one container, so a focus changes classes only: no tile is made again, and a camera's
  // canvas and the watched share's viewer stay as they are. Escape (outside fullscreen) and Back
  // give the grid back.

  import type { Snippet } from "svelte";
  import { callArrangement, callTiles, callViewOnScreen } from "../stores/call-view.js";
  import { toggleFocus, unfocus } from "../stores/call-focus.js";
  import { callMembers } from "../stores/roster.js";
  import { pushLayer } from "../stores/back-stack.js";
  import { fitGrid, tileKey } from "../call-view-rules.js";
  import SpeakerTile from "./stage/SpeakerTile.svelte";
  import ShareTile from "./stage/ShareTile.svelte";

  interface Props {
    /** The stream view's own controls (StreamStage's chat toggles), on a big share's bar. */
    controls?: Snippet;
  }
  let { controls }: Props = $props();

  let width = $state(0);
  let height = $state(0);
  /** A phone's width: smaller tiles in the strip, and less room around them. */
  const narrow = $derived(width > 0 && width < 600);

  /** Room around and between the tiles, in px: the CSS below uses the same. */
  const PAD = $derived(narrow ? 12 : 24);
  const GAP = 12;

  const people = $derived(new Map($callMembers.map((m) => [m.user_id, m])));
  /** In the call's order, whichever is big: a focus moves a tile by its class, never in this list. */
  const tiles = $derived($callTiles);
  const focused = $derived($callArrangement.focused);
  const focusKey = $derived(focused === null ? null : tileKey(focused));
  const alone = $derived(focused !== null && $callArrangement.others.length === 0);

  const fit = $derived(
    fitGrid(tiles.length, width - 2 * PAD, height - 2 * PAD, { gap: GAP, least: narrow ? 140 : 180 }),
  );

  // On screen, so what shows only where no call view is (our share's card) stands aside
  $effect(() => callViewOnScreen());

  // Back gives the grid back before it leaves anything else
  $effect(() => {
    if (focusKey === null) return;
    return pushLayer(unfocus);
  });

  function onkeydown(e: KeyboardEvent) {
    // A menu or a dialog over the view answers its own Escape; fullscreen leaves first
    if (e.key !== "Escape" || focusKey === null || e.defaultPrevented || document.fullscreenElement) return;
    e.preventDefault();
    unfocus();
  }
</script>

<svelte:window {onkeydown} />

<div
  class="call-view"
  class:focus={focusKey !== null}
  class:alone
  class:narrow
  bind:clientWidth={width}
  bind:clientHeight={height}
  style="--tile-w: {fit.width}px; --pad: {PAD}px; --gap: {GAP}px;"
  aria-label="In the call"
  data-stage-grid
>
  <div class="tiles">
    {#each tiles as tile (tileKey(tile))}
      {@const key = tileKey(tile)}
      {#if tile.kind === "share"}
        <div class="slot share" class:big={key === focusKey}>
          <ShareTile sharer={tile.user} focused={key === focusKey} ontogglefocus={() => toggleFocus(key)} {controls} />
        </div>
      {:else if people.has(tile.user)}
        <div class="slot person" class:big={key === focusKey}>
          <SpeakerTile user={people.get(tile.user)!} focused={key === focusKey} ontogglefocus={() => toggleFocus(key)} />
        </div>
      {/if}
    {/each}
  </div>
</div>

<style>
  /* The tiles' box is not positioned, so the big tile is placed on the view
     and stays put while the strip under it scrolls */
  .call-view {
    --strip-h: 96px;
    position: relative;
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .call-view.narrow {
    --strip-h: 72px;
  }

  /* The grid: rows of tiles as wide as fit them biggest (call-view-rules.ts
     fitGrid), centred in the room, a short last row too */
  .tiles {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    /* Plain centre first, for an engine without "safe" (an older WebKitGTK) */
    align-content: center;
    align-content: safe center;
    gap: var(--gap);
    padding: var(--pad);
    overflow: auto;
  }

  .slot {
    flex: none;
    width: var(--tile-w);
    aspect-ratio: 16 / 9;
    min-width: 0;
  }

  /* A person's box is a size container, so the avatar can follow its size.
     Not a share's: containment would hold its viewer's fullscreen-in-the-
     window (position: fixed) inside the tile */
  .slot.person {
    container-type: size;
  }

  .slot > :global(.tile) {
    box-sizing: border-box;
    height: 100%;
    min-height: 0;
    --avatar: clamp(32px, 34cqh, 112px);
  }

  /* One big: the rest are a strip under it that scrolls on its own */
  .focus .tiles {
    flex: none;
    flex-wrap: nowrap;
    align-items: stretch;
    justify-content: center;
    justify-content: safe center;
    height: calc(var(--strip-h) + var(--pad));
    margin-top: auto;
    padding: 0 var(--pad) var(--pad);
    overflow-x: auto;
    overflow-y: hidden;
  }

  .focus .slot {
    flex: none;
    width: calc(var(--strip-h) * 16 / 9);
    height: var(--strip-h);
    aspect-ratio: auto;
  }

  .focus .slot.big {
    position: absolute;
    inset: var(--pad) var(--pad) calc(var(--strip-h) + 2 * var(--pad) - var(--gap) / 2);
    width: auto;
    height: auto;
  }

  /* Nobody else: no strip, and the big tile has all the room */
  .focus.alone .tiles {
    height: 0;
    padding: 0;
  }

  .focus.alone .slot.big {
    bottom: var(--pad);
  }

  /* A phone on its side: under 520 px of height the big tile needs all of it,
     and the strip goes (its cameras are then on no screen, so not asked for) */
  @media (pointer: coarse) {
    :global(html[data-low]) .focus .tiles {
      height: 0;
      padding: 0;
    }

    :global(html[data-low]) .focus .slot.big {
      bottom: var(--pad);
    }
  }

  /* On a computer only over a chat docked below it (StreamStage.svelte): in the app's own 800 x 600
     at 150 % the bar and the strip left the picture nothing */
  :global(html[data-low] .stream-stage.below) .focus .tiles {
    height: 0;
    padding: 0;
  }

  :global(html[data-low] .stream-stage.below) .focus .slot.big {
    bottom: var(--pad);
  }

  /* The strip's tiles are small: the name and marks only, on the picture or the avatar */
  .focus .slot:not(.big) > :global(.tile) {
    padding: var(--sp-1) var(--sp-2);
    gap: var(--sp-1);
    border-radius: var(--r-md);
  }
</style>
