// A block is a view: what somebody blocked sends is filed like anything else, and
// only stops counting and being listed.

import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

const { invoked } = await import("./node-stores.mjs");
const { MAX_MESSAGES, TOO_LARGE_REASON, fromArchived, handOffOf, notSentLine, toArchived } = await import("../chat-rules.ts");
const {
  addChannelLineAtTop,
  addChannelMessage,
  addDmMessage,
  applyChannelEvent,
  applyDmEvent,
  applyStoredDmEvent,
  ensureAwayDm,
  fileStoredChannelMessage,
  fileStoredDm,
  markNotSent,
  mergeChannelHistory,
  openDm,
  quietBlockedDms,
  renameChannelChat,
} = await import("./chat.ts");
const {
  activeDmUserId,
  channelMessages,
  chatKey,
  chatUnlocked,
  clearedBefore,
  dmConversations,
  dmKey,
  dmList,
  dmMessages,
} = await import("./chat-state.ts");
const { populateFromArchive } = await import("./chat-load.ts");
const { clearServerUnread, newMessagesAt } = await import("./chat-unread.ts");
const { blocked } = await import("./blocks.ts");
const { serverAddress, userId } = await import("./connection.ts");
const { chatOnScreen } = await import("./platform.ts");
const { setWindowFocused } = await import("./page-shown.ts");

const S = "h.example:9987";
const ME = 1;
const BOB = "b0".repeat(16);
const list = new Map([[`a:${BOB}`, "bobby"]]);
const message = (content: string, timestamp: number) => ({ user_id: 5, username: "bobby", content, timestamp, id: `m${timestamp}`, account: BOB });
const stored = (content: string, timestamp: number) => ({
  peer_name: "bobby",
  peer_account: BOB,
  from_me: false,
  message_id: `s${timestamp}`,
  content,
  timestamp,
});
const own = { name: "me", account: "aa".repeat(16) };

function reset(block: boolean) {
  serverAddress.set(S);
  userId.of(S).set(ME);
  dmConversations.of(S).set([]);
  dmMessages.set(new Map());
  blocked.of(S).set(block ? new Map(list) : new Map());
}

const texts = () => (get(dmMessages).get(dmKey(S, "bobby")) ?? []).map((m: { content: string }) => m.content);
const row = () => get(dmConversations.peek(S)).find((c: { username: string }) => c.username === "bobby");
const listed = () => get(dmList).map((r: { convo: { username: string } }) => r.convo.username);

test("the control: a direct message from anybody else counts and is listed", () => {
  reset(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  assert.equal(row()?.unread, 1);
  assert.deepEqual(listed(), ["bobby"]);
});

test("a blocked direct message is filed with no unread and no listed row, and unblocking lists it again", () => {
  reset(true);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  assert.deepEqual(texts(), ["hello"], "kept");
  assert.equal(row()?.unread, 0);
  assert.deepEqual(listed(), []);
  blocked.of(S).set(new Map());
  assert.deepEqual(listed(), ["bobby"]);
  assert.equal(row()?.unread, 0, "nothing of it counts afterwards");
});

test("by the name, when the live message's account is unknown", () => {
  reset(true);
  addDmMessage(S, ME, 5, "bobby", ME, { ...message("hello", 10), account: undefined });
  assert.equal(row()?.unread, 0);
  assert.deepEqual(listed(), []);
});

test("the stored path too", () => {
  reset(false);
  fileStoredDm(S, stored("kept for me", 10), own, undefined, undefined);
  assert.equal(row()?.unread, 1, "the control");
  assert.deepEqual(listed(), ["bobby"]);

  reset(true);
  fileStoredDm(S, stored("kept for me", 10), own, undefined, undefined);
  assert.deepEqual(texts(), ["kept for me"], "kept");
  assert.equal(row()?.unread, 0);
  assert.deepEqual(listed(), []);
  blocked.of(S).set(new Map());
  assert.deepEqual(listed(), ["bobby"]);
});

const mineStored = (timestamp: number, replay = false) => ({ ...stored("my answer", timestamp), from_me: true, replay });
const file = (...rows: ReturnType<typeof stored>[]) => rows.map((r) => fileStoredDm(S, r, own, undefined, undefined));

test("our own stored answer from another device: what stands before it was read there (DEV-5)", () => {
  reset(false);
  const before = [stored("a", 10), stored("b", 11), stored("c", 12)];
  assert.deepEqual(file(...before, mineStored(13), stored("d", 14), stored("e", 15)), ["news", "news", "news", "own", "news", "news"]);
  assert.equal(row()?.unread, 2);

  reset(false);
  file(...before, mineStored(13));
  assert.equal(row()?.unread, 0);
  newMessagesAt.set(new Map());
  openDm(S, row()!.user_id, "bobby");
  assert.equal(get(newMessagesAt).size, 0, "no New line above what was answered");
  activeDmUserId.of(S).set(null);
});

test("an own row that says nothing about what was missed clears nothing (DEV-5)", () => {
  // One this browser read before its reload
  reset(false);
  assert.deepEqual(file(stored("a", 10), mineStored(13, true)), ["news", null]);
  assert.equal(row()?.unread, 1);
  // One written here, read back
  reset(false);
  file(stored("a", 10));
  addDmMessage(S, ME, ME, "me", row()!.user_id, { user_id: ME, username: "me", content: "my answer", timestamp: 13, id: "s13", account: own.account });
  assert.deepEqual(file(mineStored(13)), [null]);
  assert.equal(row()?.unread, 1);
  // One that came live and is newer stays counted
  reset(false);
  file(stored("a", 10));
  addDmMessage(S, ME, 5, "bobby", ME, message("live", 20));
  file(mineStored(13));
  assert.equal(row()?.unread, 1);
});

test("what someone newly blocked had waiting stops counting", () => {
  reset(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  addDmMessage(S, ME, 6, "carol", ME, { ...message("hi", 11), username: "carol", account: "cc".repeat(16) });
  quietBlockedDms(S);
  assert.equal(row()?.unread, 1, "nobody is blocked yet");
  blocked.of(S).set(new Map(list));
  quietBlockedDms(S);
  assert.equal(row()?.unread, 0);
  assert.equal(get(dmConversations.peek(S)).find((c: { username: string }) => c.username === "carol")?.unread, 1, "and only theirs");
});

test("a direct message in the open conversation counts while another window is in front (CHAT-1)", () => {
  reset(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  openDm(S, 5, "bobby");
  setWindowFocused(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("you there?", 11));
  fileStoredDm(S, stored("a kept one", 12), own, undefined, 5);
  setWindowFocused(true);
  assert.equal(row()?.unread, 2);
  activeDmUserId.of(S).set(null);
});

test("a direct message in the open conversation counts only while the chat is hidden, live or stored", () => {
  reset(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  openDm(S, 5, "bobby");
  addDmMessage(S, ME, 5, "bobby", ME, message("in front of us", 11));
  fileStoredDm(S, stored("this one too", 12), own, undefined, 5);
  assert.deepEqual(texts(), ["hello", "in front of us", "this one too"]);
  assert.equal(row()?.unread, 0, "the control: it is being read");
  chatOnScreen.set(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("while the call is there", 13));
  assert.equal(row()?.unread, 1);
  fileStoredDm(S, stored("and a kept one", 14), own, undefined, 5);
  assert.equal(row()?.unread, 2);
  chatOnScreen.set(true);
  activeDmUserId.of(S).set(null);
});

// ── A hide in the stored log can come before what it hides ─────────────────────

const ROOM = "lobby";
const HIDER = { user_id: 3, username: "kim", account: "aa".repeat(16) };
const hide = (target: string, at = Date.now(), on = true) => ({ event: { kind: "hide", target, on }, by: HIDER, at, content: "" });
const anyone = () => true;
const spam = (id: string, over: object = {}) => ({ user_id: 9, username: "dan", content: "spam", timestamp: Date.now() - 1000, id, account: "dd".repeat(16), ...over });
const roomRows = () => get(channelMessages).get(chatKey(S, ROOM)) ?? [];

function freshRoom() {
  clearServerUnread(S);
  channelMessages.set(new Map());
  dmMessages.set(new Map());
}

test("a hide before its target takes it when it arrives live, and it is no news", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  assert.equal(addChannelMessage(S, ROOM, spam("a")), false, "no count, no sound, no notification with its text");
  assert.equal(roomRows()[0].hide?.on, true);
  assert.equal(roomRows()[0].content, "spam", "kept");
});

test("from the stored log too", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  assert.equal(fileStoredChannelMessage(S, ROOM, spam("a")), false);
  assert.equal(roomRows()[0].hide?.on, true);
});

test("and a member's hand-off", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  mergeChannelHistory(S, ROOM, [spam("a")], "ann");
  const row = roomRows().find((m: { id?: string }) => m.id === "a");
  assert.equal(row?.hide?.on, true);
});

test("the control: a hide by someone who may not does nothing, then or later", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, undefined);
  assert.equal(addChannelMessage(S, ROOM, spam("a")), true, "news like any other");
  assert.equal(roomRows()[0].hide, undefined);
});

test("what it is asked about each copy, it is asked about a later one", () => {
  freshRoom();
  const moderatorsAreSpared = (m: { account?: string }) => m.account !== "ee".repeat(16);
  applyChannelEvent(S, ROOM, hide("a"), false, moderatorsAreSpared);
  assert.equal(addChannelMessage(S, ROOM, spam("a", { account: "ee".repeat(16), username: "kim2" })), true);
  assert.equal(roomRows()[0].hide, undefined);
});

test("a repeated id arriving first does not use the hide up", () => {
  freshRoom();
  addChannelMessage(S, ROOM, spam("a", { account: "ee".repeat(16), username: "evil", content: "decoy" }));
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  assert.equal(roomRows()[0].hide?.on, true);
  fileStoredChannelMessage(S, ROOM, spam("a"));
  assert.deepEqual(roomRows().map((m: { hide?: { on: boolean } }) => m.hide?.on), [true, true]);
});

test("a restore read after it wins whichever arrives first", () => {
  freshRoom();
  const at = Date.now();
  applyChannelEvent(S, ROOM, hide("a", at + 10, false), false, anyone);
  applyChannelEvent(S, ROOM, hide("a", at, true), false, anyone);
  assert.equal(addChannelMessage(S, ROOM, spam("a")), true);
  assert.equal(roomRows()[0].hide?.on, false);
});

test("the archive opening after a hide was read takes it too", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  populateFromArchive({ channels: { [chatKey(S, ROOM)]: [spam("a")] }, dms: {} });
  assert.equal(roomRows()[0].hide?.on, true);
});

test("the archive opened in the middle of a session joins what came in before it", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  chatUnlocked.set(true);
  freshRoom();
  const key = chatKey(S, ROOM);
  const dm = dmKey(S, "bobby");
  const at = (id: string, timestamp: number, more: object = {}) => ({ ...spam(id), timestamp, ...more });
  channelMessages.set(new Map([[key, [at("old", 5), at("both", 20, { content: "edited", edited_at: 30 }), at("new", 40)]]]));
  dmMessages.set(new Map([[dm, [at("hello", 41)]]]));
  clearedBefore.set(new Map([[dm, 7]]));
  // Cleared in this session: its old rows are in the file still
  const gone = chatKey(S, "gone");
  clearedBefore.update((marks) => marks.set(gone, 50));
  populateFromArchive({
    channels: { [key]: [at("kept", 10), at("both", 20)], [gone]: [at("was", 11)] },
    dms: { [dm]: [at("before", 9)] },
    cleared: { [key]: 5, [dm]: 3 },
  });
  assert.deepEqual(roomRows().map((m: { id: string }) => m.id), ["kept", "both", "new"], "what was cleared stays away");
  assert.equal(roomRows()[1].content, "edited");
  assert.deepEqual(get(dmMessages).get(dm)?.map((m) => m.id), ["before", "hello"]);
  assert.equal(get(channelMessages).has(gone), false);
  assert.deepEqual([...get(clearedBefore)], [[key, 5], [dm, 7], [gone, 50]], "the newer mark of each");

  // On the disk soon, not with whatever comes next
  const saves = () => invoked().filter(([cmd]: any) => cmd === "save_chat_messages").length;
  const before = saves();
  t.mock.timers.tick(10_000);
  assert.equal(saves(), before + 1);
  chatUnlocked.set(false);
  clearedBefore.set(new Map());
});

test("a channel's new name keeps what it remembered, and a new connection does not", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  renameChannelChat(S, ROOM, "foyer");
  addChannelMessage(S, "foyer", spam("a"));
  assert.equal(get(channelMessages).get(chatKey(S, "foyer"))?.[0].hide?.on, true);

  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  clearServerUnread(S);
  addChannelMessage(S, ROOM, spam("a"));
  assert.equal(roomRows()[0].hide, undefined);
});

test("it remembers a bounded number per conversation", () => {
  freshRoom();
  for (let i = 0; i < 300; i++) applyChannelEvent(S, ROOM, hide(`old${i}`), false, anyone);
  addChannelMessage(S, ROOM, spam("old0"));
  addChannelMessage(S, ROOM, spam("old299"));
  assert.deepEqual(roomRows().map((m: { hide?: object }) => !!m.hide), [false, true], "the oldest went");
});

test("what a plain member floods it with pushes nobody's hide out", () => {
  freshRoom();
  applyChannelEvent(S, ROOM, hide("a"), false, anyone);
  for (let i = 0; i < 300; i++) applyChannelEvent(S, ROOM, hide(`m${i}`), false, undefined);
  addChannelMessage(S, ROOM, spam("a"));
  assert.equal(roomRows()[0].hide?.on, true);
});

test("a hide in a direct conversation changes nothing, live or stored", () => {
  freshRoom();
  reset(false);
  addDmMessage(S, ME, 5, "bobby", ME, message("hello", 10));
  const before = get(dmMessages).get(dmKey(S, "bobby"));
  const target = before[0].id;
  applyDmEvent(S, ME, 5, "bobby", ME, hide(target));
  applyStoredDmEvent(S, "bobby", hide(target));
  assert.equal(get(dmMessages).get(dmKey(S, "bobby")), before);
  assert.equal(before[0].hide, undefined);
});

test("a report to someone away is filed under their row, not the open conversation or Unknown", () => {
  const server = "report.test:9987";
  const own = { user_id: 1, username: "carla", content: "look", timestamp: 1 };
  // The control: what writing to a made-up id with no row does
  addDmMessage(server, 1, 1, "carla", -12345, { ...own, id: "before" });
  assert.ok(get(dmMessages).get(dmKey(server, "Unknown"))?.some((m) => m.id === "before"), "it had no name");

  const bob = "b0".repeat(16);
  const id = ensureAwayDm(server, "bobby", bob);
  assert.ok(id < 0, "a made-up id");
  addDmMessage(server, 1, 1, "carla", id, { ...own, id: "r1" });
  assert.ok(get(dmMessages).get(dmKey(server, "bobby"))?.some((m) => m.id === "r1"));
  const row = get(dmConversations.peek(server)).find((c) => c.username === "bobby");
  assert.equal(row?.user_id, id);
  assert.equal(row?.account, bob, "where writing to them goes");
  assert.equal(row?.unread, 0, "our own copy counts for nothing");

  // A second one goes in the same row, and one that stands there already stays
  assert.equal(ensureAwayDm(server, "bobby", bob), id);
  assert.equal(get(dmConversations.peek(server)).filter((c) => c.username === "bobby").length, 1);
  addDmMessage(server, 1, 5, "erin", 1, { ...own, user_id: 5, username: "erin", id: "e1" });
  assert.equal(ensureAwayDm(server, "erin", "ee".repeat(16)), 5);
  assert.equal(get(dmConversations.peek(server)).find((c) => c.username === "erin")?.account, "ee".repeat(16));
});

test("a line at the top of a full channel pushes out the oldest, never the newest", () => {
  const s = "linetop.example:9987";
  const rows = Array.from({ length: MAX_MESSAGES }, (_, i) => ({ user_id: 1, username: "a", content: `m${i}`, timestamp: i + 1 }));
  channelMessages.update((m) => new Map(m).set(chatKey(s, "full"), rows));
  addChannelLineAtTop(s, "full", "Some earlier messages here can't be opened.");
  const after = get(channelMessages).get(chatKey(s, "full"))!;
  assert.equal(after.length, MAX_MESSAGES);
  assert.equal(after[0].kind, "notice", "the line is on top");
  assert.equal(after.at(-1)!.content, `m${MAX_MESSAGES - 1}`, "the newest row stays");
  assert.equal(after[1].content, "m1", "the oldest went");
});

// ── What a reader keeps of a long message (D-7) ───────────────────────────────

test("a message's text past 16 KiB is kept cut to 16 KiB on every way in to the store (D-7)", () => {
  // The relay holds a channel post to 16 KiB sealed, but a direct message or a member's
  // hand-off to 60 KiB: a modified client's longer text is cut here, live, stored, handed
  // on, and as an edit's new text
  const long = `long${"z".repeat(20_000)}`;
  const cut = 16 * 1024;
  freshRoom();
  reset(false);
  addChannelMessage(S, ROOM, spam("live", { content: long }));
  fileStoredChannelMessage(S, ROOM, spam("stored", { content: long }));
  mergeChannelHistory(S, ROOM, [spam("handed", { content: long })], "ann");
  addChannelMessage(S, ROOM, spam("edited", { content: "short" }));
  applyChannelEvent(S, ROOM, { event: { kind: "edit", target: "edited" }, by: { user_id: 9, username: "dan", account: "dd".repeat(16) }, at: Date.now(), content: long }, false);
  const lengths = Object.fromEntries(
    roomRows()
      .filter((m: { id?: string }) => m.id)
      .map((m: { id?: string; content: string }) => [m.id, m.content.length]),
  );
  // A hand-off keeps less still (`sanitizeHistory`): at most is what this is about
  assert.ok(lengths.handed > 0 && lengths.handed <= cut, String(lengths.handed));
  assert.deepEqual({ ...lengths, handed: cut }, { live: cut, stored: cut, handed: cut, edited: cut });
  addDmMessage(S, ME, 5, "bobby", ME, message(long, 10));
  fileStoredDm(S, stored(long, 11), own, undefined, undefined);
  assert.deepEqual(texts().map((t: string) => t.length), [cut, cut]);
});

// ── A post of ours that never went (item J9W-1) ──────────────────────────────

test("our own post that never went is marked not sent, its row shown before or after the word", () => {
  // The backend refuses a post the relay would refuse as too large, sealed (the relay's
  // refusal names no message, so the row stayed shown as sent). The browser's own row comes
  // first; the desktop says so before `send_channel_message` shows the row
  freshRoom();
  reset(false);
  const mine = (id: string) => ({ user_id: ME, username: "me", content: "big", timestamp: Date.now(), id });
  addChannelMessage(S, ROOM, mine("first"));
  markNotSent(S, ROOM, "first", ME, TOO_LARGE_REASON);
  markNotSent(S, ROOM, "later", ME, TOO_LARGE_REASON);
  addChannelMessage(S, ROOM, mine("later"));
  // Someone else's row under the same id (an id is its writer's to choose) is not ours
  addChannelMessage(S, ROOM, spam("theirs"));
  markNotSent(S, ROOM, "theirs", ME, TOO_LARGE_REASON);
  addChannelMessage(S, ROOM, mine("fine"));
  const marks = Object.fromEntries(roomRows().map((m: { id?: string; not_sent?: string }) => [m.id, m.not_sent ?? null]));
  assert.deepEqual(marks, { first: TOO_LARGE_REASON, later: TOO_LARGE_REASON, theirs: null, fine: null });
  assert.equal(notSentLine(TOO_LARGE_REASON), "Not sent: one message holds at most 16 KiB.");
  // Never handed on as history, and kept marked across a restart
  assert.deepEqual(handOffOf(roomRows()).map((m: { id?: string }) => m.id), ["theirs", "fine"]);
  const back = fromArchived(toArchived(roomRows()[0]));
  assert.equal(back.not_sent, TOO_LARGE_REASON);
});

test("a message with a time no date can hold is shown as of now, live, stored and loaded", () => {
  const drawn = (m: { timestamp: number }) => new Date(m.timestamp).toISOString();
  const near = (m: { timestamp: number }) => Math.abs(m.timestamp - Date.now()) < 5_000;
  for (const bad of [2 ** 63, -(2 ** 60), NaN, Infinity, 8.64e15 + 1]) {
    channelMessages.set(new Map());
    dmMessages.set(new Map());
    addChannelMessage(S, "general", { ...message("live", bad), id: "live" });
    fileStoredChannelMessage(S, "general", { ...message("kept", bad), id: "kept" });
    addDmMessage(S, ME, 5, "bobby", ME, { ...message("direct", bad), id: "direct" });
    fileStoredDm(S, { ...stored("stored", bad), message_id: "stored" }, { name: "me", account: "aa".repeat(16) }, undefined, 5);
    const rows = [...get(channelMessages).values(), ...get(dmMessages).values()].flat();
    assert.deepEqual(rows.map((m) => m.content).sort(), ["direct", "kept", "live", "stored"], `${bad}`);
    for (const m of rows) assert.ok(near(m) && drawn(m), `${m.content} at ${bad}`);
    const loaded = fromArchived(toArchived(message("archived", bad)));
    assert.ok(near(loaded) && drawn(loaded), `loaded at ${bad}`);
  }
  // One a date can hold stays as it is, however wrong its clock was
  assert.equal(fromArchived(toArchived(message("old", 5))).timestamp, 5);
  channelMessages.set(new Map());
  addChannelMessage(S, "general", message("ahead", 8.64e15));
  assert.equal([...get(channelMessages).values()][0][0].timestamp, 8.64e15);
});
