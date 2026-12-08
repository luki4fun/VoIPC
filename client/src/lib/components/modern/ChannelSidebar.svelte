<script lang="ts">
  // The modern layout's channel list: a flat list of rows with the people in
  // each channel nested under it.
  //
  // The names are *asked* for rather than pushed. A `UserJoined` broadcast goes
  // to every session — it doubles as the user-count update — but it carries an
  // empty username to anyone outside the channel it names, so that moving
  // between an anonymous channel and an ordinary one cannot hand outsiders both
  // names for the same person. stores/rosters.ts does the asking, through the
  // one query the server already answers carefully: a channel that hides its
  // members or carries a password is refused to anyone not in it, and an
  // anonymous one answers with its pseudonyms unless the asker is an admin.
  //
  // So a row shows what this client is *allowed* to know, which for most rows is
  // everybody and for some is nobody. That decision stays on the server.
  //
  // A click previews a channel; the way in is a button in the pane it opens,
  // with a double click on the row as the desktop shortcut. The classic sidebar
  // behaves the same, through the same functions in stores/channel-ui.ts, so
  // the two layouts cannot drift on what a click does.

  import {
    channelLayout,
    currentChannelId,
    previewChannelId,
    viewingVoice,
  } from "../../stores/channels.js";
  import { channelRosters } from "../../stores/rosters.js";
  import { rosterForRow, shownMarks } from "../../roster-rules.js";
  import { userId, isAdmin, isDeafened, isMuted, serverAddress, serverKey } from "../../stores/connection.js";
  import { account } from "../../stores/account.js";
  import { blocked, blockedMember } from "../../stores/blocks.js";
  import { isBlocked } from "../../block-rules.js";
  import { restrictions } from "../../stores/restrictions.js";
  import { markTitle } from "../../restrict-rules.js";
  import { showChatPane } from "../../stores/platform.js";
  import { lookUpNames } from "../../stores/lobby.js";
  import { closeDmRow, openDm } from "../../stores/chat.js";
  import {
    activeDmUserId,
    activeDmUsername,
    activeTextChannelId,
    channelUnread,
    chatKey,
    dmList,
    joinedTextChannelIds,
    unreadPerChannel,
    unseenChannels,
  } from "../../stores/chat-state.js";
  import { channelRings } from "../../stores/marks.js";
  import { rowMark } from "../../marks-rules.js";
  import { ago, awayHint, liveIdOf, reach, writeToId } from "../../dm-rules.js";
  import { notificationBody } from "../../chat-rules.js";
  import { levelTitle } from "../../notify-rules.js";
  import { marksChannel } from "../../follow-rules.js";
  import { groupChannels, shownOf, type ChannelGroup } from "../../channel-groups.js";
  import { uiPrefs } from "../../stores/ui-prefs.js";
  import {
    canEditChannel,
    channelNotify,
    cycleChannelNotify,
    toggleCategory,
    joinChannel,
    leaveTextChannel,
    leftTextChannelNames,
    openChannelSettings,
    selectChannel,
    showCreateForm,
  } from "../../stores/channel-ui.js";
  import { users, speakingUsers } from "../../stores/users.js";
  import { audibleIds } from "../../stores/room.js";
  import { isCulled, visibleChannels } from "../../stores/roster.js";
  import { openShare } from "../../stores/user-menu.js";
  import { memberMenu } from "../../actions/member-menu.js";
  import { closeRow } from "../../actions/focus.js";
  import { avatarStyle } from "../../avatar.js";
  import { shortName } from "../../username.js";
  import ChannelCreateForm from "../ChannelCreateForm.svelte";
  import Icon from "../Icons.svelte";
  import MemberName from "../MemberName.svelte";
  import AvatarPicture from "../AvatarPicture.svelte";
  import ChannelTags from "../ChannelTags.svelte";
  import type { ChannelInfo, UserInfo } from "../../types.js";
  import { camerasMarkedNow } from "../../stores/camera.js";


  // Text above voice, the way Discord groups them. A text channel has no
  // members nested under it: its subscribers are in voice channels of their
  // own, and listing them twice would say they are in two places at once.
  // Which channels are listed at all: stores/roster.ts `visibleChannels`
  const groups = $derived(groupChannels($visibleChannels, $channelLayout));
  // Who a conversation is with, if they stand in the lobby (protocol 25): asked again each minute
  let dmTick = $state(0);
  $effect(() => {
    void dmTick;
    lookUpNames($serverAddress, $dmList.map(({ convo }) => convo.username));
  });
  $effect(() => {
    const every = setInterval(() => dmTick++, 60_000);
    return () => clearInterval(every);
  });
  const foldedIds = $derived($uiPrefs.folded_categories[serverKey($serverAddress)] ?? []);
  /** What a folded category's heading says is waiting in it. */
  const unreadIn = (g: ChannelGroup) =>
    [...g.text, ...g.voice].reduce((n, c) => n + channelUnread($unreadPerChannel, $serverAddress, c.name), 0);

  // What a direct conversation's "3h" is counted from, while previews show it
  let now = $state(Date.now());
  $effect(() => {
    if (!$uiPrefs.dm_previews) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  /** The members this client is allowed to show under a row. */
  function membersOf(channel: ChannelInfo): UserInfo[] {
    // Per row, with that row's own hide-members rule — see roster-rules.ts.
    // The panel-wide `hideMembers` belongs to whichever channel the member list
    // is showing, which follows the text channel the user opened, and applying
    // it here emptied the voice room they are standing in.
    return rosterForRow(channel, $channelRosters, $currentChannelId, $users, $isAdmin);
  }
</script>

{#snippet notifyButton(channel: ChannelInfo)}
  <!-- `$uiPrefs` first: the store it reads does not make this reactive by itself. -->
  {@const level = $uiPrefs && channelNotify($serverAddress, channel)}
  <button
    class="settings-icon"
    title={levelTitle(level)}
    aria-label={levelTitle(level)}
    onclick={() => cycleChannelNotify($serverAddress, channel)}
  ><Icon name={level === "nothing" ? "bell-off" : "bell"} size={14} /></button>
{/snippet}

{#snippet textRow(channel: ChannelInfo)}
        {@const subscribed = $joinedTextChannelIds.has(channel.channel_id)}
        {@const left = !subscribed && marksChannel($leftTextChannelNames, channel)}
        {@const unread = channelUnread($unreadPerChannel, $serverAddress, channel.name)}
        {@const mark = $uiPrefs && rowMark({
          left,
          level: channelNotify($serverAddress, channel),
          unread,
          unseen: $unseenChannels.has(chatKey($serverAddress, channel.name)),
          ring: $channelRings.get(channel.channel_id) === "lit",
        })}
        <div class="channel-row">
        <button
          class="channel"
          class:has-actions={subscribed || canEditChannel(channel)}
          class:active={$activeTextChannelId === channel.channel_id}
          class:unjoined={!subscribed}
          class:has-news={mark === "dot" || mark === "count"}
          class:left
          onclick={() => selectChannel(channel)}
          title={subscribed ? undefined : "Click to read it; joining is a button in the chat pane"}
        >
          <span class="channel-icon"><Icon name="hash" size={18} /></span>
          <span class="channel-name">{channel.name}</span>

          {#if left}
            <span class="proximity-tag" title="You left this channel — click to read, rejoin to write">left</span>
          {/if}
          {#if channel.has_password}
            <span class="channel-icon"><Icon name="lock" size={14} /></span>
          {/if}
          <ChannelTags {channel} />
          {#if mark === "count"}
            <span class="channel-unread">{unread}</span>
          {:else if mark === "dot"}
            <span class="channel-dot" role="img" aria-label="New messages" title="New messages"></span>
          {:else if mark === "ring"}
            <span class="channel-ring" role="img" aria-label="Someone wrote here while you were away" title="Someone wrote here while you were away. It may not be here."></span>
          {/if}
        </button>
        {#if subscribed || canEditChannel(channel)}
          <span class="row-actions">
            {#if subscribed}
              {@render notifyButton(channel)}
              <button
                class="settings-icon"
                title={channel.log && $account?.cloud ? "Leave this channel: its kept messages stop coming to you; what you have stays" : "Leave this channel"}
                aria-label={channel.log && $account?.cloud ? "Leave this channel: its kept messages stop coming to you; what you have stays" : "Leave this channel"}
                onclick={() => leaveTextChannel(channel.channel_id)}
              ><Icon name="close" size={14} /></button>
            {/if}
            {#if canEditChannel(channel)}
              <button
                class="settings-icon"
                title="Channel settings"
                aria-label="Channel settings"
                onclick={(e) => openChannelSettings(channel.channel_id, e)}
              ><Icon name="channel-settings" size={14} /></button>
            {/if}
          </span>
        {/if}
        </div>
      {/snippet}

{#snippet voiceRow(channel: ChannelInfo)}
      {@const joined = channel.channel_id === $currentChannelId}
      {@const members = membersOf(channel)}
      {@const unread = channelUnread($unreadPerChannel, $serverAddress, channel.name)}
      <div class="channel-row">
      <button
        class="channel"
        class:has-actions={joined || canEditChannel(channel)}
        class:active={joined}
        class:previewing={channel.channel_id === $previewChannelId && !joined}
        onclick={() => selectChannel(channel)}
        ondblclick={() => joinChannel(channel.channel_id, channel.has_password)}
        title={joined ? "Click to show its chat" : "Click to look; joining is a button in the chat pane"}
      >
        <span class="channel-icon">
          {#if channel.has_password}
            <Icon name="lock" size={18} />
          {:else}
            <Icon name="speaker" size={18} />
          {/if}
        </span>
        <span class="channel-name">{channel.name}</span>

        {#if channel.proximity !== "off"}
          <span class="proximity-tag" title="Proximity chat: you hear people where they stand"
            >{channel.proximity.toUpperCase()}</span
          >
        {/if}
        <ChannelTags {channel} />

        {#if unread > 0}
          <span class="channel-unread">{unread}</span>
        {/if}
        {#if !(channel.hide_members && !$isAdmin)}
          <span class="user-count">{channel.user_count}</span>
        {/if}
      </button>
      {#if joined || canEditChannel(channel)}
        <span class="row-actions">
          {#if joined}
            {@render notifyButton(channel)}
          {/if}
          {#if canEditChannel(channel)}
          <button
            class="settings-icon"
            title="Channel settings"
            aria-label="Channel settings"
            onclick={(e) => openChannelSettings(channel.channel_id, e)}
          ><Icon name="channel-settings" size={14} /></button>
          {/if}
        </span>
      {/if}
      </div>

      {#if members.length > 0}
        <div class="nested">
          {#each members as member (member.user_id)}
            <!-- The own row's marks are this device's, not the relay's word (dive 6 F11) -->
            {@const marks = shownMarks(member, $userId, $isMuted, $isDeafened)}
            <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
            <div
              class="nested-member"
              class:speaking={joined && $viewingVoice && $speakingUsers.has(member.user_id)}
              class:culled={isCulled(member.user_id, $audibleIds, $userId, !joined || !$viewingVoice)}
              use:memberMenu={{ user: member, self: member.user_id === $userId }}
            >
              <span class="nested-avatar" style={avatarStyle(member.username)}
                >{member.username.charAt(0).toUpperCase()}<AvatarPicture account={member.account} /></span
              >
              <span class="nested-name" title={member.username}><MemberName username={member.username} account={member.account} /></span>
              {#if $blockedMember(member)}
                <span class="blocked-mark" role="img" title="You blocked this person" aria-label="You blocked this person"><Icon name="ban" size={12} /></span>
              {/if}
              {#if marks.muted}
                <span class="status-icon muted" title="Muted"><Icon name="mic-off" size={12} /></span>
              {/if}
              {#if $restrictions.has(member.user_id)}
                {@const held = markTitle($restrictions.get(member.user_id)!, Date.now())}
                <span class="status-icon restricted-mark" role="img" title={held} aria-label={held}><Icon name="hourglass" size={12} /></span>
              {/if}
              {#if marks.deafened}
                <span class="status-icon deafened" title="Deafened"><Icon name="headphones-off" size={12} /></span>
              {/if}
              {#if joined && $viewingVoice && $camerasMarkedNow.has(member.user_id)}
                <!-- Only the call's room is told whose camera is on -->
                <span class="status-icon camera-mark" role="img" title="Camera on" aria-label="Camera on"><Icon name="camera" size={12} /></span>
              {/if}
              {#if member.is_screen_sharing}
                <!-- One click watches, in the call we are in; elsewhere a marker -->
                {#if joined && $viewingVoice}
                  <button
                    class="live-tag watch"
                    title={member.user_id === $userId ? "Show what you are sharing" : "Watch the stream"}
                    onclick={(e) => {
                      e.stopPropagation();
                      openShare(member.user_id);
                    }}>LIVE</button
                  >
                {:else}
                  <span class="live-tag" title="Sharing screen">LIVE</span>
                {/if}
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    {/snippet}


<div class="channel-list modern">
  <div class="sidebar-head">
    <span class="sidebar-title">Channels</span>
    <button
      class="add-btn"
      onclick={() => showCreateForm.update((v) => !v)}
      title="Create channel"
    >
      <Icon name="plus" size={18} />
    </button>
  </div>

  <ChannelCreateForm />

  {#each groups as group, g (group.category?.id ?? "top")}
    {@const folded = !!group.category && foldedIds.includes(group.category.id)}
    {#if group.category}
      {@const id = group.category.id}
      <button
        class="category-head"
        aria-expanded={!folded}
        onclick={() => toggleCategory($serverAddress, id)}
      >
        <span class="category-arrow" class:folded><Icon name="chevron-down" size={12} /></span>
        <span class="sidebar-title">{group.category.name}</span>
        {#if folded && unreadIn(group) > 0}
          <span class="channel-unread">{unreadIn(group)}</span>
        {:else if folded && group.text.some((c) => $unseenChannels.has(chatKey($serverAddress, c.name)))}
          <span class="channel-dot" role="img" aria-label="New messages"></span>
        {/if}
      </button>
    {/if}
    {@const text = shownOf(group.text, folded, (c) => $activeTextChannelId === c.channel_id)}
    {@const voice = shownOf(group.voice, folded, (c) => c.channel_id === $currentChannelId)}
    <!-- The headings tell text from voice where it is not a category's own business. -->
    {#if text.length > 0}
      {#if !group.category}
        <div class="sidebar-head">
          <span class="sidebar-title">Text channels</span>
        </div>
      {/if}
      <!-- `text`/`voice` name the two groups for test-ui.mjs, which has to click
           a voice row and a text row and mean different things by each. -->
      <div class="channels text">
        {#each text as channel (channel.channel_id)}
          {@render textRow(channel)}
        {/each}
      </div>
    {/if}
    {#if !group.category && text.length > 0}
      <div class="sidebar-head">
        <span class="sidebar-title">Voice channels</span>
      </div>
    {/if}
    {#if voice.length > 0 || (g === 0 && !group.category)}
      <div class="channels voice">
        {#each voice as channel (channel.channel_id)}
          {@render voiceRow(channel)}
        {/each}
      </div>
    {/if}
  {/each}


  {#if $dmList.length > 0}
    <div class="dm-section">
      <div class="sidebar-head">
        <span class="sidebar-title">Direct messages</span>
      </div>
      <!-- Keyed by name: a person coming back gets a new id, and the row (and
           the focus on it) must stay the same one -->
      <div class="dm-list" role="group" aria-label="Direct messages">
        {#each $dmList as { convo, last } (convo.username)}
          {@const seen = writeToId(convo.user_id, liveIdOf(convo.username, $users, $channelRosters))}
          {@const r = reach(convo.user_id, seen, convo.account, !!$account?.cloud)}
          {@const who = shortName(convo.username)}
          {@const open = $activeDmUserId !== null && $activeDmUsername === convo.username}
          {@const preview = $uiPrefs.dm_previews && last && !isBlocked($blocked, convo, false) ? notificationBody(last) : ""}
          <div class="channel-row">
            <button
              class="dm-entry"
              class:active={open}
              class:away={r !== "live"}
              aria-current={open ? "true" : undefined}
              aria-label={[who, r !== "live" && "away", convo.unread > 0 && `${convo.unread} unread`, preview].filter(Boolean).join(", ")}
              title={r !== "live" ? awayHint(who, r) : undefined}
              onclick={() => {
                openDm($serverAddress, seen ?? convo.user_id, convo.username);
                // On a phone this list is a drawer over the chat
                showChatPane();
              }}
            >
              <span class="dm-avatar" aria-hidden="true" style={avatarStyle(convo.username)}
                >{convo.username.charAt(0).toUpperCase()}</span
              >
              <span class="dm-text">
                <span class="dm-name" title={convo.username}>{who}</span>
                {#if preview}<span class="dm-preview">{preview}</span>{/if}
              </span>
              {#if r !== "live"}<span class="proximity-tag">away</span>{/if}
              {#if $uiPrefs.dm_previews && last}<span class="dm-ago">{ago(last.timestamp, now)}</span>{/if}
              {#if convo.unread > 0}<span class="dm-unread">{convo.unread}</span>{/if}
            </button>
            <span class="row-actions">
              <button
                class="settings-icon"
                title="Close — the messages are kept"
                aria-label="Close conversation with {who}"
                onclick={(e) => closeRow(e, () => closeDmRow($serverAddress, convo.username))}
              ><Icon name="close" size={14} /></button>
            </span>
          </div>
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .channel-list.modern {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    width: 100%;
    background: var(--bg-secondary);
    overflow-y: auto;
    /* overflow-y alone makes x scroll too: a long name is cut, not panned */
    overflow-x: hidden;
    padding-bottom: 8px;
  }

  .sidebar-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 16px 8px 4px 16px;
  }

  .sidebar-title {
    font-size: var(--fs-micro);
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.02em;
    color: var(--text-secondary);
  }

  .add-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 20px;
    height: 20px;
    padding: 0;
    background: transparent;
    color: var(--text-secondary);
    border: none;
  }

  .add-btn:hover {
    color: var(--text-primary);
  }

  .channels {
    display: flex;
    flex-direction: column;
    padding: 0 8px;
  }

  .channel {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 6px 8px;
    margin-top: 1px;
    background: transparent;
    color: var(--text-secondary);
    text-align: left;
    font-size: 15px;
    border-radius: 4px;
    /* `manipulation` keeps the double click that joins while dropping the
       300ms double-tap-to-zoom delay a tap would otherwise pay. */
    touch-action: manipulation;
  }

  .channel:hover,
  .channel-row:hover > .channel {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .channel.active {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .channel.previewing {
    color: var(--text-primary);
  }

  /* A text channel you are not in: still listed, still readable once joined. */
  .channel.unjoined {
    color: var(--text-muted);
  }

  /* One you walked out of, which the tag beside it says in words. Dimmer
     than merely unjoined, because the difference is a decision you made. */
  .channel.left {
    color: var(--text-muted);
    font-style: italic;
  }

  .channel-icon {
    display: flex;
    align-items: center;
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .channel-name {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .proximity-tag,
  .channel :global(.proximity-tag) {
    font-size: var(--fs-micro);
    font-weight: 700;
    letter-spacing: 0.05em;
    padding: 1px 4px;
    border-radius: 4px;
    background: var(--bg-tertiary);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .user-count {
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .category-head {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    padding: 12px 8px 4px;
    background: none;
    border: none;
    color: inherit;
    cursor: pointer;
    text-align: left;
  }
  .category-arrow {
    display: inline-flex;
    transition: transform 0.1s;
  }
  .category-arrow.folded {
    transform: rotate(-90deg);
  }
  /* Something new and no count: the row says so, and the dot is there for who sees no bold */
  .channel.has-news {
    color: var(--text-primary);
    font-weight: 600;
  }

  .channel-dot,
  .channel-ring {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
  }

  .channel-dot {
    background: var(--text-primary);
  }

  /* Hollow: only that someone wrote, and what they wrote may not be here */
  .channel-ring {
    border: 1.5px solid var(--text-secondary);
    box-sizing: border-box;
  }

  .channel-unread {
    min-width: 16px;
    padding: 0 5px;
    border-radius: 8px;
    background: var(--danger);
    color: var(--on-danger);
    font-size: var(--fs-micro);
    font-weight: 700;
    text-align: center;
    flex-shrink: 0;
  }

  /* The row's own controls are buttons beside the row's button, not spans
     inside it: a button in a button is invalid, and Tab never reached them
     (H5-04). They sit over the row's right edge, as they did. */
  .channel-row {
    position: relative;
  }

  .row-actions {
    position: absolute;
    right: 8px;
    top: 50%;
    transform: translateY(-50%);
    display: flex;
    gap: 4px;
  }

  .settings-icon {
    display: none;
    align-items: center;
    padding: 2px;
    background: none;
    border: none;
    color: var(--text-secondary);
    cursor: pointer;
  }

  .channel-row:hover .settings-icon,
  .channel-row:focus-within .settings-icon {
    display: flex;
  }

  .channel-row:hover > .channel.has-actions,
  .channel-row:focus-within > .channel.has-actions {
    padding-right: 52px;
  }

  /* A touch screen has no hover: without this the leave ✕ and the settings
     gear exist only while a finger is held on the row, which is not a gesture
     anybody finds. */
  @media (hover: none) {
    .settings-icon {
      display: flex;
    }
    .channel.has-actions {
      padding-right: 52px;
    }
    .dm-entry {
      padding-right: 32px;
    }
  }

  .settings-icon:hover {
    color: var(--text-primary);
  }

  .nested {
    display: flex;
    flex-direction: column;
    padding-left: 22px;
  }

  .nested-member {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px;
    border-radius: 4px;
    font-size: var(--fs-md);
    color: var(--text-secondary);
  }

  .nested-member:hover {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  /* A game says who is in earshot by leaving everyone else out — shown rather
     than hidden, for the same reason as in the classic member list. */
  .nested-member.culled {
    color: var(--text-muted);
  }

  .nested-member.culled .nested-avatar {
    opacity: 0.5;
  }

  .nested-avatar {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    border-radius: 50%;
    font-size: var(--fs-micro);
    font-weight: 600;
    flex-shrink: 0;
    transition: box-shadow var(--dur-fast);
  }

  .nested-member.speaking .nested-avatar {
    box-shadow: 0 0 0 2px var(--speaking);
  }

  .nested-name {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .blocked-mark {
    display: inline-flex;
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .status-icon {
    display: flex;
    flex-shrink: 0;
  }

  .status-icon.restricted-mark {
    color: var(--warning);
  }

  .status-icon.muted {
    color: var(--danger);
  }

  .status-icon.deafened {
    color: var(--warning);
  }

  .status-icon.camera-mark {
    color: var(--speaking);
  }

  /* A share going out is live, so mint, filled: the same pill as Stage's
     Watch button, and the on-accent pair is the one tested at 4.5:1 on every
     palette (accent as bare text is only held to 3:1) */
  .live-tag {
    font-size: var(--fs-micro);
    font-weight: 700;
    letter-spacing: 0.05em;
    padding: 1px 5px;
    border-radius: 4px;
    border: none;
    background: var(--accent);
    color: var(--on-accent);
    flex-shrink: 0;
  }

  button.live-tag {
    line-height: inherit;
  }

  button.live-tag:hover {
    background: var(--accent-hover);
  }

  .dm-section {
    border-top: 1px solid var(--border);
    margin-top: 8px;
  }

  .dm-list {
    display: flex;
    flex-direction: column;
    padding: 0 8px;
  }

  .dm-entry {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 8px;
    background: transparent;
    color: var(--text-secondary);
    text-align: left;
    font-size: 15px;
    border-radius: 4px;
  }

  .dm-entry:hover,
  .channel-row:hover > .dm-entry,
  .dm-entry.active {
    background: var(--bg-hover);
    color: var(--text-primary);
  }

  .dm-avatar {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    border-radius: 50%;
    font-size: var(--fs-micro);
    font-weight: 600;
    flex-shrink: 0;
  }

  .dm-text {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
  }

  .dm-name,
  .dm-preview {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dm-preview,
  .dm-ago {
    font-size: var(--fs-sm);
    color: var(--text-muted);
  }

  .dm-ago {
    flex-shrink: 0;
  }

  /* Archived, and their person is on no list we see: as "out of earshot" is */
  .dm-entry.away .dm-name {
    color: var(--text-muted);
  }

  .dm-entry.away .dm-avatar {
    opacity: 0.5;
  }

  .channel-row:hover > .dm-entry,
  .channel-row:focus-within > .dm-entry {
    padding-right: 32px;
  }

  .dm-unread {
    min-width: 16px;
    padding: 0 5px;
    border-radius: 8px;
    background: var(--danger);
    color: var(--on-danger);
    font-size: var(--fs-micro);
    font-weight: 700;
    text-align: center;
  }

  /* ── Touch ── 44px to aim at (--hit). The rows grow rather than their icons
     growing over each other: a list row on a phone is 44-48px anyway, and a
     taller row gives the leave and settings buttons its full height. */
  @media (pointer: coarse) {
    .add-btn {
      width: var(--hit);
      height: var(--hit);
      margin: -8px -12px -8px 0;
    }
    .channel,
    .dm-entry {
      min-height: var(--hit);
    }
    .nested-member {
      min-height: 40px;
    }
    .settings-icon {
      min-width: 40px;
      min-height: var(--hit);
      justify-content: center;
    }
    .channel.has-actions {
      padding-right: 92px;
    }
    .dm-entry,
    .channel-row:hover > .dm-entry {
      padding-right: 52px;
    }
    button.live-tag {
      position: relative;
      padding: 4px 10px;
    }
    /* The pill stays small to look at; what a finger has to hit is larger */
    button.live-tag::after {
      content: "";
      position: absolute;
      inset: -10px -6px;
    }
  }
</style>
