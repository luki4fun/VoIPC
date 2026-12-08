<script lang="ts">
  // Our camera before it goes live (privacy rule 2): the camera button opens this, the device
  // opens for a local preview with the choice of device, and only "Turn on" tells the room.
  // Closing it without that closes the device; leaving voice or moving to another room closes it
  // too (stores/camera.ts). Mounted once, in App.svelte; what it does is stores/camera.ts.

  import { untrack } from "svelte";
  import { backdrop, dialog } from "../actions/dialog.js";
  import {
    cameraDevices,
    cameraPreviewError,
    cameraPreviewOpen,
    closeCameraPreview,
    ownCamera,
    ownCameraPicture,
    ownCameraStream,
    rememberedCameraDevice,
    showCameraDevice,
    turnCameraOn,
    type CameraDevice,
  } from "../stores/camera.js";
  import { mediaStream } from "../actions/media-stream.js";

  let devices = $state<CameraDevice[]>([]);
  let chosen = $state<string>("");
  let opening = $state(false);
  let turning = $state(false);

  /** Opens the chosen device, then lists the devices again: their names come once one is allowed. */
  async function open(id: string) {
    opening = true;
    const ok = await showCameraDevice(id || null);
    opening = false;
    if (!$cameraPreviewOpen) return;
    devices = await cameraDevices();
    if (!ok && id) {
      // A device that is gone: the browser's choice instead
      chosen = "";
      if (await showCameraDevice(null)) devices = await cameraDevices();
    }
  }

  $effect(() => {
    if (!$cameraPreviewOpen) return;
    untrack(() => {
      devices = [];
      chosen = rememberedCameraDevice() ?? "";
      void open(chosen);
    });
  });

  async function turnOn() {
    turning = true;
    await turnCameraOn();
    turning = false;
  }

  // The picture is the preview's stream, read again whenever the device opens or closes
  const stream = $derived.by(() => {
    void $ownCamera.preview;
    return $cameraPreviewOpen ? ownCameraStream() : null;
  });
</script>

{#if $cameraPreviewOpen}
  <div class="overlay" role="presentation" onclick={backdrop(closeCameraPreview)}>
    <div class="camera-preview" use:dialog={{ onclose: closeCameraPreview }} aria-labelledby="camera-preview-title">
      <h3 id="camera-preview-title" class="dialog-title">Your camera</h3>
      <p class="note">Only you see this preview. Nobody sees your camera until you turn it on.</p>

      <div class="picture" data-camera-preview>
        {#if stream}
          <!-- Mirrored, as a mirror shows you; the room sees it the right way round -->
          <video use:mediaStream={stream} autoplay muted playsinline></video>
        {:else if $ownCamera.preview && $ownCameraPicture}
          <!-- The desktop app's picture (stores/camera.ts ownCameraPicture), mirrored the same -->
          <img src={$ownCameraPicture} alt="" />
        {:else}
          <span class="waiting">{opening ? "Opening the camera…" : "No picture"}</span>
        {/if}
      </div>

      {#if devices.length > 1}
        <label class="device">
          <span>Camera</span>
          <select
            bind:value={chosen}
            onchange={() => void open(chosen)}
            disabled={opening || turning}
            aria-label="Which camera"
          >
            {#each devices as d, i (d.deviceId || i)}
              <option value={d.deviceId}>{d.label || `Camera ${i + 1}`}</option>
            {/each}
          </select>
        </label>
      {/if}

      {#if $cameraPreviewError}
        <p class="error" role="alert">{$cameraPreviewError}</p>
      {/if}

      <div class="actions">
        <button class="btn btn-secondary" onclick={closeCameraPreview}>Cancel</button>
        <button
          class="btn btn-primary"
          onclick={turnOn}
          disabled={!$ownCamera.preview || opening || turning}
          data-camera-turn-on
        >Turn on</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-picker);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--sp-4);
    background: var(--scrim);
  }

  .camera-preview {
    width: min(480px, 100%);
    max-height: calc(100dvh - 32px);
    overflow-y: auto;
    padding: var(--sp-6);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    box-shadow: var(--shadow-dialog);
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
  }

  .dialog-title {
    font-size: var(--fs-xl);
    color: var(--text-primary);
  }

  .note {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
  }

  .picture {
    position: relative;
    display: grid;
    place-items: center;
    aspect-ratio: 16 / 9;
    background: var(--well);
    border-radius: var(--r-sm);
    overflow: hidden;
  }

  .picture video,
  .picture img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    transform: scaleX(-1);
  }

  .waiting {
    font-size: var(--fs-sm);
    color: var(--text-muted);
  }

  .device {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-size: var(--fs-md);
    color: var(--text-primary);
  }

  .device select {
    flex: 1;
    min-width: 0;
  }

  .error {
    font-size: var(--fs-md);
    color: var(--danger);
  }

  .actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--sp-2);
  }
</style>
