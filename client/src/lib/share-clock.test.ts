// The share's one clock. Pure.

import { test } from "node:test";
import assert from "node:assert/strict";
import { ShareClock } from "./share-clock.ts";

test("row 5.6: sound and picture captured together get one stamp, whatever their clocks' origins", () => {
  // The share started at page time 10 000 ms. The video track counts from an arbitrary origin
  // (page time 10 000 is its 3 456 789), the AudioContext from its own (page time 10 000 is its 2 000)
  const clock = new ShareClock(10_000);
  const video = (page: number) => page - 10_000 + 3_456_789;
  const audio = (page: number) => page - 10_000 + 2_000;
  // Units reach the page late by varying amounts; the sound's frame 20 ms after its first sample
  clock.note("video", video(10_100), 10_100 + 9);
  clock.note("video", video(10_133), 10_133 + 4);
  clock.note("video", video(10_166), 10_166 + 30); // a main-thread stall: does not move it
  clock.note("audio", audio(10_100), 10_100 + 20 + 6, 20);
  clock.note("audio", audio(10_120), 10_120 + 20 + 3, 20);
  // Captured at page time 10 500, both: one stamp, within the least hand-over seen (3-4 ms)
  const v = clock.stamp("video", video(10_500));
  const a = clock.stamp("audio", audio(10_500));
  assert.ok(Math.abs(v - 500) <= 4 && Math.abs(a - 500) <= 4, `video ${v}, audio ${a}`);
  assert.ok(Math.abs(v - a) <= 1, `video ${v} and audio ${a} on one clock`);
  // Nothing noted yet: 0, never a stamp on a guessed origin
  assert.equal(new ShareClock(0).stamp("audio", 123), 0);
});
