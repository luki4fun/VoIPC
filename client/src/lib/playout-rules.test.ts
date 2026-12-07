// A share viewer's playout clock: frames drawn at their capture spacing, a little later than
// they arrive, with the sharer's timestamp a clamped hint.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  PLAYOUT_BACKLOG_GAP_MS,
  PLAYOUT_MAX_MS,
  PLAYOUT_MIN_MARGIN_MS,
  PLAYOUT_QUEUE_MS,
  PLAYOUT_READY_FRAMES,
  PlayoutClock,
  heldToSound,
  pageSoundOffset,
  SYNC_HOLD_MAX_MS,
} from "./playout-rules.ts";

/** A repeatable jitter in [0, span) ms. */
function jitter(seed: number, span: number): () => number {
  let x = seed;
  return () => {
    x = (x * 1103515245 + 12345) % 2147483648;
    return (x / 2147483648) * span;
  };
}

function sd(xs: number[]): number {
  const m = xs.reduce((a, b) => a + b, 0) / xs.length;
  return Math.sqrt(xs.reduce((a, b) => a + (b - m) ** 2, 0) / xs.length);
}

test("frames that arrive with jitter are drawn at their capture spacing, a little later", () => {
  const clock = new PlayoutClock();
  const j = jitter(7, 30);
  const iv = 1000 / 30;
  const ready: number[] = [];
  const due: number[] = [];
  for (let i = 0; i < 300; i++) {
    const captured = 5000 + i * iv;
    const at = captured + 40 + j(); // 40 ms on the way, and up to 30 ms of jitter
    ready.push(at);
    due.push(clock.due(captured, at));
  }
  const steps = (xs: number[]) => xs.slice(101).map((x, i) => x - xs[100 + i]);
  assert.ok(sd(steps(ready)) > 8, `arrivals wobble: sd ${sd(steps(ready))}`);
  assert.ok(sd(steps(due)) < 2, `draws keep the capture spacing: sd ${sd(steps(due))}`);
  for (let i = 0; i < due.length; i++) {
    assert.ok(due[i] >= ready[i] && due[i] <= ready[i] + PLAYOUT_MAX_MS, `frame ${i} held ${due[i] - ready[i]} ms`);
  }
  // What it costs: about the jitter, never more than the bound
  const held = due.slice(100).map((d, i) => d - ready[100 + i]);
  const mean = held.reduce((a, b) => a + b, 0) / held.length;
  assert.ok(mean > 5 && mean < 30, `held ${mean.toFixed(1)} ms on average`);
});

test("R5: a queue that fills and drains (the transit wandering 80 ms over 1.5 s) is not held for: one display frame and its wobble", () => {
  const iv = 1000 / 30;
  const clock = new PlayoutClock();
  const j = jitter(11, 6);
  const held: number[] = [];
  for (let i = 0; i < 300; i++) {
    const captured = 5000 + i * iv;
    // A congested link's queue: 150 ms on the way, up to 80 ms more and back over 45 frames
    const at = captured + 150 + 40 * (1 - Math.cos((2 * Math.PI * i) / 45)) + j();
    const d = clock.due(captured, at);
    assert.ok(d >= at && d <= at + PLAYOUT_MAX_MS);
    if (i >= 100) held.push(d - at);
  }
  const mean = held.reduce((a, b) => a + b, 0) / held.length;
  // Held for the queue's height, it was 30-40 ms on average (every frame of the trough waiting for the crest)
  assert.ok(mean < PLAYOUT_MIN_MARGIN_MS + 6, `held ${mean.toFixed(1)} ms on average`);
  assert.ok(PLAYOUT_QUEUE_MS < PLAYOUT_MAX_MS);
});

test("on a steady link the hold is one display frame at most", () => {
  const clock = new PlayoutClock();
  let held = 0;
  for (let i = 0; i < 100; i++) {
    const captured = i * 33;
    held = clock.due(captured, captured + 20) - (captured + 20);
  }
  assert.ok(held <= PLAYOUT_MIN_MARGIN_MS, `held ${held} ms`);
});

test("a frame later than its due time is drawn at once", () => {
  const clock = new PlayoutClock();
  for (let i = 0; i < 50; i++) clock.due(i * 33, i * 33 + 20);
  const late = 50 * 33 + 20 + 200;
  assert.equal(clock.due(50 * 33, late), late);
});

test("the sharer's timestamp is a hint: not rising, far off or missing, the frame goes as it comes", () => {
  const clock = new PlayoutClock();
  for (let i = 0; i < 50; i++) clock.due(1000 + i * 33, 1000 + i * 33 + 20);
  const now = 1000 + 50 * 33 + 20;
  assert.equal(clock.due(1000 + 10 * 33, now), now, "a timestamp that went back");
  assert.equal(clock.due(undefined, now), now, "none");
  assert.equal(clock.due(NaN, now), now, "not a number");
  // One far ahead of the clock's estimate (a relay that lies, or a new share): never held past the bound
  const lie = clock.due(now + 60_000, now);
  assert.ok(lie >= now && lie <= now + PLAYOUT_MAX_MS, `held ${lie - now} ms`);
  // A timestamp that claims to be just ahead is held, but never past the bound
  const fresh = new PlayoutClock();
  for (let i = 0; i < 50; i++) fresh.due(i * 33, i * 33 + 20);
  const t = 50 * 33 + 20;
  const ahead = fresh.due(50 * 33 + 1500, t);
  assert.ok(ahead <= t + PLAYOUT_MAX_MS, `held ${ahead - t} ms`);
});

test("after a slow start (frames bunched behind a keyframe) the hold comes back down within 1.5 s", () => {
  const clock = new PlayoutClock();
  // The first keyframe takes 300 ms; the frames captured meanwhile arrive right behind it
  const keyAt = 300;
  clock.due(0, keyAt);
  for (let i = 1; i <= 9; i++) clock.due(i * 33, keyAt + i * 2);
  // Then the link is steady: 20 ms on the way
  let held = 0;
  for (let i = 10; i < 55; i++) {
    const captured = i * 33;
    held = clock.due(captured, captured + 20) - (captured + 20);
  }
  assert.ok(held <= PLAYOUT_MIN_MARGIN_MS, `still held ${held} ms after 1.5 s`);
});

test("one late frame in a while (a periodic keyframe) is drawn late, not every frame held for it", () => {
  const clock = new PlayoutClock();
  const holds: number[] = [];
  for (let i = 0; i < 400; i++) {
    const captured = i * 33;
    const at = captured + 20 + (i % 120 < 3 ? 70 : 0); // the keyframe and two frames behind it
    holds.push(clock.due(captured, at) - at);
  }
  const steady = holds.slice(200).filter((_, k) => (200 + k) % 120 >= 3);
  const most = Math.max(...steady);
  assert.ok(most <= 40, `frames between keyframes held up to ${most} ms`);
});

test("P4b: a hole's backlog is drawn as it comes, and the frames after it on time at once (30 and 60 fps)", () => {
  // The share bench's burst row: 300 ms of 100 % loss. The frames captured in the hole come at once
  // after it, 6 ms (30 fps) or 124 ms (60 fps: the sharer's resend timer) past its end, 1 ms apart
  for (const [fps, resend] of [
    [30, 6],
    [60, 124],
  ]) {
    const iv = 1000 / fps;
    const clock = new PlayoutClock();
    const j = jitter(5, 4);
    const hole = 10_000;
    const end = hole + 300;
    let backlog = 0;
    const after: number[] = [];
    let before = 0;
    for (let i = 0; i < 20 * fps; i++) {
      const captured = i * iv;
      const at = captured < hole ? captured + 20 + j() : captured < end ? end + resend + backlog++ : captured + 20 + j();
      const held = clock.due(captured, at) - at;
      if (captured >= hole - 2000 && captured < hole) before = Math.max(before, held);
      else if (captured >= hole && captured < end) assert.equal(held, 0, `${fps} fps: the backlog's frame ${captured} is drawn as it comes`);
      else if (at > end + resend + 100 && at < end + 1500) after.push(held);
    }
    assert.ok(resend < PLAYOUT_BACKLOG_GAP_MS + 300);
    // Before P4b the hold rose to the bound for the next second (96 ms over the steady hold at 30 fps)
    const most = Math.max(...after);
    assert.ok(most <= before + 4, `${fps} fps: frames after the hole held up to ${most.toFixed(1)} ms (before it ${before.toFixed(1)})`);
  }
});

test("P4b: a clump after a gap shorter than the bound is still jitter, held for", () => {
  // Every 10th frame comes 80 ms late and the two behind it right after it (a gap of 113 ms, under
  // PLAYOUT_BACKLOG_GAP_MS): a jittery link's clump, which the hold covers as before
  const clock = new PlayoutClock();
  const iv = 1000 / 30;
  const held: number[] = [];
  for (let i = 0; i < 300; i++) {
    const captured = i * iv;
    const k = i % 10;
    const at = k < 3 ? captured - k * iv + 20 + 80 + k : captured + 20;
    const h = clock.due(captured, at) - at;
    if (i >= 150 && k >= 3) held.push(h);
  }
  assert.ok(iv + 80 < PLAYOUT_BACKLOG_GAP_MS);
  // The clumps' lateness is in the margin: the frames between them wait for it (a backlog would leave one display frame)
  const mean = held.reduce((a, b) => a + b, 0) / held.length;
  assert.ok(mean > PLAYOUT_MIN_MARGIN_MS + 20, `frames between the clumps held ${mean.toFixed(1)} ms on average`);
});

test("P4b review R1: a share's lowest rungs (10 and 5 fps) are no hole: their jitter is held for as at 30 fps", () => {
  // A text share at 30 fps runs 10 fps on level 4 and 5 fps on level 5: frames 100-200 ms apart,
  // over the bound by their spacing alone. 40 +-25 ms on the way, in order (the bench's jitnr link)
  for (const fps of [10, 5]) {
    const iv = 1000 / fps;
    const clock = new PlayoutClock();
    const j = jitter(13, 50);
    const ready: number[] = [];
    const due: number[] = [];
    for (let i = 0; i < 200; i++) {
      const captured = 5000 + i * iv;
      const at = captured + 15 + j();
      ready.push(at);
      due.push(clock.due(captured, at));
    }
    const steps = (xs: number[]) => xs.slice(51).map((x, i) => x - xs[50 + i]);
    assert.ok(sd(steps(ready)) > 8, `${fps} fps: arrivals wobble: sd ${sd(steps(ready)).toFixed(1)}`);
    // Taken for a backlog, every frame (5 fps) or the late ones (10 fps) were drawn as they came: sd 20 / 4 ms
    assert.ok(sd(steps(due)) < 2.5, `${fps} fps: draws keep the capture spacing: sd ${sd(steps(due)).toFixed(1)}`);
    for (let i = 0; i < due.length; i++) assert.ok(due[i] >= ready[i] && due[i] <= ready[i] + PLAYOUT_MAX_MS);
  }
});

test("P4b review N5: the first frame of a share, and the first after the clock starts over, are held by the clock", () => {
  const clock = new PlayoutClock();
  assert.equal(clock.due(0, 20), 20 + PLAYOUT_MIN_MARGIN_MS, "a share's first frame is no hole's backlog");
  clock.due(33, 53);
  // A hole: this frame comes 300 ms later than its spacing, a backlog, drawn as it comes...
  assert.equal(clock.due(66, 386), 386);
  assert.equal(clock.due(99, 387), 387);
  // ...and the clock starts over within it (a new decoder): the next frame is the clock's first
  clock.reset();
  assert.equal(clock.due(132, 400), 400 + PLAYOUT_MIN_MARGIN_MS);
});

/** Holds (due - ready) of `n` frames at 30 fps with jitter, captured from `from`, ready `transit` ms later. */
function run(clock: PlayoutClock, from: number, readyFrom: number, n: number, j: () => number): number[] {
  const held: number[] = [];
  for (let i = 0; i < n; i++) {
    const at = readyFrom + i * 33 + j();
    held.push(clock.due(from + i * 33, at) - at);
  }
  return held;
}

test("R8: a sharer clock that goes back, or one stamp far ahead, starts the clock over: frames are held again", () => {
  const inBound = (h: number[]) => h.every((x) => x >= 0 && x <= PLAYOUT_MAX_MS);
  const clock = new PlayoutClock();
  const j = jitter(3, 30);
  const before = run(clock, 50_000, 50_040, 60, j);
  assert.ok(before.slice(30).some((h) => h > 0), "jitter: frames are held");
  // The sharer's clock restarts 10 s lower while this sink lives
  const back = run(clock, 40_000, 52_100, 60, j);
  assert.ok(back.slice(30).some((h) => h > 0), "held again after the clock went back");
  assert.ok(inBound(back));
  // One stamp an hour ahead (a relay that lies): bounded, and forgotten at the next honest frame
  const at = 52_100 + 60 * 33;
  const lie = clock.due(40_000 + 3_600_000, at) - at;
  assert.ok(lie >= 0 && lie <= PLAYOUT_MAX_MS, `the lie held ${lie} ms`);
  const after = run(clock, 40_000 + 60 * 33, at + 33, 60, j);
  assert.ok(after.slice(30).some((h) => h > 0), "held again after the lie");
  assert.ok(inBound(after));
  // A frame encoded again keeps its capture time: drawn as it comes, the clock untouched
  const same = clock.due(40_000 + 119 * 33, at + 34 * 60);
  assert.equal(same, at + 34 * 60);
});

test("R12: at 60 fps the sink's ready queue holds every frame the clock may hold", () => {
  // The sink (video-sink.ts) in small: frames in order (the assembler's), an animation frame
  // every 16.7 ms draws the newest that is due (8 ms slack) and passes over the older ones.
  const x = jitter(11, 1);
  const clock = new PlayoutClock();
  const iv = 1000 / 60;
  const ready: number[] = [];
  let last = 0;
  let raf = 0;
  let most = 0;
  for (let i = 0; i < 3000; i++) {
    const captured = 10_000 + i * iv;
    // A skewed link: most frames on time, one in ten 100 ms late (behind a burst)
    const at = Math.max(last, captured + 30 + x() * 5 + (x() < 0.1 ? 100 : 0));
    last = at;
    for (; raf <= at; raf += iv) {
      let k = -1;
      while (k + 1 < ready.length && ready[k + 1] <= raf + 8) k++;
      ready.splice(0, k + 1);
    }
    ready.push(clock.due(captured, at));
    most = Math.max(most, ready.length);
  }
  assert.ok(most > 6, `the clock holds ${most} frames here (the old queue kept 6)`);
  assert.ok(most <= PLAYOUT_READY_FRAMES, `${most} frames wait, the queue keeps ${PLAYOUT_READY_FRAMES}`);
});

test("row 5.6: the picture is held to its sound, never the sound to the picture", () => {
  const now = 10_000;
  // Captured at 5 000 on the sharer's clock, due at 10 030 by the picture's own transit;
  // its sound is heard 50 ms after the picture would be shown: held to it
  assert.equal(heldToSound(10_030, 5_000, 5_080, now), 10_080);
  // The sound earlier than the picture: the picture is not drawn early, and nothing else moves
  assert.equal(heldToSound(10_030, 5_000, 4_990, now), 10_030);
  // No sound, an old sharer (no same_clock), no timestamp: the picture plays alone
  assert.equal(heldToSound(10_030, 5_000, null, now), 10_030);
  assert.equal(heldToSound(10_030, undefined, 5_080, now), 10_030);
  // Unauthenticated hints: at most SYNC_HOLD_MAX_MS from now, and a mapping a second later is ignored
  assert.equal(heldToSound(10_030, 5_000, 5_300, now), now + SYNC_HOLD_MAX_MS);
  assert.equal(heldToSound(10_030, 5_000, 6_500, now), 10_030);
});

test("row 5.6, desktop viewer: the app's sound offset (wall clock) is held to on the page's clock", () => {
  // The app's mixer: frames stamped 5 000 leave the mix at epoch 1 700 000 010 080
  const epochOffset = 1_700_000_010_080 - 5_000;
  const pageZero = 1_700_000_000_000; // the wall clock at the page clock's zero
  const offset = pageSoundOffset(epochOffset, pageZero);
  assert.equal(offset, 5_080);
  // So a frame captured at 5 000, due at 10 030 on the page, waits for its sound at 10 080
  assert.equal(heldToSound(10_030, 5_000, offset, 10_000), 10_080);
  // No sound heard lately (the app said null): the picture plays alone
  assert.equal(pageSoundOffset(null, pageZero), null);
  assert.equal(pageSoundOffset(Number.NaN, pageZero), null);
});
