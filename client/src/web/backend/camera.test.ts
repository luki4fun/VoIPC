// Our camera (camera.ts) on the paths that close its device without a click on "off" (cam-a
// review F4; camera brief rules 1 and 3): a refusal, the relay ending it, the connection ending,
// and a reconnect, whose new connection's camera is off until the preview and "Turn on". The
// device is a stand-in whose tracks count their stops; the session a stub that writes down what
// it was asked to send and emit. Leaving voice and turning it off are the camera lane's
// (test-web.sh CAMERA=1), as is switching channel.

import { test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    // The call's module holds the media engines, which a camera needs only for its bridge
    if (url.endsWith("/web/backend/call.ts")) {
      return { format: "module", source: "export const voiceSession = () => null;", shortCircuit: true };
    }
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({});", shortCircuit: true };
    }
    return next(url, context);
  },
});
const { Camera } = await import("./camera.ts");
const { cameraTop } = await import("../../lib/camera-rules.ts");

(globalThis as any).VideoEncoder ??= class {};

/** A camera device: one video track whose `stop()` ends it. */
function device(deviceId = "front", size = { width: 640, height: 360 }) {
  const track = {
    readyState: "live",
    contentHint: "",
    stops: 0,
    stop() {
      this.readyState = "ended";
      this.stops++;
    },
    addEventListener() {},
    getSettings: () => ({ ...size, deviceId }),
  };
  const stream = { getVideoTracks: () => [track], getTracks: () => [track] };
  return { track, stream };
}

/** A session in a voice room whose browser opens `devices` in turn; what it sent and emitted. */
function inRoom() {
  const opened: ReturnType<typeof device>[] = [];
  Object.defineProperty(navigator, "mediaDevices", {
    value: {
      getUserMedia: async (c: any) => {
        // As large as it is asked for
        const d = device(c.video.deviceId?.exact, { width: c.video.width.ideal, height: c.video.height.ideal });
        opened.push(d);
        return d.stream;
      },
    },
    configurable: true,
  });
  const sent: unknown[] = [];
  const emitted: [string, any][] = [];
  const s = {
    channelId: 5,
    ended: false,
    carriesVoice: () => true,
    sendControl: (m: unknown) => void sent.push(m),
    emit: (ev: string, p: unknown) => void emitted.push([ev, p]),
  };
  const camera = new Camera(s as any);
  // The encoder probe is the browser's: a stand-in answer
  (camera as any).codec = { codec: "H264", webCodec: "avc1.42E01F" };
  return { camera, opened, sent, emitted, s };
}

/** A camera turned on: the preview first, then "Turn on". */
async function turnedOn() {
  const room = inRoom();
  await room.camera.openPreview(null);
  await room.camera.turnOn();
  assert.deepEqual(room.sent.map((m) => Object.keys(m as object)[0]), ["StartCamera"]);
  assert.ok(room.camera.state.on && room.camera.state.preview);
  return room;
}

test("the camera opens and goes out at the quality picked, and changes it while on", async () => {
  const { camera, sent } = inRoom();
  await camera.openPreview(null, null, cameraTop(720));
  await camera.turnOn();
  const { codec, ...started } = (sent[0] as any).StartCamera;
  assert.deepEqual(started, { width: 1280, height: 720, same_clock: false });
  assert.equal(camera.state.level, 0);
  await camera.openPreview(null, null, cameraTop(360));
  assert.equal(camera.previewStream?.getVideoTracks()[0].getSettings().height, 360);
  assert.equal(camera.state.level, 2, "it encodes at the new quality from here on");
  assert.ok(camera.state.on);
});

test("the camera that is on closes before it opens again at another quality, and goes on at the old one if it does not", async () => {
  const { camera, opened } = inRoom();
  await camera.openPreview(null, null, cameraTop(360));
  await camera.turnOn();
  const real = navigator.mediaDevices.getUserMedia;
  let refuse = 0;
  (navigator.mediaDevices as any).getUserMedia = async (c: any) => {
    // Chrome: a second stream of a camera that is open has the first one's size
    const live = opened.find((d) => d.track.readyState === "live");
    if (live) return device("front", live.track.getSettings()).stream;
    if (c.video.height.ideal === refuse) throw Object.assign(new Error("Could not start video source"), { name: "NotReadableError" });
    return real(c);
  };
  const height = () => camera.previewStream?.getVideoTracks()[0].getSettings().height;
  for (const [id, quality] of [[null, 720], ["front", 540]] as const) {
    await camera.openPreview(id, null, cameraTop(quality));
    assert.equal(height(), quality);
  }
  refuse = 720;
  await assert.rejects(camera.openPreview(null, null, cameraTop(720)), /Could not start/);
  assert.equal(height(), 540);
  assert.equal(camera.state.level, 1, "encoded as the picture it has");
  assert.ok(camera.state.on);
});

test("a refusal closes the device and says why, and tells the relay nothing back", async () => {
  const room = await turnedOn();
  room.camera.onRefused("Cameras are off in this channel.");
  assert.equal(room.opened[0].track.stops, 1, "the device is closed");
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.ok(!room.camera.state.on && !room.camera.state.preview);
  assert.deepEqual(room.sent.length, 1, "no StopCamera for what the relay ended");
  const refused = room.emitted.find(([ev]) => ev === "camera-refused");
  assert.deepEqual(refused?.[1], { reason: "Cameras are off in this channel.", no_cameras: false });
  // A refusal while only the preview is open (a 1.16 relay's) closes its device too
  const early = inRoom();
  await early.camera.openPreview(null);
  early.camera.onRefused("This server does not carry cameras yet.");
  assert.equal(early.opened[0].track.readyState, "ended");
  assert.equal(early.emitted.find(([ev]) => ev === "camera-refused")?.[1].no_cameras, true);
});

test("the relay's end of our camera closes the device and is not told back", async () => {
  const room = await turnedOn();
  room.camera.onStoppedByRelay();
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.ok(!room.camera.state.on);
  assert.equal(room.sent.length, 1, "no StopCamera");
});

test("the connection's end closes the device (Session.end: stop without telling)", async () => {
  const room = await turnedOn();
  room.camera.stop(false);
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.equal(room.sent.length, 1, "nothing sent on a connection that is going");
  // Turned off by a click, the room is told
  const clicked = await turnedOn();
  clicked.camera.stop();
  assert.equal(clicked.opened[0].track.readyState, "ended");
  assert.deepEqual(clicked.sent.at(-1), "StopCamera");
});

test("a reconnect's camera is off: nothing opens or goes out until the preview and Turn on (rule 1)", async () => {
  const before = await turnedOn();
  before.camera.stop(false);
  // The new connection's session has a camera of its own, new
  const after = inRoom();
  assert.deepEqual(
    { on: after.camera.state.on, preview: after.camera.state.preview },
    { on: false, preview: false },
  );
  await assert.rejects(after.camera.turnOn(), /preview first/);
  assert.equal(after.opened.length, 0, "no device opened");
  assert.equal(after.sent.length, 0, "no StartCamera");
  await after.camera.openPreview(null);
  assert.equal(after.sent.length, 0, "the preview alone tells nobody");
  await after.camera.turnOn();
  assert.deepEqual(after.sent.map((m) => Object.keys(m as object)[0]), ["StartCamera"]);
});

test("a device that opened after the camera was closed meanwhile is closed at once", async () => {
  const room = inRoom();
  const opening = room.camera.openPreview(null);
  room.camera.stop();
  await assert.rejects(opening, /closed meanwhile/);
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.ok(!room.camera.state.preview);
});

test("closing the preview closes a device not turned on, and leaves a camera on as it is", async () => {
  // The desktop app's `close_preview` rule, the same command on both backends (cam-b review F6)
  const preview = inRoom();
  await preview.camera.openPreview(null);
  preview.camera.closePreview();
  assert.equal(preview.opened[0].track.readyState, "ended");
  assert.ok(!preview.camera.state.preview);
  assert.equal(preview.sent.length, 0, "a preview was never told");
  const on = await turnedOn();
  on.camera.closePreview();
  assert.equal(on.opened[0].track.readyState, "live", "a camera on stays on");
  assert.ok(on.camera.state.on);
  assert.equal(on.sent.length, 1, "no StopCamera");
});

/** A room on a phone that opens one camera at a time: a second one while the first is open is
 *  refused, as Android's browsers do. `broken`: the devices no open gets at all. */
async function onOnePhone(broken: string[] = [], refusal = "NotReadableError") {
  const room = await turnedOn();
  const asked: string[] = [];
  const real = navigator.mediaDevices.getUserMedia;
  (navigator.mediaDevices as any).getUserMedia = async (c: any) => {
    const id = c.video.deviceId.exact;
    asked.push(id);
    if (broken.includes(id) || room.opened.some((d) => d.track.readyState === "live")) {
      throw Object.assign(new Error("Could not start video source"), { name: refusal });
    }
    return real(c);
  };
  // The encoder is the browser's: what counts here is which device it was started on
  const encodes: unknown[] = [];
  const camera = room.camera as any;
  camera.startEncoding = () => void (encodes.push(camera.stream), (camera.encoding = camera.stream !== null));
  camera.stopEncoding = () => void (camera.encoding = false);
  room.camera.onViewerCount(1);
  return { ...room, asked, encodes };
}

test("a phone that opens one camera at a time switches: the old one closes, then the new one opens", async () => {
  const room = await onOnePhone();
  await room.camera.openPreview("back");
  assert.deepEqual(room.asked, ["back", "back"]);
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.equal(room.opened[1].track.readyState, "live");
  assert.ok(room.camera.state.on && room.camera.state.preview);
  assert.equal(room.encodes.at(-1), room.opened[1].stream, "its viewers get the new device's picture");
  assert.equal(room.sent.length, 1, "the room heard nothing of it");
});

test("a switch to a camera another app holds goes back to the one that was on, and says so", async () => {
  const room = await onOnePhone(["back"]);
  await assert.rejects(room.camera.openPreview("back"), /Could not start video source/);
  assert.deepEqual(room.asked, ["back", "back", "front"]);
  assert.equal(room.opened[1].track.readyState, "live");
  assert.ok(room.camera.state.on && room.camera.state.preview);
  assert.equal(room.encodes.at(-1), room.opened[1].stream, "its viewers see it go on");
  assert.equal(room.sent.length, 1, "the room heard nothing of it");
});

test("a second pick that fails while the first still opens leaves no camera on without a device", async () => {
  const room = await onOnePhone(["gone"]);
  const real = navigator.mediaDevices.getUserMedia;
  let land = () => {};
  const held = new Promise<void>((r) => (land = r));
  let tries = 0;
  (navigator.mediaDevices as any).getUserMedia = async (c: any) => {
    // The first pick's second try takes its time
    if (c.video.deviceId.exact === "back" && ++tries === 2) await held;
    return real(c);
  };
  const first = room.camera.openPreview("back");
  await new Promise((r) => setImmediate(r));
  await assert.rejects(room.camera.openPreview("gone"));
  land();
  await assert.rejects(first, /closed meanwhile/);
  assert.ok(room.opened.every((d) => d.track.readyState === "ended"));
  assert.ok(!room.camera.state.on);
  assert.deepEqual(room.sent.at(-1), "StopCamera");
});

test("a switch after which no camera opens at all ends the camera, and the room is told", async () => {
  const room = await onOnePhone(["back", "front"]);
  await assert.rejects(room.camera.openPreview("back"), /Could not start video source/);
  assert.equal(room.opened[0].track.readyState, "ended");
  assert.ok(!room.camera.state.on && !room.camera.state.preview);
  assert.deepEqual(room.sent.at(-1), "StopCamera");
});

test("a switch the person refused, or to a camera that is gone, keeps the one that is on", async () => {
  for (const [refusal, words] of [["NotAllowedError", /Could not start/], ["OverconstrainedError", /not there any more/]] as const) {
    const room = await onOnePhone([], refusal);
    await assert.rejects(room.camera.openPreview("back"), words);
    assert.deepEqual(room.asked, ["back"], "asked once");
    assert.equal(room.opened[0].track.readyState, "live");
    assert.ok(room.camera.state.on);
  }
});

test("a camera closed while a switch tries again stays closed", async () => {
  const room = await onOnePhone();
  const switching = room.camera.openPreview("back");
  room.camera.stop();
  await assert.rejects(switching);
  assert.ok(room.opened.every((d) => d.track.readyState === "ended"));
  assert.ok(!room.camera.state.on);
});
