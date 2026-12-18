// A camera's rules (camera-rules.ts): the face ladder, its frames on their way, its keys, the watched set.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CAMERA_CLIMB_AFTER_MS,
  CAMERA_KEY_NET_MS,
  CAMERA_KEY_SPACING_MS,
  CAMERA_LEVELS,
  CAMERA_PAUSED,
  CAMERA_STEP_HOLD_MS,
  CAMERA_IN_FLIGHT_MAX,
  CAMERA_IN_FLIGHT_MIN,
  CAMERAS_WATCHED_MAX,
  cameraInFlightCap,
  cameraLinkTrouble,
  cameraNextLevel,
  cameraRung,
  cameraSize,
  cameraWantsKey,
  camerasToWatch,
  CAMERA_SHOWN_FLOORS_MAX,
  ShownFloors,
  relayHasNoCameras,
} from "./camera-rules.ts";

test("the face ladder keeps 30 fps while it shrinks, then halves the rate, then pauses", () => {
  assert.deepEqual(
    CAMERA_LEVELS.map((l) => `${l.width}x${l.height}@${l.fps} ${l.kbps}k`),
    ["640x360@30 600k", "480x270@30 350k", "320x180@30 200k", "320x180@15 120k"],
  );
  assert.equal(cameraRung(CAMERA_PAUSED), null);
  assert.equal(cameraRung(0)?.width, 640);
  // Every rung costs less than the one above it
  for (let i = 1; i < CAMERA_LEVELS.length; i++) assert.ok(CAMERA_LEVELS[i].kbps < CAMERA_LEVELS[i - 1].kbps);
});

test("trouble steps one rung at a time, held between steps, down to the pause and no further", () => {
  // Fresh trouble, long after the last change: one step
  assert.equal(cameraNextLevel(0, 0, 10_000), 1);
  // Trouble again right after the step: held
  assert.equal(cameraNextLevel(1, 0, CAMERA_STEP_HOLD_MS - 1), 1);
  assert.equal(cameraNextLevel(1, 0, CAMERA_STEP_HOLD_MS), 2);
  // Trouble from before the last change is what that change answered
  assert.equal(cameraNextLevel(2, 5_000, 3_000), 2);
  // The pause is the bottom
  assert.equal(cameraNextLevel(CAMERA_PAUSED, 0, 60_000), CAMERA_PAUSED);
});

test("a quiet camera climbs one rung after the climb wait, a paused one comes back", () => {
  assert.equal(cameraNextLevel(2, CAMERA_CLIMB_AFTER_MS - 1, CAMERA_CLIMB_AFTER_MS - 1), 2);
  assert.equal(cameraNextLevel(2, CAMERA_CLIMB_AFTER_MS, CAMERA_CLIMB_AFTER_MS), 1);
  assert.equal(cameraNextLevel(2, 60_000, CAMERA_CLIMB_AFTER_MS - 1), 2);
  assert.equal(cameraNextLevel(CAMERA_PAUSED, 60_000, 60_000), CAMERA_PAUSED - 1);
  // Never past the top; a camera that never had trouble stays there
  assert.equal(cameraNextLevel(0, Infinity, Infinity), 0);
});

test("the link summary is trouble when most viewers dropped, fell behind or reported loss", () => {
  assert.equal(cameraLinkTrouble(0, 0, 0, 0), false);
  assert.equal(cameraLinkTrouble(1, 0, 1, 0), true);
  assert.equal(cameraLinkTrouble(4, 2, 0, 0), false);
  assert.equal(cameraLinkTrouble(4, 0, 0, 3), true);
  assert.equal(cameraLinkTrouble(3, 2, 0, 0), true);
});

test("a camera's keys: the first, an ask spaced from the last forced one, and the 20 s net", () => {
  assert.equal(cameraWantsKey(false, Infinity, Infinity), true);
  assert.equal(cameraWantsKey(false, 1_000, 1_000), false);
  assert.equal(cameraWantsKey(true, 1_000, CAMERA_KEY_SPACING_MS - 1), false);
  assert.equal(cameraWantsKey(true, 1_000, CAMERA_KEY_SPACING_MS), true);
  assert.equal(cameraWantsKey(false, CAMERA_KEY_NET_MS, 0), true);
  // Never the share's 4 s timer
  assert.equal(cameraWantsKey(false, 4_000, 4_000), false);
});

test("the watched set is the on-screen tiles of others whose camera is on, at most nine", () => {
  const on = new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
  assert.deepEqual(camerasToWatch([3, 99, 3, 5, 7], on, 7), [3, 5]);
  const all = Array.from({ length: 12 }, (_, i) => i + 1);
  assert.equal(camerasToWatch(all, on, 0).length, CAMERAS_WATCHED_MAX);
  assert.deepEqual(camerasToWatch(all, on, 0), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
  assert.deepEqual(camerasToWatch([], on, 0), []);
});

test("only the 1.16 relay's refusal says the relay carries no camera", () => {
  assert.equal(relayHasNoCameras("This server does not carry cameras yet."), true);
  assert.equal(relayHasNoCameras("Cameras are off in this channel."), false);
});

test("a camera sends its source's shape within the rung, never scaled up, in even numbers", () => {
  assert.deepEqual(cameraSize(640, 360, 0), [640, 360]);
  assert.deepEqual(cameraSize(1280, 720, 0), [640, 360]);
  assert.deepEqual(cameraSize(1280, 720, 1), [480, 270]);
  // A 4:3 webcam keeps 4:3 inside the 16:9 box
  assert.deepEqual(cameraSize(640, 480, 0), [480, 360]);
  assert.deepEqual(cameraSize(320, 240, 0), [320, 240]);
  // Odd results are rounded to even
  assert.deepEqual(cameraSize(1000, 563, 2), [320, 180]);
  assert.deepEqual(cameraSize(640, 360, CAMERA_PAUSED), [0, 0]);
});

test("a camera's frames on their way follow the link's round trip, so a long one with room keeps 30 fps (cam-a F1)", () => {
  // A short round trip: three, as before
  assert.equal(cameraInFlightCap(30, 20), CAMERA_IN_FLIGHT_MIN);
  assert.equal(cameraInFlightCap(30, Infinity), CAMERA_IN_FLIGHT_MIN, "before the link showed one");
  // delay100 (a 200 ms round trip): 30 fps needs about six on their way, and the margin's two more
  assert.equal(cameraInFlightCap(30, 200), 8);
  assert.ok(cameraInFlightCap(30, 200) >= Math.ceil((30 * 200) / 1000) + 1);
  // Half the frames, half the streams
  assert.equal(cameraInFlightCap(15, 200), 4);
  // Never more than its share of the relay's grant
  assert.equal(cameraInFlightCap(30, 1000), CAMERA_IN_FLIGHT_MAX);
});

// The replay floor (cam-e2e-review E2): the same cases as voipc-share's camera/tests.rs

test("a new tile drops what its view showed of that stream, and nothing newer", () => {
  const shown = new ShownFloors();
  for (let id = 100; id <= 110; id++) shown.handed(7, 0xab, id);
  const floor = shown.floorOf(7);
  assert.ok(floor.replayed(0xab, 100) && floor.replayed(0xab, 110), "shown already");
  assert.ok(floor.replayed(0xab, 3), "an older run of the same stream");
  assert.ok(!floor.replayed(0xab, 111), "the live frames after it");
  // A floor is the highest handed, whatever order they came in
  shown.handed(7, 0xab, 105);
  assert.ok(!shown.floorOf(7).replayed(0xab, 111));
});

test("a restarted sender shows under its new stream, and others are not held", () => {
  const shown = new ShownFloors();
  shown.handed(7, 0xab, 5_000);
  const floor = shown.floorOf(7);
  // A new ring (new app, new connection): a new random stream id, ids from 0
  assert.ok(!floor.replayed(0xac, 0));
  // Another sender's camera, the same stream id even, is its own
  assert.ok(!shown.floorOf(8).replayed(0xab, 1));
  // A tile keeps the floor it opened with
  shown.handed(7, 0xab, 6_000);
  assert.ok(!floor.replayed(0xab, 5_500), "taken as it opened");
  assert.ok(shown.floorOf(7).replayed(0xab, 5_500));
});

test("leaving the room forgets every floor, and too many start over", () => {
  const shown = new ShownFloors();
  shown.handed(7, 0xab, 50);
  shown.forget();
  assert.ok(!shown.floorOf(7).replayed(0xab, 50));
  // Past the cap a new stream starts the floors over; a known one only moves
  for (let stream = 0; stream < CAMERA_SHOWN_FLOORS_MAX; stream++) shown.handed(9, stream, 10);
  shown.handed(9, 0, 11);
  assert.ok(shown.floorOf(9).replayed(1, 10), "a known stream moved, nothing lost");
  shown.handed(9, 0xffffffff, 1);
  assert.ok(!shown.floorOf(9).replayed(1, 10), "started over");
  assert.ok(shown.floorOf(9).replayed(0xffffffff, 1));
});
