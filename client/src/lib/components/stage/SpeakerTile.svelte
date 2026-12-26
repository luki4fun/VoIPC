<script lang="ts">
  // One person in the call view (CallView.svelte), in both layouts: a large
  // avatar with the mint ring while they talk, their name, and what they are
  // doing to their own audio. A click opens the same member menu as every list
  // (actions/member-menu.ts) — volume, poke, direct message — so nothing a
  // person can do to somebody here is new code. The menu's trigger is the
  // person (`.who`), stretched over the whole tile. A share they make is a
  // tile of its own (ShareTile.svelte).
  //
  // A camera replaces the avatar (1.17): ours shows our own preview while it
  // is on, someone else's is drawn by the backend on this tile's canvas once
  // its first picture came (the avatar until then). Which tiles show one:
  // stores/camera.ts; a tile on screen asks for its camera (camera-watch.ts).
  //
  // A tile with a picture is shown big by a click (1.18), as Discord's, and
  // the grid comes back by another: its member menu is then on a right click,
  // a long press and the keys, and its "Show big" button is the keyboard's
  // way to the same.

  import { untrack } from "svelte";
  import { avatarStyle } from "../../avatar.js";
  import { shortName } from "../../username.js";
  import { isDeafened, isMuted, userId } from "../../stores/connection.js";
  import { restrictions } from "../../stores/restrictions.js";
  import { markTitle } from "../../restrict-rules.js";
  import { speakingUsers } from "../../stores/users.js";
  import { audibleIds } from "../../stores/room.js";
  import { isCulled } from "../../stores/roster.js";
  import { shownMarks } from "../../roster-rules.js";
  import { memberMenu } from "../../actions/member-menu.js";
  import Icon from "../Icons.svelte";
  import MemberName from "../MemberName.svelte";
  import AvatarPicture from "../AvatarPicture.svelte";
  import type { UserInfo } from "../../types.js";
  import {
    cameraFrames,
    camerasMarkedNow,
    camerasShownNow,
    ownCamera,
    ownCameraPicture,
    ownCameraStream,
    ownPictureOnScreen,
    dropCameraCanvas,
    setCameraCanvas,
  } from "../../stores/camera.js";
  import { cameraTile } from "../../stores/camera-watch.js";
  import { keepAwake } from "../../stores/keep-awake.js";
  import { camerasStalled } from "../../stores/camera-stall.js";
  import { unreadable } from "../../stores/key-health.js";
  import { UNREADABLE_MARK } from "../../key-health-rules.js";
  import { mediaStream } from "../../actions/media-stream.js";
  import { tallPicture } from "../../picture-shape.js";

  interface Props {
    user: UserInfo;
    /** The big tile of the call view. */
    focused?: boolean;
    /** Shows this tile big, or the grid again. */
    ontogglefocus: () => void;
  }
  let { user, focused = false, ontogglefocus }: Props = $props();

  const self = $derived(user.user_id === $userId);
  // The own tile's marks are this device's, not the relay's word (dive 6 F11)
  const marks = $derived(shownMarks(user, $userId, $isMuted, $isDeafened));
  const talking = $derived($speakingUsers.has(user.user_id));
  const culled = $derived(isCulled(user.user_id, $audibleIds, $userId, false));
  // Their sound and picture do not open on this device (the backend's key health)
  const sealed = $derived($unreadable.has(user.user_id));

  const camera = $derived($camerasShownNow.has(user.user_id));
  // Ours: the preview's stream, read again whenever the device opens or closes
  const ownStream = $derived.by(() => {
    void $ownCamera.preview;
    return self && camera ? ownCameraStream() : null;
  });
  const mirrored = $derived($ownCamera.facing !== "environment");
  // Ours in the app: its pictures as JPEGs (no stream there)
  const drawsOwn = $derived(self && camera && $ownCamera.preview);
  const ownPicture = $derived(drawsOwn ? $ownCameraPicture : null);
  $effect(() => {
    if (drawsOwn) return ownPictureOnScreen();
  });
  // Someone else's: this tile's canvas, handed to the backend while it is here
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  /** The camera's pictures-on-a-new-canvas count when this canvas was handed over. */
  let framesBefore = $state(0);
  // By the id alone: a roster for the room we stand in hands every tile a new `user` object,
  // and a canvas handed over again waited for a first picture the backend had drawn long
  // before, the avatar back over a picture still playing
  const tileUser = $derived(user.user_id);
  $effect(() => {
    const id = tileUser;
    const canvas = canvasEl;
    if (!canvas) return;
    framesBefore = untrack(() => $cameraFrames.get(id) ?? 0);
    setCameraCanvas(id, canvas);
    return () => dropCameraCanvas(id, canvas);
  });
  const picture = $derived(
    camera &&
      (self
        ? ownStream !== null || ownPicture !== null
        : canvasEl !== null && ($cameraFrames.get(user.user_id) ?? 0) > framesBefore),
  );

  // Their picture is an old one: nothing came for a while (a lock says more, where it is that)
  const stalled = $derived(picture && !self && !sealed && $camerasStalled.has(user.user_id));

  // Watching somebody's camera needs no hand on the mouse; our own picture is no reason
  $effect(() => {
    if (picture && !self) return keepAwake();
  });

  // A picture is worth showing big; one shown big can always be put back
  const focusable = $derived(picture || focused);

  const doing = $derived(
    [
      talking ? "talking" : null,
      marks.muted ? "muted" : null,
      marks.deafened ? "deafened" : null,
      $restrictions.has(user.user_id) ? "held back on this server" : null,
      user.is_screen_sharing ? "sharing their screen" : null,
      $camerasMarkedNow.has(user.user_id) ? "camera on" : null,
      stalled ? "no picture right now" : null,
      culled ? "out of earshot in the game" : null,
      sealed ? "cannot be heard or seen on this device yet" : null,
    ]
      .filter(Boolean)
      .join(", "),
  );
</script>

<div
  class="tile"
  class:talking
  class:culled
  class:camera
  class:picture
  class:stalled
  class:focused
  data-stage-tile={user.user_id}
  use:cameraTile={user.user_id}
>
  {#if camera}
    <div class="picture-layer" aria-hidden="true">
      {#if self}
        <!-- Mirrored, as a mirror shows you, unless it looks away from you; the room sees it the
             right way round -->
        {#if ownStream}<video class:mirrored use:mediaStream={ownStream} use:tallPicture autoplay muted playsinline></video>
        {:else if ownPicture}<img class:mirrored use:tallPicture src={ownPicture} alt="" />{/if}
      {:else}
        <canvas bind:this={canvasEl} data-camera-canvas={user.user_id}></canvas>
      {/if}
    </div>
  {/if}
  <!-- svelte-ignore a11y_no_static_element_interactions, a11y_click_events_have_key_events -->
  <div
    class="who"
    aria-label="{shortName(user.username)}{self ? ' (you)' : ''}{doing ? `, ${doing}` : ''}"
    use:memberMenu={{ user, idle: false, self, click: !focusable }}
    onclick={focusable ? ontogglefocus : undefined}
  >
    <span class="avatar" style={avatarStyle(user.username)} aria-hidden="true"
      >{user.username.charAt(0).toUpperCase()}<AvatarPicture account={user.account} /></span
    >
    {#if self && picture && $ownCamera.paused}<span class="paused-note" data-camera-paused>Paused: weak connection</span>{/if}
    {#if stalled}<span class="paused-note" data-camera-stalled>No picture right now</span>{/if}
    <span class="name" title={user.username}>
      <MemberName username={user.username} account={user.account} />{#if self}<span class="you">(you)</span>{/if}
    </span>
    <span class="marks" aria-hidden="true">
      {#if marks.muted}<span class="mark" title="Muted"><Icon name="mic-off" size={14} /></span>{/if}
      {#if $restrictions.has(user.user_id)}{@const held = markTitle($restrictions.get(user.user_id)!, Date.now())}<span class="mark restricted-mark" role="img" title={held} aria-label={held}><Icon name="hourglass" size={14} /></span>{/if}
      {#if marks.deafened}<span class="mark" title="Deafened"><Icon name="headphones-off" size={14} /></span>{/if}
      {#if $camerasMarkedNow.has(user.user_id) && !picture}<span class="mark camera-mark" title="Camera on"><Icon name="camera" size={14} /></span>{/if}
      {#if sealed}<span class="mark sealed-mark" role="img" title={UNREADABLE_MARK} aria-label={UNREADABLE_MARK} data-sealed><Icon name="lock" size={14} /></span>{/if}
    </span>
  </div>
  {#if focusable}
    <!-- The keyboard's way to what a click on the picture does -->
    <button
      class="focus-btn"
      onclick={(e) => {
        e.stopPropagation();
        ontogglefocus();
      }}
      aria-label={focused ? "Show everyone" : `Show ${shortName(user.username)} big`}
      title={focused ? "Show everyone" : "Show big"}
      data-tile-focus
    >
      <Icon name={focused ? "minimize" : "maximize"} size={16} />
    </button>
  {/if}
</div>

<style>
  .tile {
    position: relative;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--sp-2);
    min-height: 168px;
    padding: var(--sp-4) var(--sp-3);
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    color: var(--text-primary);
    cursor: pointer;
    transition: border-color var(--dur-fast), background-color var(--dur-fast);
    /* Its own stacking context, for the trigger's layer below */
    isolation: isolate;
  }

  .tile:hover {
    background: var(--bg-hover);
  }

  .who {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--sp-2);
    min-width: 0;
    max-width: 100%;
  }

  /* The whole tile is the trigger, as it was: a layer over the tile's own
     background and under everything on it, so the name and the marks keep
     their tooltips and Watch its own click */
  .who::after {
    content: "";
    position: absolute;
    inset: 0;
    z-index: -1;
  }

  /* Keyboard focus rings the tile, not the avatar and name inside it */
  .who:focus-visible {
    outline: none;
  }

  .tile:has(> .who:focus-visible) {
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }

  /* The call view sizes it to its tile (`--avatar`) */
  .avatar {
    position: relative;
    display: grid;
    place-items: center;
    width: var(--avatar, 72px);
    height: var(--avatar, 72px);
    border-radius: 50%;
    font-size: calc(var(--avatar, 72px) * 0.28);
    font-weight: 700;
    /* The ring is drawn by the box-shadow, so talking never moves a pixel */
    box-shadow: 0 0 0 0 transparent;
    transition: box-shadow var(--dur-fast);
  }

  /* Mint means live: the ring is the one place the tile uses it */
  .tile.talking .avatar {
    box-shadow:
      0 0 0 3px var(--bg-secondary),
      0 0 0 6px var(--speaking);
  }

  .tile.talking {
    border-color: color-mix(in srgb, var(--speaking) 45%, var(--border));
  }

  .name {
    max-width: 100%;
    font-size: var(--fs-md);
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .you {
    margin-left: 0.3em;
    font-weight: 400;
    color: var(--text-secondary);
  }

  .marks {
    position: absolute;
    top: var(--sp-2);
    right: var(--sp-2);
    display: flex;
    gap: var(--sp-1);
    color: var(--danger);
  }

  .mark {
    display: inline-flex;
  }

  .mark.sealed-mark {
    color: var(--danger);
  }

  .mark.camera-mark {
    color: var(--speaking);
  }

  .tile.culled {
    color: var(--text-muted);
  }

  .tile.culled .avatar {
    opacity: 0.5;
  }

  /* A camera (1.17): the picture fills the tile under the name and the
     marks; the avatar stays until the first picture came. The name moves
     to the bottom corner, and the menu's layer still spans the tile */
  .tile.camera {
    overflow: hidden;
  }

  .picture-layer {
    position: absolute;
    inset: 0;
    z-index: -1;
    pointer-events: none;
    container-type: size;
  }

  .tile.picture .picture-layer {
    background: var(--well);
  }

  .picture-layer video,
  .picture-layer img,
  .picture-layer canvas {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }

  .tile.stalled .picture-layer canvas {
    opacity: 0.4;
  }

  .picture-layer .mirrored {
    transform: scaleX(-1);
  }

  /* A phone held upright in a wide tile: all of it shows, where filling the tile left a strip */
  @container (min-aspect-ratio: 1 / 1) {
    .picture-layer :global([data-tall]) {
      object-fit: contain;
    }
  }

  .tile.picture {
    justify-content: flex-end;
    align-items: flex-start;
    padding: var(--sp-2);
  }

  .tile.picture .who {
    align-items: flex-start;
  }

  .tile.picture .avatar {
    display: none;
  }

  .tile.picture .name {
    padding: 2px 8px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
    font-size: var(--fs-sm);
  }

  /* Ours goes on moving here while nobody gets it; theirs stands still and looks alive */
  .paused-note {
    padding: 2px 8px;
    border-radius: var(--r-pill);
    background: var(--warning);
    color: var(--on-success);
    font-size: var(--fs-sm);
    font-weight: 600;
  }

  .tile.picture .marks {
    padding: 2px 4px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
  }

  /* No marks, no pill: an empty one was a dark dash on the picture's corner */
  .tile.picture .marks:not(:has(.mark)) {
    display: none;
  }

  /* The ring moves to the tile's edge: the face is the picture now */
  .tile.picture.talking {
    border-color: var(--speaking);
    outline: 2px solid var(--speaking);
    outline-offset: -2px;
  }

  /* Shown big, the whole picture shows, as the sender framed it */
  .tile.focused .picture-layer video,
  .tile.focused .picture-layer img,
  .tile.focused .picture-layer canvas {
    object-fit: contain;
  }

  /* Show big / show everyone: on the picture's corner while the pointer or
     the keyboard is on the tile, always where there is no pointer to hover */
  .focus-btn {
    position: absolute;
    right: var(--sp-2);
    bottom: var(--sp-2);
    display: inline-grid;
    place-items: center;
    width: 32px;
    height: 32px;
    padding: 0;
    border-radius: var(--r-sm);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
    color: var(--text-primary);
    opacity: 0;
    transition: opacity var(--dur-fast);
  }

  .tile:hover .focus-btn,
  .tile:focus-within .focus-btn,
  .tile.focused .focus-btn {
    opacity: 1;
  }

  @media (hover: none) {
    .focus-btn {
      opacity: 1;
    }
  }

  /* A finger's size on a phone */
  @media (pointer: coarse) {
    .focus-btn {
      width: var(--hit);
      height: var(--hit);
    }
  }
</style>
