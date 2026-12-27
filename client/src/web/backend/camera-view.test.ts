// The cameras we watch (camera-view.ts), what it tells the relay and asks of a camera (cam-a
// review): the watched set told again when a camera stops and comes back, and never faster than
// the relay's WatchCameras budget (F6); no keyframe asked at a tile's start, where a first viewer's
// camera starts on one (F8); a camera started again in another codec gets a decoder for it (F9).
// The decoder, the assembler and the canvas are stand-ins: the tiles' pictures are the camera
// lane's (test-web.sh CAMERA=1).

import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

await import("../../lib/stores/node-stores.mjs");
/** The codecs the stand-in decoder was opened for, in order, and how many tiles closed. */
(globalThis as any).__sinks = { opened: [] as string[], closed: 0, waiting: true, fed: [] as Uint8Array[], refuse: false, most: [] as number[], pushed: 0, lost: 0 };
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({ newCameraAssembler: () => ({}) });", shortCircuit: true };
    }
    if (url.endsWith("/web/backend/video-feed.ts")) {
      return {
        format: "module",
        // Records what reached the feed; refuses to open while `__sinks.refuse` (a forged fragment)
        source: "export class VideoFeed { constructor(_a, whole) { globalThis.__sinks.whole = whole; } push(_k, _c, b) { if (globalThis.__sinks.refuse) throw new Error('no'); globalThis.__sinks.fed.push(b); return { is_keyframe: b[0] === 0x17 }; } close() {} }",
        shortCircuit: true,
      };
    }
    if (url.endsWith("/lib/video-sink.ts")) {
      return {
        format: "module",
        source: `
          export const probeCodec = async (codec) => "dec-" + codec;
          export class VideoSink {
            constructor(_host, codec, most) { globalThis.__sinks.opened.push(codec); globalThis.__sinks.most.push(most); }
            get waitingForKey() { return globalThis.__sinks.waiting; }
            setCanvas() {}
            push() { globalThis.__sinks.pushed++; }
            lost() { globalThis.__sinks.lost++; }
            close() { globalThis.__sinks.closed++; }
          }`,
        shortCircuit: true,
      };
    }
    // Transform, not strip: its tiles take their view as a parameter property
    if (url.endsWith("/web/backend/camera-view.ts")) {
      const source = stripTypeScriptTypes(readFileSync(fileURLToPath(url), "utf8"), { mode: "transform" });
      return { format: "module", source, shortCircuit: true };
    }
    return next(url, context);
  },
});
const { CameraView } = await import("./camera-view.ts");
const { CAMERA_VIEW_PIXELS_MAX } = await import("../../lib/camera-rules.ts");
const sinks = (globalThis as any).__sinks as { opened: string[]; closed: number; waiting: boolean; fed: Uint8Array[]; refuse: boolean };

const ALICE = 7;

/** A view on a connection that carries the call; what it sent the relay. */
function view(told: () => boolean = () => false) {
  const sent: any[] = [];
  const stalls: [number, boolean][] = [];
  const s = {
    userId: 1,
    channelId: 5,
    ended: false,
    carriesVoice: () => true,
    sendControl: (m: unknown) => void sent.push(m),
    emit: (event: string, data: any) => void (event === "camera-stalled" && stalls.push([data.user_id, data.stalled])),
    mediaKeys: { hasChannel: () => true },
    // Every fragment here opens: nothing is told unreadable (key-health.ts has its own tests)
    keyHealth: { failed: () => {}, opened: () => {}, isTold: told },
    camera: { onStarted() {}, onStoppedByRelay() {} },
  };
  const v = new CameraView(s as any);
  const watches = () => sent.filter((m) => m.WatchCameras).map((m) => m.WatchCameras.user_ids);
  const keyAsks = () => sent.filter((m) => m.RequestCameraKeyframe).length;
  return { v, sent, stalls, watches, keyAsks };
}

/** The page's clocks, stood in for: its timers and `performance.now`. */
let clock = 1_000_000;
let timers: typeof mock.timers;
function clocks(t: { mock: typeof mock }) {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  t.mock.method(performance, "now", () => clock);
  timers = t.mock.timers;
}

/** `ms` later, with the settle timer and the decoder probe run. */
async function settle(ms = 300) {
  for (let left = ms; left > 0; left -= 10) {
    clock += 10;
    timers.tick(10);
  }
  for (let i = 0; i < 5; i++) await new Promise<void>((r) => queueMicrotask(r));
}

test("a camera that stops and comes back within the settle is told again (F6)", async (t) => {
  clocks(t);
  const { v, watches } = view();
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.deepEqual(watches(), [[ALICE]]);
  // The relay drops the watch at the stop; the page asks again when it comes back
  v.handleCameraStopped({ user_id: ALICE });
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.deepEqual(watches(), [[ALICE], [ALICE]], "told again: the relay forgot it at the stop");
  v.close();
});

test("the watched set is told at most four times a second, the relay's budget (F6)", async (t) => {
  clocks(t);
  const { v, watches } = view();
  for (const id of [11, 12, 13, 14, 15, 16, 17, 18]) {
    v.handleCameraStarted({ user_id: id, codec: "H264", width: 640, height: 360 });
  }
  // Tiles scrolling on and off screen every 50 ms for two seconds
  for (let i = 0; i < 40; i++) {
    v.watch([11 + (i % 8)]);
    await settle(50);
  }
  await settle();
  const sends = watches().length;
  assert.ok(sends >= 6 && sends <= 9, `${sends} WatchCameras over 2.3 s, never past 4/s`);
  v.close();
});

test("a tile asks no keyframe at its start; a delta while it waits for one does (F8)", async (t) => {
  clocks(t);
  const { v, keyAsks } = view();
  sinks.waiting = true;
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(keyAsks(), 0, "a first viewer's camera starts on a key: none asked");
  // The first viewer's key comes
  const packet = (type: number) => new Uint8Array([type, 0, 0, 0, ALICE, 0, 0, 0, 1]);
  v.onPacket(packet(0x17));
  assert.equal(keyAsks(), 0);
  // A camera already running: its first delta asks
  v.onPacket(packet(0x16));
  assert.equal(keyAsks(), 1);
  // ... and again while none came, at most one a second
  await settle(2000);
  assert.ok(keyAsks() >= 2 && keyAsks() <= 3, `${keyAsks()} asks in 2 s`);
  v.close();
});

// ivy, 2026-12-22: a viewer without the room's keys watched a camera. Its tile got no picture, so
// it asked the camera for a keyframe every second for the whole call, and that camera sent a
// keyframe a second to everyone who could see it. A tile whose frames do not open asks none.
test("a tile whose frames do not open asks its camera for no keyframe", async (t) => {
  clocks(t);
  let sealed = true;
  const { v, keyAsks } = view(() => sealed);
  sinks.waiting = true;
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  const packet = (type: number) => new Uint8Array([type, 0, 0, 0, ALICE, 0, 0, 0, 1]);
  v.onPacket(packet(0x16));
  await settle(3000);
  assert.equal(keyAsks(), 0, "nothing asked while its frames do not open");
  // They open again: the tile asks as any tile waiting for its keyframe
  sealed = false;
  await settle(2000);
  assert.ok(keyAsks() >= 1, `${keyAsks()} asks once they open`);
  v.close();
});

test("a camera started again in another codec gets a decoder for that codec (F9)", async (t) => {
  clocks(t);
  const { v } = view();
  sinks.opened.length = 0;
  const closedBefore = sinks.closed;
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.deepEqual(sinks.opened, ["dec-H264"]);
  // The same codec again (a new size while on): the tile stays
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 480, height: 270 });
  await settle();
  assert.deepEqual(sinks.opened, ["dec-H264"]);
  v.handleCameraStarted({ user_id: ALICE, codec: "Vp9", width: 640, height: 360 });
  await settle();
  assert.deepEqual(sinks.opened, ["dec-H264", "dec-Vp9"], "a new decoder for the new codec");
  assert.equal(sinks.closed, closedBefore + 1, "the old tile closed");
  v.close();
});

// The replay floor (cam-e2e-review E2): the view keeps the highest frame id it handed a tile, per
// sender and stream, and a tile made later drops what it already showed.

/** A sealed camera fragment of ALICE's `stream`, one fragment per frame (header as video.rs). */
function sealed(stream: number, frameId: number, key: boolean): Uint8Array {
  const b = new Uint8Array(21 + 8);
  const v = new DataView(b.buffer);
  b[0] = key ? 0x17 : 0x16;
  v.setUint32(1, ALICE);
  v.setUint32(5, frameId);
  b[9] = 0;
  b[10] = 1;
  v.setUint32(17, stream);
  return b;
}
/** Hands ALICE's tile the frames `from..=to` of `stream`, the first a keyframe; how many reached it. */
function hand(v: { onPacket(b: Uint8Array): void }, stream: number, from: number, to: number): number {
  const before = sinks.fed.length;
  for (let id = from; id <= to; id++) v.onPacket(sealed(stream, id, id === from));
  return sinks.fed.length - before;
}
const STREAM = 0x5eed0001;

test("a run this view showed is dropped by a tile made after it; the live frames show (E2)", async (t) => {
  clocks(t);
  const { v } = view();
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(hand(v, STREAM, 1, 10), 10);
  // Scrolled away and back: a new tile
  v.watch([]);
  await settle();
  v.watch([ALICE]);
  await settle();
  assert.equal(hand(v, STREAM, 1, 10), 0, "a replay of what was shown");
  assert.equal(hand(v, STREAM, 5, 10), 0);
  // The camera went on while no tile watched; back on screen, its live frames show
  assert.equal(hand(v, STREAM, 31, 40), 10);
  v.close();
});

test("a restarted sender under its new stream shows; a fragment that did not open raises no floor (E2)", async (t) => {
  clocks(t);
  const { v } = view();
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(hand(v, STREAM, 1, 500), 500);
  // A forged fragment far ahead: it does not open, so it moves no floor
  sinks.refuse = true;
  hand(v, STREAM + 7, 1_000_000, 1_000_000);
  sinks.refuse = false;
  // Its app restarted: a new ring, a new random stream id, ids from 0; the relay says stop, then
  // start (seconds apart: the tile closes, and a new one is made)
  v.handleCameraStopped({ user_id: ALICE });
  await settle();
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(hand(v, STREAM + 1, 0, 9), 10, "never held under the old stream's floor");
  assert.equal(hand(v, STREAM + 7, 10, 12), 3, "the forged fragment's stream has no floor");
  assert.equal(hand(v, STREAM, 1, 500), 0, "the old stream's run stays dropped");
  v.close();
});

test("a room left forgets what it showed (E2)", async (t) => {
  clocks(t);
  const { v } = view();
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(hand(v, STREAM, 1, 10), 10);
  v.forget();
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(hand(v, STREAM, 1, 10), 10, "a new room starts with no floor");
  v.close();
});

test("a camera whose frames stop is said to have, once, until one comes or its tile goes (WEB-8)", async (t) => {
  clocks(t);
  const { v, stalls } = view();
  const frame = () => (globalThis as any).__sinks.whole({ gap_before: false, is_keyframe: false, frame: new Uint8Array(1), timestamp: 1 });
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  frame();
  await settle(2_500);
  frame();
  await settle(2_500);
  assert.deepEqual(stalls, [], "a slow one is not a stalled one");
  await settle(3_000);
  assert.deepEqual(stalls, [[ALICE, true]]);
  frame();
  assert.deepEqual(stalls, [[ALICE, true], [ALICE, false]], "at once with the next frame");
  await settle(5_000);
  // Off screen: nobody watches it, so its silence says nothing
  v.watch([]);
  await settle();
  assert.deepEqual(stalls.slice(2), [[ALICE, true], [ALICE, false]]);
  await settle(5_000);
  assert.equal(stalls.length, 4);
  v.close();
});

test("a camera is held to a camera's rate and size, not a share's", async (t) => {
  clocks(t);
  const counts = (globalThis as any).__sinks as { most: number[]; pushed: number; lost: number };
  const { v, sent } = view();
  const frame = () => (globalThis as any).__sinks.whole({ gap_before: false, is_keyframe: false, frame: new Uint8Array(1), timestamp: 1 });
  v.watch([ALICE]);
  v.handleCameraStarted({ user_id: ALICE, codec: "H264", width: 640, height: 360 });
  await settle();
  assert.equal(counts.most.at(-1), CAMERA_VIEW_PIXELS_MAX);
  counts.pushed = counts.lost = 0;
  // 30 a second for ten seconds all go to its decoder
  for (let i = 0; i < 100; i++) {
    for (let k = 0; k < 3; k++) frame();
    await settle(100);
  }
  assert.deepEqual([counts.pushed, counts.lost], [300, 0]);
  // 500 at once: one burst's worth, the rest lost, and told to the camera as lost
  for (let i = 0; i < 500; i++) frame();
  assert.deepEqual([counts.pushed - 300, counts.lost], [45, 455]);
  await settle(2_100);
  const told = sent.filter((m) => m.CameraLossReport).map((m) => m.CameraLossReport.frames_dropped);
  assert.deepEqual(told, [455]);
  v.close();
});
