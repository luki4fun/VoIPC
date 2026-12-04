<script lang="ts">
  import ChatDialog from "./ChatDialog.svelte";
  import { channels, currentChannelId } from "../../stores/channels.js";
  import { addNotification } from "../../stores/notifications.js";
  import { account } from "../../stores/account.js";
  import { myRestriction } from "../../stores/restrictions.js";
  import { blocked } from "../../stores/blocks.js";
  import { isBlocked } from "../../block-rules.js";
  import { users } from "../../stores/users.js";
  import { liveIdOf, reach, writeToId } from "../../dm-rules.js";
  import { dmConversations, joinedTextChannelIds } from "../../stores/chat-state.js";
  import { lastPostAt, me, listenOnly } from "../../stores/channel-ui.js";
  import { canManage, postBlock, slowModeLabel } from "../../channel-post-rules.js";
  import { channelRosters } from "../../stores/rosters.js";
  import { shortName } from "../../username.js";
  import { passedOn } from "../../report-rules.js";
  import { copyTo, type Target } from "../../stores/chat-send.js";
  import type { ChatMessage, FileConv } from "../../types.js";
  // Forwarding a message: where it can go on its server (the channels we may write in, our direct
  // conversations), each with why it would be refused there now. The panel opens and closes it.

  let {
    forwarding,
    quote,
    unhurried,
    onclose,
    onSlowPost,
  }: {
    forwarding: { m: ChatMessage; from: FileConv | null; server: string };
    /** The message as one line (the panel's `oneLine`). */
    quote: string;
    /** Slow mode does not hold us back (a moderator who hides). */
    unhurried: boolean;
    onclose: () => void;
    onSlowPost: () => void;
  } = $props();

  interface Dest {
    key: string;
    label: string;
    target: Target;
    /** Why a post would be refused there now. */
    blocked?: string;
  }

  /** Where a message can be forwarded on this server: the channels we may
   *  write in, and our direct conversations. */
  const destinations = $derived.by((): Dest[] => {
    if (!forwarding) return [];
    const server = forwarding.server;
    const out: Dest[] = [];
    for (const ch of $channels) {
      const here = ch.text ? $joinedTextChannelIds.has(ch.channel_id) : ch.channel_id !== 0 && ch.channel_id === $currentChannelId;
      if (!here) continue;
      const b = postBlock(ch, canManage(ch, $me), lastPostAt(server, ch.channel_id), Date.now(), unhurried);
      out.push({
        key: `c${ch.channel_id}`,
        label: ch.text ? `#${ch.name}` : ch.name,
        target: { server, channelId: ch.channel_id },
        blocked: $myRestriction?.text
          ? "You cannot write on this server for now"
          : $listenOnly.has(ch.channel_id)
          ? "You can only read here"
          : b?.kind === "announce"
            ? "Only moderators post here"
            : b?.kind === "slow"
              ? `Slow mode: ${slowModeLabel(b.remainingSecs)}`
              : undefined,
      });
    }
    for (const c of $dmConversations) {
      // Keyed by name, as the sidebar's rows (dm-rules `listRows`), and like them
      // without someone blocked
      if (out.some((d) => d.key === `d${c.username}`) || isBlocked($blocked, c, false)) continue;
      const seen = writeToId(c.user_id, liveIdOf(c.username, $users, $channelRosters));
      const r = reach(c.user_id, seen, c.account, !!$account?.cloud);
      if (r === "readonly") continue;
      const dm = { peer: seen ?? c.user_id, name: c.username, away: r === "kept" ? c.account : undefined };
      out.push({
        key: `d${c.username}`,
        label: `@${shortName(c.username)}`,
        target: { server, dm },
        blocked: $myRestriction?.direct ? "You cannot write direct messages yet" : undefined,
      });
    }
    return out;
  });

  /** Forward the message as a new one of ours in `d`, labelled with who wrote it first and when. */
  async function forwardTo(d: Dest) {
    const f = forwarding;
    onclose();
    if (!f) return;
    const { m } = f;
    const fwd = passedOn(m.fwd ?? { name: m.username, at: m.timestamp }, m.username);
    if (await copyTo(f, d.target, fwd, false, onSlowPost)) addNotification(`Forwarded to ${d.label}`, "info", 2500);
  }
</script>

<ChatDialog label="Forward message" kind="forward-dialog" {onclose}>
  {@const m = forwarding.m}
    <span class="link-title">Forward to…</span>
    <p class="forward-quote"><strong>{shortName(m.fwd?.name ?? m.username)}</strong> {quote}</p>
    {#if destinations.length === 0}
      <p class="ttl-note">Join a channel, or open a conversation with someone, to forward this there.</p>
    {/if}
    <ul class="forward-list">
      {#each destinations as d (d.key)}
        <li>
          <button class="forward-dest" type="button" disabled={!!d.blocked} onclick={() => forwardTo(d)}>
            <span>{d.label}</span>
            {#if d.blocked}<span class="forward-why">{d.blocked}</span>{/if}
          </button>
        </li>
      {/each}
    </ul>
    <div class="link-actions">
      <button class="link-close-btn" onclick={onclose}>Cancel</button>
    </div>
</ChatDialog>

<style>
  .forward-dest {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    width: 100%;
    min-height: var(--hit);
    padding: 0 10px;
    border: none;
    border-radius: var(--r-sm);
    background: none;
    color: var(--text-primary);
    font-size: var(--fs-body);
    text-align: left;
    cursor: pointer;
  }

  .forward-dest:hover:not(:disabled),
  .forward-dest:focus-visible {
    background: var(--bg-hover);
  }

  .forward-dest:disabled {
    color: var(--text-muted);
    cursor: default;
  }
</style>
