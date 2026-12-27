<script lang="ts">
  // The bottom-left panel: who you are, and the two buttons you reach for
  // most. Everything it does goes through stores/voice.ts, the same actions the
  // classic voice bar and the push-to-talk key use.

  import { avatarStyle } from "../../avatar.js";
  import {
    connectionState,
    isDeafened,
    isMuted,
    userId,
    username,
  } from "../../stores/connection.js";
  import { users } from "../../stores/users.js";
  import { toggleDeafen, toggleMute } from "../../stores/voice.js";
  import { micFailed } from "../../stores/mic-failed.js";
  import { selfHeard } from "../../stores/self-heard.js";
  import Icon from "../Icons.svelte";
  import MemberName from "../MemberName.svelte";
  import AvatarPicture from "../AvatarPicture.svelte";

  interface Props {
    onopensettings: () => void;
    onopenvoice: () => void;
  }
  let { onopensettings, onopenvoice }: Props = $props();

  // The name the channel knows us by: in an anonymous channel that is not the
  // one we connected with, and the member list carries the right one.
  const me = $derived($users.find((u) => u.user_id === $userId));
  const displayName = $derived(me?.username ?? $username);
</script>

<div class="user-panel">
  <button class="me" onclick={onopenvoice} title="Voice settings">
    <span class="avatar" class:speaking={$selfHeard} style={avatarStyle(displayName)}
      >{displayName.charAt(0).toUpperCase() || "?"}<AvatarPicture account={me?.account} /></span
    >
    <span class="who">
      <span class="name" title={displayName}><MemberName username={displayName} account={me?.account} /></span>
      <!-- What the line under your name says is about the connection first:
           it read "Connected" behind the connect dialog otherwise. -->
      <span class="sub">
        {$connectionState !== "connected"
          ? $connectionState === "connecting"
            ? "Connecting…"
            : $connectionState === "reconnecting"
              ? "Reconnecting…"
              : "Disconnected"
          : $isMuted
            ? "Muted"
            : $micFailed
              ? "Microphone off"
              : $selfHeard
                ? "Talking"
                : "Connected"}
      </span>
    </span>
  </button>

  <div class="panel-actions">
    <button aria-label="Mute" aria-pressed={$isMuted}
      class="panel-btn"
      class:danger={$isMuted}
      onclick={toggleMute}
      title={$isMuted ? "Unmute (Ctrl+M)" : "Mute (Ctrl+M)"}
    >
      <Icon name={$isMuted ? "mic-off" : "mic-on"} size={18} />
    </button>
    <button aria-label="Deafen" aria-pressed={$isDeafened}
      class="panel-btn"
      class:danger={$isDeafened}
      onclick={toggleDeafen}
      title={$isDeafened ? "Undeafen (Ctrl+D)" : "Deafen (Ctrl+D)"}
    >
      <Icon name={$isDeafened ? "headphones-off" : "headphones-on"} size={18} />
    </button>
    <!-- `settings-btn` as well as the panel styling: "open settings" is then one
         selector in either layout, which is the same reason the channel rows and
         member rows kept their class names across the split. -->
    <button aria-label="Settings" class="panel-btn settings-btn" onclick={onopensettings} title="Settings">
      <Icon name="settings" size={18} />
    </button>
  </div>
</div>

<style>
  .user-panel {
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 6px 8px;
    background: var(--bg-tertiary);
    flex-shrink: 0;
  }

  .me {
    display: flex;
    align-items: center;
    gap: 8px;
    flex: 1;
    min-width: 0;
    padding: 4px;
    background: transparent;
    border: none;
    border-radius: 4px;
    text-align: left;
  }

  .me:hover {
    background: var(--bg-hover);
  }

  .avatar {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 32px;
    height: 32px;
    border-radius: 50%;
    font-size: var(--fs-body);
    font-weight: 600;
    flex-shrink: 0;
  }

  .avatar.speaking {
    box-shadow: 0 0 0 2px var(--speaking);
  }

  .who {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .name {
    font-size: var(--fs-body);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* "Disconnected", "Reconnecting…": cut short like the name, rather than
     running under the buttons beside it (and at the 12 px floor) */
  .sub {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .panel-actions {
    display: flex;
    gap: 2px;
    flex-shrink: 0;
  }

  .panel-btn {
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

  .panel-btn:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .panel-btn.danger {
    color: var(--danger);
  }

  @media (pointer: coarse) {
    .panel-btn {
      width: var(--hit);
      height: var(--hit);
    }
    /* A finger's three buttons left a phone's drawer one letter of the name:
       where the name has less than this, the buttons go on a row of their own */
    .user-panel {
      flex-wrap: wrap;
    }
    .me {
      flex: 1 1 120px;
    }
    .panel-actions {
      margin-left: auto;
    }
  }
</style>
