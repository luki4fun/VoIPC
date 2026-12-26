<script lang="ts">
  // The camera button in the voice bar, beside mute and share, as Discord's: off, one click turns
  // the camera on and our tile shows it (privacy rule 1: only this click opens the device; rule 3:
  // our tile shows it while it is on); on, it turns the camera off; while it opens, a click
  // cancels. Its caret opens the device menu (CameraDeviceMenu.svelte). Its state is the
  // camera's: lit while on, with how many watch, and "paused" when the link has no room for it. A
  // phone's camera turns round beside it while it is on, front to back and again.
  // Whether it shows and why it is off: camera-stage-rules.ts `cameraButton`.

  import {
    cameraButtonState,
    cameraFlips,
    cameraOpening,
    cancelCameraOn,
    flipCamera,
    ownCamera,
    showOwnCameraRequested,
    turnCameraOff,
    turnCameraOn,
  } from "../stores/camera.js";
  import { addNotification } from "../stores/notifications.js";
  import { pageBox } from "../ui-scale.js";
  import CameraDeviceMenu from "./CameraDeviceMenu.svelte";
  import Icon from "./Icons.svelte";

  const button = $derived($cameraButtonState);
  const on = $derived($ownCamera.on);
  const opening = $derived($cameraOpening && !on);
  const refused = $derived(!on && !opening && button.shown && !!button.off);
  const label = $derived(
    on
      ? $ownCamera.paused
        ? "Turn your camera off (paused: the link has no room for it now)"
        : $ownCamera.viewers > 0
          ? `Turn your camera off (${$ownCamera.viewers} watching)`
          : "Turn your camera off"
      : opening
        ? "Opening the camera… (click to cancel)"
        : button.shown && button.off
          ? button.off
          : "Turn your camera on",
  );

  const flipLabel = $derived($ownCamera.facing === "environment" ? "Use the front camera" : "Use the back camera");

  let menuAt = $state<{ x: number; y: number; up: number } | null>(null);

  function click() {
    // Why not, said on a press: a phone shows no tooltip
    if (refused) addNotification(label, "info");
    else if (on) void turnCameraOff();
    else if (opening) cancelCameraOn();
    else void turnCameraOn().then((is) => is && showOwnCameraRequested.update((n) => n + 1));
  }

  function toggleMenu(ev: MouseEvent) {
    ev.stopPropagation();
    if (menuAt) {
      menuAt = null;
      return;
    }
    const r = pageBox(ev.currentTarget as HTMLElement);
    menuAt = { x: r.left, y: r.bottom + 6, up: r.top - 6 };
  }
</script>

{#if button.shown}
  <div class="camera-split" class:on class:paused={on && $ownCamera.paused}>
    <!-- Before the camera's button, which stays under the thumb that pressed it -->
    {#if $cameraFlips}
      <button
        class="camera-flip"
        aria-label={flipLabel}
        title={flipLabel}
        onclick={() => void flipCamera()}
        data-camera-flip
      >
        <Icon name="camera-flip" size={16} />
      </button>
    {/if}
    <button
      class="camera-btn"
      aria-label={on ? "Camera on" : "Camera"}
      aria-pressed={on}
      aria-busy={opening}
      title={label}
      aria-disabled={refused}
      onclick={click}
      data-camera-button
    >
      <Icon name={on ? "camera" : "camera-off"} size={16} />
      {#if opening}<span class="opening" aria-hidden="true"></span>{/if}
      {#if on && $ownCamera.viewers > 0}<span class="viewers num">{$ownCamera.viewers}</span>{/if}
      {#if on && $ownCamera.paused}<span class="paused-tag">Paused</span>{/if}
    </button>
    <button
      class="camera-caret"
      aria-label="Choose a camera"
      aria-haspopup="menu"
      aria-expanded={!!menuAt}
      title="Choose a camera"
      onclick={toggleMenu}
      data-camera-caret
    >
      <Icon name="chevron-down" size={12} />
    </button>
  </div>
  {#if menuAt}
    <CameraDeviceMenu at={menuAt} onclose={() => (menuAt = null)} />
  {/if}
{/if}

<style>
  .camera-split {
    display: inline-flex;
    align-items: stretch;
    border-radius: var(--r-sm);
    background: var(--bg-tertiary);
    color: var(--text-secondary);
  }

  .camera-btn,
  .camera-flip,
  .camera-caret {
    display: inline-flex;
    align-items: center;
    min-height: 32px;
    background: none;
    color: inherit;
    font-size: var(--fs-sm);
    font-weight: 600;
  }

  .camera-btn {
    justify-content: center;
    gap: 6px;
    padding: 4px 8px 4px 10px;
  }

  .camera-split > :first-child {
    border-radius: var(--r-sm) 0 0 var(--r-sm);
  }

  .camera-flip + .camera-btn {
    border-left: 1px solid color-mix(in srgb, currentColor 20%, transparent);
  }

  .camera-flip,
  .camera-caret {
    justify-content: center;
    padding: 4px 6px;
  }

  .camera-flip {
    min-width: 32px;
  }

  .camera-caret {
    border-left: 1px solid color-mix(in srgb, currentColor 20%, transparent);
    border-radius: 0 var(--r-sm) var(--r-sm) 0;
  }

  .camera-btn:hover:not([aria-disabled="true"]),
  .camera-flip:hover,
  .camera-caret:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .camera-btn[aria-disabled="true"] {
    opacity: 0.5;
    cursor: not-allowed;
  }

  /* Mint means live: on is the one state that sends */
  .camera-split.on {
    background: var(--speaking);
    color: var(--on-success);
  }

  .camera-split.on .camera-btn:hover,
  .camera-split.on .camera-flip:hover,
  .camera-split.on .camera-caret:hover {
    background: color-mix(in srgb, black 12%, transparent);
    color: inherit;
  }

  .camera-split.on.paused {
    background: var(--warning);
  }

  .opening {
    width: 10px;
    height: 10px;
    border: 2px solid currentColor;
    border-right-color: transparent;
    border-radius: 50%;
    animation: spin 0.8s linear infinite;
  }

  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .opening {
      animation: none;
    }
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
    .camera-btn,
    .camera-flip,
    .camera-caret {
      min-width: var(--hit);
      min-height: var(--hit);
    }
  }
</style>
