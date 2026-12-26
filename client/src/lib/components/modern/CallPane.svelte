<script lang="ts">
  // The call in Modern's centre pane (1.18), where the chat is otherwise, as Discord's: the
  // call view (StreamStage: the call's shares and people as tiles, a big share with its chat
  // docked) under a header like the chat's, with the shell's own buttons. The channel list, the
  // voice panel and the member list stay as they are beside it. ModernShell shows it while its
  // Call button is on, and always while a share is staged (watched, or ours big), so a watched
  // share never plays where nothing shows it. Back stops a watched share (Stop's meaning on a
  // phone), a big tile giving the grid back first (stores/call-view.ts), or puts the chat back.

  import type { Snippet } from "svelte";
  import { centreView } from "../../stores/room.js";
  import { streamStage } from "../../stores/screenshare.js";
  import { backFromWatch } from "../../stores/call-view.js";
  import { voiceChannel } from "../../stores/channels.js";
  import { callMembers } from "../../stores/roster.js";
  import { pushLayer } from "../../stores/back-stack.js";
  import StreamStage from "../StreamStage.svelte";
  import Icon from "../Icons.svelte";

  interface Props {
    /** The shell's own buttons (drawers, room, call, mixer, members), as the chat's header has. */
    headerExtra?: Snippet;
  }
  let { headerExtra }: Props = $props();

  $effect(() => {
    if ($streamStage === "watch") return pushLayer(backFromWatch);
    if ($centreView === "call") return pushLayer(() => centreView.set("chat"));
  });
</script>

<section class="call-pane" aria-label="Call" data-call-pane>
  <div class="call-header">
    <span class="call-title">
      <Icon name="volume" size={14} />
      <span class="call-name" title={$voiceChannel?.name}>{$voiceChannel?.name ?? "Call"}</span>
    </span>
    <span class="call-count num" title="In the call">{$callMembers.length}</span>
    {#if headerExtra}
      <span class="header-extra">{@render headerExtra()}</span>
    {/if}
  </div>
  <div class="call-body"><StreamStage /></div>
</section>

<style>
  .call-pane {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    min-height: 0;
  }

  /* As the chat's header, so switching between them moves nothing */
  .call-header {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 16px;
    font-size: var(--fs-md);
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border);
  }

  .call-title {
    display: flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    flex-shrink: 1;
    color: var(--text-primary);
    font-weight: 600;
  }

  .call-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .call-count {
    padding: 0 8px;
    border-radius: var(--r-pill);
    background: var(--bg-tertiary);
    font-size: var(--fs-sm);
    font-weight: 600;
  }

  .header-extra {
    display: flex;
    align-items: center;
    gap: 4px;
    margin-left: auto;
  }

  .call-body {
    flex: 1;
    display: flex;
    min-height: 0;
  }
</style>
