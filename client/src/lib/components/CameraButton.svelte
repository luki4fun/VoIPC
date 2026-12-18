<script lang="ts">
  // The camera button in the voice bar, beside mute and share: off, it opens the preview
  // (CameraPreview.svelte; nothing goes out until "Turn on"); on, it turns the camera off. Its
  // state is the camera's: lit while on, with how many watch, and "paused" when the link has no
  // room for it. Whether it shows and why it is off: camera-stage-rules.ts `cameraButton`.

  import { cameraButtonState, openCameraPreview, ownCamera, turnCameraOff } from "../stores/camera.js";
  import Icon from "./Icons.svelte";

  const button = $derived($cameraButtonState);
  const on = $derived($ownCamera.on);
  const label = $derived(
    on
      ? $ownCamera.paused
        ? "Turn your camera off (paused: the link has no room for it now)"
        : $ownCamera.viewers > 0
          ? `Turn your camera off (${$ownCamera.viewers} watching)`
          : "Turn your camera off"
      : button.shown && button.off
        ? button.off
        : "Turn your camera on",
  );
</script>

{#if button.shown}
  <button
    class="camera-btn"
    class:on
    class:paused={on && $ownCamera.paused}
    aria-label={on ? "Camera on" : "Camera"}
    aria-pressed={on}
    title={label}
    disabled={!on && button.shown && !!button.off}
    onclick={() => (on ? void turnCameraOff() : openCameraPreview())}
    data-camera-button
  >
    <Icon name={on ? "camera" : "camera-off"} size={16} />
    {#if on && $ownCamera.viewers > 0}<span class="viewers num">{$ownCamera.viewers}</span>{/if}
    {#if on && $ownCamera.paused}<span class="paused-tag">Paused</span>{/if}
  </button>
{/if}

<style>
  .camera-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 32px;
    padding: 4px 10px;
    border-radius: var(--r-sm);
    background: var(--bg-tertiary);
    color: var(--text-secondary);
    font-size: var(--fs-sm);
    font-weight: 600;
  }

  .camera-btn:hover:not(:disabled) {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .camera-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  /* Mint means live: on is the one state that sends */
  .camera-btn.on {
    background: var(--speaking);
    color: var(--on-success);
  }

  .camera-btn.on.paused {
    background: var(--warning);
  }

  .viewers {
    min-width: 16px;
    padding: 0 4px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, currentColor 20%, transparent);
    text-align: center;
  }

  .paused-tag {
    font-size: var(--fs-micro);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  @media (pointer: coarse) {
    .camera-btn {
      min-height: var(--hit);
    }
  }
</style>
