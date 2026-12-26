// A watched share while a phone's page is on no screen (share-away.ts): stopped after 20 s, its
// place in the call view kept, and watched again with the page back in the same call; never one
// whose sound plays, and never after the call, its connection or the share ended meanwhile.

import { afterEach, beforeEach, mock, test } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./node-stores.mjs");
const { get } = await import("svelte/store");
const { voice } = await import("./channels.ts");
await import("./voice.ts"); // the call's end ends its shares
await import("./call-view.ts"); // a new watch is shown big
const { callFocus } = await import("./call-focus.ts");
const { notifications } = await import("./notifications.ts");
const { currentFrame, resetScreenShareState, screenAudioReceiving, stopWatching, watchingUserId } = await import("./screenshare.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");
const { shareListeners } = await import("../events/share.ts");
const { followShareAway } = await import("./share-away.ts");

const SERVER = "relay.example:9987";
const ANN = 7;
const show = (shown: boolean) => pageShownAppListeners["window-shown"]({ payload: { shown } } as never);
const wait = (ms: number) => mock.timers.tick(ms);
const asked = () =>
  invoked()
    .filter(([c]: [string]) => /watch/.test(c))
    .map(([c, a]: [string, { sharerUserId?: number }]) => (a ? `${c}(${a.sharerUserId})` : c));
/** The relay's answers, as the backend hands them on. */
const confirmed = (sharer = ANN) => shareListeners["watching-screenshare"](SERVER, { sharer_user_id: sharer, codec: "H264" });
const stopEchoed = () => shareListeners["stopped-watching-screenshare"](SERVER, { reason: "requested" });

let unfollow: () => void;
beforeEach(() => {
  mock.timers.enable({ apis: ["setTimeout"] });
  show(true);
  voice.set({ server: SERVER, channelId: 5 });
  confirmed();
  currentFrame.set("canvas");
  notifications.set([]);
  invoked().length = 0;
  unfollow = followShareAway();
});
afterEach(() => {
  unfollow();
  resetScreenShareState();
  mock.timers.reset();
});

test("20 s away stop it once, and the way back watches it again where it was", () => {
  callFocus.set(null); // the person had put the grid back
  show(false);
  wait(19_999);
  assert.deepEqual(asked(), []);
  wait(1);
  assert.deepEqual(asked(), ["stop_watching_screen_share"]);
  stopEchoed();
  wait(60_000);
  assert.equal(get(watchingUserId), ANN, "its tile stays the watched one");
  assert.equal(get(currentFrame), null, "with no old picture on the way back");
  show(true);
  assert.deepEqual(asked(), ["stop_watching_screen_share", `watch_screen_share(${ANN})`]);
  screenAudioReceiving.set(true);
  screenAudioReceiving.set(false);
  confirmed();
  assert.equal(asked().length, 2, "asked for once");
  assert.equal(get(callFocus), null, "the layout is as it was left");
  // And away again
  show(false);
  wait(20_000);
  assert.equal(asked().length, 3);
});

test("back before the relay has answered the stop: that answer does not end the new watch", () => {
  show(false);
  wait(20_000);
  show(true);
  stopEchoed();
  assert.equal(get(watchingUserId), ANN);
  confirmed();
  assert.equal(get(watchingUserId), ANN);
  // A stop of our own is one again
  stopEchoed();
  assert.equal(get(watchingUserId), null);
});

test("a short look elsewhere changes nothing", () => {
  show(false);
  wait(5_000);
  show(true);
  wait(60_000);
  assert.deepEqual(asked(), []);
});

test("one with sound goes on, until 20 s after the sound is over", () => {
  screenAudioReceiving.set(true);
  show(false);
  wait(600_000);
  assert.deepEqual(asked(), []);
  screenAudioReceiving.set(false);
  wait(20_000);
  assert.deepEqual(asked(), ["stop_watching_screen_share"]);
});

test("the connection cut meanwhile: the page the shell wakes for the reconnect watches nothing", () => {
  show(false);
  wait(20_000);
  invoked().length = 0;
  voice.set(null);
  show(true); // MainActivity's pageAwake
  voice.set({ server: SERVER, channelId: 5 });
  show(false);
  show(true);
  wait(60_000);
  assert.deepEqual(asked(), []);
  assert.equal(get(watchingUserId), null);
});

test("the share over meanwhile, or stopped here as it comes back: it stays off", async () => {
  show(false);
  wait(20_000);
  shareListeners["screenshare-stopped"](SERVER, { user_id: ANN });
  show(true);
  assert.deepEqual(asked(), ["stop_watching_screen_share"]);
  confirmed();
  show(false);
  wait(20_000);
  show(true);
  await stopWatching();
  invoked().length = 0;
  show(false);
  show(true);
  assert.deepEqual(asked(), []);
});

test("refused on the way back: said, and its place is given up", () => {
  show(false);
  wait(20_000);
  stopEchoed();
  show(true);
  shareListeners["watch-refused"](SERVER, { sharer_user_id: ANN, reason: "this share is full" });
  assert.equal(get(watchingUserId), null);
  assert.match(get(notifications).at(-1)!.message, /this share is full/);
});
