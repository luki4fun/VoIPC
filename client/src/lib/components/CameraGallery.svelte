<script lang="ts">
  // The call's cameras as a grid of tiles: the Modern layout's camera view, which has no stage of
  // its own (the Stage layout shows cameras on its tiles). The tiles are the Stage's, so a camera,
  // its name, its marks and its member menu look and work the same in both.

  import { callMembers } from "../stores/roster.js";
  import { camerasShownNow, incomingCameras } from "../stores/camera.js";
  import SpeakerTile from "./stage/SpeakerTile.svelte";

  const shown = $derived($callMembers.filter((m) => $camerasShownNow.has(m.user_id)));
  const columns = $derived(Math.min(3, Math.max(1, Math.ceil(Math.sqrt(shown.length)))));
</script>

<div class="camera-gallery" data-camera-gallery>
  {#if shown.length > 0}
    <div class="grid" style="--cols: {columns}">
      {#each shown as user (user.user_id)}
        <SpeakerTile {user} />
      {/each}
    </div>
  {:else}
    <p class="empty">
      {$incomingCameras
        ? "No camera is on in this call."
        : "Other people's cameras are off on this device (Settings, Voice & video)."}
    </p>
  {/if}
</div>

<style>
  .camera-gallery {
    display: flex;
    overflow: auto;
  }

  .grid {
    margin: auto;
    display: grid;
    grid-template-columns: repeat(var(--cols), minmax(200px, 480px));
    gap: var(--sp-3);
    padding: var(--sp-4);
    width: 100%;
    justify-content: center;
  }

  .grid > :global(.tile) {
    aspect-ratio: 16 / 9;
    min-height: 0;
  }

  .empty {
    margin: auto;
    padding: var(--sp-6);
    color: var(--text-muted);
    font-size: var(--fs-md);
    text-align: center;
  }

  @media (max-width: 720px) {
    .grid {
      grid-template-columns: minmax(0, 1fr);
    }
  }
</style>
