// What the sidebar may draw under a channel, and what it must not even ask for.
//
// The server is the authority on both — `is_channel_public_or_member` and
// `users_in_channel_for` in crates/voipc-server/src/state.rs. These pin the
// client's half: that it mirrors the same gate rather than inventing a laxer
// one, and that a roster fetched before joining never shadows the authoritative
// push for the channel we are actually in.

import { test } from "node:test";
import assert from "node:assert/strict";
import { listsChannel, rosterForRow, rosterOf, summonOffered, takesSwitch, trustRosterCount, worthAsking } from "./roster-rules.ts";
import type { ChannelInfo, UserInfo } from "./types.ts";

function channel(over: Partial<ChannelInfo> = {}): ChannelInfo {
  return {
    channel_id: 1,
    name: "general",
    description: "",
    max_users: 0,
    user_count: 0,
    has_password: false,
    created_by: null,
    proximity: "off",
    hidden: false,
    anonymous: false,
    screen_share: true,
    hide_members: false,
    routed: false,
    text: false,
    auto_join: false,
    ...over,
  };
}

function user(id: number, name: string): UserInfo {
  return {
    user_id: id,
    username: name,
    channel_id: 1,
    is_muted: false,
    is_deafened: false,
    is_screen_sharing: false,
    is_admin: false,
    shares_history: false,
  };
}

test("the lobby is never asked whole where it comes in pages (protocol 25)", () => {
  assert.equal(worthAsking(channel({ channel_id: 0 }), 5, false, new Set(), true, true), false);
  assert.equal(worthAsking(channel({ channel_id: 0 }), 5, true, new Set(), true, true), false, "not for an admin either");
  assert.equal(worthAsking(channel({ channel_id: 0 }), 5, false, new Set(), true, false), true, "an older relay's is");
});

test("an ordinary channel is worth asking about", () => {
  assert.equal(worthAsking(channel(), 0, false), true);
});

test("our own channel is never asked for", () => {
  // It is pushed to us as a UserList, which is both authoritative and fresher.
  assert.equal(worthAsking(channel({ channel_id: 7 }), 7, false), false);
});

test("the client does not ask what the server would refuse", () => {
  // Mirrors is_channel_public_or_member: a channel that hides its members, or
  // carries a password, tells nobody outside it who is in there.
  assert.equal(worthAsking(channel({ hide_members: true }), 0, false), false);
  assert.equal(worthAsking(channel({ has_password: true }), 0, false), false);
});

test("an admin is answered where everyone else is refused", () => {
  assert.equal(worthAsking(channel({ hide_members: true }), 0, true), true);
  assert.equal(worthAsking(channel({ has_password: true }), 0, true), true);
  // Still not our own channel, admin or not.
  assert.equal(worthAsking(channel({ channel_id: 7 }), 7, true), false);
});

test("a text channel we joined is asked about even when it would refuse an outsider", () => {
  // The server answers a member (is_channel_public_or_member), and a text
  // channel is not the channel we stand in, so its roster only ever changes by
  // broadcast. Never asking again would freeze it at the join snapshot.
  const joined = new Set([5]);
  const locked = channel({ channel_id: 5, has_password: true, text: true });
  assert.equal(worthAsking(locked, 0, false), false, "not joined: still refused");
  assert.equal(worthAsking(locked, 0, false, joined), true);
  assert.equal(
    worthAsking(channel({ channel_id: 5, hide_members: true, text: true }), 0, false, joined),
    true,
  );
  // Somebody else's locked channel stays out of reach
  assert.equal(worthAsking(channel({ channel_id: 6, has_password: true }), 0, false, joined), false);
});

test("an anonymous channel is asked about by its members and admins only", () => {
  // A row carries the user id beside the pseudonym, so the server tells nobody outside (1.18.1)
  assert.equal(worthAsking(channel({ anonymous: true }), 0, false), false);
  assert.equal(worthAsking(channel({ anonymous: true }), 0, true), true);
  // An empty answer from an older server's habit does not zero its count
  assert.equal(trustRosterCount([], channel({ anonymous: true }), 0, false), false);
});

test("our own channel is drawn from the push, not from a stale answer", () => {
  const asked = new Map([[7, [user(1, "stale")]]]);
  const pushed = [user(1, "fresh"), user(2, "bob")];
  assert.deepEqual(rosterOf(7, asked, 7, pushed), pushed);
});

test("another channel is drawn from what we asked for", () => {
  const asked = new Map([[3, [user(9, "carol")]]]);
  assert.deepEqual(rosterOf(3, asked, 7, []), [user(9, "carol")]);
});

test("a roster corrects the member count, unless the empty one means 'refused'", () => {
  const locked = channel({ channel_id: 5, has_password: true });
  // A name in the answer is a real member, whatever channel it came from
  assert.equal(trustRosterCount([user(1, "a")], locked, 0, false), true);
  // Empty from a channel that would have answered us: really empty
  assert.equal(trustRosterCount([], channel({ channel_id: 5 }), 0, false), true);
  // Empty from one that refuses outsiders: says nothing about how many are in it
  assert.equal(trustRosterCount([], locked, 0, false), false);
  assert.equal(trustRosterCount([], locked, 0, true), true, "an admin is answered");
  assert.equal(trustRosterCount([], locked, 5, false), true, "our own channel is pushed");
  assert.equal(
    trustRosterCount([], channel({ channel_id: 5, has_password: true, text: true }), 0, false, new Set([5])),
    true,
    "a text channel we are in answers us as a member",
  );
});

test("a hidden-member text channel does not blank the room you stand in", () => {
  // Standing in voice channel 7, reading a text channel that hides its members.
  // The rule is the text channel's; the room's roster is not its to hide.
  const room = channel({ channel_id: 7 });
  const secretive = channel({ channel_id: 9, text: true, hide_members: true });
  const here = [user(1, "me"), user(2, "bob")];
  const rosters = new Map([[9, [user(3, "carol")]]]);

  assert.deepEqual(rosterForRow(room, rosters, 7, here, false), here);
  assert.deepEqual(rosterForRow(secretive, rosters, 7, here, false), [user(3, "carol")]);

  // And where it does apply — the channel we are in, whose roster is pushed to
  // us in full rather than filtered by the server — it still applies.
  const hiddenRoom = channel({ channel_id: 7, hide_members: true });
  assert.deepEqual(rosterForRow(hiddenRoom, rosters, 7, here, false), []);
  assert.deepEqual(rosterForRow(hiddenRoom, rosters, 7, here, true), here, "admins always see it");
});

test("a channel we know nothing about draws nobody", () => {
  // Not an error and not a guess: a refused roster and an empty one look the
  // same here on purpose, because the difference is not ours to display.
  assert.deepEqual(rosterOf(42, new Map(), 7, [user(1, "me")]), []);
});

test("an invite on a privilege is offered in a room we stand in, to a holder, on a relay that has it", () => {
  const room = channel();
  assert.equal(summonOffered(room, true, null), true);
  assert.equal(summonOffered(room, true, 19), true);
  // Each of these alone takes it away
  assert.equal(summonOffered(room, false, null), false, "no privilege");
  assert.equal(summonOffered(room, true, 18), false, "a relay still asking for the creator");
  assert.equal(summonOffered(undefined, true, null), false, "in no room");
  assert.equal(summonOffered(channel({ channel_id: 0 }), true, null), false, "the lobby");
  assert.equal(summonOffered(channel({ anonymous: true }), true, null), false, "behind a pseudonym");
});

test("a pseudonym's row never takes the sharing switch, but its owner's and an admin's do (G1)", () => {
  const anonymous = { anonymous: true };
  assert.equal(takesSwitch(anonymous, 7, 1, false), false, "someone else's pseudonym");
  assert.equal(takesSwitch(anonymous, 7, 7, false), true, "their own row");
  assert.equal(takesSwitch(anonymous, 7, 1, true), true, "an admin's view");
  assert.equal(takesSwitch({ anonymous: false }, 7, 1, false), true, "the control: a row under the name");
  assert.equal(takesSwitch(undefined, 7, 1, false), true, "a channel not listed here");
});

// Dive 6 F11: the mute mark on the user's own row was whatever the relay said (`UserList`,
// `UserMuted`), so a relay could show "muted" on the user's own name while the microphone was
// open. The own row takes this device's flags; everybody else's stay the relay's word.
test("the user's own row shows this device's mute and deafen, never the relay's", async () => {
  const { shownMarks } = await import("./roster-rules.ts");
  const row = (user_id: number, is_muted: boolean, is_deafened: boolean) => ({ user_id, is_muted, is_deafened });
  // The relay says the user is muted and deafened; on this device they are neither
  assert.deepEqual(shownMarks(row(4, true, true), 4, false, false), { muted: false, deafened: false });
  assert.deepEqual(shownMarks(row(4, false, false), 4, true, false), { muted: true, deafened: false });
  // Somebody else's is the relay's
  assert.deepEqual(shownMarks(row(5, true, false), 4, false, true), { muted: true, deafened: false });
  // Not signed in (0): a row of nobody (0, a count in a hidden room) is not ours
  assert.deepEqual(shownMarks(row(0, true, false), 0, false, false), { muted: true, deafened: false });
  // The lists draw it: each of them, for the own row
  const { readFileSync } = await import("node:fs");
  for (const [file, name] of [
    ["./components/modern/MemberList.svelte", "user"],
    ["./components/modern/ChannelSidebar.svelte", "member"],
    ["./components/stage/SpeakerTile.svelte", "user"],
  ]) {
    const source = readFileSync(new URL(file, import.meta.url), "utf8");
    assert.match(source, new RegExp(`shownMarks\\(${name}, \\$userId, \\$isMuted, \\$isDeafened\\)`), file);
    assert.doesNotMatch(source, new RegExp(`${name}\\.is_(muted|deafened)\\b`), `${file} draws the relay's word`);
  }
});

// A hidden channel is listed for whoever may manage it or is in it (the relay's
// `layout::for_session` holds the same rule). Found 2026-12-01 on ivy: a guest who made
// a text channel and hid it lost it from their own sidebar at once.
test("a hidden channel stays listed for its creator, a manager and whoever is in it", () => {
  const none = new Set<number>();
  const hiddenText = channel({ channel_id: 7, hidden: true, text: true, created_by: 42 });
  const hiddenVoice = channel({ channel_id: 8, hidden: true, created_by: 42 });
  // its creator: they could hide it, so they still see it, text or voice, in it or not
  assert.equal(listsChannel(hiddenText, 42, false, null, none), true);
  assert.equal(listsChannel(hiddenVoice, 42, false, 3, none), true);
  // someone else: not in it, no power over channels
  assert.equal(listsChannel(hiddenText, 5, false, null, none), false);
  assert.equal(listsChannel(hiddenVoice, 5, false, 3, none), false);
  // `voipc:channels` (an admin) sees every hidden channel
  assert.equal(listsChannel(hiddenText, 5, true, null, none), true);
  // in it: the voice channel one stands in, a text channel one joined (by invite, say)
  assert.equal(listsChannel(hiddenVoice, 5, false, 8, none), true);
  assert.equal(listsChannel(hiddenText, 5, false, null, new Set([7])), true);
  // joining a text channel is not standing in a voice one, nor the other way round
  assert.equal(listsChannel(hiddenVoice, 5, false, null, new Set([8])), false);
  // a channel nobody made (from the relay's config) is no one's to keep by creation;
  // before the hello, `me` is 0
  assert.equal(listsChannel(channel({ channel_id: 9, hidden: true, created_by: null }), 0, false, null, none), false);
  // not hidden: everyone; the lobby, channel 0: no one
  assert.equal(listsChannel(channel({ channel_id: 10 }), 5, false, null, none), true);
  assert.equal(listsChannel(channel({ channel_id: 0 }), 5, true, 0, none), false);
});

test("the sidebars list channels by listsChannel", async () => {
  const { readFileSync } = await import("node:fs");
  const source = readFileSync(new URL("./stores/roster.ts", import.meta.url), "utf8");
  assert.match(source, /listsChannel\(c, \$me, \$can\("voipc:channels"\), \$current, \$joined\)/);
});
