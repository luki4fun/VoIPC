import { test } from "node:test";
import assert from "node:assert/strict";
import { ago, archivedPeers, awayFileNote, closeMarkKey, dmCountsUnread, lastSaid, listRows, liveIdOf, reach, writeToId } from "./dm-rules.ts";
import type { ChatMessage, UserInfo } from "./types.ts";

const S = "h.example:9987";
const msg = (username: string, timestamp: number, more: Partial<ChatMessage> = {}): ChatMessage => ({
  user_id: 1,
  username,
  content: "hi",
  timestamp,
  ...more,
});
const user = (user_id: number, username: string): UserInfo =>
  ({ user_id, username, channel_id: 1, is_muted: false, is_deafened: false, is_screen_sharing: false, is_admin: false }) as UserInfo;

test("the archive's conversations on one server come back, with the peer's account", () => {
  const dms = new Map<string, ChatMessage[]>([
    [`${S}/bob#0001`, [msg("bob#0001", 1, { account: "aa" }), msg("me", 2, { account: "me" }), msg("bob#0001", 3, { account: "bb" })]],
    [`${S}/eve#0002`, [msg("me", 5)]],
    [`other:1/bob#0001`, [msg("bob#0001", 1)]],
  ]);
  assert.deepEqual(archivedPeers(dms, S), [{ name: "bob#0001", account: "bb" }, { name: "eve#0002" }]);
});

test("notices, tombstones and Unknown are not a conversation to list", () => {
  const dms = new Map<string, ChatMessage[]>([
    [`${S}/gone#1`, [msg("", 1, { kind: "notice" }), msg("gone#1", 2, { kind: "deleted" })]],
    [`${S}/Unknown`, [msg("me", 1)]],
    [`${S}/kept#2`, [msg("", 1, { kind: "notice" }), msg("kept#2", 2)]],
  ]);
  assert.deepEqual(archivedPeers(dms, S).map((p) => p.name), ["kept#2"]);
  assert.deepEqual(archivedPeers(dms, ""), []);
});

test("lastSaid skips our own notices", () => {
  const last = lastSaid([msg("a", 1), msg("", 9, { kind: "notice" }), msg("b", 5)]);
  assert.equal(last?.username, "b");
  assert.equal(lastSaid([msg("", 1, { kind: "notice" })]), undefined);
});

test("writing goes to the newest id anybody knows, and never back to an older one", () => {
  assert.equal(writeToId(9, 5), 9, "a roster older than the row");
  assert.equal(writeToId(5, 9), 9, "they came back");
  assert.equal(writeToId(-3, 9), 9);
  assert.equal(writeToId(9, undefined), 9);
  assert.equal(writeToId(-3, undefined), undefined, "a made-up id goes nowhere");
});

test("liveIdOf takes the newest id, and is not fooled by a pseudonym", () => {
  const stale = new Map([[7, [user(5, "bob#0001")]]]);
  assert.equal(liveIdOf("bob#0001", [user(9, "bob#0001")], stale), 9, "a roster that went stale");
  assert.equal(liveIdOf("bob#0001", [user(5, "bob#0001"), user(9, "bob#0001")], new Map()), 9, "both sides of a reconnect");
  const anon = new Map([[7, [user(5, "Guest-1234")]]]);
  assert.equal(liveIdOf("Guest-1234", [], anon), undefined);
  const account = new Map([[7, [{ ...user(5, "bob"), account: [1, 2] } as unknown as UserInfo]]]);
  assert.equal(liveIdOf("bob", [], account), 5);
});

test("liveIdOf finds an exact name in our room or any roster", () => {
  const rosters = new Map([[7, [user(42, "bob#0001")]]]);
  assert.equal(liveIdOf("bob#0001", [user(3, "eve")], rosters), 42);
  assert.equal(liveIdOf("eve#0002", [user(3, "eve#0002")], rosters), 3);
  assert.equal(liveIdOf("bob", [], rosters), undefined);
  assert.equal(liveIdOf("", [user(3, "")], rosters), undefined);
});

test("reach: here is live, an away account is kept only with cloud on, a guest is read-only", () => {
  assert.equal(reach(5, undefined, undefined, false), "live");
  assert.equal(reach(-9, 12, undefined, false), "live");
  assert.equal(reach(-9, undefined, "aa", true), "kept");
  assert.equal(reach(-9, undefined, "aa", false), "readonly");
  assert.equal(reach(-9, undefined, undefined, true), "readonly");
});

test("a file for somebody away says that the server does not keep it as it keeps the words", () => {
  assert.equal(
    awayFileNote("kept"),
    "They are away. The server keeps files only for a short time. Later they can load it while you are online.",
  );
  assert.equal(awayFileNote("live"), null);
  assert.equal(awayFileNote("readonly"), null);
});

test("rows go newest first, and a closed one stays out until something newer comes", () => {
  const dms = new Map<string, ChatMessage[]>([
    [`${S}/a`, [msg("a", 10)]],
    [`${S}/b`, [msg("b", 30)]],
    [`${S}/c`, [msg("c", 20)]],
  ]);
  const rows = [{ username: "a", unread: 0 }, { username: "b", unread: 0 }, { username: "c", unread: 0 }];
  const names = (marks: Map<string, number>, active: string | null = null) =>
    listRows(rows, dms, S, marks, active).map((r) => r.convo.username);

  assert.deepEqual(names(new Map()), ["b", "c", "a"]);
  const closedB = new Map([[closeMarkKey(`${S}/b`), 30]]);
  assert.deepEqual(names(closedB), ["c", "a"]);
  // The open one shows whatever its mark says
  assert.deepEqual(names(closedB, "b"), ["b", "c", "a"]);
  // Written to after it was closed: back
  dms.set(`${S}/b`, [msg("b", 30), msg("b", 31)]);
  assert.deepEqual(names(closedB), ["b", "c", "a"]);
});

test("a closed row with unread messages still shows", () => {
  const dms = new Map([[`${S}/a`, [msg("a", 10)]]]);
  const marks = new Map([[closeMarkKey(`${S}/a`), 99]]);
  assert.equal(listRows([{ username: "a", unread: 1 }], dms, S, marks, null).length, 1);
  assert.equal(listRows([{ username: "a", unread: 0 }], dms, S, marks, null).length, 0);
});

test("two rows under one name list once", () => {
  const rows = [{ username: "a", unread: 0 }, { username: "a", unread: 2 }];
  assert.equal(listRows(rows, new Map(), S, new Map(), null).length, 1);
});

test("ago is short at every boundary", () => {
  const now = 1_000_000_000_000;
  assert.equal(ago(now - 59_000, now), "now");
  assert.equal(ago(now - 60_000, now), "1m");
  assert.equal(ago(now - 3_599_000, now), "59m");
  assert.equal(ago(now - 3_600_000, now), "1h");
  assert.equal(ago(now - 86_400_000, now), "1d");
  assert.equal(ago(now - 7 * 86_400_000, now), "1w");
  assert.equal(ago(now - 365 * 86_400_000, now), "1y");
  // A clock behind the message's own is "now", not a negative time
  assert.equal(ago(now + 5_000, now), "now");
});

test("our own forward into a closed conversation is not unread", () => {
  const closed = { onScreen: false, notice: false };
  assert.equal(dmCountsUnread({ ...closed, echo: true }), false);
  assert.equal(dmCountsUnread({ ...closed, echo: false }), true);
  assert.equal(dmCountsUnread({ echo: false, onScreen: true, notice: false }), false);
  assert.equal(dmCountsUnread({ echo: false, onScreen: false, notice: true }), false);
});

test("someone blocked stays off the list, unless theirs is the conversation open", () => {
  const dms = new Map<string, ChatMessage[]>([
    [`${S}/bob`, [msg("bob", 5)]],
    [`${S}/eve`, [msg("eve", 6)]],
  ]);
  const rows = [
    { username: "bob", unread: 2 },
    { username: "eve", unread: 0 },
  ];
  const names = (active: string | null, blocked?: (r: { username: string }) => boolean) =>
    listRows(rows, dms, S, new Map(), active, blocked).map((r) => r.convo.username);
  const bob = (r: { username: string }) => r.username === "bob";
  assert.deepEqual(names(null, bob), ["eve"], "even with unread messages");
  assert.deepEqual(names("bob", bob), ["eve", "bob"], "the one open is listed");
  assert.deepEqual(names(null), ["eve", "bob"], "the control: unblocked, it is back");
});

test("what someone blocked writes never makes a conversation unread", () => {
  const m = { echo: false, onScreen: false, notice: false };
  assert.equal(dmCountsUnread(m), true);
  assert.equal(dmCountsUnread({ ...m, blocked: true }), false);
  assert.equal(dmCountsUnread({ ...m, blocked: false }), true);
});
