// A camera's rules (camera-rules.ts): the face ladder, its frames on their way, its keys, the watched set.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  CAMERA_CLIMB_AFTER_MS,
  CAMERA_KEY_NET_MS,
  CAMERA_KEY_SPACING_MS,
  CAMERA_DEFAULT_TOP,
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
  cameraTop,
  cameraTopAmong,
  cameraWantsKey,
  camerasToWatch,
  CAMERA_SHOWN_FLOORS_MAX,
  CAMERA_VIEW_FPS_MAX,
  CAMERA_VIEW_PIXELS_MAX,
  CameraFrameBudget,
  ShownFloors,
  relayHasNoCameras,
} from "./camera-rules.ts";

test("the face ladder keeps 30 fps while it shrinks, then halves the rate, then pauses", () => {
  assert.deepEqual(
    CAMERA_LEVELS.map((l) => `${l.width}x${l.height}@${l.fps} ${l.kbps}k`),
    ["1280x720@30 1100k", "960x540@30 850k", "640x360@30 600k", "480x270@30 350k", "320x180@30 200k", "320x180@15 120k"],
  );
  assert.equal(cameraRung(CAMERA_PAUSED), null);
  assert.equal(cameraRung(0)?.width, 1280);
  // Every rung costs less than the one above it
  for (let i = 1; i < CAMERA_LEVELS.length; i++) assert.ok(CAMERA_LEVELS[i].kbps < CAMERA_LEVELS[i - 1].kbps);
});

/** The quality these cameras are picked at: 640x360. */
const TOP = 2;

test("trouble steps one rung at a time, held between steps, down to the pause and no further", () => {
  // Fresh trouble, long after the last change: one step
  assert.equal(cameraNextLevel(2, TOP, 0, 10_000), 3);
  // Trouble again right after the step: held
  assert.equal(cameraNextLevel(3, TOP, 0, CAMERA_STEP_HOLD_MS - 1), 3);
  assert.equal(cameraNextLevel(3, TOP, 0, CAMERA_STEP_HOLD_MS), 4);
  // Trouble from before the last change is what that change answered
  assert.equal(cameraNextLevel(4, TOP, 5_000, 3_000), 4);
  // The pause is the bottom
  assert.equal(cameraNextLevel(CAMERA_PAUSED, TOP, 0, 60_000), CAMERA_PAUSED);
});

test("a quiet camera climbs one rung after the climb wait, a paused one comes back", () => {
  assert.equal(cameraNextLevel(4, TOP, CAMERA_CLIMB_AFTER_MS - 1, CAMERA_CLIMB_AFTER_MS - 1), 4);
  assert.equal(cameraNextLevel(4, TOP, CAMERA_CLIMB_AFTER_MS, CAMERA_CLIMB_AFTER_MS), 3);
  assert.equal(cameraNextLevel(4, TOP, 60_000, CAMERA_CLIMB_AFTER_MS - 1), 4);
  assert.equal(cameraNextLevel(CAMERA_PAUSED, TOP, 60_000, 60_000), CAMERA_PAUSED - 1);
  // Never past the top; a camera that never had trouble stays there
  assert.equal(cameraNextLevel(2, TOP, Infinity, Infinity), 2);
});

test("a camera starts at the quality picked and never climbs above it", () => {
  // The three picked by height, 540p for anything else
  assert.deepEqual([720, 540, 360].map(cameraTop), [0, 1, 2]);
  assert.deepEqual([undefined, null, "720", 1080, 270].map(cameraTop), Array(5).fill(CAMERA_DEFAULT_TOP));
  assert.equal(CAMERA_LEVELS[CAMERA_DEFAULT_TOP].height, 540);
  assert.equal(cameraNextLevel(1, 1, Infinity, Infinity), 1);
  assert.equal(cameraNextLevel(1, 0, Infinity, Infinity), 0);
  // Trouble takes the best quality down through the others
  assert.equal(cameraNextLevel(0, 0, 0, 10_000), 1);
});

test("many cameras go out smaller, and grow back once there are few", () => {
  assert.deepEqual([1, 2, 3, 4, 5, 9].map((n) => cameraTopAmong(0, n)), [0, 0, 1, 1, 2, 2]);
  assert.equal(cameraTopAmong(2, 1), 2, "a small one picked stays small");
  // Never more pixels for a viewer than nine cameras at 640x360
  for (let on = 1; on <= CAMERAS_WATCHED_MAX; on++) {
    const { width, height } = CAMERA_LEVELS[cameraTopAmong(0, on)];
    assert.ok(on * width * height <= 9 * 640 * 360, `${on} on`);
  }
  // Down at once, without trouble and within the hold; up only after the quiet wait
  assert.equal(cameraNextLevel(0, 2, Infinity, 0), 2);
  assert.equal(cameraNextLevel(2, 0, Infinity, CAMERA_CLIMB_AFTER_MS - 1), 2);
  assert.equal(cameraNextLevel(2, 0, Infinity, CAMERA_CLIMB_AFTER_MS), 1);
});

test("the link summary is trouble when most viewers dropped or fell behind; reports only beside the relay's word", () => {
  assert.equal(cameraLinkTrouble(0, 0, 0, 0), false);
  assert.equal(cameraLinkTrouble(0, 1, 1, 1), false);
  assert.equal(cameraLinkTrouble(1, 0, 1, 0), true);
  assert.equal(cameraLinkTrouble(4, 0, 0, 3), true);
  // Reports alone: a lone lost frame, or the echo of a drop counted already
  assert.equal(cameraLinkTrouble(1, 1, 0, 0), false);
  assert.equal(cameraLinkTrouble(3, 2, 0, 0), false);
  // Beside the relay's word for some of them: most viewers' links
  assert.equal(cameraLinkTrouble(3, 2, 1, 0), true);
  assert.equal(cameraLinkTrouble(4, 2, 1, 1), false);
});

/** What becomes of a camera's level while each of its `viewers` has the same trouble. */
interface Trouble {
  /** When the relay starts a drop for a viewer or refuses its keyframe (ms): `dropped` for 1 s. */
  drops: number[];
  /** While the viewer is behind. */
  behind?: (t: number) => boolean;
  /** When a frame reaches the viewer after a gap: in its next report, one every 2 s, which the
   *  relay counts for 2 s. */
  gaps: number[];
}

/** The levels a camera takes over 40 s, [ms, level] each: the relay's word once a second through
 *  cameraLinkTrouble, a frame every 33 ms through cameraNextLevel. */
function levelsOver(viewers: number, { drops, behind, gaps }: Trouble, tickAt: number, reportAt: number): [number, number][] {
  const steps: [number, number][] = [];
  let level = TOP;
  let changedAt = -Infinity;
  let troubleAt = -Infinity;
  let reportedAt = -Infinity;
  for (let t = 0; t < 40_000; t++) {
    if (t % 2000 === reportAt && gaps.some((g) => g > t - 2000 && g <= t)) reportedAt = t;
    if (t % 1000 === tickAt) {
      const dropped = drops.some((d) => d <= t && t - d < 1000);
      const count = (yes: boolean) => (yes ? viewers : 0);
      const late = behind?.(t) ?? false;
      if (cameraLinkTrouble(viewers, count(t - reportedAt < 2000), count(dropped), count(late))) troubleAt = t;
    }
    if (t % 33 !== 0) continue;
    const next = cameraNextLevel(level, TOP, t - troubleAt, t - changedAt);
    if (next === level) continue;
    level = next;
    changedAt = t;
    steps.push([t, level]);
  }
  return steps;
}

/** Every phase of the relay's tick and the viewers' report, for one viewer and for two. */
function everyPhase(trouble: Trouble, check: (steps: [number, number][], what: string) => void): void {
  for (const viewers of [1, 2]) {
    for (let tickAt = 0; tickAt < 1000; tickAt += 100) {
      for (let reportAt = 0; reportAt < 2000; reportAt += 200) {
        check(levelsOver(viewers, trouble, tickAt, reportAt), `${viewers} viewers, tick ${tickAt}, report ${reportAt}`);
      }
    }
  }
}

test("one 2 s hold at the relay costs a camera at most one step, a lone lost frame none", () => {
  // The drop, a keyframe refused half a second into it (wifi-jitter's lane), then the gap
  everyPhase({ drops: [10_000, 10_500], gaps: [12_100] }, (steps, what) => {
    assert.deepEqual(steps.map(([, l]) => l), [3, 2], what);
  });
  everyPhase({ drops: [], gaps: [10_000] }, (steps, what) => assert.deepEqual(steps, [], what));
});

test("a link too small for every rung still pauses the camera in about 8 s", () => {
  // Alone on its link a camera is dropped for, asked for a keyframe 2 s after the last, behind again
  const drops = Array.from({ length: 15 }, (_, i) => 10_000 + 2000 * i);
  const behind = (t: number) => t >= 10_000 && t % 2000 < 700;
  everyPhase({ drops, behind, gaps: drops.map((d) => d + 1900) }, (steps, what) => {
    assert.deepEqual(steps.slice(0, 4).map(([, l]) => l), [3, 4, 5, CAMERA_PAUSED], what);
    assert.ok(steps[3][0] <= 18_100, `${what}: paused at ${steps[3][0]}`);
  });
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
  assert.deepEqual(cameraSize(640, 360, 2), [640, 360]);
  assert.deepEqual(cameraSize(1280, 720, 2), [640, 360]);
  assert.deepEqual(cameraSize(1280, 720, 3), [480, 270]);
  // A 4:3 webcam keeps 4:3 inside the 16:9 box
  assert.deepEqual(cameraSize(640, 480, 2), [480, 360]);
  assert.deepEqual(cameraSize(320, 240, 2), [320, 240]);
  // A phone held upright: the box stands too, so a face has the pixels it has lying down
  assert.deepEqual(cameraSize(360, 640, 2), [360, 640]);
  assert.deepEqual(cameraSize(480, 640, 2), [360, 480]);
  assert.deepEqual(cameraSize(720, 1280, 4), [180, 320]);
  assert.deepEqual(cameraSize(480, 480, 2), [360, 360]);
  // Odd results are rounded to even
  assert.deepEqual(cameraSize(1000, 563, 4), [320, 180]);
  // The larger qualities, from a device that has the pixels and from one that does not
  assert.deepEqual(cameraSize(1280, 720, 0), [1280, 720]);
  assert.deepEqual(cameraSize(1280, 720, 1), [960, 540]);
  assert.deepEqual(cameraSize(576, 1024, 1), [540, 960]);
  assert.deepEqual(cameraSize(640, 480, 0), [640, 480]);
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
  // Past the cap a new stream starts its sender's floors over; a known one only moves
  for (let stream = 0; stream < CAMERA_SHOWN_FLOORS_MAX; stream++) shown.handed(9, stream, 10);
  shown.handed(9, 0, 11);
  assert.ok(shown.floorOf(9).replayed(1, 10), "a known stream moved, nothing lost");
  shown.handed(9, 0xffffffff, 1);
  assert.ok(!shown.floorOf(9).replayed(1, 10), "started over");
  assert.ok(shown.floorOf(9).replayed(0xffffffff, 1));
});

test("a sender of many streams starts only its own floors over", () => {
  const shown = new ShownFloors();
  shown.handed(7, 0xab, 50);
  for (let stream = 0; stream < 3 * CAMERA_SHOWN_FLOORS_MAX; stream++) shown.handed(9, stream, 10);
  // Nor does the next one to come pay for it
  shown.handed(8, 0xcd, 60);
  assert.ok(shown.floorOf(7).replayed(0xab, 50));
  assert.ok(shown.floorOf(8).replayed(0xcd, 60));
});

test("a viewer decodes a camera's 30 a second, and of a flood no more than 45", () => {
  const steady = new CameraFrameBudget(0);
  for (let i = 0; i < 900; i++) assert.ok(steady.take((i * 1000) / 30), `frame ${i}`);
  const flood = new CameraFrameBudget(0);
  let passed = 0;
  for (let i = 0; i < 10_000; i++) if (flood.take(i / 10)) passed++;
  assert.ok(passed <= 91, `${passed} in a second: one burst and the rate`);
  for (const l of CAMERA_LEVELS) assert.ok(l.width * l.height * 2 <= CAMERA_VIEW_PIXELS_MAX && l.fps <= CAMERA_VIEW_FPS_MAX);
});
