<script lang="ts">
  // The camera button's device menu (its caret): which camera the button opens, the system's
  // choice first, and the way to the camera settings (the test). A pick is remembered on this
  // device and, while the camera is on, switches its picture at once (stores/camera.ts
  // pickCameraDevice). What it lists: camera-stage-rules.ts cameraMenuItems. Placed at its
  // opening point as the emote card is, and a menu by its keys.

  import { portal } from "../actions/portal.js";
  import { menu } from "../actions/menu.js";
  import { fit } from "../actions/fit.js";
  import { cameraDevices, pickCameraDevice, rememberedCameraDevice, type CameraDevice } from "../stores/camera.js";
  import { cameraMenuItems } from "../camera-stage-rules.js";
  import { settingsAsk } from "../stores/channel-ui.js";
  import Icon from "./Icons.svelte";

  let { at, onclose }: { at: { x: number; y: number; up: number }; onclose: () => void } = $props();

  let devices = $state<CameraDevice[] | null>(null);
  let picked = $state(rememberedCameraDevice());
  const items = $derived(cameraMenuItems(devices ?? [], picked));

  $effect(() => {
    void cameraDevices().then((d) => (devices = d));
    // A click anywhere else closes it
    addEventListener("click", onclose);
    return () => removeEventListener("click", onclose);
  });

  function pick(id: string | null) {
    picked = id;
    onclose();
    void pickCameraDevice(id);
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div
  class="camera-menu"
  style="left: {at.x}px; top: {at.y}px"
  use:portal
  use:fit={at.up}
  use:menu={{ onclose, label: "Camera" }}
  onclick={(e) => e.stopPropagation()}
  data-camera-menu
>
  <span class="head">Camera</span>
  {#each items as item (item.id ?? "")}
    <button type="button" role="menuitemradio" aria-checked={item.checked} onclick={() => pick(item.id)}>
      <span class="mark" class:checked={item.checked} aria-hidden="true"></span>
      <span class="label">{item.label}</span>
    </button>
  {/each}
  {#if devices !== null && items.length === 1}
    <p class="hint">Each camera shows here by name once one has been on.</p>
  {/if}
  <hr />
  <button
    type="button"
    onclick={() => {
      onclose();
      settingsAsk.set({ tab: "voice", place: "camera" });
    }}
    data-camera-settings-open
  >
    <Icon name="settings" size={14} />
    <span class="label">Camera settings…</span>
  </button>
</div>

<style>
  .camera-menu {
    position: fixed;
    z-index: var(--z-menu);
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 220px;
    max-width: min(320px, calc(var(--window-w, 100vw) - 16px));
    padding: 6px;
    font-size: var(--fs-sm);
    color: var(--text-primary);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    box-shadow: var(--shadow-menu);
  }

  .head {
    padding: 4px 8px;
    font-size: var(--fs-micro);
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-muted);
  }

  button {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 32px;
    padding: 4px 8px;
    border-radius: var(--r-sm);
    background: none;
    color: inherit;
    text-align: left;
  }

  button:hover,
  button:focus-visible {
    background: var(--bg-hover);
  }

  .label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .mark {
    flex: none;
    width: 12px;
    height: 12px;
    border: 2px solid var(--text-muted);
    border-radius: 50%;
  }

  .mark.checked {
    border-color: var(--accent);
    background: radial-gradient(var(--accent) 0 40%, transparent 45%);
  }

  .hint {
    padding: 4px 8px;
    color: var(--text-muted);
  }

  hr {
    width: 100%;
    margin: 4px 0;
    border: none;
    border-top: 1px solid var(--border);
  }

  @media (pointer: coarse) {
    button {
      min-height: var(--hit);
    }
  }
</style>
