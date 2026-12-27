// The password prompt and the new channel form wait for the relay's answer (GAP-7): refused, what
// was typed stays; let in, it closes, and only then is the password remembered.

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";
import { invoked } from "./node-stores.mjs";

const ui = await import("./channel-ui.ts");
const { channels } = await import("./channels.ts");
const { activeTextChannelId, joinedTextChannelIds } = await import("./chat-state.ts");
const { channelPassword, serverAddress, userId } = await import("./connection.ts");
const { notifications } = await import("./notifications.ts");
const { dropJoinWaits } = await import("./join-wait.ts");
const { rosterListeners } = await import("../events/roster.ts");
const { channelsListeners } = await import("../events/channels.ts");

const S = "h.example:9987";
const ME = 1;
const channel = (channel_id: number, name: string, over = {}) =>
  ({ channel_id, name, has_password: true, user_count: 0, text: false, created_by: 9, proximity: "off", ...over }) as any;
const vault = channel(5, "vault", { text: true });
const room = channel(6, "room");
const cellar = channel(8, "cellar", { text: true });
const general = channel(7, "general", { text: true, has_password: false });

const seated = (id: number) =>
  rosterListeners["user-list"](S, { channel_id: id, users: [{ user_id: ME, username: "me#1", channel_id: id }] as any });
const refusedWith = (reason: string) => channelsListeners["channel-error"](S, { reason });
const tick = () => new Promise((r) => setTimeout(r, 0));
async function answer(password: string) {
  ui.passwordPromptInput.set(password);
  await ui.submitPasswordJoin();
}

beforeEach(() => {
  serverAddress.set(S);
  userId.of(S).set(ME);
  channels.of(S).set([channel(0, "General", { has_password: false }), vault, room, cellar, general]);
  joinedTextChannelIds.of(S).set(new Set([7]));
  activeTextChannelId.of(S).set(7);
  notifications.set([]);
  ui.cancelPasswordPrompt();
  ui.cancelCreate();
  dropJoinWaits(S);
  invoked().length = 0;
});

test("a refused password keeps the prompt open with the reason, and nothing else moves", async () => {
  await ui.joinChannel(5, true);
  await answer("wrong");
  assert.equal(get(ui.passwordPromptChannelId), 5, "it waits for the answer");
  refusedWith("incorrect channel password");
  assert.equal(get(ui.passwordPromptChannelId), 5);
  assert.equal(get(ui.passwordPromptError), "incorrect channel password");
  assert.deepEqual(get(notifications), [], "said once");
  assert.equal(channelPassword(S, "vault"), null);
  assert.equal(get(activeTextChannelId.peek(S)), 7, "what was being read stays");
});

test("a wrong try and then the right one: in, and the right one is remembered", async () => {
  await ui.joinChannel(5, true);
  await answer("wrong");
  refusedWith("incorrect channel password");
  await answer("right");
  assert.equal(get(ui.passwordPromptError), "", "a new try starts clean");
  seated(5);
  assert.equal(get(ui.passwordPromptChannelId), null);
  assert.equal(channelPassword(S, "vault"), "right");
  assert.equal(get(activeTextChannelId.peek(S)), 5);
});

test("a refused password is not remembered when they get in another way", async () => {
  await ui.joinChannel(8, true);
  await answer("wrong");
  refusedWith("incorrect channel password");
  ui.cancelPasswordPrompt();
  seated(8); // An invite they took
  assert.equal(channelPassword(S, "cellar"), null);

  // Cancelled before the relay's no came
  joinedTextChannelIds.of(S).set(new Set([7]));
  await ui.joinChannel(8, true);
  await answer("wrong");
  ui.cancelPasswordPrompt();
  refusedWith("incorrect channel password");
  assert.equal(get(notifications).length, 1, "said, as the prompt is gone");
  seated(8);
  assert.equal(channelPassword(S, "cellar"), null);
});

test("let in some other way with the prompt still open, it closes and keeps nothing", async () => {
  await ui.joinChannel(8, true);
  await answer("wrong");
  refusedWith("incorrect channel password");
  seated(8);
  assert.equal(get(ui.passwordPromptChannelId), null);
  assert.equal(channelPassword(S, "cellar"), null);
});

test("an invite link's password is kept once it let us in, and not when it was refused", () => {
  ui.keepLinkPassword(S, cellar, "stale");
  refusedWith("incorrect channel password");
  seated(8);
  assert.equal(channelPassword(S, "cellar"), null);
  ui.keepLinkPassword(S, cellar, "good");
  seated(8);
  assert.equal(channelPassword(S, "cellar"), "good");
});

test("a voice room: the text channel being read closes once we are seated, not before", async () => {
  await ui.joinChannel(6, true);
  await answer("secret");
  assert.equal(get(activeTextChannelId.peek(S)), 7);
  seated(6);
  assert.equal(get(ui.passwordPromptChannelId), null);
  assert.equal(get(activeTextChannelId.peek(S)), null);
  assert.equal(channelPassword(S, "room"), "secret");
});

test("a refusal with no prompt open is a toast, with no developer button", () => {
  refusedWith("channel is full");
  assert.deepEqual(get(notifications).map((n) => [n.message, n.type, n.report]), [["channel is full", "error", false]]);
});

test("a new channel's form stays until the channel is there", async () => {
  ui.showCreateForm.set(true);
  ui.newChannelName.set("general");
  ui.newChannelPassword.set("pw");
  await ui.createChannel();
  refusedWith("a channel with that name already exists");
  assert.ok(get(ui.showCreateForm));
  assert.equal(get(ui.newChannelPassword), "pw", "nothing to type again");
  assert.equal(get(notifications).length, 1);

  ui.newChannelName.set("games");
  await ui.createChannel();
  channelsListeners["channel-created"](S, channel(8, "other", { created_by: 9 }));
  assert.ok(get(ui.showCreateForm), "somebody else's");
  channelsListeners["channel-created"](S, channel(9, "games", { created_by: ME }));
  assert.ok(!get(ui.showCreateForm));
  assert.equal(channelPassword(S, "games"), "pw");
  assert.equal(channelPassword(S, "general"), null);
  await tick();
});
