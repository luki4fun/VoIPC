<script lang="ts">
  // The virtual room and the mixing desk, full screen.
  //
  // VoIPC's centre column is a slot the classic layout swaps between chat, room
  // and mixer. This layout has no such column and nothing equivalent, so
  // in this layout they take the whole window and close with Escape — the shape
  // Discord uses for an Activity.
  //
  // Driven by `centreView`, the store the other layout reads. There is
  // deliberately no second selector: the comment in stores/room.ts explains why
  // one selector beats several booleans, and that reasoning did not stop
  // applying because a second layout arrived.
  //
  // The call and its shares are not an activity (1.18): they are the centre
  // pane's call view (CallPane.svelte), with the lists still beside them.

  import { dialog } from "../../actions/dialog.js";
  import { centreView, currentProximity } from "../../stores/room.js";
  import RoomView from "../RoomView.svelte";
  import MixerView from "../MixerView.svelte";
  import Icon from "../Icons.svelte";

  interface Props {
    /** Height of the phone's talk button, which draws over this view: the
     *  body leaves that much room so the bottom of the view stays usable. */
    pttSpace?: number;
  }
  let { pttSpace = 0 }: Props = $props();

  const showRoom = $derived($centreView === "room" && $currentProximity !== "off");
  const showMixer = $derived($centreView === "mixer");
  const open = $derived(showRoom || showMixer);
  const title = $derived(showRoom ? "Virtual room" : showMixer ? "Mixing desk" : "");

  function close() {
    centreView.set("chat");
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key === "Escape" && open) {
      e.preventDefault();
      close();
    }
  }
</script>

<svelte:window {onkeydown} />

{#if open}
  <div
    class="activity"
    aria-label={title}
    style="--ptt-space: {pttSpace}px"
    use:dialog={{ onclose: close }}
  >
    <div class="activity-bar">
      <span class="activity-title">{title}</span>
      <span class="activity-actions">
        <button aria-label="Close (Esc)" class="activity-close" onclick={close} title="Close (Esc)">
          <Icon name="close" size={18} />
        </button>
      </span>
    </div>
    <div class="activity-body">
      {#if showRoom}
        <RoomView />
      {:else if showMixer}
        <MixerView />
      {/if}
    </div>
  </div>
{/if}

<style>
  .activity {
    position: fixed;
    inset: 0;
    z-index: var(--z-activity);
    display: flex;
    flex-direction: column;
    background: var(--bg-primary);
    /* Android draws the WebView under its status and navigation bars, the
       same as for the shell: without these the bar sits under the clock and
       a docked chat's message box under the back button. Zero elsewhere. */
    box-sizing: border-box;
    padding: env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom)
      env(safe-area-inset-left);
  }

  .activity-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 10px 16px;
    background: var(--bg-secondary);
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .activity-title {
    font-size: var(--fs-body);
    font-weight: 600;
    color: var(--text-primary);
  }

  .activity-actions {
    display: flex;
    align-items: center;
    gap: 8px;
  }

  .activity-close {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 32px;
    height: 32px;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: none;
    border-radius: 4px;
  }

  .activity-close:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .activity-body {
    flex: 1;
    display: flex;
    min-height: 0;
    overflow: hidden;
    padding-bottom: var(--ptt-space, 0px);
  }

  .activity-body > :global(*) {
    flex: 1;
    min-width: 0;
    min-height: 0;
  }

  @media (pointer: coarse) {
    .activity-close {
      width: var(--hit);
      height: var(--hit);
    }
  }
</style>
