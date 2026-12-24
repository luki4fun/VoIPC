<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import { onMount } from "svelte";
  import Icon from "./Icons.svelte";
  import { frameArrived, framePainted, latestFrame } from "../view-timing.js";
  import type { SharedFrame } from "../view-tally.js";
  import { viewStats } from "../share-view-stats.js";
  import { shareFigures } from "../stores/screenshare.js";
  import { sampleShareStats, tellMainWindow } from "../stores/share-stats.js";
  import {
    canvasView,
    setNativeCanvas,
    stopPull,
    takeShareView,
    tellMainWindowTooLarge,
    type PullEvents,
  } from "../native-view.js";
  import ShareViewPill from "./ShareViewPill.svelte";
  import { keepAwake } from "../stores/keep-awake.js";

  let { sharerName = "Unknown" }: { sharerName: string } = $props();

  let displayFrame = $state<string | null>(null);
  let displaySeq = -1;
  let pendingFrame: string | null = null;
  let rafScheduled = false;
  let audioReceiving = $state(false);
  /** The WebView's decoder has put its first picture on the canvas. */
  let canvasShown = $state(false);

  $effect(() => keepAwake());

  // Where the WebView decodes the share, this window draws it to its own canvas (native-view.ts)
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  $effect(() => {
    setNativeCanvas(canvasEl);
    return () => setNativeCanvas(null);
  });

  const pullEvents: PullEvents = {
    first: () => (canvasShown = true),
    // The main window says why, as when it draws the share itself
    tooLarge: () => {
      tellMainWindowTooLarge();
      stopWatching();
    },
  };

  /** This window draws the watched share from now on (the main window stops drawing it). */
  function takeOver() {
    canvasShown = false;
    void takeShareView(pullEvents);
  }

  onMount(() => {
    const unlistenFns: Array<() => void> = [];
    takeOver();
    // Another share watched while this window is open: it draws that one
    listen("watching-screenshare", () => takeOver()).then((fn) => unlistenFns.push(fn));

    // Register event listeners and collect unlisten functions
    listen<SharedFrame | string>("screenshare-frame", (event) => {
      viewStats.cameShown(event.payload);
      pendingFrame = frameArrived(event.payload);
      if (!rafScheduled) {
        rafScheduled = true;
        requestAnimationFrame(() => {
          rafScheduled = false;
          if (pendingFrame) {
            displayFrame = pendingFrame;
            displaySeq = latestFrame();
          }
        });
      }
    }).then((fn) => unlistenFns.push(fn));

    // The main window closes this too, when watching stops (App.svelte). Not on
    // `screenshare-stopped`: that is anybody in the channel ending theirs, and
    // closed this window while the one it shows was still live.
    listen("stopped-watching-screenshare", () => {
      getCurrentWindow().destroy().catch(() => {});
    }).then((fn) => unlistenFns.push(fn));

    let lastRecvCount = 0;
    // This window's own stats (a window of its own: its own draws, its own poll); the first
    // read is the base, so the counts run from when it opened. What it drew also goes to the
    // main window, which draws nothing of the share meanwhile
    const statsInterval = setInterval(() => {
      invoke<[number, number]>("get_screen_audio_status")
        .then(([, recvCount]) => {
          audioReceiving = recvCount !== lastRecvCount;
          lastRecvCount = recvCount;
        })
        .catch(() => {});
      sampleShareStats(0);
      tellMainWindow();
    }, 500);

    return () => {
      clearInterval(statsInterval);
      stopPull();
      unlistenFns.forEach((fn) => fn());
    };
  });

  function stopWatching() {
    invoke("stop_watching_screen_share").catch(() => {});
    getCurrentWindow().destroy().catch(() => {});
  }

  let contentEl = $state<HTMLDivElement | null>(null);

  function toggleFullscreen() {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      contentEl?.requestFullscreen().catch(() => {});
    }
  }
</script>

<div class="popout-viewer">
  <div class="popout-header">
    <span class="sharer-name">{sharerName}'s screen</span>
    <span class="audio-status" class:active={audioReceiving}>
      <span class="audio-icon" aria-hidden="true"><Icon name="music-note" size={12} /></span>
      {#if audioReceiving}
        <span class="audio-label">Audio</span>
        <span class="audio-dot"></span>
      {:else}
        <span class="audio-label">No audio</span>
      {/if}
    </span>
    {#if $shareFigures?.resolution}<ShareViewPill figures={$shareFigures} />{/if}
    <button
      class="fullscreen-btn"
      onclick={toggleFullscreen}
      title="Fullscreen (double-click video)"
      aria-label="Fullscreen"
    ><Icon name="maximize" size={16} /></button>
    <button class="stop-btn" onclick={stopWatching}>Stop watching</button>
  </div>
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="popout-content"
    bind:this={contentEl}
    ondblclick={toggleFullscreen}
    role="presentation"
  >
    {#if $canvasView}
      <canvas class="frame" class:hidden={!canvasShown} bind:this={canvasEl} aria-label="Screen share"></canvas>
      {#if !canvasShown}<div class="waiting">Waiting for video stream...</div>{/if}
    {:else if displayFrame}
      <img src={displayFrame} alt="Screen share" class="frame" onload={() => { framePainted(displaySeq); viewStats.drawn(); }} />
    {:else}
      <div class="waiting">Waiting for video stream...</div>
    {/if}
  </div>
</div>

<style>
  .popout-viewer {
    display: flex;
    flex-direction: column;
    height: 100vh;
    background: #000;
  }

  .popout-header {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 8px 16px;
    background: var(--bg-secondary);
    border-bottom: 1px solid var(--border);
    user-select: none;
    overflow: hidden;
    min-width: 0;
  }

  .sharer-name {
    font-size: var(--fs-body);
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    flex-shrink: 1;
    min-width: 0;
  }

  .audio-status {
    display: flex;
    align-items: center;
    gap: 4px;
    font-size: var(--fs-micro);
    color: var(--text-secondary);
    padding: 2px 8px;
    border-radius: 10px;
    background: var(--bg-tertiary);
    flex-shrink: 0;
  }

  .audio-status.active {
    color: var(--success);
    background: color-mix(in srgb, var(--success) 12%, transparent);
  }

  .audio-icon {
    font-size: var(--fs-body);
  }

  .audio-label {
    font-size: var(--fs-micro);
  }

  .audio-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--success);
    animation: pulse 1s infinite;
  }

  @keyframes pulse {
    0%, 100% { opacity: 1; }
    50% { opacity: 0.3; }
  }

  .fullscreen-btn {
    margin-left: auto;
    background: transparent;
    color: var(--text-secondary);
    border: 1px solid var(--border);
    padding: 4px 8px;
    font-size: var(--fs-md);
    line-height: 1;
    cursor: pointer;
    border-radius: 4px;
    flex-shrink: 0;
  }

  .fullscreen-btn:hover {
    color: var(--text-primary);
    border-color: var(--text-secondary);
  }

  .popout-content:fullscreen {
    background: #000;
  }

  .stop-btn {
    background: var(--danger);
    color: var(--on-danger);
    padding: 4px 12px;
    font-size: var(--fs-micro);
    border: none;
    border-radius: 6px;
    cursor: pointer;
    flex-shrink: 0;
    white-space: nowrap;
  }

  .stop-btn:hover {
    opacity: 0.9;
  }

  .popout-content {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
  }

  .frame {
    max-width: 100%;
    max-height: 100%;
    object-fit: contain;
  }

  .frame.hidden {
    display: none;
  }

  .waiting {
    color: var(--text-secondary);
    font-size: var(--fs-md);
    font-style: italic;
  }

  /* A finger needs 44px (--hit) */
  @media (pointer: coarse) {
    .stop-btn, .fullscreen-btn {
      min-width: var(--hit);
      min-height: var(--hit);
    }
  }
</style>
