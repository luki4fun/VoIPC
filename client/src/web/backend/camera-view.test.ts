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
(globalThis as any).__sinks = { opened: [] as string[], closed: 0, waiting: true };
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({ newCameraAssembler: () => ({}) });", shortCircuit: true };
    }
    if (url.endsWith("/web/backend/video-feed.ts")) {
      return {
        format: "module",
        source: "export class VideoFeed { constructor() {} push(_k, _c, b) { return { is_keyframe: b[0] === 0x17 }; } close() {} }",
        shortCircuit: true,
      };
    }
    if (url.endsWith("/lib/video-sink.ts")) {
      return {
        format: "module",
        source: `
          export const probeCodec = async (codec) => "dec-" + codec;
          export class VideoSink {
            constructor(_host, codec) { globalThis.__sinks.opened.push(codec); }
            get waitingForKey() { return globalThis.__sinks.waiting; }
            setCanvas() {} push() {} lost() {}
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
const sinks = (globalThis as any).__sinks as { opened: string[]; closed: number; waiting: boolean };

const ALICE = 7;

/** A view on a connection that carries the call; what it sent the relay. */
function view() {
  const sent: any[] = [];
  const s = {
    userId: 1,
    channelId: 5,
    ended: false,
    carriesVoice: () => true,
    sendControl: (m: unknown) => void sent.push(m),
    emit: () => {},
    mediaKeys: { hasChannel: () => true },
    camera: { onStarted() {}, onStoppedByRelay() {} },
  };
  const v = new CameraView(s as any);
  const watches = () => sent.filter((m) => m.WatchCameras).map((m) => m.WatchCameras.user_ids);
  const keyAsks = () => sent.filter((m) => m.RequestCameraKeyframe).length;
  return { v, sent, watches, keyAsks };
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
