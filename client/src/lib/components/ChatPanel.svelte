<script lang="ts">
  import type { Snippet } from "svelte";

  interface Props {
    /**
     * Extra controls for the right-hand end of the header.
     *
     * The room and mixer buttons, where a shell has no voice bar to put them
     * in. A snippet rather than a
     * `variant` string: one prop, and the shell keeps its own markup.
     */
    headerExtra?: Snippet;
  }
  let { headerExtra }: Props = $props();
  import { invoke } from "@tauri-apps/api/core";
  import { tick, untrack } from "svelte";
  import { channels } from "../stores/channels.js";
  import { uiPrefs } from "../stores/ui-prefs.js";
  import { serverAddress, serverKey, userId, username } from "../stores/connection.js";
  import { chatOnScreen } from "../stores/platform.js";
  import { searchNames } from "../stores/lobby.js";
  import { addNotification } from "../stores/notifications.js";
  import { confirmAction } from "../stores/confirm.js";
  import { get } from "svelte/store";
  import { account, accountHex } from "../stores/account.js";
  import { can, chatMods, wasReported } from "../stores/powers.js";
  import { myRestriction } from "../stores/restrictions.js";
  import { heldLine } from "../restrict-rules.js";
  import { blocked, foldedAt, revealedRows } from "../stores/blocks.js";
  import { foldedLine } from "../block-rules.js";
  import { users } from "../stores/users.js";
  import { emoteLimits, emoteSets, noteEmotes, pendingImport } from "../stores/emotes.js";
  import { showAdminPanel } from "../stores/admin-ui.js";
  import { isEmoteReaction, stickerText } from "../emote-rules.js";
  import { chatEvents } from "../relay-rules.js";
  import { olderRelay } from "../stores/relay.js";
  import { pinnedOf, rowKey, sameRow, splitChatKey, type ChatPlace } from "../chat-rules.js";
  import { threadView } from "../thread-rules.js";
  import type { ChatEvent, ChatMessage, FileConv } from "../types.js";
  import { fetchFile, fileLimits, sendFile } from "../files.js";
  import { mentionNames as mentionNamesOf, plainText } from "../markdown.js";
  import { powerTokens } from "../mention-rules.js";
  import { community, livePath, moderation, moves } from "../relay-rules.js";
  import { groupStyles } from "../stores/channels.js";
  import { awayFileNote, awayHint, liveIdOf, reach } from "../dm-rules.js";
  import { prepare } from "../image-prep.js";
  import { sealedLen } from "../file-rules.js";
  import { attachDm, closeDm } from "../stores/chat.js";
  import {
    dmConversations,
    activeDmUserId,
    activeDmUsername,
    joinedTextChannelIds,
    unreadPerChannel,
    chatKey,
    dmKey,
    channelMessages,
    dmMessages,
  } from "../stores/chat-state.js";
  import { receivedNow } from "../stores/chat-hides.js";
  import { forgetNewMessages, newMessagesAt } from "../stores/chat-unread.js";
  import { forgetClearedBefore, clearChannelChat, clearDmChat } from "../stores/chat-purge.js";
  import { historyPrefix, historyScopes, inScope } from "../stores/history-scope.js";
  import {
    channelMessageTtl,
    dmMessageTtl,
    endPreview,
    giveNsfwConsent,
    hideCheck,
    joinChannel,
    joinTextChannel,
    lastPostAt,
    leftTextChannelNames,
    me,
    messageJump,
    settingsAsk,
    showMessage,
    nsfwConsented,
    setDmMessageTtl,
    listenOnly,
  } from "../stores/channel-ui.js";
  import { canManage, needsNsfwConsent, postBlock, slowModeLabel } from "../channel-post-rules.js";
  import { marksChannel } from "../follow-rules.js";
  import { modNote } from "../stores/admin-ops.js";
  import { allowed } from "../scopes.js";
  import { displayChannelId, displayRoster, isPreviewing, shownMessages } from "../stores/roster.js";
  import { channelRosters, goneFrom, textSeats } from "../stores/rosters.js";
  import { askSharers, channelOpened, handOffs } from "../stores/handoff.js";
  import { channelRings } from "../stores/marks.js";
  import { dismissGk, gkChannels } from "../stores/gk.js";
  import { gkLines } from "../gk-rules.js";
  import { emptyLine, ringLine, sharersIn } from "../history-rules.js";
  import { ownMentionNames } from "../mention-rules.js";
  import Icon from "./Icons.svelte";
  import Composer from "./chat/Composer.svelte";
  import MessageList, { HIDE_ONLINE_ONLY, type MessageActions } from "./chat/MessageList.svelte";
  import ThreadPane from "./chat/ThreadPane.svelte";
  import SearchPane from "./chat/SearchPane.svelte";
  import ArchivePane from "./chat/ArchivePane.svelte";
  import { importedHas, importedRound, probeImported } from "../stores/imported.js";
  import type { Hit } from "../search-rules.js";
  import { shortName } from "../username.js";
  import { type NotATaker } from "../report-rules.js";
  import { fileConvOf, sendAgain, sendTo, type Target } from "../stores/chat-send.js";
  import { spokenLines } from "../stores/spoken-lines.js";
  import { draftKey } from "../stores/chat-drafts.js";
  import ForwardDialog from "./chat/ForwardDialog.svelte";
  import ReportDialog from "./chat/ReportDialog.svelte";
  import LinkPopup from "./chat/LinkPopup.svelte";
  import SharedTag from "./chat/SharedTag.svelte";

  let messagesContainer = $state<HTMLDivElement | null>(null);

  // Links open a copy popup, never a browser (MessageList draws the buttons).
  // It shows, and copies, where the link goes as a browser would read it,
  // with its host on its own line and a word for what is no web address
  // (R2-12).
  let linkPopupUrl = $state<string | null>(null);

  let isDmMode = $derived($activeDmUserId !== null);
  /** The direct conversation on screen, by the name it is filed under: what
   *  stays the same when its person comes back under a new id. */
  const dmName = $derived(isDmMode ? $activeDmUsername : null);
  const dmRow = $derived(dmName === null ? undefined : $dmConversations.find((c) => c.username === dmName));
  /** Their id now, when they are on a list we see (dm-rules.ts). */
  const dmSeenId = $derived(dmName === null ? undefined : liveIdOf(dmName, $users, $channelRosters));
  const dmReach = $derived(isDmMode ? reach($activeDmUserId ?? 0, dmSeenId, dmRow?.account, !!$account?.cloud) : "live");
  // Their person is here, under a newer id: an archived conversation's, or one
  // who came back after a reload. Theirs from now on. Never an older id: a
  // roster can hold the one they had before a message moved the row.
  $effect(() => {
    const [server, name, id] = [$serverAddress, dmName, dmSeenId];
    if (name !== null && id !== undefined && id > ($activeDmUserId ?? 0)) untrack(() => attachDm(server, name, id));
  });

  // The channel whose chat is on screen: a preview, then the text channel the
  // user opened, then the channel they stand in. `displayChannelId` and
  // `isPreviewing` come from stores/roster.ts, which the member lists read as
  // well — this pane deriving its own copy would be a second answer to "which
  // channel is being shown", and the pane and the member list are meant to be
  // showing the same one.
  let effectiveChannel = $derived(
    $channels.find((c) => c.channel_id === $displayChannelId)
  );
  let channelName = $derived(effectiveChannel?.name ?? "");
  /** How prose names it: `#` belongs to a text channel, never to a voice one. */
  let channelLabel = $derived(effectiveChannel && !effectiveChannel.text ? channelName : `#${channelName}`);
  let isPasswordProtected = $derived(effectiveChannel?.has_password ?? false);

  // The lobby: in no voice channel on this server, and no other channel open.
  // Nothing to read there — the server keeps no chat for it.
  let isLobby = $derived($displayChannelId === 0);

  // Can send messages only in a channel we are in: not a preview, not the
  // lobby, not a text channel we only have on screen, and not while a DM holds
  // the pane.
  let canSendChannelMessage = $derived(
    !$isPreviewing &&
      !isLobby &&
      !isDmMode &&
      (!effectiveChannel?.text || $joinedTextChannelIds.has($displayChannelId))
  );

  // An announcement channel, or slow mode still counting down: the server
  // would refuse the post, and the pane shows a sent message before it hears
  // back — so the composer asks first (channel-post-rules.ts).
  let isManager = $derived(effectiveChannel ? canManage(effectiveChannel, $me) : false);
  let slowModeSecs = $derived(effectiveChannel?.slow_mode_secs ?? 0);
  /** Ticks once a second while a slow-mode countdown is on screen. */
  let now = $state(Date.now());
  /** Bumped on every send, so the countdown starts without waiting for a tick. */
  let sentCount = $state(0);
  /** A post slow mode counts (chat-send.ts `onSlowPost`): the countdown starts now. */
  function restartCountdown() {
    now = Date.now();
    sentCount++;
  }
  /** The channel's gate lets us only read here (`ListenOnly`). */
  let listening = $derived(!isDmMode && !!effectiveChannel && $listenOnly.has(effectiveChannel.channel_id));
  /** A moderator or the new-member wait holds us back here: said in the composer's
   *  place, at a fixed time, so nothing ticks. */
  let silenced = $derived.by(() => {
    const h = $myRestriction;
    if (!h || !(isDmMode ? h.direct : h.text)) return "";
    return heldLine(h, isDmMode ? "direct" : "text", Date.now());
  });
  /** Slow mode does not hold us back here: a hide is a post, and must not wait. */
  let unhurried = $derived($can("voipc:hide") && moderation($olderRelay?.protocol ?? null));
  let block = $derived.by(() => {
    void sentCount;
    if (isDmMode || !effectiveChannel) return null;
    return postBlock(effectiveChannel, isManager, lastPostAt($serverAddress, $displayChannelId), now, unhurried);
  });
  $effect(() => {
    if (slowModeSecs === 0 || isManager || unhurried || isDmMode) return;
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  // A channel marked 18+ that this server has no consent for: its messages
  // stay hidden behind the question until the user answers it.
  let nsfwGated = $derived(!isDmMode && needsNsfwConsent(effectiveChannel, $nsfwConsented));
  /** The pane shows a gate, not the conversation: nothing of it opens, threads included. */
  const gated = $derived(nsfwGated || (!isDmMode && $isPreviewing && isPasswordProtected && !effectiveChannel?.text));

  // This server's channels: another server's unread is on its icon in the rail
  let totalUnreadChannels = $derived.by(() => {
    void $historyScopes;
    const prefix = historyPrefix($serverAddress);
    let total = 0;
    for (const [key, count] of $unreadPerChannel) {
      if (key.startsWith(prefix)) total += count;
    }
    return total;
  });

  // stores/roster.ts decides which conversation is on screen, for this pane
  // and for the stream view's unread dot alike.
  let displayMessages = $derived($shownMessages);

  // ── Replies and threads ──────────────────────────────────────────────────
  //
  // Answers carry the id of what they answer (thread-rules.ts); which of them
  // fold into a thread is worked out here, from this copy of the conversation.
  const view = $derived(threadView(displayMessages, { auto: $uiPrefs.group_threads }));
  /** Slow mode still counting: a send waits, and the button says how long. */
  let held = $derived(
    block?.kind === "slow"
      ? { label: slowModeLabel(block.remainingSecs), title: `Slow mode: one message every ${slowModeLabel(slowModeSecs)}` }
      : null,
  );
  /** Whether this conversation can be written in, answers included. */
  let canAnswer = $derived(
    !silenced &&
      (isDmMode ? dmReach !== "readonly" : canSendChannelMessage && !listening && block?.kind !== "announce"),
  );
  /** Whose message box this is (chat-drafts.ts), and that in words. */
  const draftHere = $derived(isDmMode ? draftKey("dm", $activeDmUsername) : draftKey("channel", channelName));
  const placeHere = $derived(isDmMode ? shortName($activeDmUsername) : channelLabel);

  // Raw: a $state proxy of a message is never === the message itself, and
  // these are looked up in the conversation by identity
  let replyingTo = $state.raw<ChatMessage | null>(null);
  let threadRoot = $state.raw<ChatMessage | null>(null);
  /** A thread's answers as last seen, by its first message's id, for its unread dot. */
  let threadSeen = $state(new Map<string, number>());
  let composer = $state<{ focus: () => void; addFiles: (files: Iterable<File>) => void } | null>(null);
  let mainList = $state<{ jumpTo: (m: ChatMessage) => boolean } | null>(null);
  /** The thread on screen, while its first message is still here: as it is
   *  now, which a reaction or an edit may have made a new object of. */
  const openThread = $derived.by(() => {
    const was = threadRoot;
    const root = was && !gated ? displayMessages.find((m) => sameRow(m, was)) : undefined;
    if (!root) return null;
    return { root, answers: view.threads.get(root) ?? [] };
  });

  // Both belong to the conversation they were opened in
  $effect(() => {
    void $serverAddress;
    void $displayChannelId;
    void dmName;
    replyingTo = null;
    threadRoot = null;
    archiving = false;
  });

  // ── What came from Discord ───────────────────────────────────────────────
  //
  // Beside the conversation and never in it (ArchivePane). `canSendChannelMessage` is the
  // client's copy of what lets someone read it: they stand in the channel. So a preview
  // asks nothing, and nothing goes before an 18+ channel's consent.
  let archiving = $state(false);
  const archiveReadable = $derived(moves($olderRelay?.protocol ?? null) && !!$account && canSendChannelMessage && !gated);
  $effect(() => {
    void $importedRound;
    // A relay of the live path says at connect, and opening asks nothing there
    if (archiveReadable && !livePath($olderRelay?.protocol ?? null)) probeImported($serverAddress, $displayChannelId);
  });
  const archiveHere = $derived(archiveReadable && $importedHas.has($displayChannelId));
  function openArchive() {
    searching = false;
    threadRoot = null;
    archiving = true;
  }
  // One pane at a time, whichever way the other opened
  $effect(() => {
    if (searching || threadRoot) archiving = false;
  });

  // An open thread's answers count as read, new ones included
  $effect(() => {
    const t = openThread;
    if (!t?.root.id) return;
    void t.answers.length;
    untrack(() => {
      threadSeen.set(t.root.id!, Date.now());
      threadSeen = new Map(threadSeen);
    });
  });

  function replyTo(m: ChatMessage) {
    replyingTo = m;
    composer?.focus();
  }

  /** Open the thread on `m`; `write`: to answer in it, so the box gets the cursor. */
  function openThreadOn(m: ChatMessage, write = false) {
    replyingTo = null;
    threadRoot = m;
    threadWrite = write;
  }
  let threadWrite = $state(false);

  // ── Mentions and "New" ───────────────────────────────────────────────────

  /** The conversation's key in the chat stores. */
  const currentKey = $derived.by(() => {
    // A sign-in changes whose history the same names stand for
    void $historyScopes;
    return isDmMode ? dmKey($serverAddress, $activeDmUsername) : chatKey($serverAddress, channelName);
  });
  /** Where the unread part of this conversation began, until the reader moves on. */
  const newSince = $derived($newMessagesAt.get(currentKey));
  $effect(() => {
    const key = currentKey;
    return () => forgetNewMessages(key);
  });

  /**
   * Who an `@` can name: the people of the conversation on screen (the
   * channel's roster, not the voice room's; the other person in a direct
   * one). In an anonymous channel every member sees others under pseudonyms
   * of their own, so a name typed there means nothing to anyone else: no
   * mentions at all, ours included (R2-11).
   */
  const anonymousHere = $derived(!isDmMode && !!effectiveChannel?.anonymous);
  // Keyed by the names themselves: the user list is rebuilt for every mute
  // and join, and a new array here would parse every message on screen again
  const mentionKey = $derived(
    anonymousHere
      ? ""
      : (isDmMode
          ? [$activeDmUsername]
          : $displayRoster.map((u) => u.username)
        ).join("\n"),
  );
  const mentionable = $derived(mentionKey ? mentionKey.split("\n") : []);
  /** Full names, and short ones only where one person here goes by it. */
  const mentionNames = $derived(mentionNamesOf(mentionable));
  /** Our own names here, with the tag, and without it where that is ours alone. */
  const myNames = $derived(
    !$username || anonymousHere
      ? []
      : ownMentionNames($username, mentionable, !!effectiveChannel?.text && livePath($olderRelay?.protocol ?? null)),
  );
  /** An `@` being typed in a channel: on a relay that sends the lobby in pages, ask it who
   *  goes by that name, so the list below can offer them. */
  let mentionTimer: ReturnType<typeof setTimeout> | undefined;
  function mentionSearch(q: string) {
    if (isDmMode || anonymousHere) return;
    clearTimeout(mentionTimer);
    const server = $serverAddress;
    mentionTimer = setTimeout(() => searchNames(server, q), 250);
  }
  /** Who the message box offers after an `@`: everybody but us. */
  // Once each: an account from before `here` was reserved would otherwise be offered
  // twice, and a keyed list stops the page at a repeat
  const mentionOthers = $derived([
    ...new Set([
      ...mentionable.filter((n) => n !== $username),
      ...(!isDmMode && !anonymousHere && $can("voipc:mention_all") && community($olderRelay?.protocol ?? null)
        ? powerTokens($groupStyles)
        : []),
    ]),
  ]);

  // ── Search ───────────────────────────────────────────────────────────────

  let searching = $state(false);
  let panelEl = $state<HTMLDivElement | null>(null);
  type Conv = ChatPlace;
  const everywhere = $derived.by(() => {
    const out: { conv: Conv; messages: ChatMessage[] }[] = [];
    for (const [kind, map] of [["channel", $channelMessages], ["dm", $dmMessages]] as const) {
      for (const [key, messages] of map) {
        const at = splitChatKey(key);
        // Only the history each server shows: a guest's, or the account's signed in there
        if (!at || !inScope(at.server, at.scope) || (kind === "channel" && behindNsfwGate(at.server, at.name))) continue;
        const conv = { kind, key, ...at };
        out.push({ conv, messages: messages.filter((m) => !$foldedAt(conv, m)) });
      }
    }
    return out;
  });
  /** Every open server's channels, for which of them are 18+. */
  const channelLists = channels.all();
  /** A channel marked 18+ that its server has no consent for: its messages
   *  are not shown, so they are not searched either (R2-15). `server` as chat
   *  keys name it. */
  function behindNsfwGate(server: string, name: string): boolean {
    for (const [address, list] of $channelLists) {
      if (serverKey(address) !== server) continue;
      return needsNsfwConsent(list.find((c) => c.name === name), $uiPrefs.nsfw_ok.includes(server));
    }
    return false;
  }
  function convLabel(c: Conv): string {
    const name = c.kind === "dm" ? `@${shortName(c.name)}` : c.name;
    return c.server === serverKey($serverAddress) ? name : `${name} · ${c.server}`;
  }

  function pickResult(hit: Hit<Conv | null>) {
    searching = false;
    if (hit.conv === null || hit.conv.key === currentKey) {
      tick().then(() => {
        if (!mainList?.jumpTo(hit.msg)) showElsewhere(hit.msg);
      });
      return;
    }
    showMessage(hit.conv, hit.msg, thisPane);
  }

  // The conversation of a message to show came on screen (a search result
  // here, a file in Settings): go to it, once, and only past its gate. A
  // result found here is this pane's to show, not another one's on screen.
  const thisPane = Symbol("chat pane");
  let jumped: { msg: ChatMessage } | null = null;
  $effect(() => {
    const jump = $messageJump;
    if (!jump || jump === jumped || (jump.from && jump.from !== thisPane) || gated || !displayMessages.includes(jump.msg)) return;
    jumped = jump;
    tick().then(() => {
      if (!mainList?.jumpTo(jump.msg)) showElsewhere(jump.msg);
    });
  });

  /** Ctrl+F (⌘F) while the chat has the focus, or nothing has (a click in
   *  the list focuses nothing, and WebView2's own find bar would open, D1-03):
   *  the browser's own find knows nothing of threads. With nothing focused,
   *  the first chat on screen takes it, so two panes never both open. */
  function onWindowKeydown(e: KeyboardEvent) {
    if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "f" || !panelEl) return;
    const active = document.activeElement;
    const ours =
      panelEl.contains(active) ||
      ((!active || active === document.body) &&
        [...document.querySelectorAll<HTMLElement>(".chat-panel")].find((p) => p.getClientRects().length > 0) === panelEl);
    if (!ours) return;
    e.preventDefault();
    searching = true;
  }

  /** A quote led to a message not drawn in the main flow: it is in a thread. */
  function showElsewhere(m: ChatMessage) {
    for (const [root, answers] of view.threads) {
      if (answers.includes(m)) {
        threadRoot = root;
        return;
      }
    }
  }

  /** From the thread pane, to a message in the conversation itself. */
  function showInMain(m: ChatMessage) {
    threadRoot = null;
    tick().then(() => {
      if (!mainList?.jumpTo(m)) showElsewhere(m);
    });
  }

  // Who in this channel would answer a request for its recent chat, on the list
  // that counts for it. A first opening asks some; this is what the user can do
  // afterwards — having cleared the channel by accident, or because somebody
  // who was away then is here now.
  let historySharers = $derived(anonymousHere ? [] : sharersIn($displayRoster, $userId, $goneFrom.get($displayChannelId)));
  let canResync = $derived(!$isPreviewing && !isLobby && !isDmMode && historySharers.length > 0);

  async function resyncHistory() {
    const server = $serverAddress;
    const channelId = $displayChannelId;
    const sharers = historySharers;
    try {
      // Deliberate, so it also takes back a deletion: asking is how you undo
      // having cleared a channel, and nothing else reopens that door.
      forgetClearedBefore(server, channelName);
      // Only a few are picked, and those are who it says
      const asked = await askSharers(server, channelId, sharers.map((u) => u.user_id));
      const names = sharers.filter((u) => asked.includes(u.user_id)).map((u) => shortName(u.username)).join(", ");
      addNotification(`Asked ${names} for #${channelName}'s recent chat`, "info", 3000);
    } catch (e) {
      addNotification(`Could not ask for history: ${e}`, "error");
    }
  }

  // ── What an empty channel knows, and a ring ──────────────────────────────

  const followedHere = $derived(!isDmMode && !$isPreviewing && !gated && !!effectiveChannel?.text && $joinedTextChannelIds.has($displayChannelId));
  // A live relay: asks and rings are this app's to make. Older ones ask at the join themselves.
  const liveHere = $derived(livePath($olderRelay?.protocol ?? null));
  const handOff = $derived($handOffs.get($displayChannelId));
  const leftToAsk = $derived(followedHere ? historySharers.filter((u) => !handOff?.asked.has(u.user_id)) : []);
  const askState = $derived({
    asking: !!handOff?.asking,
    asked: handOff?.asked.size ?? 0,
    left: leftToAsk.length,
    leftName: leftToAsk.length === 1 ? shortName(leftToAsk[0].username) : null,
  });
  const nothingHere = $derived(
    emptyLine({
      direct: isDmMode,
      previewing: $isPreviewing,
      ...askState,
      wrote: ($textSeats.get($displayChannelId)?.lastPost ?? 0) > 0,
      seat: followedHere && !!effectiveChannel?.log && !!$account?.cloud,
    }),
  );
  const ring = $derived(!isDmMode && $channelRings.has($displayChannelId) ? ringLine(askState) : null);
  // The channel's group key (plan 3h): what becomes of our posts here, then what to know
  const gkHere = $derived(isDmMode || isLobby ? undefined : $gkChannels.get($displayChannelId));
  const gkShown = $derived(gkHere ? gkLines(channelLabel, gkHere, !!effectiveChannel?.text) : []);

  $effect(() => {
    if (!followedHere || !liveHere || !$chatOnScreen) return;
    const [server, id] = [$serverAddress, $displayChannelId];
    untrack(() => channelOpened(server, id));
  });

  async function askLeft() {
    const server = $serverAddress;
    try {
      await askSharers(server, $displayChannelId, leftToAsk.map((u) => u.user_id));
    } catch (e) {
      addNotification(`Could not ask for history: ${e}`, "error");
    }
  }

  // Follow the conversation to its end — when it is another conversation, or
  // when this one grew and the reader was already at the end. Not on every
  // change of the list: it is rebuilt for a message on any channel of any
  // server, and following each of those pulled a reader out of the history
  // they were scrolled back into.
  //
  // "At the end" is kept from the reader's own scrolling, never measured when
  // a message comes: rows off screen are only estimated (`content-visibility`,
  // R2-05), so the height says little. And while they are at the end, the end
  // is held there as rows settle into their real size (`followEnd`).
  let atEnd = true;
  let followedConversation = "";
  let followedEnd = "";
  function toEnd() {
    if (messagesContainer) messagesContainer.scrollTop = messagesContainer.scrollHeight;
  }
  $effect.pre(() => {
    const conversation = `${$serverAddress}|${$displayChannelId}|${dmName}`;
    const last = displayMessages.at(-1);
    const end = `${displayMessages.length}|${last?.id ?? last?.timestamp ?? ""}`;
    const switched = conversation !== followedConversation;
    if (!switched && end === followedEnd) return;
    followedConversation = conversation;
    followedEnd = end;
    if (switched) atEnd = true;
    if (!atEnd) return;
    tick().then(toEnd);
  });

  /** Hold the end in view while the reader is there and the rows change size. */
  function followEnd(node: HTMLElement) {
    const ro = new ResizeObserver(() => {
      if (atEnd) toEnd();
    });
    ro.observe(node);
    return { destroy: () => ro.disconnect() };
  }

  // Scrolled back into the conversation: a way back down that does not need
  // a long fling (and says when something new arrived meanwhile)
  let scrolledUp = $state(false);
  function onMessagesScroll() {
    const el = messagesContainer;
    if (!el) return;
    const below = el.scrollHeight - el.scrollTop - el.clientHeight;
    atEnd = below < 40;
    scrolledUp = below > 200;
  }
  function jumpToLatest() {
    messagesContainer?.scrollTo({ top: messagesContainer.scrollHeight, behavior: "smooth" });
  }

  // ── Destruction timer ────────────────────────────────────────────────────
  //
  // A channel's is the channel's: the server advertises it, everyone in the
  // room sees the same number, and only its creator or an admin may change it
  // (the gear dialog). A direct message has no such object, so it is this
  // user's own answer for that person, and it travels with each message they
  // write. Either way what is shown here is what our messages will carry.

  const TTL_CHOICES: Array<{ secs: number; label: string }> = [
    { secs: 0, label: "Off" },
    { secs: 5 * 60, label: "5 minutes" },
    { secs: 60 * 60, label: "1 hour" },
    { secs: 8 * 60 * 60, label: "8 hours" },
    { secs: 24 * 60 * 60, label: "24 hours" },
    { secs: 7 * 24 * 60 * 60, label: "7 days" },
  ];

  function ttlLabel(secs: number): string {
    return TTL_CHOICES.find((c) => c.secs === secs)?.label ?? `${Math.round(secs / 60)} minutes`;
  }

  let showTtlPicker = $state(false);
  // Re-read whenever the conversation changes, or the prefs do: `$uiPrefs` and
  // `$channels` are the two stores those answers live in.
  const activeTtl = $derived.by(() => {
    void $uiPrefs;
    void $channels;
    return isDmMode
      ? dmMessageTtl($serverAddress, $activeDmUsername)
      : channelMessageTtl($serverAddress, $displayChannelId);
  });

  function chooseTtl(secs: number) {
    showTtlPicker = false;
    if (!isDmMode) return;
    setDmMessageTtl($serverAddress, $activeDmUsername, secs);
  }

  /**
   * Where what is written now goes: read once, when sending starts. A file
   * takes a while to upload, and the conversation on screen may change
   * meanwhile; its message must still go where its file went.
   */
  function targetNow(): Target {
    const server = $serverAddress;
    if (isDmMode) {
      const peer = $activeDmUserId ?? 0;
      return { server, dm: { peer, name: $activeDmUsername, away: peer < 0 ? dmRow?.account : undefined } };
    }
    return { server, channelId: $displayChannelId };
  }

  const fileConv = $derived.by(() => fileConvOf(targetNow()));

  /**
   * The composer hands over what to send; a held one never gets here. `refs`
   * comes from the thread pane; the main composer's answer is `replyingTo`,
   * which joins the thread of what it answers, if that is in one.
   */
  async function sendMessage(content: string, refs?: { replyTo: string; thread: string }): Promise<boolean> {
    // Your own message is followed to, from wherever you had scrolled (not
    // one into a thread: the list under the pane stays where it was)
    if (!refs) atEnd = true;
    const [answering, from] = [replyingTo, draftHere];
    replyingTo = null;
    const replyTo = refs?.replyTo ?? answering?.id ?? null;
    const thread = refs?.thread ?? answering?.thread ?? null;
    const went = await sendTo(targetNow(), content, replyTo, thread, undefined, { onSlowPost: restartCountdown });
    // What it answered comes back with the words (the composer's half)
    if (!went && draftHere === from) replyingTo ??= answering;
    return went;
  }

  /**
   * One file, as its own message with `caption`: made ready (a photo made
   * smaller unless `original`), sealed and stored on the relay (progress under
   * `op`), then the message, to where it was written. Throws for the composer
   * to show; `CannotClean` asks the person about sending the original.
   * `refs` come from the thread pane, else the main composer's answer counts.
   */
  async function sendFileMessage(file: File, original: boolean, caption: string, op: string, refs?: { replyTo: string; thread: string }): Promise<void> {
    const t = targetNow();
    const conv = fileConvOf(t);
    if (!conv) throw new Error("Files cannot be sent to them now");
    if (!refs) atEnd = true;
    const answering = refs ? null : replyingTo;
    const ready = await prepare(file, original);
    const max = get(fileLimits.peek(t.server))?.max_bytes;
    // Deflate may shrink a file; what is compressed already will not
    if (max && !ready.compress && sealedLen(ready.bytes.length) > max) {
      throw new Error(`Larger than this server takes (${Math.floor(max / 1_000_000)} MB at most)`);
    }
    const blob = await sendFile(t.server, conv, ready.bytes, ready.compress, op);
    // The answer goes with the first file that goes; a failure keeps it
    if (answering && replyingTo === answering) replyingTo = null;
    const { bytes: _, compress: __, ...about } = ready;
    const replyTo = refs?.replyTo ?? answering?.id ?? null;
    const thread = refs?.thread ?? answering?.thread ?? null;
    if (!(await sendTo(t, caption, replyTo, thread, { ...blob, ...about }, { onSlowPost: restartCountdown }))) {
      throw new Error("Not sent");
    }
  }

  // ── Reactions, edits, deletes, pins, forwards ────────────────────────────
  //
  // Each is an event sent into this conversation like a message (an envelope
  // kind, protocol 13), so whatever stops a post stops it too: the relay
  // counts it against slow mode, but for a hide's holder, and refuses it in an
  // announcement channel. Who may do what is every reader's to check
  // (chat-rules.ts `applyEvent`).

  /**
   * Send `event` about `m` into `t`, the conversation `m` is in. It lives no
   * longer than `m` does: in a stored log an edit's new text must not outlive
   * the message it changes (R3-06), so it takes what is left of `m`'s timer,
   * and goes not at all once that has run out. Returns whether it went.
   */
  async function sendEvent(t: Target, event: ChatEvent, m: ChatMessage, content = ""): Promise<boolean> {
    const left = m.expires_at === undefined ? undefined : Math.floor((m.expires_at - Date.now()) / 1000);
    if (left !== undefined && left < 1) return false;
    return sendTo(t, content, null, null, undefined, { event, ttlCap: left, onSlowPost: restartCountdown });
  }

  /**
   * What a moderator may do here, or nothing. Not in a direct conversation, nor in
   * an anonymous channel, where it would unmask them as staff. Kept only where
   * this channel keeps messages and they keep copies: otherwise it reaches only
   * whoever is online, which the action says.
   */
  function hideActions(t: Target): MessageActions["hide"] {
    void $chatMods;
    if (!("channelId" in t) || isDmMode || anonymousHere || !$can("voipc:hide") || !moderation($olderRelay?.protocol ?? null)) return undefined;
    const by = { user_id: $userId, username: "", account: $account ? accountHex($account.info.id) : undefined };
    const may = hideCheck(t.server, t.channelId, by);
    if (!may) return undefined;
    const onlineOnly = !effectiveChannel?.log || !$account?.cloud;
    // Their own word for the log. A token admin has no account for it to name.
    const noted = !!$account && allowed($account.info.scopes, "voipc:hide");
    return {
      // A ban's is the server's word: a restore would only last until the next connect
      may: (m) => !m.hide?.ban && may(m),
      onlineOnly,
      send: async (m, on) => {
        if (!(await sendEvent(t, { kind: "hide", target: m.id!, on }, m))) return;
        if (noted) modNote(t.server, t.channelId, m.username, m.id!, on);
        if (on && onlineOnly) addNotification(HIDE_ONLINE_ONLY, "warning");
      },
    };
  }

  /** What the message tools offer here. Forward is not a post here, and
   *  goes wherever the person may post. */
  const actions = $derived.by((): MessageActions => {
    // Not a member's copy: forwarded, its claimed writer would become a
    // "Forwarded from" label with no mark of hearsay (D-15)
    const forward = (m: ChatMessage) => {
      if (m.kind !== "shared") forwarding = { m, from: fileConv, server: $serverAddress };
    };
    // Its picture as the importer's first row: the file itself, which the
    // importer sanitizes and shows before anything goes up
    const makeEmote =
      $can("voipc:emotes") && $emoteLimits
        ? async (m: ChatMessage) => {
            const server = $serverAddress;
            try {
              const bytes = await fetchFile(server, fileConv ?? { channel: 0 }, m.file!);
              pendingImport.set({ server, name: m.file!.name, bytes });
              showAdminPanel.set(true);
            } catch (e) {
              addNotification(`The picture could not be loaded: ${String(e).replace(/^Error: /, "")}`, "error");
            }
          }
        : undefined;
    // Whatever stops a post here: someone muted or read-only can still report
    const report = moderation($olderRelay?.protocol ?? null) ? openReport : undefined;
    // A relay of 1.0's protocol: its apps show none of these (relay-rules.ts)
    if (!chatEvents($olderRelay?.protocol ?? null)) return { makeEmote };
    if (!canAnswer || held) return { forward, report, makeEmote };
    // The conversation these messages are in, read now: a delete is sent
    // after its question is answered, by when another one may be on screen
    const t = targetNow();
    return {
      forward,
      report,
      react: (m, emoji, on) => {
        if (on && isEmoteReaction(emoji)) noteEmotes(t.server, [emoji.slice(1, -1)]);
        return sendEvent(t, { kind: "react", target: m.id!, emoji, on }, m);
      },
      edit: (m, text) => sendEvent(t, { kind: "edit", target: m.id! }, m, text),
      remove: (m) => sendEvent(t, { kind: "delete", target: m.id! }, m),
      resend: (m) => sendAgain(t, m, fileConv, restartCountdown),
      // A pin counts only from a manager, which every reader checks
      pin: !isDmMode && isManager ? (m, on) => sendEvent(t, { kind: "pin", target: m.id!, on }, m) : undefined,
      hide: hideActions(t),
      makeEmote,
    };
  });

  /** The message being forwarded, and where it is fetched from (its file). */
  let forwarding = $state.raw<{ m: ChatMessage; from: FileConv | null; server: string } | null>(null);

  // ── Reports ──────────────────────────────────────────────────────────────
  //
  // One direct message per person who takes them, carrying a marked forward
  // (report-rules.ts). The relay answers who; it never sees that this is a report.

  /** The message being reported, and what it was read as when the item was pressed. */
  let reporting = $state.raw<{ m: ChatMessage; from: FileConv | null; server: string; channel: string; writer: NotATaker } | null>(null);

  function openReport(m: ChatMessage) {
    const server = $serverAddress;
    if (m.kind === "shared") return;
    if (m.id && wasReported(server, m.username, m.id)) {
      addNotification("You reported that message already", "info");
      return;
    }
    reporting = {
      m,
      from: fileConv,
      server,
      channel: isDmMode ? "" : channelName,
      // An id says who wrote it only on the connection it arrived on
      writer: { name: m.username, account: m.account, user_id: receivedNow(server, m) ? m.user_id : undefined },
    };
  }

  function closeReport() {
    reporting = null;
  }

  // The list below follows the server on screen, a report goes on the message's, and
  // an id there is a stranger here
  $effect(() => {
    if (reporting && $serverAddress !== reporting.server) untrack(closeReport);
  });

  /** What a message of the conversation on screen says instead of itself, if it does. */
  function foldedHere(m: ChatMessage): string | null {
    return foldedLine($blocked, m, anonymousHere, $revealedRows);
  }

  /** A message as one line: a pin's or a forward's. */
  function oneLine(m: ChatMessage): string {
    const line = foldedHere(m);
    if (line) return line;
    const text = plainText(m.content);
    return (text.length > 80 ? `${text.slice(0, 80)}…` : text) || m.file?.name || "…";
  }

  /** The channel's pinned messages, newest pin first. */
  const pinned = $derived(isDmMode || gated ? [] : pinnedOf(displayMessages));
  let showPins = $state(false);

  function goToPinned(m: ChatMessage) {
    showPins = false;
    tick().then(() => {
      if (!mainList?.jumpTo(m)) showElsewhere(m);
    });
  }

  /** Files dropped on the conversation go to its composer, which stages them. */
  /** Files held over the chat: it says it takes them before they are let go. */
  let dragging = $state(false);
  function dropFiles(e: DragEvent) {
    if (!e.dataTransfer?.types.includes("Files") || !canSendFiles) return;
    e.preventDefault();
    dragging = e.type === "dragover";
    if (e.type === "drop") composer?.addFiles(e.dataTransfer.files);
  }
  function leaveDrag(e: DragEvent) {
    const into = e.relatedTarget as Node | null;
    if (!into || !(e.currentTarget as HTMLElement).contains(into)) dragging = false;
  }
  const canSendFiles = $derived(!!$fileLimits && fileConv !== null);

  function backToChannel() {
    closeDm($serverAddress);
  }

  /** The trash button with no server copy to think about: asks, then clears. */
  async function confirmClearHere() {
    const where = isDmMode ? `your conversation with ${shortName($activeDmUsername ?? "")}` : channelLabel;
    const ok = await confirmAction({
      title: "Clear this conversation?",
      body: `The messages in ${where} are removed from this device. Everyone else keeps theirs.`,
      confirm: "Clear",
      danger: true,
    });
    if (ok) clearCurrentChat();
  }

  function clearCurrentChat() {
    if (isDmMode) {
      clearDmChat($serverAddress, $activeDmUserId!, $activeDmUsername);
    } else {
      clearChannelChat($serverAddress, channelName);
    }
  }

  /** What "away" means for this conversation, on the header's tag. */
  const awayTitle = $derived(awayHint(shortName($activeDmUsername), dmReach));

  /** Why nothing can be written to them now (`dmReach` "readonly"). */
  const readOnlyWhy = $derived.by(() => {
    const why = !dmRow?.account
      ? "they have no account here"
      : !$account
        ? "you're not signed in here"
        : "your cloud copies are off here";
    return `You can write to ${shortName($activeDmUsername)} when they're back — ${why}, so nothing can be kept for them.`;
  });

  // The server's copy of this conversation, where this account keeps one:
  // clearing can delete what we wrote there too (1.0, A6)
  let showClearMenu = $state(false);
  let keptConv = $derived.by(() => {
    const me = $account;
    if (!me?.cloud) return null;
    if (!isDmMode) return effectiveChannel?.log || null;
    const peer =
      dmRow?.account ?? ((a) => (a ? accountHex(a) : undefined))($users.find((u) => u.user_id === $activeDmUserId)?.account);
    if (!peer) return null;
    const [lo, hi] = [accountHex(me.info.id), peer].sort();
    return `d:${lo}:${hi}`;
  });

  function clearAndPurge() {
    const [server, conv] = [$serverAddress, keptConv];
    clearCurrentChat();
    if (conv) invoke("account_purge", { server, conv }).catch((e) => addNotification(`Could not delete the server's copy: ${e}`, "error"));
  }

  function stopKeeping() {
    const [server, conv] = [$serverAddress, keptConv];
    if (conv) invoke("account_leave", { server, conv }).then(
      () => addNotification(`${channelLabel} is no longer kept for you, until you come back to it`, "info"),
      (e) => addNotification(String(e), "error"),
    );
  }
</script>

<!-- Any click elsewhere closes the header's pop-ups; Escape closes them too -->
<svelte:window
  onclick={() => { showClearMenu = false; showTtlPicker = false; showPins = false; }}
  onkeydown={(e) => {
    onWindowKeydown(e);
    if (e.key === "Escape" && (showClearMenu || showTtlPicker || showPins)) {
      showClearMenu = false;
      showTtlPicker = false;
      showPins = false;
    }
  }}
/>

<div class="chat-panel" bind:this={panelEl}>
  <div class="chat-header" class:custom={headerExtra}>
    {#if isDmMode}
      <button aria-label="Back to channel chat" class="back-btn" onclick={backToChannel} title="Back to channel chat"><Icon name="arrow-left" size={16} /></button>
      <span class="chat-title" title={$activeDmUsername}><span class="chat-title-text">DM with {shortName($activeDmUsername)}</span></span>
      {#if dmReach !== "live"}
        <span class="ttl-label" title={awayTitle}>away</span>
      {/if}
      {#if totalUnreadChannels > 0}
        <span class="unread-badge" title="Unread channel messages">{totalUnreadChannels}</span>
      {/if}
    {:else}
      {#if $isPreviewing}
        <button aria-label="Stop previewing" class="back-btn" onclick={endPreview} title="Stop previewing"><Icon name="arrow-left" size={16} /></button>
      {/if}
      {#if !isLobby}
        <!-- Channel 0 is "not in voice", not a channel: it has no name to show -->
        <!-- The channel's own kind: a voice channel's chat is not a # channel -->
        <span class="chat-title"
          ><Icon name={effectiveChannel && !effectiveChannel.text ? "volume" : "hash"} size={14} />
          <span class="chat-title-text" title={channelName}>{channelName}</span></span
        >
      {/if}
      {#if $isPreviewing}
        <span class="preview-label">preview</span>
      {/if}
    {/if}
    {#if canResync}
      <button
        class="resync-btn"
        class:first={displayMessages.length === 0 || isLobby}
        onclick={resyncHistory}
        title="Ask for recent messages"
        aria-label="Ask for recent messages"
      ><Icon name="history" size={16} /></button>
    {/if}
    {#if activeTtl > 0}
      <span class="ttl-label" title="Every message written here is deleted for everyone once its timer runs out">
        <Icon name="clock" size={13} /> {ttlLabel(activeTtl)}
      </span>
    {/if}
    {#if !isDmMode && !isLobby && effectiveChannel?.text && effectiveChannel?.announce}
      <span class="ttl-label" title="Only the channel's moderators post here">
        <Icon name="megaphone" size={13} /> Announcements
      </span>
    {/if}
    {#if !isDmMode && !isLobby && slowModeSecs > 0}
      <span
        class="ttl-label"
        title="Slow mode: each member may post once every {slowModeLabel(slowModeSecs)}; moderators are exempt"
      >
        <Icon name="hourglass" size={13} /> {slowModeLabel(slowModeSecs)}
      </span>
    {/if}
    {#if !isDmMode && !isLobby && effectiveChannel?.nsfw}
      <span class="ttl-label nsfw-label" title="This channel is marked 18+">18+</span>
    {/if}
    {#if isDmMode}
      <button
        class="clear-chat-btn"
        onclick={(e) => { e.stopPropagation(); showTtlPicker = !showTtlPicker; }}
        title="Delete messages you send here after a while"
        aria-label="Message timer"
        aria-expanded={showTtlPicker}
      ><Icon name="clock" size={16} /></button>
      {#if showTtlPicker}
        <div class="ttl-picker">
          <p class="ttl-note">
            Messages you send {shortName($activeDmUsername)} are deleted on both sides once the timer runs
            out. What they send you carries theirs.
          </p>
          {#each TTL_CHOICES as choice (choice.secs)}
            <button
              class="ttl-choice"
              class:active={activeTtl === choice.secs}
              onclick={() => chooseTtl(choice.secs)}
            >{choice.label}</button>
          {/each}
        </div>
      {/if}
    {/if}
    {#if pinned.length > 0}
      <button
        class="clear-chat-btn pins-btn"
        onclick={(e) => { e.stopPropagation(); showPins = !showPins; }}
        title="Pinned messages"
        aria-label="Pinned messages ({pinned.length})"
        aria-expanded={showPins}
      ><Icon name="pin" size={16} /><span class="num">{pinned.length}</span></button>
      {#if showPins}
        <div class="ttl-picker pins-menu" role="presentation" onclick={(e) => e.stopPropagation()}>
          <p class="ttl-note">Pinned by the channel's moderators</p>
          {#each pinned as p (rowKey(p))}
            <button class="ttl-choice pin-row" onclick={() => goToPinned(p)}>
              <span class="pin-who">{shortName(p.username)}</span>
              {#if p.kind === "shared"}<SharedTag />{/if}
              <span class="pin-text">{oneLine(p)}</span>
            </button>
          {/each}
        </div>
      {/if}
    {/if}
    {#if archiveHere}
      <button
        class="clear-chat-btn archive-btn"
        onclick={() => (archiving ? (archiving = false) : openArchive())}
        title="History from Discord"
        aria-label="History from Discord"
        aria-expanded={archiving}
      ><Icon name="archive" size={16} /></button>
    {/if}
    {#if isDmMode || !isLobby}
      <button
        class="clear-chat-btn search-btn"
        onclick={() => (searching = !searching)}
        title="Search messages (Ctrl+F)"
        aria-label="Search messages"
        aria-expanded={searching}
      ><Icon name="search" size={16} /></button>
    {/if}
    {#if displayMessages.some((m) => m.file) && !gated}
      <button
        class="clear-chat-btn"
        onclick={() => settingsAsk.set({ tab: "files", place: `${isDmMode ? "dm" : "channel"} ${currentKey}` })}
        title="Files in this conversation"
        aria-label="Files in this conversation"
      ><Icon name="paperclip" size={16} /></button>
    {/if}
    {#if displayMessages.length > 0 && (isDmMode || !isLobby)}
      <button
        class="clear-chat-btn"
        onclick={(e) => { if (keptConv) { e.stopPropagation(); showClearMenu = !showClearMenu; } else void confirmClearHere(); }}
        title="Clear chat history"
        aria-label="Clear chat history"
        aria-expanded={keptConv ? showClearMenu : undefined}
      ><Icon name="trash" size={16} /></button>
      {#if showClearMenu && keptConv}
        <div class="ttl-picker clear-menu" role="presentation" onclick={(e) => e.stopPropagation()}>
          <button class="ttl-choice" onclick={() => { showClearMenu = false; clearCurrentChat(); }}>Clear here</button>
          {#if !silenced}
            <button class="ttl-choice" onclick={() => { showClearMenu = false; clearAndPurge(); }}>
              Clear here, and delete what I wrote from the server's copy
            </button>
          {/if}
          {#if !isDmMode && !effectiveChannel?.text}
            <button class="ttl-choice" onclick={() => { showClearMenu = false; stopKeeping(); }}>Stop keeping this channel's messages for me</button>
          {/if}
          {#if silenced}
            <p class="ttl-note clear-held">
              Deleting what you wrote from the server's copy waits until you can write here again: other people's
              devices could not be asked to drop their copies until then.
            </p>
          {:else}
            <p class="ttl-note">
              Other people's devices are asked to drop their copies of what you wrote; one that already read them
              may keep them.
            </p>
          {/if}
        </div>
      {/if}
    {/if}
    {#if headerExtra}
      <span class="header-extra">{@render headerExtra()}</span>
    {/if}
  </div>

  <div class="chat-body">
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div class="chat-main" ondragover={dropFiles} ondrop={dropFiles} ondragleave={leaveDrag}>
  {#if dragging}
    <div class="drop-zone" aria-hidden="true"><Icon name="paperclip" size={20} /> Drop to attach</div>
  {/if}
  <div class="messages" bind:this={messagesContainer} onscroll={onMessagesScroll}>
    {#if !isDmMode && isLobby}
      <div class="empty-state">Pick a channel: # to chat, the speaker to talk</div>
    {:else if nsfwGated}
      <div class="empty-state nsfw-gate">
        <p>{channelLabel} is marked <strong>18+</strong>.</p>
        <p>Only open it if you are 18 or older. You will not be asked again on this server.</p>
        <button class="join-text-btn" onclick={() => giveNsfwConsent($serverAddress)}>
          I am 18 or older — show it
        </button>
      </div>
    {:else if !isDmMode && $isPreviewing && isPasswordProtected && !effectiveChannel?.text}
      <div class="empty-state">This channel is password protected. Join to view messages.</div>
    {:else if displayMessages.length === 0}
      <div class="empty-state">
        {ring ? ring.line : nothingHere.line}
        {#if (ring ?? nothingHere).button}
          <p class="archive-empty"><button class="join-text-btn" onclick={askLeft}>{(ring ?? nothingHere).button}</button></p>
        {/if}
        {#if nothingHere.under}
          <p class="archive-empty">{nothingHere.under}</p>
        {/if}
        {#if archiveHere}
          <p class="archive-empty"><button class="join-text-btn archive-open" onclick={openArchive}>History from Discord is here</button></p>
        {/if}
      </div>
    {:else}
      <div class="message-rows" use:followEnd>
      <MessageList
        bind:this={mainList}
        messages={view.main}
        all={displayMessages}
        threads={view.threads}
        orphans={view.orphans}
        onlink={(url) => (linkPopupUrl = url)}
        onreply={canAnswer ? replyTo : undefined}
        onthread={canAnswer ? (m) => openThreadOn(m, true) : undefined}
        onopenthread={(m) => openThreadOn(m)}
        threadSeen={(root) => (root.id ? threadSeen.get(root.id) : undefined) ?? 0}
        onjumpelsewhere={showElsewhere}
        names={mentionNames}
        me={myNames}
        anonymous={anonymousHere}
        {newSince}
        server={$serverAddress}
        {fileConv}
        {actions}
      />
      </div>
      {#if scrolledUp}
        <button class="jump-latest" onclick={jumpToLatest}>
          <Icon name="chevron-down" size={14} /> Jump to latest
        </button>
      {/if}
    {/if}
  </div>

  <!-- What arrived just now, for a screen reader. The list itself is no live region: it is drawn
       anew on scrolling, and would read its history out -->
  <div class="sr-only" role="status" data-spoken>
    {#if !gated}{#key $spokenLines}{#each $spokenLines as line}<p>{line}</p>{/each}{/key}{/if}
  </div>

  {#if ring && displayMessages.length > 0}
    <div class="preview-footer ring-line" role="status">
      {ring.line}
      {#if ring.button}<button class="join-text-btn" onclick={askLeft}>{ring.button}</button>{/if}
    </div>
  {/if}

  {#each gkShown as g (g.key)}
    <div class="preview-footer post-block gk-line" role="status">
      <Icon name={g.wait ? "hourglass" : "shield"} size={14} /> {g.line}
      {#if g.key !== "state"}
        <button class="gk-dismiss" aria-label="Dismiss" onclick={() => dismissGk($serverAddress, $displayChannelId, g.key)}
          ><Icon name="close" size={14} /></button
        >
      {/if}
    </div>
  {/each}

  {#if isDmMode && dmReach === "readonly"}
    <div class="preview-footer post-block">
      <Icon name="lock" size={14} /> {readOnlyWhy}
    </div>
  {:else if isDmMode && silenced}
    <div class="preview-footer post-block held-back" role="status">
      <Icon name="hourglass" size={14} /> {silenced}
    </div>
  {:else if isDmMode}
    <Composer
      bind:this={composer}
      placeholder={dmReach === "kept"
        ? `Message ${shortName($activeDmUsername)} — kept on the server for them`
        : `Message ${shortName($activeDmUsername)}…`}
      mentionables={mentionOthers}
      server={$serverAddress}
      conversation={draftHere}
      place={placeHere}
      onsend={sendMessage}
      onsendfile={canSendFiles ? sendFileMessage : undefined}
      maxBytes={$fileLimits?.max_bytes}
      fileNote={awayFileNote(dmReach)}
      onsticker={$emoteSets.stickers ? (e) => sendMessage(stickerText(e)) : undefined}
      replying={replyingTo?.username ?? null}
      oncancelreply={() => (replyingTo = null)}
    />
  {:else if canSendChannelMessage && silenced}
    <div class="preview-footer post-block held-back" role="status">
      <Icon name="hourglass" size={14} /> {silenced}
    </div>
  {:else if canSendChannelMessage && listening}
    <div class="preview-footer post-block" role="status">
      <Icon name="lock" size={14} /> You can only read and listen in {channelLabel}: its groups say who speaks
    </div>
  {:else if canSendChannelMessage && block?.kind === "announce"}
    <div class="preview-footer post-block">
      <Icon name="megaphone" size={14} /> Only moderators can post in #{channelName}
    </div>
  {:else if canSendChannelMessage}
    <Composer
      bind:this={composer}
      placeholder={`Message ${channelLabel}…`}
      mentionables={mentionOthers}
      onmentionquery={mentionSearch}
      server={$serverAddress}
      conversation={draftHere}
      place={placeHere}
      {held}
      onsend={sendMessage}
      onsendfile={canSendFiles ? sendFileMessage : undefined}
      maxBytes={$fileLimits?.max_bytes}
      onsticker={$emoteSets.stickers ? (e) => sendMessage(stickerText(e)) : undefined}
      replying={replyingTo?.username ?? null}
      oncancelreply={() => (replyingTo = null)}
    />
  {:else if effectiveChannel?.text}
    <div class="preview-footer">
      <button class="join-text-btn" onclick={() => joinTextChannel(effectiveChannel!)}>
        {#if marksChannel($leftTextChannelNames, effectiveChannel)}
          Rejoin #{channelName} — you left this channel
        {:else}
          Join #{channelName} to write here
        {/if}
      </button>
    </div>
  {:else if $isPreviewing && !isLobby}
    <!-- The way into a voice channel, next to the pane a click already opened.
         A double click on the row does the same, but there is no such gesture
         on a phone. Password-protected too: `joinChannel` opens the prompt. -->
    <div class="preview-footer">
      <button
        class="join-voice-btn"
        onclick={() => joinChannel($displayChannelId, isPasswordProtected)}
        title="Moves you into {channelName}, and takes your voice with you"
      >Join {channelName} to talk and chat</button>
    </div>
  {/if}
  </div>
  {#if archiving && archiveHere}
    <ArchivePane
      server={$serverAddress}
      channelId={$displayChannelId}
      onlink={(url) => (linkPopupUrl = url)}
      onclose={() => (archiving = false)}
    />
  {:else if searching}
    <SearchPane
      here={gated ? [] : displayMessages.filter((m) => !foldedHere(m))}
      {everywhere}
      labelOf={convLabel}
      onpick={pickResult}
      onclose={() => (searching = false)}
    />
  {:else if openThread}
    <ThreadPane
      root={openThread.root}
      focusComposer={threadWrite}
      answers={openThread.answers}
      all={displayMessages}
      conversation={draftHere}
      place={placeHere}
      {held}
      onsend={canAnswer ? sendMessage : undefined}
      onsendfile={canAnswer && canSendFiles ? sendFileMessage : undefined}
      onlink={(url) => (linkPopupUrl = url)}
      onclose={() => (threadRoot = null)}
      onjumpelsewhere={showInMain}
      names={mentionNames}
      me={myNames}
      anonymous={anonymousHere}
      mentionables={mentionOthers}
      server={$serverAddress}
      {fileConv}
      {actions}
    />
  {/if}
  </div>
</div>

{#if forwarding}
  <ForwardDialog {forwarding} quote={oneLine(forwarding.m)} {unhurried} onclose={() => (forwarding = null)} onSlowPost={restartCountdown} />
{/if}

{#if reporting}
  {#key reporting}
    <ReportDialog {reporting} quote={oneLine(reporting.m)} onclose={closeReport} onSlowPost={restartCountdown} />
  {/key}
{/if}

{#if linkPopupUrl !== null}
  <LinkPopup url={linkPopupUrl} onclose={() => (linkPopupUrl = null)} />
{/if}

<style>
  .chat-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
    flex: 1;
    min-width: 0;
  }

  .ttl-label {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    margin-left: 8px;
    font-size: var(--fs-sm);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .ttl-picker {
    position: absolute;
    top: 100%;
    right: 8px;
    z-index: var(--z-sticky);
    display: flex;
    flex-direction: column;
    min-width: 200px;
    padding: 6px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--bg-secondary);
    box-shadow: var(--shadow-menu);
  }

  .ttl-note {
    margin: 4px 6px 8px;
    font-size: var(--fs-micro);
    line-height: 1.4;
    color: var(--text-muted);
  }

  .ttl-choice {
    padding: 6px 8px;
    border: none;
    border-radius: 4px;
    background: none;
    color: var(--text-primary);
    font-size: var(--fs-sm);
    text-align: left;
    cursor: pointer;
  }

  .ttl-choice:hover {
    background: var(--bg-hover, var(--bg-tertiary));
  }

  .ttl-choice.active {
    color: var(--text-primary);
    font-weight: 600;
  }

  .chat-header {
    display: flex;
    align-items: center;
    /* the timer picker hangs off it */
    position: relative;
    gap: 8px;
    padding: 12px 16px;
    /* A channel's name as its owner wrote it: shouted in tracked capitals it
       was neither (and "# LOUNGE" was a voice channel) */
    font-size: var(--fs-md);
    color: var(--text-secondary);
    border-bottom: 1px solid var(--border);
  }
  /* The keyboard is up on a phone held sideways: some 130 px are left, for what is written in, be
     it a message, an answer in a thread, an edit or the search */
  @media (max-height: 240px) and (pointer: coarse) {
    .chat-panel:has(> .chat-body :global(:is(input, textarea):focus)) > .chat-header,
    .chat-body:has(:global(.edit-input:focus)) :global(.input-bar) {
      display: none;
    }
  }
  /* Only the name gives way: at a large font scale the tools at the end were
     pushed off a phone's screen */
  .chat-header > * {
    flex-shrink: 0;
  }

  .chat-title {
    color: var(--text-primary);
    font-weight: 600;
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .chat-header > .chat-title {
    flex-shrink: 1;
    min-width: 0;
  }
  .chat-title-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .back-btn {
    display: flex;
    align-items: center;
    justify-content: center;
    background: transparent;
    color: var(--text-secondary);
    padding: 4px;
    border: none;
    border-radius: 4px;
    cursor: pointer;
  }

  .back-btn:hover {
    color: var(--text-primary);
  }

  /* The clear button sits at the right end unless the shell put controls
     there, in which case they take the margin and it stays beside the title. */
  .chat-header.custom .clear-chat-btn,
  .chat-header.custom .resync-btn.first {
    margin-left: 0;
  }

  /* Same quiet treatment as the clear button it sits beside */
  .resync-btn {
    display: flex;
    align-items: center;
    background: transparent;
    color: var(--text-secondary);
    padding: 4px;
    border: none;
    border-radius: 4px;
    cursor: pointer;
    /* Quiet, not hidden: 0.35 left them invisible on a touch screen */
    opacity: 0.7;
    transition: opacity var(--dur-fast);
  }

  /* Takes the margin when it is the first of the two */
  .resync-btn.first {
    margin-left: auto;
  }

  .chat-header:hover .resync-btn,
  .resync-btn:focus-visible {
    opacity: 1;
  }

  .resync-btn:hover {
    color: var(--text-primary);
  }

  .header-extra {
    display: flex;
    align-items: center;
    gap: 4px;
    margin-left: auto;
  }

  .clear-chat-btn {
    display: flex;
    align-items: center;
    margin-left: auto;
    background: transparent;
    color: var(--text-secondary);
    padding: 4px;
    border: none;
    border-radius: 4px;
    cursor: pointer;
    /* Quiet, not hidden: 0.35 left them invisible on a touch screen */
    opacity: 0.7;
    transition: opacity var(--dur-fast);
  }

  .chat-header:hover .clear-chat-btn,
  .clear-chat-btn:focus-visible {
    opacity: 1;
  }

  .clear-chat-btn:hover {
    color: var(--danger);
  }

  .unread-badge {
    background: var(--text-primary);
    color: var(--bg-primary);
    font-size: var(--fs-micro);
    padding: 1px 6px;
    border-radius: 10px;
    font-weight: 600;
  }

  /* The conversation, and beside it (or over it, where there is no room) an
     open thread */
  .chat-body {
    flex: 1;
    min-height: 0;
    display: flex;
    position: relative;
    container-type: inline-size;
  }

  .chat-main {
    position: relative;
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  /* Ink, not mint: a place to put something is not something live */
  .drop-zone {
    position: absolute;
    inset: 8px;
    z-index: var(--z-raised);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--sp-2);
    font-size: var(--fs-md);
    font-weight: 600;
    color: var(--text-primary);
    background: color-mix(in srgb, var(--bg-primary) 88%, transparent);
    border: 2px dashed var(--text-muted);
    border-radius: var(--r-md);
    pointer-events: none;
  }
  /* Before Chrome 111 (no color-mix): solid. After the rule, as in
     Lightbox.svelte: with var() inside, color-mix parses and would win */
  @supports not (background: color-mix(in srgb, red 50%, blue)) {
    .drop-zone {
      background: var(--bg-primary);
    }
  }

  .chat-body > :global(.thread-pane),
  .chat-body > :global(.search-pane),
  .chat-body > :global(.archive-pane) {
    width: min(380px, 45%);
    border-left: 1px solid var(--border);
  }

  @container (max-width: 700px) {
    .chat-body > :global(.thread-pane),
    .chat-body > :global(.search-pane),
    .chat-body > :global(.archive-pane) {
      position: absolute;
      inset: 0;
      width: auto;
      border-left: none;
      z-index: var(--z-pane);
    }
  }

  .messages {
    flex: 1;
    overflow-y: auto;
    padding: 8px 16px;
  }

  /* Rides the bottom of the list while you read further up */
  .jump-latest {
    position: sticky;
    bottom: 8px;
    left: 100%;
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 8px 0 0 auto;
    padding: 6px 12px;
    border-radius: var(--r-pill);
    background: var(--bg-tertiary);
    color: var(--text-primary);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-menu);
    font-size: var(--fs-sm);
  }

  .jump-latest:hover {
    background: var(--bg-hover);
  }

  .archive-empty {
    margin: 12px 0 0;
  }

  .empty-state {
    color: var(--text-secondary);
    font-size: var(--fs-body);
    text-align: center;
    padding: 32px 16px;
    font-style: italic;
  }

  .pins-btn {
    gap: 2px;
    font-size: var(--fs-sm);
  }

  .pins-btn:hover,
  .archive-btn:hover {
    color: var(--text-primary);
  }

  .pins-menu {
    max-width: min(360px, calc(var(--window-w, 100vw) - 32px));
    max-height: 320px;
    overflow-y: auto;
  }

  .pin-row {
    display: flex;
    gap: 6px;
    min-width: 0;
  }

  .pin-who {
    flex-shrink: 0;
    font-weight: 600;
  }

  .pin-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-secondary);
  }

  .preview-label {
    font-size: var(--fs-micro);
    color: var(--text-muted);
    border: 1px solid var(--text-muted);
    padding: 1px 5px;
    border-radius: 3px;
    text-transform: uppercase;
  }

  .preview-footer {
    padding: 10px 16px;
    font-size: var(--fs-sm);
    color: var(--text-secondary);
    text-align: center;
    border-top: 1px solid var(--border);
    font-style: italic;
  }

  .preview-footer.post-block {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
  }

  .gk-dismiss {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: var(--hit);
    min-height: var(--hit);
    background: none;
    border: none;
    color: var(--text-muted);
  }

  .nsfw-label {
    color: var(--danger);
    font-weight: 600;
  }

  .nsfw-gate p {
    margin: 0 0 10px;
    font-style: normal;
  }

  .join-text-btn,
  .join-voice-btn {
    min-height: var(--hit);
    padding: 4px 12px;
    background: var(--accent);
    color: var(--on-accent);
    border: none;
    border-radius: 4px;
    font-size: var(--fs-sm);
    font-style: normal;
  }
</style>
