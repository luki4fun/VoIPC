// Creating, joining and configuring a channel: the state behind the sidebar's
// forms and dialogs, and every command they send.
//
// Lifted out of ChannelList when a second sidebar appeared. Both sidebars' rows
// behave the same — a click looks, the pane's button enters — and everything
// under them is the same three dialogs and the same five commands; a second copy
// of the channel settings dialog is a second place for the options to drift out
// of order.
//
// The markup is ChannelDialogs.svelte (the overlays, mounted once by App.svelte)
// and ChannelCreateForm.svelte (inline, because it belongs in the sidebar it
// was opened from).

import { derived, get, writable, type Readable, type Writable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { levelOf, nextLevel, type NotifyLevel } from "../notify-rules.js";
import { adminOps, livePath } from "../relay-rules.js";
import { marksChannel, toFollow } from "../follow-rules.js";

import { channelLayout, channelName, channels, currentChannelId, previewChannelId, previewUsers, voiceServer } from "./channels.js";
import {
  channelPassword,
  forgetChannelPassword,
  isAdmin,
  rememberChannelPassword,
  serverAddress,
  serverKey,
  userId,
} from "./connection.js";
import { scoped } from "./scoped.js";
import { closeDm, openDm, openTextChannel, renameChannelChat } from "./chat.js";
import { activeDmUserId, activeTextChannelId, dmConversations, joinedTextChannelIds } from "./chat-state.js";
import { clearChannelUnread, channelLogNames, noteChannelLogNames, onArchiveRead } from "./chat-unread.js";
import { openServers } from "./servers.js";
import { currentRosterOf, onlineById } from "./rosters.js";
import { refreshList } from "./sweep.js";
import { quietOf } from "./quiet.js";
import { users } from "./users.js";
import { shortName } from "../username.js";
import type { Actor, ChatPlace } from "../chat-rules.js";
import { afterJoin } from "./join-wait.js";
import { addNotification } from "./notifications.js";
import { relayAccounts } from "./account.js";
import { can, canOn, chatMods } from "./powers.js";
import { adminGate, adminOp } from "./admin-ops.js";
import { olderRelay } from "./relay.js";
import { showChatPane } from "./platform.js";
import { updateActiveStreamChat, updateUiPrefs, uiPrefs } from "./ui-prefs.js";
import { streamStage } from "./screenshare.js";
import { buildInviteLink, buildServerLink, splitAddress } from "../invite.js";
import { canManage, canManageAs, hideRight, needsNsfwConsent, type Me } from "../channel-post-rules.js";
import { moderation } from "../relay-rules.js";
import type { ProximityMode } from "../spatial.js";
import type { ChannelGate, ChannelInfo, ChatMessage, UserInfo } from "../types.js";

// ── Create ─────────────────────────────────────────────────────────────────

export const showCreateForm = writable(false);
export const newChannelName = writable("");
export const newChannelPassword = writable("");
export const newChannelProximity = writable<ProximityMode>("off");
export const newChannelAnonymous = writable(false);
/** A text channel rather than a voice room. */
export const newChannelText = writable(false);

function resetCreateForm(): void {
  newChannelName.set("");
  newChannelPassword.set("");
  newChannelProximity.set("off");
  newChannelAnonymous.set(false);
  newChannelText.set(false);
  showCreateForm.set(false);
}

export const cancelCreate = resetCreateForm;

// Every action below is one the user took on the server on screen, so each
// reads `serverAddress` once, on the way in, and names that server from then
// on. Reading it again after an `await` could land the rest of the work on a
// server the user switched to in the meantime.

/** The channel asked for and not made yet: the relay's answer comes later (`ownChannelMade`), and
 *  a refusal leaves the form as it was typed. */
let making: { server: string; name: string; password: string } | null = null;

export async function createChannel(): Promise<void> {
  const server = get(serverAddress);
  const name = get(newChannelName).trim();
  if (!name) return;
  const password = get(newChannelPassword);
  making = { server, name, password };
  try {
    await invoke("create_channel", {
      server,
      name,
      password: password || null,
      proximity: get(newChannelProximity),
      anonymous: get(newChannelAnonymous),
      text: get(newChannelText),
    });
  } catch (e) {
    console.error("Failed to create channel:", e);
    addNotification(`Failed to create channel: ${e}`, "error");
  }
}

/** A channel of ours is there: the form that asked for it has done its work. */
export function ownChannelMade(server: string, name: string): void {
  if (making?.server !== server || making.name !== name) return;
  if (making.password) rememberChannelPassword(server, name, making.password);
  making = null;
  if (get(newChannelName).trim() === name) resetCreateForm();
}

// ── Preview and join ───────────────────────────────────────────────────────

/**
 * Show who is in a channel without joining it.
 *
 * Puts a `request_channel_users` on the wire every time, so anything that calls
 * it on hover has to debounce — otherwise a pointer crossing the sidebar sends
 * one request per row on the way past.
 */
export function previewChannel(channelId: number): void {
  const server = get(serverAddress);
  // Always exit DM mode when picking a channel
  if (get(activeDmUserId) !== null) closeDm(server);

  if (channelId === get(currentChannelId)) {
    // Picking our own channel clears the preview and shows its chat
    previewChannelId.of(server).set(null);
    previewUsers.of(server).set([]);
    return;
  }
  previewChannelId.of(server).set(channelId);
  const name = get(channels).find((c) => c.channel_id === channelId)?.name;
  if (name) clearChannelUnread(server, name);
  invoke("request_channel_users", { server, channelId }).catch((e: unknown) =>
    console.error("Failed to request channel users:", e),
  );
}

/** Stop looking at another channel: back to the one we stand in, or — out of
 *  voice — to the plain "pick something" pane, which has no row of its own to
 *  click any more now that the lobby is not listed. */
export function endPreview(): void {
  const server = get(serverAddress);
  previewChannelId.of(server).set(null);
  previewUsers.of(server).set([]);
}

/**
 * Join a channel, or ask for its password first.
 *
 * The password branch is why both layouts call this rather than `join_channel`:
 * the modern sidebar joins on a single click, and without it that click would
 * fire a join the server refuses.
 */
export async function joinChannel(channelId: number, hasPassword: boolean): Promise<boolean> {
  const server = get(serverAddress);
  const alreadyIn =
    channelId === get(currentChannelId) || get(joinedTextChannelIds).has(channelId);
  if (!alreadyIn && !askNsfwConsent(server, channelId, () => void joinChannel(channelId, hasPassword))) {
    return false;
  }
  if (hasPassword && !alreadyIn) {
    promptServer = server;
    passwordPromptChannelId.set(channelId);
    passwordPromptInput.set("");
    passwordPromptError.set("");
    // Asked, not joined: the caller must not act as though we were in it
    return false;
  }
  try {
    // Joining a voice channel here takes voice away from any other server:
    // the backend leaves it there once this join is confirmed.
    await invoke("join_channel", { server, channelId, password: null });
    // Asking to be in a text channel undoes having walked out of it. Only a
    // text channel: the list is of names, and a voice room may share one.
    if (isTextChannel(server, channelId)) {
      forgetLeft(server, channelId);
      // Their own act, so it says nothing the join did not: who else is there
      if (livePath(get(olderRelay.peek(server))?.protocol ?? null)) refreshList(server, channelId);
    }
    // Into a voice room: its chat, not a text channel left open before
    // (`displayChannelId` prefers that one once the preview ends)
    else activeTextChannelId.of(server).set(null);
    return true;
  } catch (e) {
    console.error("Failed to join channel:", e);
    addNotification(`Failed to join channel: ${e}`, "error");
    return false;
  }
}

// ── Text channels ──────────────────────────────────────────────────────────
//
// A text channel is a subscription: joining one does not cost you the voice
// channel you stand in, and several can be open at once. That is why leaving
// needs its own command — `join_channel(0)`, which is how you leave a voice
// channel (`leaveVoice` in voice.ts), says nothing about a subscription.

/**
 * One click on a channel row, in either sidebar.
 *
 * A click looks; it never enters. A text channel we are in opens its chat, one
 * we are not in is previewed read-only, and a voice channel is previewed — its
 * members and its recent chat, without moving. **Entering any of them is the
 * button in the pane this click opens**, because joining announces you to
 * everybody there, takes your voice with you, and undoes having walked out of a
 * text channel — too much to happen by brushing a row on the way past. A double
 * click on a voice row joins it too, which is the older habit and is still
 * wired by both sidebars; a phone has no double click, so it cannot be the only
 * way in.
 *
 * Clicking the voice channel you are already in is how you ask for its chat.
 */
export async function selectChannel(channel: ChannelInfo): Promise<void> {
  const server = get(serverAddress);
  if (channel.text) {
    if (!get(joinedTextChannelIds).has(channel.channel_id)) {
      previewChannel(channel.channel_id);
      showChatPane();
      return;
    }
    openTextChannel(server, channel.channel_id);
    clearChannelUnread(server, channel.name);
    // On a phone the channel list is a tab of its own in one layout and a
    // drawer over the chat in the other: picking a channel to read has to show
    // the chat in both, or the tap looks like it did nothing.
    showChatPane();
    return;
  }
  if (channel.channel_id === get(currentChannelId)) {
    // Back to where we stand, from whatever we were reading: the pane and the
    // member list both follow the preview, so clicking our own channel has to
    // clear it or there is no way back to our own members.
    previewChannelId.of(server).set(null);
    previewUsers.of(server).set([]);
    openTextChannel(server, null);
    showChatPane();
    return;
  }
  previewChannel(channel.channel_id);
  showChatPane();
}

/**
 * Enter a text channel: the deliberate step a click no longer takes.
 *
 * Only the button in the chat pane comes here — no row gesture does — so
 * re-entering a channel the user walked out of is something they asked for by
 * name.
 */
export async function joinTextChannel(channel: ChannelInfo): Promise<void> {
  const server = get(serverAddress);
  // Asked here rather than only in joinChannel, so a yes goes on to open it
  if (!askNsfwConsent(server, channel.channel_id, () => void joinTextChannel(channel))) return;
  // A password prompt opens instead of a join; the pane follows once the
  // password goes through, not while the dialog is still up.
  if (!(await joinChannel(channel.channel_id, channel.has_password))) return;
  openJoinedTextChannel(server, channel.channel_id, channel.name);
}

/** Show a text channel we have just entered; `openTextChannel` drops the
 *  preview of it. */
export function openJoinedTextChannel(server: string, channelId: number, name: string): void {
  openTextChannel(server, channelId);
  clearChannelUnread(server, name);
  // Only where it is on screen: the user may have gone to look at another
  // server while the join was on its way.
  if (get(serverAddress) === server) showChatPane();
}

/** Walk out of a text channel, and remember it for the next connect. */
export async function leaveTextChannel(channelId: number): Promise<void> {
  const server = get(serverAddress);
  const name = channelName(server, channelId);
  try {
    await invoke("leave_channel", { server, channelId });
    rememberLeft(server, channelId);
    // Stay on the channel rather than dropping the user somewhere else: the
    // pane turns read-only and offers the way back in, which is what tells
    // them the leave went through.
    if (get(activeTextChannelId.peek(server)) === channelId) {
      openTextChannel(server, null);
      if (get(serverAddress) === server) previewChannel(channelId);
    }
    addNotification(`Left #${name ?? channelId} — click it to read, rejoin to write`, "info", 4000);
  } catch (e) {
    console.error("Failed to leave channel:", e);
    addNotification(`Failed to leave channel: ${e}`, "error");
  }
}

/**
 * The auto-joins already asked for on each connection. It goes with the
 * connection (`dropServer`), so a reconnect asks again.
 *
 * The caller is an effect over the channel list, which fires on every change of it,
 * while `joinedTextChannelIds` is still empty because the server has not answered
 * yet. Each pass asks only for what is new here.
 */
const autoJoinAsked = scoped<Set<number>>(() => new Set());

/**
 * Follow the text channels a server asks every client into, in one frame that tells
 * nobody, however many there are (`toFollow` says which). A gate that keeps this person
 * out, or lets them in only for holding `*`, comes back in `TextJoined`'s `refused`.
 * A relay before the live path answers joins one by one, each a broadcast.
 */
export function autoJoinTextChannels(server: string, list: ChannelInfo[]): void {
  const joined = get(joinedTextChannelIds.peek(server));
  const asked = get(autoJoinAsked.of(server));
  const wanted = toFollow(list, {
    sent: new Set([...asked, ...joined]),
    left: (c) => isLeft(server, c),
    consented: hasNsfwConsent(server),
  });
  if (wanted.length === 0) return;
  for (const id of wanted) asked.add(id);
  // Put back, so the next pass tries again: only what went through should stop it
  const undo = (ids: number[], e: unknown) => {
    for (const id of ids) asked.delete(id);
    console.error("Failed to auto-join text channels:", e);
  };
  if (livePath(get(olderRelay.peek(server))?.protocol ?? null)) {
    const quiet = quietOf(server, wanted);
    const whole = wanted.filter((id) => !quiet.includes(id));
    invoke("join_text_channels", { server, channels: whole, quiet }).catch((e: unknown) => undo(wanted, e));
    return;
  }
  for (const channelId of wanted) {
    invoke("join_channel", { server, channelId, password: null }).catch((e: unknown) => undo([channelId], e));
  }
}

/** The channel is gone, or gone from what they may see: its id may come back, and if it does
 *  it is wanted again. */
export function forgetAutoJoinAsk(server: string, channelId: number): void {
  get(autoJoinAsked.of(server)).delete(channelId);
}

/** Kicked out of a text channel: as if they had walked out, so they stay out until they click. */
export function markKicked(server: string, channelId: number): void {
  if (!isTextChannel(server, channelId)) return;
  get(autoJoinAsked.of(server)).add(channelId);
  rememberLeft(server, channelId);
}

// ── The list of text channels this user walked out of ──────────────────────
//
// Kept per server, by name and by log: a user-created channel's id is not stable
// across a restart, a name can change while someone is away, and two servers'
// `#general` are not the same room.

/**
 * What this server's list holds, for the sidebars to draw the difference between
 * a channel nobody ever joined and one this user walked out of (`marksChannel`).
 */
export const leftTextChannelNames: Readable<Set<string>> = derived(
  [uiPrefs, serverAddress],
  ([$prefs, $address]) =>
    new Set($address ? ($prefs.left_text_channels[serverKey($address)] ?? []) : []),
);

export function isLeft(server: string, channel: Pick<ChannelInfo, "log" | "name">): boolean {
  const key = serverKey(server);
  return !!key && marksChannel(get(uiPrefs).left_text_channels[key] ?? [], channel);
}

// ── Destruction timers ─────────────────────────────────────────────────────

/**
 * A channel's destruction timer in seconds, as the server advertises it;
 * 0 is off.
 *
 * Read fresh rather than remembered: it is the channel's answer, the server
 * announces every change of it, and a message takes the one in force when it
 * arrives.
 */
export function channelMessageTtl(server: string, channelId: number): number {
  return get(channels.peek(server)).find((c) => c.channel_id === channelId)?.message_ttl_secs ?? 0;
}

/** The timer this user set for their messages to one person on a server; 0 is off. */
export function dmMessageTtl(server: string, peerName: string): number {
  const key = serverKey(server);
  if (!key) return 0;
  return get(uiPrefs).dm_timers[`${key}/${peerName}`] ?? 0;
}

/** Set, or with 0 clear, the timer for messages written to one person. */
export function setDmMessageTtl(server: string, peerName: string, secs: number): void {
  const key = serverKey(server);
  if (!key) return;
  updateUiPrefs((p) => {
    if (secs > 0) p.dm_timers[`${key}/${peerName}`] = secs;
    else delete p.dm_timers[`${key}/${peerName}`];
  });
}

/** Fold a category in the sidebar, or open it again. */
export function toggleCategory(server: string, id: number): void {
  const key = serverKey(server);
  if (!key) return;
  updateUiPrefs((p) => {
    const now = p.folded_categories[key] ?? [];
    const next = now.includes(id) ? now.filter((i) => i !== id) : [...now, id];
    if (next.length > 0) p.folded_categories[key] = next;
    else delete p.folded_categories[key];
  });
}

/**
 * The welcome channel to open on `server`, once ever on this device. A server
 * with none is marked as well: nobody already here is pulled in when one is set.
 * Not one that wants 18+ consent, which has to be asked for by opening it.
 */
export function firstVisit(server: string): ChannelInfo | null {
  const key = serverKey(server);
  if (!key || get(uiPrefs).welcomed.includes(key)) return null;
  updateUiPrefs((p) => {
    p.welcomed = [...p.welcomed, key];
  });
  const id = get(channelLayout.peek(server)).channels.find((p) => p.welcome)?.channel_id;
  const channel = get(channels.peek(server)).find((c) => c.channel_id === id);
  return channel && !needsNsfwConsent(channel, hasNsfwConsent(server)) ? channel : null;
}

/** A channel made in the app was renamed: what this device keeps by its name goes
 *  with it. Otherwise its pane is empty, what was deleted can come back, and someone
 *  who left is joined again. */
export function channelRenamed(server: string, from: string, to: string): void {
  renameChannelChat(server, from, to);
  const pass = channelPassword(server, from);
  if (pass) {
    rememberChannelPassword(server, to, pass);
    forgetChannelPassword(server, from);
  }
  const key = serverKey(server);
  if (!key) return;
  updateUiPrefs((p) => {
    const left = p.left_text_channels[key];
    if (left?.includes(from)) p.left_text_channels[key] = left.map((n) => (n === from ? to : n));
    const level = p.channel_notify[`${key}/${from}`];
    if (level) {
      p.channel_notify[`${key}/${to}`] = level;
      delete p.channel_notify[`${key}/${from}`];
    }
  });
}

/**
 * A channel renamed while this device was away comes only as a new list (W3-18), and what
 * it keeps by the old name stayed there: an empty pane, what was deleted handed back, a
 * channel left joined again. By its stored log, which a rename keeps, it goes as a live
 * rename does. Onto a name another one here still moves away from, that one first; a ring
 * goes through a name no channel can have. A name two logs claim is left alone. Each
 * logged channel's name is then kept for the next list.
 */
export function channelsListed(server: string, list: ChannelInfo[]): void {
  const known = channelLogNames(server);
  let todo = list.flatMap((c) => {
    const was = c.log ? known.get(c.log) : undefined;
    return was !== undefined && was !== c.name ? [{ from: was, to: c.name }] : [];
  });
  todo = todo.filter((r) => todo.filter((o) => o.from === r.from).length === 1);
  while (todo.length > 0) {
    const free = todo.filter((r) => !todo.some((o) => o !== r && o.from === r.to));
    if (free.length === 0) {
      const [first, ...rest] = todo;
      const aside = `${first.from}\u0000`;
      channelRenamed(server, first.from, aside);
      todo = [{ from: aside, to: first.to }, ...rest];
      continue;
    }
    for (const r of free) channelRenamed(server, r.from, r.to);
    todo = todo.filter((r) => !free.includes(r));
  }
  noteChannelLogNames(server, list);
}

// Unlocked after the list came: the archive's names had not seen it
onArchiveRead((server) => channelsListed(server, get(channels.peek(server))));

/** The channel, as far as its notifications go. */
type NotifyChannel = Pick<ChannelInfo, "name" | "user_count" | "auto_join" | "text">;

/** What this channel's messages may do to this person (`notify-rules.ts`). */
export function channelNotify(server: string, channel: NotifyChannel): NotifyLevel {
  const key = serverKey(server);
  return levelOf(key ? get(uiPrefs).channel_notify[`${key}/${channel.name}`] : undefined, channel.user_count, channel.text && channel.auto_join);
}

/** The next level, kept for this channel from then on. */
export function cycleChannelNotify(server: string, channel: NotifyChannel): void {
  const key = serverKey(server);
  if (!key) return;
  const level = nextLevel(channelNotify(server, channel));
  updateUiPrefs((p) => {
    p.channel_notify[`${key}/${channel.name}`] = level;
  });
}

/** Whether an id names a text channel, per the list that server sent. */
export function isTextChannel(server: string, channelId: number): boolean {
  return get(channels.peek(server)).some((c) => c.channel_id === channelId && c.text);
}

function rememberLeft(server: string, channelId: number): void {
  const key = serverKey(server);
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!key || !channel) return;
  const marks = [channel.name, ...(channel.log ? [channel.log] : [])];
  updateUiPrefs((p) => {
    const list = p.left_text_channels[key] ?? [];
    p.left_text_channels[key] = [...list, ...marks.filter((m) => !list.includes(m))];
  });
}

/** Undo having walked out of a text channel: it auto-joins again. */
export function forgetLeft(server: string, channelId: number): void {
  const key = serverKey(server);
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!key || !channel) return;
  updateUiPrefs((p) => {
    const list = p.left_text_channels[key];
    if (!list || !marksChannel(list, channel)) return;
    const next = list.filter((n) => n !== channel.name && n !== channel.log);
    if (next.length > 0) p.left_text_channels[key] = next;
    else delete p.left_text_channels[key];
  });
}

// ── 18+ channels ───────────────────────────────────────────────────────────
//
// A channel marked 18+ (`nsfw`) asks before it is joined or shown, once per
// server: the answer is remembered with the other per-server choices, and the
// server is never told it. Joining is the gate that matters — a member is the
// only one who receives the channel's messages — and the chat pane hides what
// this client may already hold of one until the user has answered.

/** Whether the user confirmed being 18+ for this server's channels. */
export function hasNsfwConsent(server: string): boolean {
  const key = serverKey(server);
  return !!key && get(uiPrefs).nsfw_ok.includes(key);
}

/** `hasNsfwConsent` for the server on screen, as a store. */
export const nsfwConsented: Readable<boolean> = derived(
  [uiPrefs, serverAddress],
  ([$prefs, $address]) => !!$address && $prefs.nsfw_ok.includes(serverKey($address)),
);

export function giveNsfwConsent(server: string): void {
  const key = serverKey(server);
  if (!key) return;
  updateUiPrefs((p) => {
    if (!p.nsfw_ok.includes(key)) p.nsfw_ok = [...p.nsfw_ok, key];
  });
  // What only waited for this; the list has not changed, so nothing else would ask
  autoJoinTextChannels(server, get(channels.peek(server)));
}

/** The open consent dialog: which channel, and what to do on a yes. */
export const nsfwPrompt = writable<{ server: string; name: string; then: () => void } | null>(null);

/**
 * True if joining `channelId` may go ahead now. Otherwise the consent dialog
 * opens and `then` runs if the user confirms.
 */
export function askNsfwConsent(server: string, channelId: number, then: () => void): boolean {
  const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!needsNsfwConsent(channel, hasNsfwConsent(server))) return true;
  // The join it leads to acts on the server on screen: if that changed while
  // the dialog was up, the yes is kept for `server`, and nothing is joined.
  nsfwPrompt.set({ server, name: channel?.name ?? "", then: () => get(serverAddress) === server && then() });
  return false;
}

export function confirmNsfwPrompt(): void {
  const prompt = get(nsfwPrompt);
  nsfwPrompt.set(null);
  if (!prompt) return;
  giveNsfwConsent(prompt.server);
  prompt.then();
}

export function cancelNsfwPrompt(): void {
  nsfwPrompt.set(null);
}

// ── Who may post ───────────────────────────────────────────────────────────
//
// See channel-post-rules.ts: the server enforces announcement channels and
// slow mode; the composer asks first so a refused post is never shown as sent.

/** The channels where a gate lets us only listen and read (`ListenOnly`,
 *  1.7): the relay drops what we say there, and the app says so. */
export const listenOnly = scoped<Set<number>>(() => new Set());
/** `listenOnly` of the server carrying the call. */
export const voiceListenOnly = listenOnly.at(voiceServer);

/** Who we are on the server on screen, for `canManage`. */
export const me: Readable<Me> = derived([userId, isAdmin, can], ([$id, $admin, $can]) => ({
  userId: $id,
  isAdmin: $admin,
  isModerator: $can("voipc:channels"),
}));

/** Someone on that channel's list, or on any list of who is online: a text channel has no
 *  list of its own on the live path, and a moderator posting from elsewhere still is one. */
function onlineRow(server: string, channelId: number, uid: number): UserInfo | undefined {
  return currentRosterOf(server, channelId).find((u) => u.user_id === uid) ?? onlineById(server).get(uid);
}

/** What a post on the live path says of its writer, as a roster row would. */
export type PostFlags = Pick<UserInfo, "user_id" | "is_admin" | "is_moderator">;

/**
 * Whether `uid` is one of channel `channelId`'s managers on `server`, by what its post
 * says of them, or else the roster's roles now: what a pin is checked against. Ourselves
 * as `me` is (an admin by token too); anyone else as the user list has them, and
 * nobody it does not list.
 */
export function managesChannel(server: string, channelId: number, uid: number, post?: PostFlags): boolean {
  const ch = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!ch) return false;
  const entry = post ?? onlineRow(server, channelId, uid);
  if (uid !== get(userId.peek(server))) return canManageAs(ch, entry);
  return canManage(ch, { userId: uid, isAdmin: get(isAdmin.peek(server)), isModerator: canOn(server, "voipc:channels") });
}

/**
 * Whether a hide from `by` counts in channel `channelId` of `server`, and on which
 * messages; undefined where it counts on none, as with no such privilege or in an
 * anonymous channel. Who holds it is the relay's word by account, so someone away
 * counts; a token admin, who has no account, only while the roster shows them.
 *
 * A relay lying here gets a named fake moderator and one extra click: a hide
 * destroys nothing.
 */
export function hideCheck(server: string, channelId: number, by: Actor, post?: PostFlags): ((m: ChatMessage) => boolean) | undefined {
  const ch = get(channels.peek(server)).find((c) => c.channel_id === channelId);
  if (!ch || !moderation(get(olderRelay.peek(server))?.protocol ?? null)) return undefined;
  const mods = get(chatMods.peek(server));
  const listed = by.account ? mods.get(by.account) : undefined;
  // Not 0, which is both someone away and us before `connect` has answered
  const mine = by.user_id !== 0 && by.user_id === get(userId.peek(server));
  const row = post ?? onlineRow(server, channelId, by.user_id);
  const hider = {
    hide: !!listed?.hide || (mine && canOn(server, "voipc:hide")),
    admin: !!listed?.admin || (mine && get(isAdmin.peek(server))) || !!row?.is_admin,
  };
  if (!hideRight(ch, hider, false)) return undefined;
  return (m) => hideRight(ch, hider, m.kind !== "shared" && !!m.account && mods.has(m.account));
}

/** Slow mode does not hold this account back on `server` (`postBlock`). */
export function unhurriedOn(server: string): boolean {
  return canOn(server, "voipc:hide") && moderation(get(olderRelay.peek(server))?.protocol ?? null);
}

/** When this client last posted in each channel, per server (ms). For slow
 *  mode's countdown; the server keeps its own clock and has the last word. */
const lastPosts = new Map<string, number>();

export function notePost(server: string, channelId: number, at = Date.now()): void {
  lastPosts.set(`${serverKey(server)}/${channelId}`, at);
}

export function lastPostAt(server: string, channelId: number): number | undefined {
  return lastPosts.get(`${serverKey(server)}/${channelId}`);
}

// ── Password prompt (joining) ──────────────────────────────────────────────

export const passwordPromptChannelId = writable<number | null>(null);
export const passwordPromptInput = writable("");
/** Why the relay did not let them in with what was typed; "" while it said nothing. */
export const passwordPromptError = writable("");
/** The server the prompt was opened on: the answer goes there, whatever is on
 *  screen by the time it is typed. */
let promptServer = "";

export function cancelPasswordPrompt(): void {
  passwordPromptChannelId.set(null);
  passwordPromptInput.set("");
  passwordPromptError.set("");
}

/** A join asked for with a password. Refused, the password is no more kept, whatever lets them in
 *  after that: an invite, a moderator. */
type PasswordAsk = { server: string; channelId: number; refused: boolean };
/** The last one from the prompt, an object of its own per press. */
let promptAsk: PasswordAsk | null = null;
/** The last one from an invite link. */
let linkAsk: PasswordAsk | null = null;

/** An invite link's password for `channel`, kept once it let us in: a link can carry a wrong one. */
export function keepLinkPassword(server: string, channel: { channel_id: number; name: string }, password: string): void {
  const ask = (linkAsk = { server, channelId: channel.channel_id, refused: false });
  afterJoin(server, channel.channel_id, () => {
    if (!ask.refused) rememberChannelPassword(server, channel.name, password);
  });
}

/** A refusal from `server`, shown in the prompt that asked. False: none did, say it elsewhere. */
export function passwordRefused(server: string, reason: string): boolean {
  if (linkAsk?.server === server) linkAsk.refused = true;
  if (promptAsk?.server !== server) return false;
  promptAsk.refused = true;
  if (get(passwordPromptChannelId) !== promptAsk.channelId) return false;
  passwordPromptError.set(reason);
  return true;
}

export async function submitPasswordJoin(): Promise<void> {
  const channelId = get(passwordPromptChannelId);
  if (channelId === null) return;
  const server = promptServer;
  const password = get(passwordPromptInput);
  const ask = (promptAsk = { server, channelId, refused: false });
  passwordPromptError.set("");
  // The command ends once the ask is sent; whether we are in comes later, or a refusal does
  afterJoin(server, channelId, () => {
    if (promptAsk !== ask) return;
    promptAsk = null;
    const open = get(passwordPromptChannelId) === channelId;
    // Refused and cancelled: they came in some other way, which has its own say
    if (ask.refused && !open) return;
    const channel = get(channels.peek(server)).find((c) => c.channel_id === channelId);
    if (channel && password && !ask.refused) rememberChannelPassword(server, channel.name, password);
    if (channel?.text) {
      forgetLeft(server, channelId);
      if (livePath(get(olderRelay.peek(server))?.protocol ?? null)) refreshList(server, channelId);
    }
    // Into a voice room: its chat, as joinChannel does without a password
    else if (channel) activeTextChannelId.of(server).set(null);
    if (open) cancelPasswordPrompt();
    // A text channel was picked to be read: show it, now that we are in it
    if (channel?.text) openJoinedTextChannel(server, channelId, channel.name);
  });
  try {
    await invoke("join_channel", { server, channelId, password: password || null });
  } catch (e) {
    console.error("Failed to join channel:", e);
    addNotification(`Failed to join channel: ${e}`, "error");
  }
}

// ── Invite link ────────────────────────────────────────────────────────────

/** Shown for manual copying when the clipboard is blocked. */
export const inviteLinkPopup = writable<string | null>(null);

/** The channel an invite names: the text channel being read, else the one we talk in. */
export const inviteChannelId = derived(
  [activeTextChannelId, currentChannelId],
  ([text, talking]) => text ?? talking,
);

export async function copyInviteLink(): Promise<void> {
  const server = get(serverAddress);
  const channel = get(channels).find((c) => c.channel_id === get(inviteChannelId));
  if (!channel || channel.channel_id === 0) return;
  const { host, port } = splitAddress(server);
  // The password rides along only when this session knows it — it created the
  // channel, or joined with it.
  const password = channel.has_password ? channelPassword(server, channel.name) : null;
  const link = buildInviteLink(host, port, channel.name, password);
  if (channel.has_password && !password) {
    addNotification(
      "This session does not know the channel password — the link will ask the joiner for it",
      "warning",
    );
  }
  await copyLink(link, "Invite link copied");
}

/** In the lobby: the server's own link. */
export async function copyServerLink(): Promise<void> {
  const { host, port } = splitAddress(get(serverAddress));
  await copyLink(buildServerLink(host, port), "Server link copied");
}

async function copyLink(link: string, done: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(link);
    addNotification(done, "info", 2500);
  } catch {
    inviteLinkPopup.set(link);
  }
}

// ── Channel settings ───────────────────────────────────────────────────────
//
// The server lets the creator, or any admin, change these. Channels that came
// from channels.json have no creator, so those are admin-only.

export const passwordEditChannelId = writable<number | null>(null);
export const passwordEditInput = writable("");
/** Does the edited channel have a password right now? */
export const passwordEditHasPassword = writable(false);
/** Explicit "remove the password"; an empty field alone means "leave it". */
export const passwordEditRemove = writable(false);
export const settingsProximity = writable<ProximityMode>("off");
export const settingsHidden = writable(false);
export const settingsAnonymous = writable(false);
export const settingsScreenShare = writable(true);
/** Cameras may be turned on here (protocol 28; voice rooms only). */
export const settingsCameras = writable(true);
export const settingsHideMembers = writable(false);
export const settingsRouted = writable(false);
/** Seconds a message written here lives; 0 is no timer. */
export const settingsMessageTtl = writable(0);
/** The edited channel's name: every channel's gear opens the same dialog. */
export const settingsChannelName = writable("");
/** The edited channel is a text channel: the voice options do not apply. */
export const settingsIsText = writable(false);
/** Only the channel's managers may post (text channels only). */
export const settingsAnnounce = writable(false);
/** One post per this many seconds per member; 0 is off. */
export const settingsSlowMode = writable(0);
/** Marked 18+. */
export const settingsNsfw = writable(false);

/** Each option the settings dialog edits: its store, its name in the channel
 *  and on the wire (voipc_protocol ChannelOptions), and what a channel that
 *  never set it reads as. One row per option, from filling the dialog in to
 *  sending what changed. */
const OPTIONS: [Writable<any>, string, boolean | number][] = [
  [settingsHidden, "hidden", false],
  [settingsAnonymous, "anonymous", false],
  [settingsScreenShare, "screen_share", true],
  [settingsCameras, "cameras", true],
  [settingsHideMembers, "hide_members", false],
  [settingsRouted, "routed", false],
  [settingsMessageTtl, "message_ttl_secs", 0],
  [settingsAnnounce, "announce", false],
  [settingsSlowMode, "slow_mode_secs", 0],
  [settingsNsfw, "nsfw", false],
];

/** The channel as it was when the dialog opened, so only changes are sent. */
let settingsBefore: ChannelInfo | null = null;
/** The server it was opened on — see `promptServer`. */
let settingsServer = "";

/** The channel's gate as the settings dialog edits it (1.7), once the relay
 *  sent it; null where it is not ours to change. */
export const settingsGate = writable<ChannelGate | null>(null);
let gateBefore: ChannelGate | null = null;

adminGate.all().subscribe(() => {
  const id = get(passwordEditChannelId);
  const g = get(adminGate.peek(settingsServer));
  if (id === null || !g || g.channel_id !== id || get(settingsGate)) return;
  gateBefore = { groups: [...g.gate.groups], speakers: [...g.gate.speakers] };
  settingsGate.set({ groups: [...g.gate.groups], speakers: [...g.gate.speakers] });
});

/** Tick or untick a group in one of the gate's two lists. */
export function toggleGate(list: keyof ChannelGate, group: string, on: boolean): void {
  settingsGate.update((g) => {
    if (!g) return g;
    const rest = g[list].filter((x) => x !== group);
    return { ...g, [list]: on ? [...rest, group].sort() : rest };
  });
}

const sameGate = (a: ChannelGate, b: ChannelGate) =>
  [...a.groups].sort().join(" ") === [...b.groups].sort().join(" ") &&
  [...a.speakers].sort().join(" ") === [...b.speakers].sort().join(" ");

export function canEditChannel(channel: {
  channel_id: number;
  created_by: number | null;
}): boolean {
  // Moderators too: the server has always let them, the gear did not show
  return canManage(channel, get(me));
}

export function openChannelSettings(channelId: number, e?: Event): void {
  e?.stopPropagation();
  settingsServer = get(serverAddress);
  const channel = get(channels).find((c) => c.channel_id === channelId);
  passwordEditChannelId.set(channelId);
  // Leave the input empty — an empty field keeps the current password
  passwordEditInput.set("");
  passwordEditRemove.set(false);
  passwordEditHasPassword.set(channel?.has_password ?? false);
  settingsProximity.set(channel?.proximity ?? "off");
  settingsChannelName.set(channel?.name ?? "");
  settingsIsText.set(channel?.text ?? false);
  const now = (channel ?? {}) as Record<string, unknown>;
  for (const [store, key, unset] of OPTIONS) store.set(now[key] ?? unset);
  settingsBefore = channel ?? null;
  settingsGate.set(null);
  gateBefore = null;
  const server = settingsServer;
  if (canOn(server, "voipc:channels") && get(relayAccounts.peek(server)) && adminOps(get(olderRelay.peek(server))?.protocol ?? null)) {
    void adminOp({ GateGet: { channel_id: channelId } }, null, server);
  }
}

export function cancelChannelSettings(): void {
  passwordEditChannelId.set(null);
  passwordEditInput.set("");
  passwordEditRemove.set(false);
}

export async function submitChannelSettings(): Promise<void> {
  const channelId = get(passwordEditChannelId);
  if (channelId === null) return;
  const server = settingsServer;
  const before =
    get(channels.peek(server)).find((c) => c.channel_id === channelId)?.proximity ?? "off";
  const remove = get(passwordEditRemove);
  const password = get(passwordEditInput);
  const proximity = get(settingsProximity);
  try {
    // Only touch the password when the user actually asked to: saving this
    // dialog to change the proximity mode must not drop it
    if (remove || password) {
      await invoke("set_channel_password", {
        server,
        channelId,
        password: remove ? null : password,
      });
      const name = get(channels.peek(server)).find((c) => c.channel_id === channelId)?.name;
      if (name) {
        if (remove) forgetChannelPassword(server, name);
        else rememberChannelPassword(server, name, password);
      }
    }
    if (proximity !== before) {
      await invoke("set_channel_proximity", { server, channelId, proximity });
    }
    // Only what actually changed; an option left out is left alone
    const was = settingsBefore as Record<string, unknown> | null;
    const options: Record<string, unknown> = {};
    if (was) {
      for (const [store, key, unset] of OPTIONS) {
        const value = get(store);
        if (value !== (was[key] ?? unset)) options[key] = value;
      }
    }
    if (Object.keys(options).length > 0) await invoke("set_channel_options", { server, channelId, options });
    const gate = get(settingsGate);
    if (gate && gateBefore && !sameGate(gate, gateBefore)) {
      await adminOp({ GateSet: { channel_id: channelId, gate } }, null, server);
    }
    cancelChannelSettings();
  } catch (e) {
    console.error("Failed to change channel settings:", e);
    addNotification(`Failed to change channel settings: ${e}`, "error");
  }
}

// ── Going to a message ─────────────────────────────────────────────────────

/** Settings asked for from elsewhere: the chat's Files button opens Files on
 *  one conversation (`"<kind> <key>"`, as file-index.ts names a place), the
 *  camera button's menu the camera settings, a toast the voice settings. App opens Settings,
 *  Settings picks the tab, and the part asked for takes the place and clears it. */
export const settingsAsk = writable<{ tab: "files"; place: string } | { tab: "voice"; place: "camera" | "" } | null>(null);

/** "Open settings" on a toast about a microphone or a speaker. */
export const openVoiceSettings = () => settingsAsk.set({ tab: "voice", place: "" });

/** A message to bring into view once its conversation is on screen. Each chat
 *  pane goes to it once (ChatPanel.svelte); it lapses after a few seconds, so
 *  a later visit there does not jump. */
export const messageJump = writable<{ msg: ChatMessage; from?: symbol } | null>(null);

/** Open a conversation on `server`, an open one, in the chat pane. False, with a word why, where it
 *  cannot be opened now. */
export function openPlace(server: string, kind: ChatPlace["kind"], name: string): boolean {
  if (server !== get(serverAddress)) serverAddress.set(server);
  if (kind === "dm") {
    const peer =
      get(dmConversations.peek(server)).find((c) => c.username === name) ??
      get(users.peek(server)).find((u) => u.username === name);
    if (!peer) {
      addNotification(`Your conversation with ${shortName(name)} is not open now`, "info");
      return false;
    }
    openDm(server, peer.user_id, peer.username);
    showChatPane();
  } else {
    const channel = get(channels.peek(server)).find((c) => c.name === name);
    if (!channel) {
      addNotification(`${name} is not on that server any more`, "info");
      return false;
    }
    void selectChannel(channel);
  }
  // A share on screen holds the chat beside it: open it, or nothing shows
  if (get(streamStage) !== null) updateActiveStreamChat((c) => void (c.open = true));
  return true;
}

/**
 * Open the conversation at `place`, on whichever open server it is, and go to
 * `msg` in it: in the chat pane `from`, if given, else in any. False, with a
 * word why, where it cannot be opened now.
 */
export function showMessage(place: ChatPlace, msg: ChatMessage, from?: symbol): boolean {
  const server = get(openServers).find((s) => serverKey(s) === place.server);
  if (!server) {
    addNotification(`${place.server} is not connected: connect to read that conversation`, "info");
    return false;
  }
  if (!openPlace(server, place.kind, place.name)) return false;
  const jump = { msg, from };
  messageJump.set(jump);
  setTimeout(() => messageJump.update((j) => (j === jump ? null : j)), 3000);
  return true;
}
