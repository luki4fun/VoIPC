// The camera button (stores/camera.ts), as Discord's: one click opens the camera this device
// picked and turns it on; a picked camera that is gone gives way to the system's choice without
// forgetting the pick; a refusal is a toast and the device closes; a click while it opens cancels;
// a pick in the device menu switches a camera that is on; a move to another room drops an open
// in flight without a word.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";

// This device's choice is kept in localStorage, which Node has not
const kept = new Map<string, string>();
(globalThis as { localStorage?: unknown }).localStorage = {
  getItem: (k: string) => kept.get(k) ?? null,
  setItem: (k: string, v: string) => void kept.set(k, v),
  removeItem: (k: string) => void kept.delete(k),
};

const { invoked } = await import("./node-stores.mjs");
const { voice } = await import("./channels.ts");
const { notifications } = await import("./notifications.ts");
const camera = await import("./camera.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");
const { get } = await import("svelte/store");
const { CAMERA_GONE } = await import("../camera-stage-rules.ts");

const SERVER = "relay.example:9987";
const GONE = CAMERA_GONE;
const LOCKED = "Camera access is off in your system's privacy settings (Settings › Privacy › Camera).";

type Answer = (command: string, args: Record<string, unknown>) => unknown;
const answer = (f: Answer | undefined) => ((globalThis as { __answer?: Answer }).__answer = f);

let from = 0;
/** The camera commands asked since the test began, with their device. */
const asked = () =>
  invoked()
    .slice(from)
    .filter(([c]: [string]) => /camera/.test(c) && c !== "camera_support")
    .map(([c, a]: [string, { deviceId?: string | null } | undefined]) =>
      a && "deviceId" in a ? `${c}(${a.deviceId})` : c,
    );
const toasts = () => get(notifications).map((n) => n.message);

/** An answer that waits until it is let go. */
function held() {
  let release!: () => void;
  const done = new Promise<void>((r) => (release = r));
  return { done, release };
}

beforeEach(() => {
  kept.clear();
  answer(undefined);
  notifications.set([]);
  camera.ownCameraOf.of(SERVER).set({ preview: false, on: false, viewers: 0, level: 0, paused: false, facing: null });
  voice.set({ server: SERVER, channelId: 5 });
  from = invoked().length;
});

test("one click opens the camera picked here and turns it on", async () => {
  kept.set("voipc.cameraDevice", "front");
  assert.equal(await camera.turnCameraOn(), true);
  assert.deepEqual(asked(), ["open_camera_preview(front)", "start_camera"]);
  assert.equal(get(camera.cameraOpening), false);
  assert.deepEqual(toasts(), []);
});

test("a picked camera that is gone gives way to the system's choice, and stays picked", async () => {
  kept.set("voipc.cameraDevice", "unplugged");
  answer((c, a) => {
    if (c === "open_camera_preview" && a.deviceId === "unplugged") throw GONE;
  });
  assert.equal(await camera.turnCameraOn(), true);
  assert.deepEqual(asked(), ["open_camera_preview(unplugged)", "open_camera_preview(null)", "start_camera"]);
  assert.equal(camera.rememberedCameraDevice(), "unplugged", "plugged in again, it is the one");
});

test("a refusal is said in a toast, nothing goes on, and the device closes", async () => {
  answer((c) => {
    if (c === "open_camera_preview") throw LOCKED;
  });
  assert.equal(await camera.turnCameraOn(), false);
  assert.deepEqual(asked(), ["open_camera_preview(null)", "close_camera_preview"]);
  assert.deepEqual(toasts(), [`Could not turn the camera on: ${LOCKED}`]);
  assert.equal(get(camera.cameraOpening), false);
});

test("a refusal is never retried as a gone camera", async () => {
  kept.set("voipc.cameraDevice", "front");
  answer((c) => {
    if (c === "open_camera_preview") throw LOCKED;
  });
  await camera.turnCameraOn();
  assert.deepEqual(asked(), ["open_camera_preview(front)", "close_camera_preview"]);
});

test("a camera that opens but cannot go on closes again", async () => {
  answer((c) => {
    if (c === "start_camera") throw "Cameras are off in this channel.";
  });
  assert.equal(await camera.turnCameraOn(), false);
  assert.deepEqual(asked(), ["open_camera_preview(null)", "start_camera", "close_camera_preview"]);
  assert.deepEqual(toasts(), ["Could not turn the camera on: Cameras are off in this channel."]);
});

test("a click while it opens cancels: it does not go on, nothing is said", async () => {
  const opening = held();
  answer((c) => (c === "open_camera_preview" ? opening.done : undefined));
  const on = camera.turnCameraOn();
  assert.equal(get(camera.cameraOpening), true);
  assert.equal(await camera.turnCameraOn(), false, "a second turn-on while opening does nothing");
  camera.cancelCameraOn();
  assert.equal(get(camera.cameraOpening), false);
  opening.release();
  assert.equal(await on, false);
  assert.deepEqual(asked(), ["open_camera_preview(null)", "stop_camera"]);
  assert.deepEqual(toasts(), []);
});

test("a move to another room drops an open in flight without a word", async () => {
  const opening = held();
  answer((c) => {
    if (c === "open_camera_preview") return opening.done.then(() => Promise.reject("The camera was closed meanwhile"));
  });
  const on = camera.turnCameraOn();
  voice.set({ server: SERVER, channelId: 6 });
  assert.equal(get(camera.cameraOpening), false);
  opening.release();
  assert.equal(await on, false);
  assert.deepEqual(toasts(), []);
  assert.ok(!asked().includes("start_camera"));
});

test("a pick in the device menu is remembered, and switches a camera that is on", async () => {
  await camera.pickCameraDevice("back");
  assert.equal(camera.rememberedCameraDevice(), "back");
  assert.deepEqual(asked(), [], "off: nothing opens");
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: null });
  await camera.pickCameraDevice(null);
  assert.equal(camera.rememberedCameraDevice(), null);
  assert.deepEqual(asked(), ["open_camera_preview(null)"]);
});

test("the desktop app makes our own picture only while the page draws it, on a screen", async () => {
  const settle = () => new Promise((r) => setTimeout(r, 0));
  const windowShown = (shown: boolean) =>
    pageShownAppListeners["window-shown"]({ event: "window-shown", id: 0, payload: { shown } } as never);
  /** What the backend was told since the last look. */
  let seen = invoked().length;
  const told = async () => {
    await settle();
    const said = invoked().slice(seen).filter(([c]: [string]) => c === "set_own_picture_shown").map(([, a]: [string, { on: boolean }]) => a.on);
    seen = invoked().length;
    return said;
  };
  assert.deepEqual(await told(), [], "nothing said before anything draws it: it is made until then");
  const tile = camera.ownPictureOnScreen();
  assert.deepEqual(await told(), [true]);
  // The chat takes the call view's place
  tile();
  assert.deepEqual(await told(), [false]);
  const again = camera.ownPictureOnScreen();
  assert.deepEqual(await told(), [true]);
  // Settings opens over the tile, or in its place: no word about it
  const settings = camera.ownPictureOnScreen();
  again();
  assert.deepEqual(await told(), []);
  settings();
  const back = camera.ownPictureOnScreen();
  assert.deepEqual(await told(), []);
  windowShown(false);
  assert.deepEqual(await told(), [false], "the window minimized");
  windowShown(true);
  assert.deepEqual(await told(), [true]);
  back();
  assert.deepEqual(await told(), [false]);
});

test("a flip overtaken by turning the camera off, or by leaving the call, says nothing", async () => {
  for (const overtake of [() => void camera.turnCameraOff(), () => voice.set({ server: SERVER, channelId: 6 })]) {
    voice.set({ server: SERVER, channelId: 5 });
    camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: "user" });
    const open = held();
    answer(async (c) => {
      if (c !== "open_camera_preview") return;
      await open.done;
      throw new Error("The camera was closed meanwhile");
    });
    const flip = camera.flipCamera();
    overtake();
    open.release();
    await flip;
    assert.deepEqual(toasts(), []);
  }
  // One that failed by itself is said
  answer(() => Promise.reject("Another app is using the camera."));
  await camera.flipCamera();
  assert.deepEqual(toasts(), ["Could not switch the camera: Another app is using the camera."]);
});

test("a camera picked while another one still opens: only the last one can fail out loud", async () => {
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: "user" });
  const first = held();
  answer(async (c, a) => {
    if (c !== "open_camera_preview" || a.deviceId !== null) return;
    await first.done;
    throw new Error("The camera was closed meanwhile");
  });
  const flip = camera.flipCamera();
  await camera.pickCameraDevice("cam-2");
  first.release();
  await flip;
  assert.deepEqual(toasts(), []);
  answer(() => Promise.reject("Another app is using the camera."));
  await camera.pickCameraDevice("cam-3");
  assert.deepEqual(toasts(), ["Could not switch the camera: Another app is using the camera."]);
});

test("a permission refused is the person's word: said as news, and the next press asks again", async () => {
  const phone = globalThis as { __VoIPC?: { askCamera: () => void }; __voipc_camera_answer?: (a: string) => void };
  phone.__VoIPC = { askCamera: () => queueMicrotask(() => phone.__voipc_camera_answer!("no")) };
  try {
    assert.equal(await camera.turnCameraOn(), false);
    assert.deepEqual(
      get(notifications).map((n) => [n.type, n.message]),
      [["info", "Your camera stays off. Press the camera button again to allow it."]],
    );
    assert.equal(camera.cameraWanted(), false);
  } finally {
    delete phone.__VoIPC;
  }
});

test("a camera asked for by where it looks takes the picked one along; a phone starts with its front one", async () => {
  const { isMobile } = await import("./platform.ts");
  const sent: unknown[] = [];
  answer((c, a) => void (c === "open_camera_preview" && sent.push(a)));
  await camera.openPickedCamera("open_camera_preview", () => false);
  isMobile.set(true);
  try {
    await camera.openPickedCamera("open_camera_preview", () => false);
    kept.set("voipc.cameraDevice", "2");
    await camera.openPickedCamera("open_camera_preview", () => false);
    await camera.openPickedCamera("open_camera_preview", () => false, "environment");
  } finally {
    isMobile.set(false);
  }
  assert.deepEqual(sent, [
    { deviceId: null, resolution: 540 },
    { deviceId: null, facing: "user", resolution: 540 },
    { deviceId: "2", resolution: 540 },
    { deviceId: "2", facing: "environment", resolution: 540 },
  ]);
});

test("a quality picked is remembered, and a camera that is on opens again at it", async () => {
  const sent: unknown[] = [];
  answer((c, a) => void (c === "open_camera_preview" && sent.push(a)));
  await camera.pickCameraQuality(720);
  assert.deepEqual(sent, [], "a camera that is off opens nothing");
  assert.equal(kept.get("voipc.cameraQuality"), "720");
  // The one that is on stays the one that is on: a phone's back camera, turned round to from the
  // one picked here
  await camera.pickCameraDevice("cam-1");
  await camera.openPickedCamera("open_camera_preview", () => false);
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: "user" });
  await camera.flipCamera();
  await camera.pickCameraQuality(360);
  assert.deepEqual(sent, [
    { deviceId: "cam-1", resolution: 720 },
    { deviceId: null, facing: "environment", resolution: 720 },
    { deviceId: null, facing: "environment", resolution: 360 },
  ]);
  // One picked here that is gone, the system's choice on in its place: that one again
  sent.length = 0;
  answer((c, a) => {
    if (c === "open_camera_preview" && a.deviceId === "cam-1") throw new Error(GONE);
    if (c === "open_camera_preview") sent.push(a);
  });
  await camera.openPickedCamera("open_camera_preview", () => false);
  await camera.pickCameraQuality(540);
  assert.deepEqual(sent, [{ deviceId: null, resolution: 360 }, { deviceId: null, resolution: 540 }]);
  assert.deepEqual(toasts(), []);
});

test("a quality the camera does not open at is said, and the select goes back to the one that is on", async () => {
  await camera.openPickedCamera("open_camera_preview", () => false);
  const was = get(camera.cameraQuality);
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: null });
  answer(() => Promise.reject("The camera could not start: no more input formats"));
  await camera.pickCameraQuality(was === 720 ? 360 : 720);
  assert.equal(get(camera.cameraQuality), was);
  assert.equal(kept.get("voipc.cameraQuality"), String(was));
  assert.deepEqual(toasts(), ["Could not switch the camera: The camera could not start: no more input formats"]);
});

test("qualities picked one after another open one at a time, and only the last", async () => {
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: null });
  const first = held();
  const sent: unknown[] = [];
  answer(async (c, a) => {
    if (c !== "open_camera_preview") return;
    sent.push(a.resolution);
    if (sent.length === 1) await first.done;
  });
  const picks = [720, 540, 360].map((q) => camera.pickCameraQuality(q));
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(sent, [720], "the second one waits for the first");
  first.release();
  await Promise.all(picks);
  assert.deepEqual(sent, [720, 360]);
});

test("a quality picked while the camera still opens is applied once it is on", async () => {
  const open = held();
  const sent: unknown[] = [];
  answer(async (c, a) => {
    if (c === "open_camera_preview") sent.push(a.resolution);
    if (sent.length === 1) await open.done;
  });
  const before = get(camera.cameraQuality);
  const on = camera.turnCameraOn();
  await new Promise((r) => setImmediate(r));
  const picked = before === 720 ? 360 : 720;
  await camera.pickCameraQuality(picked);
  open.release();
  assert.equal(await on, true);
  assert.deepEqual(sent, [before, picked]);
});
