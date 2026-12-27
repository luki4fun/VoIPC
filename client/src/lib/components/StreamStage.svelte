<script lang="ts">
  // The stream view: the call view (CallView.svelte, 1.18) with the chat
  // docked beside it or under it while a share is on the stage — one we watch,
  // big or in the grid, or the preview of our own shown big. The chat's
  // toggles are on that share's bar while it is big, and on a bar over the
  // grid while it is not, so the chat is never out of reach.
  //
  // Shared by the layouts — Modern shows it in its centre pane (CallPane),
  // Stage on the stage — and remembered per layout in `ui_prefs.stream_chat`:
  // whether the chat is open, where, and how big (a phone on its side starts
  // with it shut, stores/ui-prefs.ts). Under 600 px of its own width the chat
  // always goes below, since a phone has no room beside anything; the side
  // width is kept for later.

  import { resizeHandle } from "../actions/resizable.js";
  import {
    defaultStreamChat,
    STREAM_CHAT_HEIGHT_MAX,
    STREAM_CHAT_HEIGHT_MIN,
    STREAM_CHAT_WIDTH_MAX,
    STREAM_CHAT_WIDTH_MIN,
  } from "../ui-prefs.js";
  import { activeStreamChat, uiLayout, updateActiveStreamChat } from "../stores/ui-prefs.js";
  import { isSharingScreen, streamStage } from "../stores/screenshare.js";
  import { openSharePicker, shareControlsShown, stopSharing } from "../stores/share-controls.js";
  import { isMobile } from "../stores/platform.js";
  import { displayChannel, displayChannelId, shownMessages } from "../stores/roster.js";
  import { activeDmUserId, activeDmUsername } from "../stores/chat-state.js";
  import { serverAddress } from "../stores/connection.js";
  import { blocked, revealedRows } from "../stores/blocks.js";
  import { newestUnfolded } from "../block-rules.js";
  import { callArrangement, chatDocked } from "../stores/call-view.js";
  import ChatPanel from "./ChatPanel.svelte";
  import CallView from "./CallView.svelte";
  import Icon from "./Icons.svelte";

  interface Props {
    /** False where the layout has a chat of its own to open instead: Stage
     *  on a phone, whose chat sheet this would only shrink the share for. */
    dockChat?: boolean;
  }
  let { dockChat = true }: Props = $props();

  let root = $state<HTMLDivElement | undefined>(undefined);
  let width = $state(0);

  const prefs = $derived($activeStreamChat);
  /** A share is on the stage: the chat docks beside the call view when asked for. */
  const staged = $derived($streamStage !== null);
  /** That share is big: the chat's toggles are on its bar. Otherwise on a bar over the grid. */
  const streamBig = $derived(staged && $callArrangement.focused?.kind === "share");
  const gridBar = $derived(dockChat && staged && !streamBig);
  const docked = $derived(dockChat && $chatDocked);
  const narrow = $derived(width > 0 && width < 600);
  const split = $derived(narrow ? "below" : prefs.split);
  const size = $derived(split === "side" ? prefs.width : prefs.height);
  const defaults = $derived(defaultStreamChat($uiLayout));

  // ── The unread dot ──
  //
  // While the chat is hidden, the toggle says when the conversation it would
  // show has moved on. "Seen" is the newest message while the chat was docked,
  // or when the conversation itself changed — opening another channel is not
  // news from this one. Newer, not just different: a message expiring under
  // its timer is no news either, nor is one from someone blocked.
  // A direct one by its person's name, which outlives their id (they came back)
  const conversation = $derived(
    `${$serverAddress}/${$activeDmUserId === null ? `#${$displayChannelId}` : `@${$activeDmUsername}`}`,
  );
  const newest = $derived(
    newestUnfolded($blocked, $shownMessages, $activeDmUserId === null && !!$displayChannel?.anonymous, $revealedRows),
  );
  let seen = $state(0);
  let seenIn = "";
  // Seen only while the chat is on screen: open, and docked beside the call view
  $effect(() => {
    if (docked || conversation !== seenIn) {
      seen = newest;
      seenIn = conversation;
    }
  });
  const unread = $derived(!docked && newest > seen);

  // Turning a phone hides the chat (stores/ui-prefs.ts) but keeps it: attached files, an answer
  // or an edit begun in it wait for the turn back. Its button closes it for good.
  let kept = $state(false);
  $effect.pre(() => {
    if (docked) kept = true;
    else if (!staged) kept = false;
  });

  function toggleChat() {
    if (prefs.open) kept = false;
    updateActiveStreamChat((c) => (c.open = !c.open));
  }

  function toggleSplit() {
    updateActiveStreamChat((c) => (c.split = c.split === "side" ? "below" : "side"));
  }
</script>

<div
  class="stream-stage"
  class:side={docked && split === "side"}
  class:below={docked && split === "below"}
  bind:this={root}
  bind:clientWidth={width}
  style="--stream-chat-size: {size}px;"
>
  <div class="stream">
    {#if gridBar}<div class="grid-bar">{@render controls()}</div>{/if}
    <CallView controls={dockChat ? controls : undefined} />
  </div>

  {#if docked}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="split-handle"
      role="separator"
      aria-label="Resize the chat"
      use:resizeHandle={{
        target: root ?? null,
        prop: "--stream-chat-size",
        axis: split === "side" ? "x" : "y",
        // The handle is on the chat's leading edge: dragging towards the
        // stream grows the chat.
        invert: true,
        min: split === "side" ? STREAM_CHAT_WIDTH_MIN : STREAM_CHAT_HEIGHT_MIN,
        max: split === "side" ? STREAM_CHAT_WIDTH_MAX : STREAM_CHAT_HEIGHT_MAX,
        defaultWidth: split === "side" ? defaults.width : defaults.height,
        current: () => size,
        onsettle: (px) =>
          updateActiveStreamChat((c) => {
            if (split === "side") c.width = px;
            else c.height = px;
          }),
      }}
    ></div>
  {/if}
  {#if docked || kept}
    <div class="stream-chat" class:away={!docked}><ChatPanel /></div>
  {/if}
</div>

{#snippet controls()}
  <!-- The stream view covers the voice bar's Share in a narrow window: its own here.
       Not on a phone, which shares nothing (the voice bar hides it there too). -->
  {#if $shareControlsShown && !$isMobile}
    {#if $isSharingScreen}
      <button aria-label="Stop sharing your screen" class="stage-btn share-toggle on" onclick={stopSharing} title="Stop sharing your screen">
        <Icon name="monitor-off" size={16} />
      </button>
    {:else}
      <button aria-label="Share your screen" class="stage-btn share-toggle" onclick={openSharePicker} title="Share your screen">
        <Icon name="monitor" size={16} />
      </button>
    {/if}
  {/if}
  <button
    class="stage-btn chat-toggle"
    class:on={prefs.open}
    aria-label={unread ? "Chat, new messages" : "Chat"}
    aria-pressed={prefs.open}
    onclick={toggleChat}
    title={prefs.open ? "Hide the chat" : unread ? "Show the chat — new messages" : "Show the chat"}
  >
    <Icon name="direct-message" size={16} />
    {#if unread}<span class="unread-dot"></span>{/if}
  </button>
  {#if prefs.open && !narrow}
    <button aria-label={split === "side" ? "Put the chat under the stream" : "Put the chat beside the stream"}
      class="stage-btn split-toggle"
      onclick={toggleSplit}
      title={split === "side" ? "Put the chat under the stream" : "Put the chat beside the stream"}
    >
      <Icon name={split === "side" ? "split-below" : "split-side"} size={16} />
    </button>
  {/if}
{/snippet}

<style>
  .stream-stage {
    display: flex;
    flex: 1;
    height: 100%;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
    background: var(--bg-primary);
  }

  .stream-stage.below {
    flex-direction: column;
  }

  .stream {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
  }

  .stream > :global(.call-view) {
    flex: 1;
    min-width: 0;
    min-height: 0;
  }

  /* The chat's toggles while no share is big: over the grid, at its end */
  .grid-bar {
    display: flex;
    justify-content: flex-end;
    gap: 6px;
    padding: var(--sp-2) var(--sp-3) 0;
  }

  /* Capped as a share of the view as well, so a size remembered from a big
     window never leaves the stream nothing in a small one. */
  .stream-chat {
    display: flex;
    flex-shrink: 0;
    min-width: 0;
    min-height: 0;
  }

  .stream-chat.away {
    display: none;
  }

  .side .stream-chat {
    width: var(--stream-chat-size);
    max-width: 60%;
    border-left: 1px solid var(--border);
  }

  .below .stream-chat {
    height: var(--stream-chat-size);
    max-height: 70%;
    border-top: 1px solid var(--border);
  }

  /* The call view keeps room for the share's bar, the strip and a picture worth seeing: at the
     app's own 800 x 600 the chat's usual height left the picture a few pixels. Not on a
     phone, where the keyboard takes that height from the chat. */
  @media not all and (pointer: coarse) {
    .below .stream-chat {
      max-height: max(140px, min(70%, 100% - 350px));
    }
  }

  /* The keyboard is up on a phone held sideways: the picture gives way to what is written in. Cut
     off below the picture, that was written in unseen, and Chromium 159 leaves the cursor of a
     box nobody can see at its start: every word came out backwards. */
  @media (max-height: 240px) and (pointer: coarse) {
    .below:has(> .stream-chat :global(:is(input, textarea):focus)) > .stream,
    .below:has(> .stream-chat :global(:is(input, textarea):focus)) > .split-handle {
      display: none;
    }

    .below:has(> .stream-chat :global(:is(input, textarea):focus)) > .stream-chat {
      flex: 1;
      height: auto;
      max-height: none;
      border-top: 0;
    }
  }

  .stream-chat > :global(.chat-panel) {
    flex: 1;
    min-width: 0;
    min-height: 0;
    width: auto;
  }

  .split-handle {
    flex-shrink: 0;
    background: transparent;
    /* The drag is ours; nothing here scrolls along it. */
    touch-action: none;
  }

  .side .split-handle {
    width: 4px;
    cursor: col-resize;
  }

  .below .split-handle {
    height: 4px;
    cursor: row-resize;
  }

  /* A finger needs more than four pixels to find. */
  @media (pointer: coarse) {
    .side .split-handle {
      width: 12px;
    }

    .below .split-handle {
      height: 12px;
    }
  }

  .split-handle:hover {
    background: var(--accent);
  }

  .stage-btn {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 3px 6px;
    background: transparent;
    color: var(--text-secondary);
    border: 1px solid var(--border);
    border-radius: 4px;
    flex-shrink: 0;
  }

  .stage-btn:hover,
  .stage-btn.on {
    color: var(--text-primary);
    border-color: var(--text-secondary);
  }

  .stage-btn.on {
    background: var(--bg-hover);
  }

  .unread-dot {
    position: absolute;
    top: -3px;
    right: -3px;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--danger);
    border: 1.5px solid var(--bg-secondary);
  }

  /* A finger needs 44px (--hit) */
  @media (pointer: coarse) {
    .stage-btn {
      min-width: var(--hit);
      min-height: var(--hit);
    }
  }
</style>
