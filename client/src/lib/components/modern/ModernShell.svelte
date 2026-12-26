<script lang="ts">
  // The modern layout: rail, channel sidebar, chat, member list.
  //
  // Named for what it is rather than what it borrows from. The shape is the one
  // most people arriving here have spent years in, and the pieces under
  // components/modern/ exist only for it; everything with behaviour in it is
  // shared with the stage layout.
  //
  // Every behaviour-carrying piece under it is shared with the stage layout —
  // the channel dialogs, the member menu, the push-to-talk keys. What is here is
  // arrangement, plus the chrome Discord has and VoIPC did not: the rail, the
  // server header, the user panel.
  //
  // Panel widths are set on *this* element rather than on :root, which is what
  // makes a width dragged here independent of the one the stage layout uses.
  //
  // The call (1.18) is the centre pane's other view, as Discord's: its Call
  // button puts the call view (CallPane) where the chat is, the lists staying
  // beside it, and a staged share (watched, or ours big) keeps it there. The
  // chat stays mounted under it, hidden, so a half-written message waits.

  import { onDestroy, untrack } from "svelte";
  import { get } from "svelte/store";
  import { backdrop, dialog } from "../../actions/dialog.js";
  import { resizeHandle } from "../../actions/resizable.js";
  import { swipeable, type Pane } from "../../actions/swipe.js";
  import { defaultPanels } from "../../ui-prefs.js";
  import { activePanels, updateActivePanels, updateActiveStreamChat } from "../../stores/ui-prefs.js";
  import { chatOnScreen, isMobile, shareCoversWindow, showChatRequested, showShareRequested } from "../../stores/platform.js";
  import { centreView, currentProximity } from "../../stores/room.js";
  import { streamStage, watchingUserId } from "../../stores/screenshare.js";
  import { chatDocked } from "../../stores/call-view.js";
  import { micLane } from "../../stores/mixer.js";
  import { viewingVoice, voice } from "../../stores/channels.js";
  import { showOwnCameraRequested } from "../../stores/camera.js";
  import { isMuted } from "../../stores/connection.js";
  import { toggleMute } from "../../stores/voice.js";
  import { serverEntries, showConnectDialog } from "../../connect.js";
  import { pushLayer } from "../../stores/back-stack.js";
  import { shellContextMenu } from "../../context-menu.js";

  import ChatPanel from "../ChatPanel.svelte";
  import CameraButton from "../CameraButton.svelte";
  import MobilePTT from "../MobilePTT.svelte";
  import ReconnectOverlay from "../ReconnectOverlay.svelte";
  import VoiceControls from "../VoiceControls.svelte";
  import Icon from "../Icons.svelte";

  import ServerRail from "./ServerRail.svelte";
  import ServerHeader from "./ServerHeader.svelte";
  import ChannelSidebar from "./ChannelSidebar.svelte";
  import VoicePanel from "./VoicePanel.svelte";
  import UserPanel from "./UserPanel.svelte";
  import MemberList from "./MemberList.svelte";
  import ActivityOverlay from "./ActivityOverlay.svelte";
  import CallPane from "./CallPane.svelte";

  interface Props {
    onopensettings: () => void;
  }
  let { onopensettings }: Props = $props();

  let shell: HTMLDivElement | undefined = $state(undefined);

  // ── Narrow layout ──────────────────────────────────────────────────────
  //
  // Three panes on a track wider than the window, dragged with a thumb. Which
  // one is showing is decided by a container query on the shell rather than by
  // $isMobile, following the argument already written in MixerView: a container
  // query is the codebase's way of being responsive, and it means the phone
  // layout also appears in a narrow desktop window, which is how it gets
  // developed without a phone. `$isMobile` stays for what is about the device.
  let pane = $state<Pane>(1);
  /** Live offset while a finger is down; null when it is not. */
  let dragOffset = $state<number | null>(null);
  /** What the push-to-talk bar actually measures, so the message list reserves
   *  the space the bar takes rather than a number somebody guessed once. It is
   *  `position: fixed`, so nothing else makes room for it. */
  let pttHeight = $state(0);

  /** Where the track sits for each pane. Not evenly spaced: the drawers are
   *  82% of the width and the chat is all of it, so the member drawer has to
   *  travel past both of the panes before it (82 + 100) less the sliver of chat
   *  it leaves showing, the same sliver the channel drawer leaves on its side. */
  const PANE_OFFSET = [0, -82, -164].map((n) => `calc(100% * ${n} / 264)`); // % of the track: all three

  // Set as custom properties rather than as a transform, so the container query
  // below decides whether the track moves at all — at desktop width the three
  // panes are simply side by side and none of this applies.
  const trackStyle = $derived(
    `--pane-offset: ${PANE_OFFSET[pane]}; --drag: ${dragOffset ?? 0}px;` +
      (dragOffset === null ? "" : " --drag-duration: 0s;"),
  );

  // An activity covers the whole window, so the drawers must not also be
  // draggable underneath it.
  const activityOpen = $derived(($centreView === "room" && $currentProximity !== "off") || $centreView === "mixer");

  /** The call view in the centre pane: asked for here, or a share staged (it never plays hidden). */
  const callPaneShown = $derived(($centreView === "call" && $viewingVoice) || $streamStage !== null);

  /** The shell's content box — what the container query below measures. Not
   *  `clientWidth`: that includes the safe-area padding, so in landscape on a
   *  phone with a notch the CSS stacked the panes while this still said
   *  "wide", and the drawer button collapsed a sidebar nobody could see. */
  let shellRect = $state<DOMRectReadOnly | undefined>(undefined);
  /** Are the panes stacked? The same 720px the container query uses —
   *  observed, for what the markup shows (inert panes, pressed buttons). */
  const narrow = $derived((shellRect?.width ?? 9999) <= 720);
  /** The same question, measured now, for a click or a touch to act on: a
   *  resize observer only reports at the next frame, and a window in the
   *  background has none — a click there read a stale "wide". */
  function isNarrow(): boolean {
    if (!shell) return narrow;
    const cs = getComputedStyle(shell);
    const width = shell.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
    return width <= 720;
  }

  function toggleDrawer(which: Pane) {
    pane = pane === which ? 1 : which;
  }

  // Picking a channel or "Message" asks for the chat (stores/platform.ts showChatPane), and
  // something can be where it is: the channel list, a drawer over it on a phone, or the call, the
  // mixer or the room. Left there, the click looked like it did nothing. A staged share keeps the
  // centre, its docked chat opening beside it.
  // Only a *new* request, as in StageShell: the counter is read once at mount, and what is open is
  // untracked, or showing the call would ask for the chat again.
  let handledRequest = get(showChatRequested);
  $effect(() => {
    const n = $showChatRequested;
    if (n === handledRequest) return;
    handledRequest = n;
    untrack(() => {
      const staged = $streamStage !== null;
      if (staged && !$chatDocked) updateActiveStreamChat((c) => (c.open = true));
      if ($centreView !== "chat" && !(staged && $centreView === "call")) centreView.set("chat");
      if (isNarrow()) pane = 1;
    });
  });

  // Whether the chat can be read now. What arrives in the open conversation while it cannot
  // counts, as in any other (chat-arrival.ts), and the Call button says so
  $effect(() =>
    chatOnScreen.set(
      !(narrow && pane !== 1) && !activityOpen && (!callPaneShown || $chatDocked) && !$shareCoversWindow,
    ),
  );
  onDestroy(() => chatOnScreen.set(true));
  const unread = $derived($serverEntries.find((e) => e.active)?.unread ?? 0);

  // A share watched from a drawer on a phone shows at once, and Back meets no drawer behind it.
  // The next one too, watched while the first is on the stage, and the same one or our own asked for again
  let handledShare = get(showShareRequested);
  $effect(() => {
    const again = $showShareRequested !== handledShare;
    handledShare = $showShareRequested;
    if (!again && ($streamStage !== "watch" || $watchingUserId === null)) return;
    untrack(() => {
      if (isNarrow()) pane = 1;
    });
  });

  // An open drawer is a layer: Android's Back and Escape put the chat back
  $effect(() => {
    if (pane === 1) return;
    return pushLayer(() => (pane = 1));
  });

  function onkeydown(e: KeyboardEvent) {
    // A dialog's own Escape stops at the dialog (actions/dialog.ts), so this
    // only sees one nothing else took
    if (e.key === "Escape" && pane !== 1 && !e.defaultPrevented) {
      e.preventDefault();
      pane = 1;
    }
  }

  /** The full voice bar, on demand: mode, VAD meter, gain and output sliders. */
  let voiceOpen = $state(false);

  const panels = $derived($activePanels);
  const defaults = defaultPanels("modern");

  // The talk button is for the call, and our camera's beside it: out of voice
  // there is nothing they could open, and the space goes back to the chat.
  const showPtt = $derived($isMobile && $voice !== null);

  // Turning our camera on shows the call, so our own tile shows what goes out
  // (privacy rule 3: visible while on)
  let handledCamera = get(showOwnCameraRequested);
  $effect(() => {
    const n = $showOwnCameraRequested;
    if (n === handledCamera) return;
    handledCamera = n;
    untrack(() => {
      if (!$viewingVoice) return;
      centreView.set("call");
      if (isNarrow()) pane = 1;
    });
  });

  // The toasts keep above the phone's bar, as above the Stage layout's dock (Toast.svelte):
  // over it, one covered the camera button it was about
  $effect(() => {
    if (!showPtt || pttHeight <= 0) return;
    const root = document.documentElement;
    root.style.setProperty("--dock-room", `calc(${pttHeight}px + max(8px, var(--safe-bottom)))`);
    return () => root.style.removeProperty("--dock-room");
  });
  $effect(() => {
    if ($centreView === "call" && !$viewingVoice) centreView.set("chat");
  });
</script>

<svelte:window {onkeydown} />

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="modern-shell"
  class:mobile={$isMobile}
  class:ptt={showPtt}
  bind:this={shell}
  bind:contentRect={shellRect}
  style="--sidebar-width: {panels.sidebar}px; --memberlist-width: {panels.members}px; --ptt-space: {pttHeight}px;"
  oncontextmenu={shellContextMenu}
>
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="track"
    style={trackStyle}
    use:swipeable={{
      pane: () => pane,
      onmove: (px) => (dragOffset = px),
      onsettle: (next) => (pane = next),
      // Only where the panes are stacked, and never under an activity.
      enabled: () => !activityOpen && isNarrow(),
    }}
  >
  <!-- Off-screen panes leave the tab order and the accessibility tree -->
  <div class="pane pane-left" inert={narrow && pane !== 0}>
  <ServerRail onadd={() => showConnectDialog.set(true)} />

  {#if panels.sidebar_open}
    <div class="sidebar">
      <ServerHeader onopensettings={onopensettings} />
      <ChannelSidebar />
      <VoicePanel />
      <UserPanel {onopensettings} onopenvoice={() => (voiceOpen = !voiceOpen)} />
    </div>
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="resize-handle"
      role="separator"
      aria-label="Resize the channel sidebar"
      use:resizeHandle={{
        target: shell ?? null,
        prop: "--sidebar-width",
        min: 160,
        max: 480,
        defaultWidth: defaults.sidebar,
        current: () => panels.sidebar,
        onsettle: (px) => updateActivePanels((p) => (p.sidebar = px)),
      }}
    ></div>
  {/if}

  </div>

  <div class="pane pane-main">
  <main class="content" inert={narrow && pane !== 1}>
    <!-- The shell's buttons are on whichever pane shows, never twice -->
    <div class="centre-chat" class:away={callPaneShown}>
      <ChatPanel headerExtra={callPaneShown ? undefined : headerControls} />
    </div>
    {#if callPaneShown}<CallPane headerExtra={headerControls} />{/if}
    <ReconnectOverlay />
  </main>
  {#if pane !== 1}
    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
    <div class="pane-scrim" onclick={() => (pane = 1)} title="Back to chat"></div>
  {/if}
  </div>

  {#if panels.members_open}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="resize-handle"
      role="separator"
      aria-label="Resize the member list"
      use:resizeHandle={{
        target: shell ?? null,
        prop: "--memberlist-width",
        min: 140,
        max: 480,
        invert: true,
        defaultWidth: defaults.members,
        current: () => panels.members,
        onsettle: (px) => updateActivePanels((p) => (p.members = px)),
      }}
    ></div>
    <div class="pane pane-members" inert={narrow && pane !== 2}><MemberList /></div>
  {/if}
  </div>

  {#if showPtt}
    <div class="mobile-ptt-bar" bind:clientHeight={pttHeight}>
      <MobilePTT />
      <!-- As the user panel's, which is behind the drawer: muting must take one tap -->
      <button
        class="bar-mute"
        class:danger={$isMuted}
        aria-label="Mute"
        aria-pressed={$isMuted}
        title={$isMuted ? "Unmute" : "Mute"}
        onclick={toggleMute}
      ><Icon name={$isMuted ? "mic-off" : "mic-on"} size={24} /></button>
      <CameraButton />
    </div>
  {/if}
</div>

{#if voiceOpen}
  <div class="voice-overlay" role="presentation" onclick={backdrop(() => (voiceOpen = false))}>
    <div class="voice-popover" aria-label="Voice" use:dialog={{ onclose: () => (voiceOpen = false) }}>
      <div class="popover-title">Voice</div>
      <!-- The real voice bar, restyled. Mode select, VAD meter, mic gain,
           output volume and the screen-share controls all come with it, so
           none of them is written twice. -->
      <VoiceControls />
    </div>
  </div>
{/if}

<!-- The talk button draws over an activity: it leaves that much room -->
<ActivityOverlay pttSpace={showPtt ? pttHeight + 16 : 0} />

{#snippet headerControls()}
  <button
    class="header-btn drawer-btn"
    onclick={() => {
      if (isNarrow()) toggleDrawer(0);
      else updateActivePanels((p) => (p.sidebar_open = !p.sidebar_open));
    }}
    title="Channels"
    aria-label="Channels"
    aria-expanded={narrow ? pane === 0 : panels.sidebar_open}
  >
    <Icon name="hamburger" size={18} />
  </button>
  {#if $currentProximity !== "off"}
    <button
      class="header-btn"
      class:on={$centreView === "room"}
      onclick={() => centreView.set($centreView === "room" ? "chat" : "room")}
      title={$centreView === "room" ? "Close the virtual room" : "Show the virtual room"}
      aria-label="Virtual room"
      aria-pressed={$centreView === "room"}
    >
      <Icon name="room" size={18} />
    </button>
  {/if}
  {#if $viewingVoice}
    <!-- A staged share keeps the call in view: Stop watching leaves it -->
    <button
      class="header-btn"
      class:on={callPaneShown}
      onclick={() => {
        if ($streamStage === null) centreView.set($centreView === "call" ? "chat" : "call");
      }}
      title={$streamStage !== null
        ? "The call stays in view while a share is shown"
        : callPaneShown
          ? "Back to the chat"
          : "Show the call"}
      aria-label={callPaneShown && unread > 0 ? `Call, ${unread} unread in the chat` : "Call"}
      aria-pressed={callPaneShown}
      aria-disabled={$streamStage !== null}
      data-call-view
    >
      <Icon name="volume" size={18} />
      {#if callPaneShown && $streamStage === null && unread > 0}<span class="header-dot" aria-hidden="true"></span>{/if}
    </button>
  {/if}
  <button
    class="header-btn"
    class:on={$centreView === "mixer"}
    class:warn={$micLane.effect !== "none"}
    onclick={() => centreView.set($centreView === "mixer" ? "chat" : "mixer")}
    title={$micLane.effect !== "none"
      ? `Mixer — your voice is going out as a ${$micLane.effect}`
      : "Mixing desk"}
    aria-label={$micLane.effect !== "none"
      ? `Mixing desk — your voice is going out as a ${$micLane.effect}`
      : "Mixing desk"}
    aria-pressed={$centreView === "mixer"}
  >
    <Icon name="music-note" size={18} />
  </button>
  <button
    class="header-btn"
    class:on={narrow ? pane === 2 : panels.members_open}
    onclick={() => {
      if (isNarrow()) toggleDrawer(2);
      else updateActivePanels((p) => (p.members_open = !p.members_open));
    }}
    title={panels.members_open ? "Hide the member list" : "Show the member list"}
    aria-label="Member list"
    aria-pressed={narrow ? pane === 2 : panels.members_open}
  >
    <Icon name="members" size={18} />
  </button>
{/snippet}

<style>
  .modern-shell {
    display: flex;
    height: 100%;
    width: var(--window-w, 100%);
    overflow: hidden;
    background: var(--bg-primary);
    container: shell / inline-size;
    /* Android draws this WebView behind the status and navigation bars, so
       without these the header sits under the clock and the user panel — the
       settings gear with it — sits under the back button. Zero everywhere the
       insets do not exist, which is every desktop and most browsers. */
    box-sizing: border-box;
    padding-top: var(--safe-top);
    padding-bottom: var(--safe-bottom);
    padding-left: var(--safe-left);
    padding-right: var(--safe-right);
  }

  .track {
    display: flex;
    flex: 1;
    min-width: 0;
  }

  /* Wide: the panes are not boxes at all, so the rail, sidebar, chat and member
     list are direct flex children of the track and lay out exactly as they did
     before there were panes. */
  .pane {
    display: contents;
  }

  .sidebar {
    display: flex;
    flex-direction: column;
    width: var(--sidebar-width, 240px);
    min-width: 160px;
    flex-shrink: 0;
    background: var(--bg-secondary);
    overflow: hidden;
  }

  .content {
    position: relative;
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    background: var(--bg-primary);
  }

  .content > :global(.chat-panel),
  .centre-chat > :global(.chat-panel) {
    flex: 1;
    min-height: 0;
    width: auto;
  }

  /* No box of its own: the chat lays out as the content's child, as before */
  .centre-chat {
    display: contents;
  }

  .centre-chat.away {
    display: none;
  }

  /* The channel sidebar and member list carry their own widths; here they fill
     the space this shell gave them. */
  .sidebar > :global(.channel-list) {
    width: 100%;
    min-width: 0;
    border-right: none;
  }

  .resize-handle {
    width: 4px;
    flex-shrink: 0;
    cursor: col-resize;
    background: transparent;
    /* Horizontal drags are ours; nothing here scrolls sideways. */
    touch-action: none;
  }

  .resize-handle:hover,
  .resize-handle:focus-visible {
    background: var(--accent);
  }

  .resize-handle:focus-visible {
    outline: none;
  }

  /* 4px to see, 12px to grab */
  .resize-handle {
    position: relative;
  }

  .resize-handle::before {
    content: "";
    position: absolute;
    inset: 0 -4px;
  }

  /* Room for the push-to-talk button, which is `position: fixed` and so makes
     room for itself nowhere. It is rendered on `$isMobile` (and only in voice)
     rather than on a width, so the space it needs is reserved on the same
     condition, `.ptt` — the
     container query below is about the shape of the panes, and in landscape it
     does not match while the bar is still there. Both columns it covers get it:
     the message list, and the drawer, whose foot is your own name with the
     mute, deafen and settings buttons on it. On the sidebar rather than on the
     pane: outside the container query below a pane is `display: contents`, and
     padding on a box that generates none does nothing — which is how landscape
     came to keep its own version of this bug. */
  .modern-shell.ptt .pane-main .content,
  .modern-shell.ptt .pane-left .sidebar {
    padding-bottom: calc(var(--ptt-space, 64px) + 16px);
  }

  .mobile-ptt-bar {
    position: fixed;
    /* A phone on its side has its navigation bar left or right */
    left: calc(8px + var(--safe-left));
    right: calc(8px + var(--safe-right));
    bottom: max(8px, var(--safe-bottom));
    /* Over the panes and over a full-window activity — you have to be able to
       talk while watching a share — but under every dialog: a talk button
       drawn over a dialog is a dialog you cannot finish (app.css, layers). */
    z-index: var(--z-ptt);
    display: flex;
    gap: 8px;
    justify-content: center;
    /* Between and beside its buttons the panes under it take the touch */
    pointer-events: none;
  }

  .mobile-ptt-bar > :global(*) {
    pointer-events: auto;
  }

  /* The keyboard is up on a phone held sideways: some 130 px are left, and what is being written
     needs them. The bar lay over the message box. */
  @media (max-height: 240px) and (pointer: coarse) {
    .modern-shell.ptt:has(.pane-main :global(:is(input, textarea):focus)) .mobile-ptt-bar {
      display: none;
    }

    .modern-shell.ptt:has(.pane-main :global(:is(input, textarea):focus)) .pane-main .content {
      padding-bottom: 0;
    }
  }

  .mobile-ptt-bar > :global(.mobile-ptt) {
    flex: 1;
    width: auto;
    min-width: 0;
  }

  /* As their neighbour looks: they lie over the panes as well */
  .bar-mute,
  .mobile-ptt-bar > :global(.camera-split) {
    border: 2px solid var(--border);
    border-radius: 12px;
    background: var(--bg-secondary);
    overflow: hidden;
  }

  .bar-mute {
    display: flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    min-width: calc(var(--hit) + 4px);
    min-height: calc(var(--hit) + 4px);
    padding: 0;
    color: var(--text-secondary);
  }

  .bar-mute.danger {
    color: var(--danger);
  }

  .mobile-ptt-bar :global(.camera-btn svg),
  .mobile-ptt-bar :global(.camera-flip svg) {
    width: 24px;
    height: 24px;
  }

  .mobile-ptt-bar > :global(.camera-split.on) {
    border-color: var(--speaking);
    background: var(--speaking);
  }

  .mobile-ptt-bar > :global(.camera-split.on.paused) {
    border-color: var(--warning);
    background: var(--warning);
  }

  /* ── The voice popover ── */
  .voice-overlay {
    position: fixed;
    inset: 0;
    z-index: var(--z-dialog-over);
    background: var(--scrim);
    display: flex;
    align-items: flex-end;
    justify-content: flex-start;
    padding: 16px;
    /* Over the navigation bar and the notch, not under them */
    padding-bottom: max(16px, var(--safe-bottom));
    padding-left: max(16px, var(--safe-left));
  }

  .voice-popover {
    /* 92% of the window: the 100% is the overlay's, less its padding */
    width: min(520px, calc((100% + 32px) * 0.92));
    padding: 12px;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: 8px;
    box-shadow: var(--shadow-dialog);
  }

  .popover-title {
    font-size: var(--fs-micro);
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.02em;
    color: var(--text-secondary);
    margin-bottom: 8px;
  }

  .voice-popover > :global(.voice-controls) {
    flex-wrap: wrap;
    padding: 0;
    background: transparent;
    border-top: none;
  }

  /* ── Header controls, rendered into ChatPanel's header ── */
  .header-btn {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 30px;
    height: 30px;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: none;
    border-radius: 4px;
  }

  /* Hover only where there is one: a finger leaves it stuck on (Stage too) */
  @media (hover: hover) {
    .header-btn:hover {
      background: var(--bg-hover);
      color: var(--text-primary);
    }
  }

  .header-btn.on {
    color: var(--text-primary);
    background: var(--bg-hover);
  }

  .header-btn.warn {
    color: var(--danger);
  }

  /* As the Stage's, on its chat button */
  .header-dot {
    position: absolute;
    top: 3px;
    right: 3px;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--danger);
    border: 2px solid var(--bg-primary);
  }

  /* A finger needs 44px; the 30px box stays for a mouse */
  @media (pointer: coarse) {
    .header-btn {
      width: var(--hit);
      height: var(--hit);
    }
  }

  /* The drawer button is only useful where the panes are stacked; at desktop
     width it collapses the sidebar instead, which is worth having but not
     worth a permanent button. */
  .drawer-btn {
    display: none;
  }

  .pane-scrim {
    display: none;
  }

  /* ── Medium: a tablet, a half-width window ──
     Rail, sidebar and members at their desktop widths left the chat ~200px
     at 768px, and dragged-out panels could take it to nothing. Between the
     phone shape and a full desktop the two side panels give way to the chat. */
  @container shell (min-width: 721px) and (max-width: 1100px) {
    .sidebar {
      width: min(var(--sidebar-width, 240px), 26%);
    }

    /* .modern too: it has to outweigh MemberList's own width rule */
    .pane-members > :global(.user-list.modern) {
      width: min(var(--memberlist-width, 240px), 22%);
      min-width: 0;
    }
  }

  /* ── Narrow: the phone shape ────────────────────────────────────────────
     Three panes on a track, dragged with a thumb. A container query rather
     than a media query, for the reason MixerView already gives: it is the
     element's own width that decides, which also means this appears in a
     narrow desktop window and can be developed without a phone. */
  @container shell (max-width: 720px) {
    .track {
      /* The three panes together, each a share of it. Not cqw, which WebKitGTK 2.54 multiplies
         by the interface scale once more */
      flex: none;
      width: 264%;
      transform: translate3d(calc(var(--pane-offset, 0%) + var(--drag, 0px)), 0, 0);
      transition: transform var(--drag-duration, var(--dur-base)) cubic-bezier(0.2, 0.8, 0.2, 1);
      /* Horizontal pans are ours, vertical ones stay with the scroller and
         stay at full speed. The same lever ChannelList pulls, and the reason
         this is not a pile of preventDefault(). */
      touch-action: pan-y;
    }

    /* A scroller in it starts over, so each list says so itself: without this a swipe over the
       messages or the channels was the browser's, and nothing moved */
    .track
      :global(
        :is(
            .messages,
            .thread-messages,
            .archive-rows,
            .archive-results,
            .search-results,
            .channel-list,
            .server-rail,
            .users,
            .idle-users
          )
      ) {
      touch-action: pan-y;
    }

    .pane {
      display: flex;
      flex-shrink: 0;
      overflow: hidden;
    }

    .pane-left {
      width: calc(100% * 82 / 264);
    }

    .pane-main {
      width: calc(100% * 100 / 264);
    }

    .pane-members {
      width: calc(100% * 82 / 264);
    }

    .pane-left .sidebar {
      width: auto;
      flex: 1;
      min-width: 0;
    }

    .pane-members > :global(.user-list) {
      width: 100%;
    }

    /* Nothing to drag when the panes are full width. */
    .resize-handle {
      display: none;
    }



    .drawer-btn {
      display: flex;
    }

    .pane-main {
      position: relative;
    }

    /* A share over the whole window (ScreenShareViewer's `immersive`) is fixed, and the track's
       transform makes the track what that is placed in: all three panes wide, its bar's buttons
       off the window. This pane's place on it is the window: 82 % of the shell inside its insets,
       as PANE_OFFSET moves the track, and back over those. */
    .pane-main :global(.viewer.immersive) {
      left: calc((var(--window-w, 100vw) - var(--safe-left) - var(--safe-right)) * 0.82 - var(--safe-left));
      right: auto;
      width: var(--window-w, 100vw);
      top: calc(-1 * var(--safe-top));
      bottom: calc(-1 * var(--safe-bottom));
      height: auto;
    }

    /* The panes beside this one reach under the insets: next to the camera of a phone on its side
       stood a strip of the member list. Not over a share that covers the window, insets and all. */
    .modern-shell:not(:has(:global(.viewer.immersive)))::after {
      content: "";
      position: fixed;
      inset: 0;
      border: 0 solid var(--bg-primary);
      border-width: 0 var(--safe-right) 0 var(--safe-left);
      pointer-events: none;
    }

    /* The dimmed backdrop: the sliver of chat still showing is the way
       back, for anyone who would rather tap than swipe. */
    .pane-scrim {
      display: block;
      position: absolute;
      inset: 0;
      background: var(--scrim);
    }
  }
</style>
