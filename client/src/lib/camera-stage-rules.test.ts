// What the page shows of cameras (camera-stage-rules.ts): the button, whose tile shows a camera,
// the strip beside a share, the tiles asked for, a camera's trouble in words.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  CAMERA_PROTOCOL,
  NO_CAMERA_SUPPORT,
  cameraButton,
  CAMERA_GONE,
  cameraDeviceGone,
  cameraErrorWords,
  cameraMenuItems,
  cameraSupportOf,
  camerasMarked,
  camerasShown,
  relayCarriesCameras,
  tilesToWatch,
  type CameraButtonInput,
} from "./camera-stage-rules.ts";

const ready: CameraButtonInput = {
  inVoice: true,
  canSend: true,
  relayProtocol: null,
  noCameras: false,
  channelCameras: true,
  listenOnly: false,
  voiceHeld: false,
  active: false,
};

test("the camera button shows in voice on a host that can send, to a relay that carries cameras", () => {
  assert.deepEqual(cameraButton(ready), { shown: true, off: null });
  assert.deepEqual(cameraButton({ ...ready, channelCameras: undefined }), { shown: true, off: null });
  // Out of voice, on a host that cannot send (the desktop app until its capture), on an older relay,
  // or on a 1.16 relay that refused a start: no button
  assert.deepEqual(cameraButton({ ...ready, inVoice: false }), { shown: false });
  assert.deepEqual(cameraButton({ ...ready, canSend: false }), { shown: false });
  assert.deepEqual(cameraButton({ ...ready, relayProtocol: CAMERA_PROTOCOL - 1 }), { shown: false });
  assert.deepEqual(cameraButton({ ...ready, noCameras: true }), { shown: false });
});

test("a camera the relay would refuse shows the button off, with why in plain words", () => {
  assert.deepEqual(cameraButton({ ...ready, channelCameras: false }), { shown: true, off: "Cameras are off in this channel" });
  assert.deepEqual(cameraButton({ ...ready, listenOnly: true }), { shown: true, off: "You can only listen in this channel" });
  const held = cameraButton({ ...ready, voiceHeld: true });
  assert.ok(held.shown && held.off?.includes("holds your voice"));
});

test("a camera on (or its preview open) always keeps a way to turn it off", () => {
  const on = { ...ready, active: true };
  for (const why of [{ channelCameras: false }, { listenOnly: true }, { voiceHeld: true }, { canSend: false }, { noCameras: true }]) {
    assert.deepEqual(cameraButton({ ...on, ...why }), { shown: true, off: null }, JSON.stringify(why));
  }
  // Out of voice the backend has closed it already
  assert.deepEqual(cameraButton({ ...on, inVoice: false }), { shown: false });
});

test("cameras ride on protocol 28 and later; a relay of our own protocol carries them", () => {
  assert.equal(relayCarriesCameras(null), true);
  assert.equal(relayCarriesCameras(28), true);
  assert.equal(relayCarriesCameras(27), false);
});

test("a host's answer is read defensively: only true is yes", () => {
  assert.deepEqual(cameraSupportOf({ send: true, view: true }), { send: true, view: true });
  assert.deepEqual(cameraSupportOf({ send: "yes", view: 1 }), NO_CAMERA_SUPPORT);
  assert.deepEqual(cameraSupportOf(null), NO_CAMERA_SUPPORT);
  assert.deepEqual(cameraSupportOf(undefined), NO_CAMERA_SUPPORT);
});

test("our tile shows our camera while it is on, others' while on unless the data saver keeps them off", () => {
  const on = new Set([1, 2, 3]);
  const base = { on, own: 1, ownOn: true, incoming: true, canView: true };
  assert.deepEqual([...camerasShown(base)].sort(), [1, 2, 3]);
  // The data saver, or a host that cannot draw: ours only (visible while on)
  assert.deepEqual([...camerasShown({ ...base, incoming: false })], [1]);
  assert.deepEqual([...camerasShown({ ...base, canView: false })], [1]);
  // The relay says ours is on, but this device has it off (a refusal on its way): no own tile
  assert.deepEqual([...camerasShown({ ...base, ownOn: false })].sort(), [2, 3]);
  assert.deepEqual([...camerasShown({ ...base, ownOn: false, incoming: false })], []);
});

test("our own camera mark is this device's camera, others' the relay's word", () => {
  // The relay told the room of our camera and not us: no mark of ours from it
  assert.deepEqual([...camerasMarked(new Set([1, 2]), 1, false)], [2]);
  // Ours on, the relay silent about it: ours marked anyway
  assert.deepEqual([...camerasMarked(new Set([2]), 1, true)].sort(), [1, 2]);
  assert.deepEqual([...camerasMarked(new Set(), 1, false)], []);
});

test("the tiles on screen are asked for in their order, each once; none with the data saver on or the page hidden", () => {
  assert.deepEqual(tilesToWatch([5, 3, 5, 9], true, true, true), [5, 3, 9]);
  assert.deepEqual(tilesToWatch([5, 3], false, true, true), []);
  assert.deepEqual(tilesToWatch([5, 3], true, false, true), []);
  // The phone app in the background (or a tab not shown): its tiles are on no screen
  assert.deepEqual(tilesToWatch([5, 3], true, true, false), []);
});

test("the big tile's person goes first only when the cap would leave them out", () => {
  const on = new Set([5, 3, 9]);
  // Within the cap the page's order stays: the relay sees nothing of which tile is big
  assert.deepEqual(tilesToWatch([5, 3, 9], true, true, true, { user: 9, on, own: 1 }), [5, 3, 9]);
  // Past it the big one is kept
  const many = Array.from({ length: 12 }, (_, i) => i + 10);
  const all = new Set(many);
  assert.deepEqual(tilesToWatch(many, true, true, true, { user: 21, on: all, own: 1 }).slice(0, 2), [21, 10]);
  assert.deepEqual(tilesToWatch(many, true, true, true, { user: 12, on: all, own: 1 }).slice(0, 3), [10, 11, 12]);
  // Not on screen, or no camera on: nothing moves
  assert.deepEqual(tilesToWatch([5, 3], true, true, true, { user: 9, on, own: 1 }), [5, 3]);
  assert.deepEqual(tilesToWatch(many, true, true, true, { user: 21, on: new Set(), own: 1 }), many);
  assert.deepEqual(tilesToWatch([5, 3], false, true, true, { user: 3, on, own: 1 }), []);
});

test("the browser's refusals read as plain words; the relay's words stay as they are", () => {
  assert.match(cameraErrorWords("Permission denied", true), /Allow it for this page/);
  assert.match(cameraErrorWords("Permission dismissed", true), /not allowed/);
  assert.match(cameraErrorWords(Object.assign(new Error("x"), { name: "NotAllowedError" }), true), /not allowed/);
  assert.equal(cameraErrorWords("Requested device not found", true), "No camera was found.");
  assert.match(cameraErrorWords("Could not start video source", true), /busy/);
  assert.equal(cameraErrorWords("Cameras are off in this channel.", true), "Cameras are off in this channel.");
  assert.equal(cameraErrorWords(new Error("Join a voice channel first"), true), "Join a voice channel first");
});

test("the desktop app's own words pass as they are, never as the browser's", () => {
  // camera_capture/linux/access.rs and nodes.rs, camera_capture.rs: the reasons the app says
  for (const words of [
    "Camera access is off in your system's privacy settings (Settings › Privacy › Camera).",
    "The camera was refused. If you were not asked, allow it in your system's privacy settings (Settings › Privacy › Camera).",
    "The camera portal failed (Portal request didn't succeed: Other).",
    "This camera only sends MJPEG pictures, which VoIPC cannot read on Linux yet.",
    "The camera opened but sent no picture.",
    "The camera could not start: no more input formats",
    "No camera was found.",
    // What the app said before 1.18, which the page turned into the browser's words
    "The camera was not allowed.",
    "Device in use",
  ]) {
    assert.equal(cameraErrorWords(words, false), words);
    assert.equal(cameraErrorWords(new Error(words), false), words);
  }
  assert.doesNotMatch(cameraErrorWords("The camera was not allowed.", false), /this page/);
});

test("a reason that came as nothing is still said in words", () => {
  for (const browser of [true, false]) {
    assert.equal(cameraErrorWords("", browser), "The camera did not open, and no reason was given.");
    assert.equal(cameraErrorWords(new Error(""), browser), "The camera did not open, and no reason was given.");
  }
});

test("the words the button says when a channel's option is off are the relay's own reason", () => {
  // The relay's refusal (state/camera.rs CAMERAS_OFF): the button says it before the click does
  const relay = readFileSync(join(import.meta.dirname, "../../../crates/voipc-server/src/state/camera.rs"), "utf8");
  const off = cameraButton({ ...ready, channelCameras: false });
  assert.ok(off.shown && off.off);
  assert.ok(relay.includes(`"${off.off}."`), "the relay refuses with the same words");
});

test("a camera that is gone is told apart from a refusal, on both hosts", () => {
  assert.ok(cameraDeviceGone(CAMERA_GONE));
  assert.ok(cameraDeviceGone(new Error(CAMERA_GONE)));
  // The desktop app says the same words (camera_capture.rs GONE)
  const rust = readFileSync(new URL("../../src-tauri/src/camera_capture.rs", import.meta.url), "utf8");
  assert.ok(rust.includes(`pub(crate) const GONE: &str = "${CAMERA_GONE}";`));
  assert.ok(!cameraDeviceGone(Object.assign(new Error("x"), { name: "NotAllowedError" })));
  assert.ok(!cameraDeviceGone("Camera access is off in your system's privacy settings (Settings › Privacy › Camera)."));
  assert.ok(!cameraDeviceGone("No camera was found."));
});

test("the device menu lists the system's choice first and checks the one picked", () => {
  const devices = [
    { deviceId: "a", label: "Front" },
    { deviceId: "b", label: "" },
  ];
  assert.deepEqual(cameraMenuItems(devices, "b"), [
    { id: null, label: "Default camera", checked: false },
    { id: "a", label: "Front", checked: false },
    { id: "b", label: "Camera 2", checked: true },
  ]);
  // Nothing picked, or the one picked is not there: the system's choice is what the button opens
  assert.equal(cameraMenuItems(devices, null)[0].checked, true);
  assert.equal(cameraMenuItems(devices, "gone")[0].checked, true);
  // The browser before its permission lists cameras with no id: not choosable yet
  assert.deepEqual(cameraMenuItems([{ deviceId: "", label: "" }], null), [
    { id: null, label: "Default camera", checked: true },
  ]);
});
