// The camera's preview dialog (stores/camera.ts) and our voice seat: a move to another room, or
// out of voice, closes the preview, whose device the backend closed on the move (cam-a review
// F10: the dialog stayed open with "No picture" and Turn on greyed until cancelled).

import { test } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./node-stores.mjs");
const { voice } = await import("./channels.ts");
const { cameraPreviewOpen, openCameraPreview } = await import("./camera.ts");
const { get } = await import("svelte/store");

const closes = () => invoked().filter(([command]: [string]) => command === "close_camera_preview").length;

test("a move to another room closes the camera's preview, and its device", () => {
  voice.set({ server: "relay.example:9987", channelId: 5 });
  openCameraPreview();
  assert.ok(get(cameraPreviewOpen));
  const before = closes();
  voice.set({ server: "relay.example:9987", channelId: 6 });
  assert.ok(!get(cameraPreviewOpen), "the preview of the old room is gone");
  assert.equal(closes(), before + 1, "the device is closed (the backend closed it on the move already)");
});

test("leaving voice closes it too; joining a room opens nothing", () => {
  voice.set({ server: "relay.example:9987", channelId: 5 });
  openCameraPreview();
  voice.set(null);
  assert.ok(!get(cameraPreviewOpen));
  voice.set({ server: "relay.example:9987", channelId: 5 });
  assert.ok(!get(cameraPreviewOpen), "never open by itself");
});

test("the same seat told again leaves an open preview open", () => {
  voice.set({ server: "relay.example:9987", channelId: 5 });
  openCameraPreview();
  voice.set({ server: "relay.example:9987", channelId: 5 });
  assert.ok(get(cameraPreviewOpen));
});
