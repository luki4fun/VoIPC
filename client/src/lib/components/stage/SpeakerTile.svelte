<script lang="ts">
  // One person in the call, as the Stage layout draws them: a large avatar
  // with the mint ring while they talk, their name, and what they are doing
  // to their own audio. A click opens the same member menu as every list
  // (actions/member-menu.ts) — volume, poke, direct message — so nothing a
  // person can do to somebody here is new code.
  //
  // The menu's trigger is the person (`.who`), stretched over the whole tile,
  // and Watch is a button beside it, not inside it: the children of a button
  // are not there for a screen reader, so Watch could not be reached (R5-06).
  //
  // A camera replaces the avatar (1.17): ours shows our own preview while it
  // is on, someone else's is drawn by the backend on this tile's canvas once
  // its first picture came (the avatar until then). Which tiles show one:
  // stores/camera.ts; a tile on screen asks for its camera (camera-watch.ts).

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
  import { openShare } from "../../stores/user-menu.js";
  import { watchingUserId } from "../../stores/screenshare.js";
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
    setCameraCanvas,
  } from "../../stores/camera.js";
  import { cameraTile } from "../../stores/camera-watch.js";
  import { mediaStream } from "../../actions/media-stream.js";

  interface Props {
    user: UserInfo;
    /** The filmstrip under a share: one row of small tiles. */
    small?: boolean;
  }
  let { user, small = false }: Props = $props();

  const self = $derived(user.user_id === $userId);
  // The own tile's marks are this device's, not the relay's word (dive 6 F11)
  const marks = $derived(shownMarks(user, $userId, $isMuted, $isDeafened));
  const talking = $derived($speakingUsers.has(user.user_id));
  const culled = $derived(isCulled(user.user_id, $audibleIds, $userId, false));
  const watched = $derived($watchingUserId === user.user_id);

  const camera = $derived($camerasShownNow.has(user.user_id));
  // Ours: the preview's stream, read again whenever the device opens or closes
  const ownStream = $derived.by(() => {
    void $ownCamera.preview;
    return self && camera ? ownCameraStream() : null;
  });
  // Ours on the desktop app: its pictures as JPEGs (no stream there)
  const ownPicture = $derived(self && camera && $ownCamera.preview ? $ownCameraPicture : null);
  // Someone else's: this tile's canvas, handed to the backend while it is here
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  /** The camera's pictures-on-a-new-canvas count when this canvas was handed over. */
  let framesBefore = $state(0);
  $effect(() => {
    const id = user.user_id;
    const canvas = canvasEl;
    if (!canvas) return;
    framesBefore = untrack(() => $cameraFrames.get(id) ?? 0);
    setCameraCanvas(id, canvas);
    return () => setCameraCanvas(id, null);
  });
  const picture = $derived(
    camera &&
      (self
        ? ownStream !== null || ownPicture !== null
        : canvasEl !== null && ($cameraFrames.get(user.user_id) ?? 0) > framesBefore),
  );

  const doing = $derived(
    [
      talking ? "talking" : null,
      marks.muted ? "muted" : null,
      marks.deafened ? "deafened" : null,
      $restrictions.has(user.user_id) ? "held back on this server" : null,
      user.is_screen_sharing ? "sharing their screen" : null,
      $camerasMarkedNow.has(user.user_id) ? "camera on" : null,
      culled ? "out of earshot in the game" : null,
    ]
      .filter(Boolean)
      .join(", "),
  );
</script>

<div
  class="tile"
  class:small
  class:talking
  class:culled
  class:camera
  class:picture
  data-stage-tile={user.user_id}
  use:cameraTile={user.user_id}
>
  {#if camera}
    <div class="picture-layer" aria-hidden="true">
      {#if self}
        <!-- Mirrored, as a mirror shows you; the room sees it the right way round -->
        {#if ownStream}<video class="own" use:mediaStream={ownStream} autoplay muted playsinline></video>
        {:else if ownPicture}<img class="own" src={ownPicture} alt="" />{/if}
      {:else}
        <canvas bind:this={canvasEl} data-camera-canvas={user.user_id}></canvas>
      {/if}
    </div>
  {/if}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="who"
    aria-label="{shortName(user.username)}{self ? ' (you)' : ''}{doing ? `, ${doing}` : ''}"
    use:memberMenu={{ user, idle: false, self }}
  >
    <span class="avatar" style={avatarStyle(user.username)} aria-hidden="true"
      >{user.username.charAt(0).toUpperCase()}<AvatarPicture account={user.account} /></span
    >
    <span class="name" title={user.username}>
      <MemberName username={user.username} account={user.account} />{#if self}<span class="you">(you)</span>{/if}
    </span>
    <span class="marks" aria-hidden="true">
      {#if marks.muted}<span class="mark" title="Muted"><Icon name="mic-off" size={small ? 12 : 14} /></span>{/if}
      {#if $restrictions.has(user.user_id)}{@const held = markTitle($restrictions.get(user.user_id)!, Date.now())}<span class="mark restricted-mark" role="img" title={held} aria-label={held}><Icon name="hourglass" size={small ? 12 : 14} /></span>{/if}
      {#if marks.deafened}<span class="mark" title="Deafened"><Icon name="headphones-off" size={small ? 12 : 14} /></span>{/if}
      {#if $camerasMarkedNow.has(user.user_id) && !picture}<span class="mark camera-mark" title="Camera on"><Icon name="camera" size={small ? 12 : 14} /></span>{/if}
    </span>
  </div>
  {#if user.is_screen_sharing && !watched}
    <button
      class="live"
      onclick={(e) => {
        e.stopPropagation();
        openShare(user.user_id);
      }}
      title={self ? "Show what you are sharing" : "Watch the stream"}
    >
      <span class="live-dot" aria-hidden="true"></span>
      {self ? "Your share" : "Watch"}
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

  .avatar {
    position: relative;
    display: grid;
    place-items: center;
    width: 72px;
    height: 72px;
    border-radius: 50%;
    font-size: var(--fs-2xl);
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

  .mark.camera-mark {
    color: var(--speaking);
  }

  .tile.culled {
    color: var(--text-muted);
  }

  .tile.culled .avatar {
    opacity: 0.5;
  }

  .live {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-height: 28px;
    padding: 2px 10px;
    border-radius: var(--r-pill);
    background: var(--accent);
    color: var(--on-accent);
    font-size: var(--fs-sm);
    font-weight: 600;
  }

  .live-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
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

  .picture-layer video.own,
  .picture-layer img.own {
    transform: scaleX(-1);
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

  .tile.picture .marks {
    padding: 2px 4px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, var(--bg-primary) 75%, transparent);
  }

  /* The ring moves to the tile's edge: the face is the picture now */
  .tile.picture.talking {
    border-color: var(--speaking);
    outline: 2px solid var(--speaking);
    outline-offset: -2px;
  }

  .tile.picture .live {
    position: absolute;
    top: var(--sp-2);
    left: var(--sp-2);
  }

  /* The filmstrip under a share */
  .tile.small {
    flex-direction: row;
    justify-content: flex-start;
    min-height: 0;
    min-width: 140px;
    padding: var(--sp-2) var(--sp-3);
    border-radius: var(--r-md);
  }

  .tile.small .who {
    flex-direction: row;
  }

  .tile.small .avatar {
    width: 32px;
    height: 32px;
    font-size: var(--fs-md);
  }

  .tile.small.talking .avatar {
    box-shadow:
      0 0 0 2px var(--bg-secondary),
      0 0 0 4px var(--speaking);
  }

  .tile.small .marks {
    position: static;
  }

  .tile.small .live {
    min-height: 24px;
  }

  /* A finger's size on a phone, the filmstrip's poster too (it is the
     button for switching to another share while watching one) */
  @media (pointer: coarse) {
    .live,
    .tile.small .live {
      min-height: var(--hit);
    }
  }
</style>
