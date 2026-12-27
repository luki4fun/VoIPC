// The apps' WebView decoder of a watched share (1.17 row 2.6): the page probes its decoders only
// where the app says its host's WebView decodes well and safely (a WebKitGTK that renders without
// DMA-BUF, as the desktop app runs it, loses the whole page to the probe), and the share's pop-out
// takes the share over from the main window, which then starts no pull of its own and says why
// when the pop-out's pull ends the share as too large. The picture waits for its sound by where
// the app's mixer says it stands, placed on the page's clock by the two clocks as they stand now.
// A new watch's pull starts its stats without the last watch's picture size. A watch that ends on
// the page alone ends its pull.

import { mock, test } from "node:test";
import assert from "node:assert/strict";

/** Every codec string the page asked about, and every frame pull it made. */
const probed: string[] = [];
const pulled: string[] = [];

class StandInDecoder {
  static async isConfigSupported(c: { codec: string }): Promise<{ supported: boolean }> {
    probed.push(c.codec);
    return { supported: c.codec === "vp8" };
  }
  state = "configured";
  decodeQueueSize = 0;
  configure(): void {}
  decode(): void {}
  reset(): void {}
  close(): void {
    this.state = "closed";
  }
}
Object.assign(globalThis, {
  VideoDecoder: StandInDecoder,
  fetch: async (url: string) => {
    pulled.push(url);
    await settle();
    return { status, arrayBuffer: async () => new ArrayBuffer(0) };
  },
});

/** What a pull is answered: 410 (over) at once, or the app's 204 while it waits for a frame. */
let status = 410;
const answers = new Map<string, unknown>();
Object.assign(globalThis, { __answer: (command: string) => answers.get(command) });
const { emitted, invoked } = await import("./stores/node-stores.mjs");
const { offerWebViewDecoding, soundOnPage, startPull, stopPull, takeShareView, tellMainWindowTooLarge } =
  await import("./native-view.ts");
const { frameCame, setViewResolution } = await import("./view-timing.ts");
const { poppedOut, resetScreenShareState, watchingUserId } = await import("./stores/screenshare.ts");
const { voice } = await import("./stores/channels.ts");
const { shareAppListeners, shareListeners } = await import("./events/share.ts");
const { notifications, removeNotification } = await import("./stores/notifications.ts");
const { get } = await import("svelte/store");

const settle = () => new Promise((r) => setTimeout(r, 0));
const calls = (command: string) => invoked().filter(([c]: [string]) => c === command);
const events = { first: () => {}, tooLarge: () => {} };

test("a host the app says no to never probes a decoder and offers none", async () => {
  answers.set("view_decoder_wanted", false);
  await offerWebViewDecoding();
  assert.deepEqual(probed, [], "no decoder made, not even asked about");
  assert.equal(calls("set_view_decoder").length, 0);
});

test("a host the app says yes to offers what its WebView decodes", async () => {
  answers.set("view_decoder_wanted", true);
  await offerWebViewDecoding();
  assert.ok(probed.includes("vp8"));
  assert.deepEqual(
    calls("set_view_decoder").map(([, a]: [string, { codecs: string[] }]) => a.codecs),
    [["Vp8"]],
  );
});

test("the pop-out pulls the share under the generation the app handed it, or nothing", async () => {
  answers.set("take_share_view", null);
  assert.equal(await takeShareView(events), false, "the native decoder's pictures come instead");
  await settle();
  assert.deepEqual(pulled, []);
  answers.set("take_share_view", { sharer_user_id: 4, codec: "Vp8", gen: 12, same_clock: false });
  assert.equal(await takeShareView(events), true);
  for (let i = 0; i < 5 && pulled.length === 0; i++) await settle();
  assert.deepEqual(pulled, ["next?gen=12&key=1"], "its own generation, waiting for a key");
  assert.equal(calls("view_fallback").length, 0);
});

test("while the share is popped out the main window starts no pull of its own", async () => {
  voice.set({ server: "relay.example:9987", channelId: 5 });
  pulled.length = 0;
  poppedOut.set(true);
  shareListeners["watching-screenshare"]("relay.example:9987", {
    sharer_user_id: 4,
    codec: "Vp8",
    view: "webview",
    gen: 13,
  });
  for (let i = 0; i < 5; i++) await settle();
  assert.deepEqual(pulled, [], "the pop-out takes it over itself");
  // Back in the main window, it pulls
  poppedOut.set(false);
  shareListeners["watching-screenshare"]("relay.example:9987", {
    sharer_user_id: 4,
    codec: "Vp8",
    view: "webview",
    gen: 14,
  });
  for (let i = 0; i < 5 && pulled.length === 0; i++) await settle();
  assert.deepEqual(pulled, ["next?gen=14&key=1"]);
});

// The app answers 410 only once it hears of the end, and a room move, a leave, a kick and a lost
// connection end the watch on the page alone: its pull went on for the rest of the run, four
// asks a second and a decoder held open.
for (const [how, ends] of [
  ["a room move, a leave or a lost connection", () => resetScreenShareState()],
  ["the app ending the watch", () => shareListeners["screen-share-force-stopped"]("relay.example:9987")],
] as const) {
  test(`${how} ends the pull of the share it no longer watches`, async () => {
    status = 204;
    try {
      voice.set({ server: "relay.example:9987", channelId: 5 });
      shareListeners["watching-screenshare"]("relay.example:9987", {
        sharer_user_id: 4,
        codec: "Vp8",
        view: "webview",
        gen: 20,
      });
      pulled.length = 0;
      for (let i = 0; i < 20 && pulled.length < 2; i++) await settle();
      assert.ok(pulled.length >= 2, "it pulls while watched");
      ends();
      await settle();
      const at = pulled.length;
      for (let i = 0; i < 20; i++) await settle();
      assert.equal(pulled.length, at, "nothing is asked for any more");
    } finally {
      stopPull();
      status = 410;
    }
  });
}

// The pop-out's pull ended a share too large to show without a word: the end the relay names is
// one the viewer asked for, which says nothing (1.17 review F2)
test("a share too large for the pop-out ends with the main window's words", () => {
  poppedOut.set(true);
  watchingUserId.set(4);
  const before = invoked().length;
  // In the pop-out: its pull's `tooLarge`
  tellMainWindowTooLarge();
  const told = emitted().filter(([target]: [string]) => target === "main");
  assert.equal(told.length, 1, "the main window is told");
  // In the main window: what its table does with it
  const [, event, payload] = told[0];
  (shareAppListeners as Record<string, (e: { payload: unknown }) => void>)[event]({ payload });
  const line = get(notifications).find(
    (n: { message: string }) => n.message === "Screen share ended: its picture is larger than VoIPC shows",
  );
  assert.ok(line, "the same words as a share too large for the main window");
  assert.equal(get(watchingUserId), null);
  assert.equal(
    invoked()
      .slice(before)
      .filter(([c]: [string]) => c === "stop_watching_screen_share").length,
    1,
  );
  removeNotification(line.id);
  poppedOut.set(false);
});

// The picture is held to where the app's mixer plays the share's sound, which the app says on the
// wall clock: mapped through `performance.timeOrigin`, a page that lived for days (the Windows
// main window in the tray) put every clock adjustment since its load on the hold, up to 120 ms
// of picture behind its sound, or no hold at all (1.17 review F6)
test("the share's sound is placed on the page's clock by the two clocks as they stand now", () => {
  // A day into the page's life, the wall clock 400 ms ahead of where its load says it should be
  const pageNow = 86_400_000;
  const wallNow = performance.timeOrigin + pageNow + 400;
  mock.timers.enable({ apis: ["Date"], now: wallNow });
  mock.method(performance, "now", () => pageNow);
  try {
    // Frames stamped 5 000 leave the app's mix 80 ms from now
    const offset = soundOnPage(wallNow + 80 - 5_000);
    assert.equal(offset === null ? null : 5_000 + offset, pageNow + 80, "heard 80 ms from now on this page");
    assert.equal(soundOnPage(null), null, "no sound heard lately");
  } finally {
    mock.timers.reset();
    mock.restoreAll();
  }
});

// A switch from one share to another the WebView also decodes is no change of path: the next
// share's reports carried the last one's picture size into its stats until it drew (Android since
// 1.13, Windows with row 2.6)
test("a new watch's pull starts its stats without the last watch's picture size", async () => {
  mock.timers.enable({ apis: ["setInterval"] });
  const before = invoked().length;
  // Share A, drawn at 1080p
  for (let seq = 3000; seq < 3025; seq++) frameCame(seq, Date.now(), "decoder");
  setViewResolution((1920 << 16) | 1080);
  mock.timers.tick(2000);
  // Share B's pull, and its first frames, before it drew any
  startPull(15, "vp8", events);
  for (let seq = 3100; seq < 3125; seq++) frameCame(seq, Date.now(), "decoder");
  mock.timers.tick(2000);
  const sizes = invoked()
    .slice(before)
    .filter(([command]: [string]) => command === "report_view_timing")
    .map(([, a]: [string, { report: { resolution: number } }]) => a.report.resolution);
  assert.deepEqual(sizes, [(1920 << 16) | 1080, 0]);
  stopPull();
  // Nothing comes for a whole report: the reports stop under the mock that started them
  mock.timers.tick(2000);
  mock.timers.reset();
  await settle();
});
