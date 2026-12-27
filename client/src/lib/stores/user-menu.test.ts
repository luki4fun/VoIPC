// Watching a share from a click (user-menu.ts watchUser): what the page shows changes when the
// relay confirms the watch, so one it refuses (full, or just ended) leaves the share on screen as
// it is, under its own sharer's name.

import { test } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./node-stores.mjs");
const { watchUser } = await import("./user-menu.ts");
const { voice } = await import("./channels.ts");
const { serverAddress } = await import("./connection.ts");
const { currentFrame, isSharingScreen, pickerSwitchMode, watchingUserId } = await import("./screenshare.ts");
const { callFocus } = await import("./call-focus.ts");
const { showShareRequested } = await import("./platform.ts");
const { shareKey } = await import("../call-view-rules.ts");
const { shareAppListeners, shareListeners } = await import("../events/share.ts");
const { get } = await import("svelte/store");

const SERVER = "relay.example:9987";
const [ANN, BEN] = [7, 9];

for (const [before, frame] of [[ANN, "canvas"], [null, null]] as const) {
  test(`a refused watch changes nothing on screen (${before ? "a share watched" : "none watched"})`, async () => {
    serverAddress.set(SERVER);
    voice.set({ server: SERVER, channelId: 5 });
    watchingUserId.set(before);
    currentFrame.set(frame);
    await watchUser(BEN);
    assert.deepEqual(invoked().at(-1), ["watch_screen_share", { sharerUserId: BEN }]);
    shareListeners["watch-refused"](SERVER, { sharer_user_id: BEN, reason: "this share is full" });
    assert.equal(get(watchingUserId), before);
    assert.equal(get(currentFrame), frame, "its picture stays: the page is told of its first one only once");
    // One it confirms is shown
    await watchUser(BEN);
    shareListeners["watching-screenshare"](SERVER, { sharer_user_id: BEN, codec: "H264" });
    assert.equal(get(watchingUserId), BEN);
    assert.equal(get(currentFrame), null);
  });
}

/** The watches asked of the backend while `run` ran. */
async function watchesAsked(run: () => Promise<void>): Promise<unknown[]> {
  const before = invoked().length;
  await run();
  return invoked()
    .slice(before)
    .filter(([cmd]) => cmd === "watch_screen_share")
    .map(([, args]) => (args as { sharerUserId: number }).sharerUserId);
}

test("a second click while the answer is out asks nothing, another share's does", async (t) => {
  serverAddress.set(SERVER);
  voice.set({ server: SERVER, channelId: 5 });
  watchingUserId.set(null);
  let now = 100_000;
  t.mock.method(performance, "now", () => now);
  // Each ask would start the watch over, and its picture waits for a new keyframe
  assert.deepEqual(await watchesAsked(async () => { await watchUser(BEN); await watchUser(BEN); }), [BEN]);
  assert.deepEqual(await watchesAsked(() => watchUser(ANN)), [ANN]);
  // An answer that never came does not block that share for good
  now += 3_100;
  assert.deepEqual(await watchesAsked(() => watchUser(ANN)), [ANN]);
  shareListeners["watching-screenshare"](SERVER, { sharer_user_id: ANN, codec: "H264" });
  // The share on screen: shown big, its watch goes on, and a drawer over it closes
  callFocus.set(null);
  const drawers = get(showShareRequested);
  assert.deepEqual(await watchesAsked(() => watchUser(ANN)), []);
  assert.equal(get(callFocus), shareKey(ANN));
  assert.equal(get(showShareRequested), drawers + 1);
  // Another's asked for, then back on it before the answer: the last click counts
  assert.deepEqual(await watchesAsked(async () => { await watchUser(BEN); await watchUser(ANN); }), [BEN, ANN]);
  // A Stop takes the ask that is out with it: the share can be asked for again at once
  shareListeners["stopped-watching-screenshare"](SERVER, { reason: "requested" });
  assert.deepEqual(await watchesAsked(() => watchUser(ANN)), [ANN]);
  shareListeners["stopped-watching-screenshare"](SERVER, { reason: "requested" });
});

test("our share ended by the server or by itself: Switch source is a new share", () => {
  serverAddress.set(SERVER);
  voice.set({ server: SERVER, channelId: 5 });
  watchingUserId.set(null);
  const ends: [string, () => void, unknown][] = [
    ["its source closed", () => shareAppListeners["screenshare-source-ended"]({ payload: null } as never), undefined],
    ["refused", () => shareListeners["screenshare-error"](SERVER, { reason: "sharing is off here" }), { tell: false }],
    // The relay dropped our last stop and still holds that share: told again, or no start works
    ["held", () => shareListeners["screenshare-error"](SERVER, { reason: "already screen sharing" }), { tell: true }],
  ];
  for (const [what, end, args] of ends) {
    isSharingScreen.set(true);
    pickerSwitchMode.set(true);
    end();
    assert.equal(get(isSharingScreen), false, what);
    assert.equal(get(pickerSwitchMode), false, what);
    const [cmd, sent] = invoked().filter(([c]) => c === "stop_screen_share").at(-1)!;
    assert.equal(cmd, "stop_screen_share");
    assert.deepEqual(sent, args, what);
  }
});

test("a watch refused by a relay before protocol 25 leaves our own share alone", async () => {
  serverAddress.set(SERVER);
  voice.set({ server: SERVER, channelId: 5 });
  watchingUserId.set(null);
  isSharingScreen.set(true);
  await watchUser(BEN);
  const before = invoked().length;
  shareListeners["screenshare-error"](SERVER, { reason: "user is not screen sharing" });
  assert.equal(get(isSharingScreen), true);
  assert.equal(invoked().length, before, "nothing stopped");
  // The ask was answered: it can be made again
  assert.deepEqual(await watchesAsked(() => watchUser(BEN)), [BEN]);
  shareListeners["watch-refused"](SERVER, { sharer_user_id: BEN, reason: "over" });
  isSharingScreen.set(false);
});
