// The browser listener's jitter buffer, which lives in the mixer worklet. It is
// a port of l4f-audio's src/jitter.rs and these are ports of its tests, so
// the two suites (one per repository) hold the two to the same rules.
//
// `currentTime` stays 0 under Node, so every timed window reads as "just now";
// a buffer whose lastChange is still null is what lets a decay through.

import { test } from "node:test";
import assert from "node:assert/strict";
import { JitterBuffer, LOSS_DEPTH, LOST, SHED_AFTER } from "../web/backend/worklets/mixer-worklet.js";

const pcm = (v: number) => new Float32Array([v]);

test("a short stall is bridged with silence and the late frame still plays", () => {
  const jb = new JitterBuffer(2);
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  assert.deepEqual(jb.pop(), pcm(0));
  assert.deepEqual(jb.pop(), pcm(1));

  // Nothing there yet: concealed, and still expecting seq 2
  assert.equal(jb.pop(), LOST);
  assert.equal(jb.pop(), LOST);

  const late = pcm(2);
  jb.push(2, late);
  assert.equal(jb.pop(), late, "the late frame was given up on");
  assert.equal(jb.targetDelay, 3, "a bridged stall must deepen the cushion");

  // A speaker who stopped: conceal the tail, then go quiet
  for (let i = 0; i < 3; i++) assert.equal(jb.pop(), LOST);
  assert.equal(jb.pop(), null);
});

test("only a phrase with a frame to spare decays", () => {
  const jb = new JitterBuffer(3);
  for (let s = 0; s < 3; s++) jb.push(s, pcm(s));
  for (let s = 0; s < 3; s++) assert.deepEqual(jb.pop(), pcm(s));
  // Arrives into an empty buffer: this phrase ran dry
  jb.push(3, pcm(3));
  assert.deepEqual(jb.pop(), pcm(3));
  jb.reset();
  assert.equal(jb.targetDelay, 3, "a phrase that ran dry decayed");

  for (let s = 10; s < 13; s++) jb.push(s, pcm(s));
  assert.deepEqual(jb.pop(), pcm(10));
  jb.push(13, pcm(13)); // two still waiting
  while (jb.pop() instanceof Float32Array);
  jb.reset();
  assert.equal(jb.targetDelay, 2, "a phrase with a frame to spare did not decay");
});

test("a standing surplus is reported once a second", () => {
  const jb = new JitterBuffer(2);
  for (let s = 0; s < 7; s++) jb.push(s, pcm(s));
  for (let i = 0; i < SHED_AFTER; i++) {
    assert.equal(jb.takeSurplus(), false, `shed early, after ${i} pops`);
    jb.pop();
    jb.push(7 + i, pcm(7 + i));
  }
  assert.equal(jb.takeSurplus(), true);
  assert.equal(jb.takeSurplus(), false, "one shed per second, not one per frame");
});

test("a lost frame shows the packet after it, for its FEC (jitter.rs peek_next)", () => {
  const jb = new JitterBuffer(2);
  const opus = (v: number) => new Uint8Array([v]);
  jb.push(0, opus(0));
  jb.push(2, opus(2));
  assert.deepEqual(jb.pop(), opus(0));
  assert.equal(jb.pop(), LOST, "1 never arrived");
  assert.deepEqual(jb.peekNext(), opus(2), "2 carries 1's in-band FEC");
  assert.deepEqual(jb.pop(), opus(2));
  // A stall, with nothing after it: concealment, no FEC to take
  assert.equal(jb.pop(), LOST);
  assert.equal(jb.peekNext(), null);
});

// ── 1.15 depth rule (jitter.rs: loss look-ahead, end_buffering, backlog) ──

const at = (t: number) => {
  (globalThis as unknown as { currentTime: number }).currentTime = t;
};

test("a loss stall grows the target to the loss depth and no further", () => {
  at(0);
  const jb = new JitterBuffer(2);
  let seq = 0;
  for (let round = 0; round < 3; round++) {
    const n = jb.targetDelay;
    for (let i = 0; i < n; i++) jb.push(seq + i, pcm(i));
    for (let i = 0; i < n; i++) assert.ok(jb.pop() instanceof Float32Array);
    // seq + n is lost; the buffer is dry when it is due
    assert.equal(jb.pop(), LOST);
    jb.push(seq + n + 1, pcm(9));
    at(10 * (round + 1)); // past the grow cooldown
    assert.equal(jb.pop(), LOST, "the gap");
    assert.equal(jb.targetDelay, LOSS_DEPTH, `round ${round}`);
    jb.reset();
    seq += 20;
  }
  at(0);
});

test("a backlog after a rebuffer keeps the newest target + 1", () => {
  at(0);
  const jb = new JitterBuffer(2);
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  jb.pop();
  jb.pop();
  for (let i = 0; i < 3; i++) assert.equal(jb.pop(), LOST);
  assert.equal(jb.pop(), null, "re-buffering");
  for (const s of [...Array.from({ length: 18 }, (_, i) => i + 2), 9]) jb.push(s, pcm(s));
  assert.equal(jb.entries.length, 3);
  assert.equal(jb.targetDelay, 2, "a reordered backlog packet is not lateness");
  for (const want of [17, 18, 19]) assert.deepEqual(jb.pop(), pcm(want));
});

test("an end of transmission ends the wait for a full cushion", () => {
  const jb = new JitterBuffer(3);
  jb.push(7, pcm(7));
  assert.equal(jb.pop(), null);
  jb.endBuffering();
  assert.deepEqual(jb.pop(), pcm(7));
});

test("a running stream's depth follows a target that grew, and decays when calm", () => {
  at(0);
  const jb = new JitterBuffer(2);
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  assert.deepEqual(jb.pop(), pcm(0));
  jb.push(3, pcm(3));
  assert.deepEqual(jb.pop(), pcm(1));
  assert.equal(jb.pop(), LOST, "2 is missing and 3 is here");
  // 2 lands late: the target grows, and the running stream owes a frame
  jb.push(2, pcm(2));
  assert.equal(jb.targetDelay, 3);
  assert.equal(jb.pop(), LOST, "the owed frame");
  assert.equal(jb.stretched, true, "concealed, never from 3's FEC");
  assert.deepEqual(jb.pop(), pcm(3));
  assert.equal(jb.stretched, false);
  // Calm for DECAY_QUIET with a frame to spare: the target steps back down
  jb.push(4, pcm(4));
  jb.push(5, pcm(5));
  jb.minDepth = 1;
  at(30);
  assert.deepEqual(jb.pop(), pcm(4));
  assert.equal(jb.targetDelay, 2);
  at(0);
});

test("a running stream's depth follows its target only up to the loss depth", () => {
  at(0);
  const jb = new JitterBuffer(2);
  // A late packet at each target, a cooldown apart: owed frames, counted
  let seq = 0;
  const owed: number[] = [];
  for (let round = 0; round < 3; round++) {
    at(2 * round);
    jb.push(seq, pcm(seq));
    jb.push(seq + 1, pcm(seq + 1));
    jb.push(seq + 3, pcm(seq + 3));
    while (jb.entries.length > 0 && jb.pop() !== LOST) {
      /* play up to the hole */
    }
    jb.push(seq + 2, pcm(seq + 2)); // lands late: the target grows
    let n = 0;
    while (jb.pop() === LOST) n++;
    owed.push(n);
    seq += 4;
  }
  assert.deepEqual(owed, [1, 0, 0], "2 -> 3 owes a frame; 3 -> 4 and 4 -> 5 do not");
  assert.equal(jb.targetDelay, 5, "the target still rises (for the next re-buffer)");
  at(0);
});

test("nothing is owed when a lost frame cannot be concealed (WebCodecs mode)", () => {
  at(0);
  const jb = new JitterBuffer(2);
  jb.conceals = false;
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  assert.deepEqual(jb.pop(), pcm(0));
  jb.push(3, pcm(3));
  assert.deepEqual(jb.pop(), pcm(1));
  assert.equal(jb.pop(), LOST);
  jb.push(2, pcm(2));
  assert.equal(jb.targetDelay, 3);
  assert.deepEqual(jb.pop(), pcm(3), "no second (silent) hole");
});

// jitter.rs a_late_copy_of_a_played_frame_is_not_lateness
test("row 5.4: a late copy of a played frame is not lateness", () => {
  const jb = new JitterBuffer(2);
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  assert.deepEqual(jb.pop(), pcm(0));
  assert.deepEqual(jb.pop(), pcm(1));
  const target = jb.targetDelay;
  jb.lastChange = null;
  // The copies of 0 and 1 land after both played
  jb.push(0, pcm(0));
  jb.push(1, pcm(1));
  assert.equal(jb.lateCopies, 2);
  assert.equal(jb.targetDelay, target, "a copy is no reason for a deeper cushion");
  assert.equal(jb.owe, 0);

  // 2 and 3 are lost (concealed past), 4 plays; then 2 arrives: real lateness
  jb.push(4, pcm(4));
  jb.push(5, pcm(5));
  assert.equal(jb.pop(), LOST);
  assert.equal(jb.pop(), LOST);
  assert.deepEqual(jb.pop(), pcm(4));
  jb.lastChange = null;
  jb.push(2, pcm(2));
  assert.equal(jb.lateCopies, 2);
  assert.ok(jb.targetDelay > target, "a concealed frame coming late still deepens it");
});
