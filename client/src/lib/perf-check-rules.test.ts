import { test } from "node:test";
import assert from "node:assert/strict";
import {
  cameraCorePercent,
  encoderKeeps60,
  rule6,
  rule6Words,
  webcamFine,
  webcamWords,
  type DrawWindow,
} from "./perf-check-rules.ts";

/** A B A B windows at these share rates, on a 60 Hz screen, shown the whole time. */
function abab(a1: number, b1: number, a2: number, b2: number, more: Partial<DrawWindow> = {}): DrawWindow[] {
  const w = (kind: "A" | "B", fps: number): DrawWindow => ({
    kind,
    fps,
    tileFps: kind === "B" ? 120 : 0,
    refreshHz: 60,
    hidden: false,
    mostEvery: 1,
    ...more,
  });
  return [w("A", a1), w("B", b1), w("A", a2), w("B", b2)];
}

test("rule 6 passes when four tiles cost the share at most 1.1 fps", () => {
  const r = rule6(abab(59.8, 59.0, 59.6, 58.8));
  assert.equal(r.verdict, "pass");
  assert.equal(r.loss, 0.8);
  assert.deepEqual(r.reasons, []);
  assert.match(rule6Words(r), /^PASS: the tiles cost the share 0.8 fps/);
  // The edge itself still passes
  assert.equal(rule6(abab(59.6, 58.5, 59.6, 58.5)).verdict, "pass");
});

test("rule 6 fails when the tiles cost more", () => {
  const r = rule6(abab(59.8, 57.0, 59.6, 57.2));
  assert.equal(r.verdict, "fail");
  assert.equal(r.loss, 2.6);
  assert.match(rule6Words(r), /^FAIL/);
});

test("a pass while the tiles gave way says so", () => {
  const w = abab(59.0, 58.4, 59.2, 58.6);
  w[1].mostEvery = 2;
  const r = rule6(w);
  assert.equal(r.verdict, "pass");
  assert.equal(r.gaveWay, true);
  assert.match(rule6Words(r), /^PASS, with the tiles giving way/);
  // Giving way in a share-alone window means nothing
  const alone = abab(59.0, 58.4, 59.2, 58.6);
  alone[0].mostEvery = 3;
  assert.equal(rule6(alone).gaveWay, false);
});

test("a window that was hidden leaves rule 6 not decided", () => {
  const w = abab(59.8, 59.0, 59.6, 58.8);
  w[2].hidden = true;
  const r = rule6(w);
  assert.equal(r.verdict, "not_decided");
  assert.equal(r.reasons.length, 1);
  assert.match(r.reasons[0], /hidden or minimized/);
  assert.equal(r.loss, 0.8, "the figures are still shown");
});

test("a screen under 58 Hz leaves it not decided, 58 does not", () => {
  const r = rule6(abab(49.8, 49.5, 49.9, 49.6, { refreshHz: 50 }));
  assert.equal(r.verdict, "not_decided");
  assert.ok(r.reasons.some((x) => /drew only 50 times a second/.test(x)));
  assert.equal(rule6(abab(57.9, 57.5, 58, 57.4, { refreshHz: 58 })).reasons.some((x) => /times a second/.test(x)), false);
});

test("two share-alone windows more than 1.5 fps apart leave it not decided", () => {
  const r = rule6(abab(59.8, 59.0, 57.9, 58.8));
  assert.equal(r.verdict, "not_decided");
  assert.ok(r.reasons.some((x) => /differ by 1.9 fps/.test(x)));
  assert.equal(rule6(abab(59.4, 59.0, 57.9, 58.8)).reasons.some((x) => /differ/.test(x)), false, "1.5 is within");
});

test("a share alone under 55.8 fps leaves it not decided, 55.8 does not", () => {
  const r = rule6(abab(54.0, 53.5, 54.4, 53.9));
  assert.equal(r.verdict, "not_decided");
  assert.ok(r.reasons.some((x) => /share alone drew only 54.2 fps/.test(x)));
  assert.equal(rule6(abab(55.8, 55.5, 55.8, 55.4)).verdict, "pass");
});

test("a draw step cut short is not decided", () => {
  const r = rule6(abab(59.8, 59.0, 59.6, 58.8).slice(0, 1));
  assert.equal(r.verdict, "not_decided");
  assert.equal(r.loss, null);
  assert.equal(rule6([]).verdict, "not_decided");
});

test("the share encoder keeps 60 fps at a p95 of 16.7 ms, not above", () => {
  assert.equal(encoderKeeps60({ mean: 10, p95: 16.7 }), true);
  assert.equal(encoderKeeps60({ mean: 2, p95: 3.2 }), true);
  assert.equal(encoderKeeps60({ mean: 10, p95: 16.8 }), false);
  assert.equal(encoderKeeps60({ mean: 10, p95: 16.8 }, "work"), false);
});

test("a latency (WebCodecs) keeps 60 fps by its mean, whatever its p95", () => {
  assert.equal(encoderKeeps60({ mean: 10.3, p95: 18.0 }, "latency"), true);
  assert.equal(encoderKeeps60({ mean: 16.7, p95: 30 }, "latency"), true);
  assert.equal(encoderKeeps60({ mean: 16.8, p95: 16.8 }, "latency"), false);
});

test("the camera's cost is its convert and encode per frame times its frame rate, of one core", () => {
  // 0.5 + 2.5 ms a frame at 30 fps: 90 ms a second, 9 % of a core
  assert.equal(cameraCorePercent(0.5, 2.5, 30), 9);
  assert.equal(cameraCorePercent(0, 0, 30), 0);
});

test("a webcam is fine from 24 fps", () => {
  assert.equal(webcamFine(24), true);
  assert.equal(webcamFine(29.9), true);
  assert.equal(webcamFine(23.9), false);
});

test("a slow webcam is said to be the camera's own rate, with what usually helps", () => {
  assert.equal(webcamWords(30), "fine");
  const slow = webcamWords(20.1);
  assert.match(slow, /^fewer frames than a fluid picture needs/);
  assert.match(slow, /camera itself sent no more/);
  assert.match(slow, /more light/);
});
