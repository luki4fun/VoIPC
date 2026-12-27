<script lang="ts">
  // Settings › Voice & Video › Cameras (1.18): which camera the camera button opens and at what
  // quality, a test of it in or out of a call (stores/camera-test.ts; its picture stays on this page and ends with
  // this section), and the data saver for other people's cameras. While our camera is on in the
  // call, the picture is the call's own. The camera button's menu asks for this section by
  // `settingsAsk` (place "camera").

  import { onDestroy } from "svelte";
  import { get } from "svelte/store";
  import { settingsAsk } from "../../stores/channel-ui.js";
  import {
    cameraDevices,
    cameraQuality,
    cameraSupport,
    incomingCameras,
    ownCamera,
    ownCameraPicture,
    ownCameraStream,
    ownPictureOnScreen,
    pickCameraDevice,
    pickCameraQuality,
    rememberedCameraDevice,
    type CameraDevice,
  } from "../../stores/camera.js";
  import {
    cameraTestAway,
    cameraTestBlocked,
    cameraTestError,
    cameraTestOpening,
    cameraTestPicture,
    cameraTestStream,
    cameraTesting,
    startCameraTest,
    stopCameraTest,
  } from "../../stores/camera-test.js";
  import { openAppSettings } from "../../android-camera.js";
  import { CAMERA_CHOICES } from "../../camera-rules.js";
  import { cameraMenuItems } from "../../camera-stage-rules.js";
  import { mediaStream } from "../../actions/media-stream.js";
  import { tallPicture } from "../../picture-shape.js";

  let devices = $state<CameraDevice[]>([]);
  let picked = $state(rememberedCameraDevice());
  const items = $derived(cameraMenuItems(devices, picked));
  let section = $state<HTMLElement>();

  // The names come once a camera has opened: listed again whenever one does
  $effect(() => {
    void $cameraTesting;
    void $ownCamera.preview;
    void cameraDevices().then((d) => (devices = d));
  });

  // Asked for from the camera button's menu: this section, in view
  $effect(() => {
    const ask = $settingsAsk;
    if (ask?.tab !== "voice" || ask.place !== "camera" || !section) return;
    section.scrollIntoView({ block: "start" });
    settingsAsk.set(null);
  });

  // Leaving the tab or closing Settings ends the test: its picture is shown nowhere else
  onDestroy(() => {
    if (get(cameraTesting) || get(cameraTestOpening)) void stopCameraTest();
  });

  async function pick(id: string | null) {
    picked = id;
    await pickCameraDevice(id);
    followPick();
  }

  async function pickQuality(resolution: number) {
    await pickCameraQuality(resolution);
    followPick();
  }

  /** A test that runs follows the pick. */
  function followPick() {
    if (get(cameraTesting) || get(cameraTestOpening)) void startCameraTest();
  }

  const callOn = $derived($ownCamera.on);
  const testing = $derived($cameraTesting && !callOn);
  // The browser's picture is a stream, read again whenever a device opens or closes
  const stream = $derived.by(() => {
    void $ownCamera.preview;
    void $cameraTesting;
    if (callOn) return ownCameraStream();
    return testing ? cameraTestStream() : null;
  });
  const mirrored = $derived(callOn ? $ownCamera.facing !== "environment" : !$cameraTestAway);
  // The app's is a JPEG per picture
  const jpeg = $derived(callOn ? $ownCameraPicture : testing ? $cameraTestPicture : null);
  const drawsOwn = $derived(callOn || $cameraTesting || $cameraTestOpening);
  $effect(() => {
    if (drawsOwn) return ownPictureOnScreen();
  });
</script>

{#if $cameraSupport.send || $cameraSupport.view}
<div class="section" bind:this={section} data-camera-settings>
  <h4>Cameras</h4>
  {#if $cameraSupport.send}
    <label class="camera-device">
      <span>Camera</span>
      <select
        value={items.find((i) => i.checked)?.id ?? ""}
        onchange={(e) => void pick((e.target as HTMLSelectElement).value || null)}
        aria-label="Which camera"
        data-camera-device
      >
        {#each items as item (item.id ?? "")}
          <option value={item.id ?? ""}>{item.label}</option>
        {/each}
      </select>
    </label>
    <label class="camera-device">
      <span>Quality</span>
      <select
        value={$cameraQuality}
        onchange={(e) => void pickQuality(Number((e.target as HTMLSelectElement).value))}
        aria-label="Camera quality"
        data-camera-quality
      >
        {#each CAMERA_CHOICES as { resolution, mbPerHour } (resolution)}
          <option value={resolution}>{resolution}p, about {mbPerHour} MB an hour</option>
        {/each}
      </select>
    </label>
    <span class="toggle-hint">
      The data is what you send, and what each person who watches you receives. It goes down by itself on a weak
      connection, and with three or more cameras on in a call.
    </span>
    <div class="picture" data-camera-test-picture>
      {#if stream}
        <!-- Mirrored, as a mirror shows you, unless it looks away from you; the call sees it the
             right way round -->
        <video class:mirrored use:mediaStream={stream} use:tallPicture autoplay muted playsinline></video>
      {:else if jpeg}
        <img class:mirrored use:tallPicture src={jpeg} alt="" />
      {:else}
        <span class="waiting">
          {$cameraTestOpening ? "Opening the camera…" : "Test your camera here. Nobody else sees this picture."}
        </span>
      {/if}
    </div>
    {#if callOn}
      <span class="toggle-hint">Your camera is on in the call: this is what it sends.</span>
    {:else}
      <div class="test-actions">
        {#if $cameraTesting || $cameraTestOpening}
          <button class="btn btn-secondary" onclick={() => void stopCameraTest()} data-camera-test-stop>Stop test</button>
        {:else}
          <button class="btn btn-secondary" onclick={() => void startCameraTest()} data-camera-test>Test camera</button>
        {/if}
      </div>
    {/if}
    {#if $cameraTestError && !callOn}
      <p class="error" role="alert">{$cameraTestError}</p>
      {#if $cameraTestBlocked}
        <div class="test-actions">
          <button class="btn btn-secondary" onclick={openAppSettings} data-camera-open-settings>Open settings</button>
        </div>
      {/if}
    {/if}
  {/if}
  {#if $cameraSupport.view}
    <label class="toggle-row">
      <input type="checkbox" checked={!$incomingCameras} onchange={(e) => incomingCameras.set(!(e.target as HTMLInputElement).checked)} data-camera-saver />
      <span class="toggle-label">Don't show other people's cameras</span>
      <span class="toggle-hint">
        Saves data on this device: their tiles show their avatar instead, and none of their cameras is sent to you.
        Your own camera is not affected.
      </span>
    </label>
  {/if}
</div>
{/if}

<style>
  .camera-device {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-size: var(--fs-md);
    color: var(--text-primary);
  }

  .camera-device select {
    flex: 1;
    min-width: 0;
  }

  .picture {
    position: relative;
    display: grid;
    place-items: center;
    width: min(360px, 100%);
    aspect-ratio: 16 / 9;
    margin-top: var(--sp-2);
    background: var(--well);
    border-radius: var(--r-sm);
    overflow: hidden;
  }

  /* Out of the grid, whose row a tall picture would stretch past the frame */
  .picture video,
  .picture img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: cover;
  }

  .picture .mirrored {
    transform: scaleX(-1);
  }

  /* A phone's upright picture, whole */
  .picture :global([data-tall]) {
    object-fit: contain;
  }

  .waiting {
    padding: var(--sp-3);
    font-size: var(--fs-sm);
    color: var(--text-muted);
    text-align: center;
  }

  .test-actions {
    display: flex;
    gap: var(--sp-2);
    margin-top: var(--sp-2);
  }

  .error {
    margin-top: var(--sp-2);
    font-size: var(--fs-md);
    color: var(--danger);
  }
</style>
