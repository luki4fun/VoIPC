// The AudioContext watch and the device-change rules (1.15 T5.2), with a
// stand-in context: what the page does when the browser stops its sound.
//
// Run: node --test src/web/backend/audio-lifecycle.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";
import { ContextWatch, inputComesBack, isListed, outputChange, type DeviceLike } from "./audio-lifecycle.ts";

type State = "running" | "suspended" | "interrupted" | "closed";

/** A context whose resume() works only while `gesture` (as the autoplay policy) or never while interrupted. */
function fakeContext(start: State) {
  const c = {
    state: start as State,
    gesture: false,
    interrupted: false,
    resumes: 0,
    onstatechange: null as (() => unknown) | null,
    resume(): Promise<void> {
      c.resumes++;
      if (c.gesture && !c.interrupted && c.state !== "closed") c.set("running");
      // Without a gesture the browser neither resumes nor rejects
      return c.state === "running" ? Promise.resolve() : new Promise(() => {});
    },
    set(s: State) {
      c.state = s;
      c.onstatechange?.();
    },
  };
  return c;
}

const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

function watched(start: State, inCall = true) {
  const ac = fakeContext(start);
  const said: boolean[] = [];
  let armed = 0;
  const call = { on: inCall };
  const w = new ContextWatch(
    ac as never,
    () => call.on,
    (b) => said.push(b),
    () => armed++,
    10,
  );
  return { ac, said, call, w, armed: () => armed };
}

test("a context the system suspends mid-call is resumed, and no banner shows when that works", async () => {
  const { ac, said } = watched("running");
  ac.gesture = true; // resuming is allowed (the page had a gesture)
  ac.set("suspended");
  await wait(30);
  assert.equal(ac.state, "running");
  assert.ok(ac.resumes >= 1);
  assert.deepEqual(said, []);
});

test("a stop that needs a click shows the banner, arms the gesture, and the click clears it", async () => {
  const { ac, said, armed, w } = watched("running");
  ac.set("suspended");
  await wait(30);
  assert.equal(ac.state, "suspended");
  assert.deepEqual(said, [true]);
  assert.equal(armed(), 1);
  assert.equal(w.isBlocked, true);
  // The click: the armed handler resumes inside the gesture
  ac.gesture = true;
  void ac.resume();
  assert.equal(ac.state, "running");
  assert.deepEqual(said, [true, false]);
  assert.equal(w.isBlocked, false);
});

test("an interruption (Safari, phones) is treated like a suspend", async () => {
  const { ac, said } = watched("running");
  ac.interrupted = true;
  ac.set("interrupted");
  await wait(30);
  assert.deepEqual(said, [true]);
  ac.interrupted = false;
  ac.set("running");
  assert.deepEqual(said, [true, false]);
});

test("out of a call nothing is resumed and no banner shows; leaving clears one", async () => {
  const idle = watched("running", false);
  idle.ac.set("suspended");
  await wait(30);
  assert.equal(idle.ac.resumes, 0);
  assert.deepEqual(idle.said, []);

  const { ac, said, call, w } = watched("running");
  ac.set("suspended");
  await wait(30);
  assert.deepEqual(said, [true]);
  call.on = false;
  w.check(); // detach
  assert.deepEqual(said, [true, false]);
});

test("a join on a context that never ran (a reload rejoined the call) asks for the click", async () => {
  const { said, w } = watched("suspended");
  w.check(); // ensureGraph after attach
  await wait(30);
  assert.deepEqual(said, [true]);
});

test("a closed context is left alone; a resume that lands before the wait ends shows nothing", async () => {
  const closed = watched("running");
  closed.ac.set("closed");
  await wait(30);
  assert.equal(closed.ac.resumes, 0);
  assert.deepEqual(closed.said, []);

  const late = watched("running");
  late.ac.set("suspended");
  late.ac.state = "running"; // the system gave it back on its own, without an event yet
  await wait(30);
  assert.deepEqual(late.said, []);
});

test("dispose stops the watch and drops the banner", async () => {
  const { ac, said, w } = watched("running");
  ac.set("suspended");
  await wait(30);
  w.dispose();
  assert.deepEqual(said, [true, false]);
  assert.equal(ac.onstatechange, null);
});

const dev = (kind: MediaDeviceKind, label: string): DeviceLike => ({ kind, label });

test("devices are found by the name Settings shows, unnamed ones by their number", () => {
  const list = [dev("audioinput", "Headset"), dev("audioinput", ""), dev("audiooutput", "Speakers")];
  assert.equal(isListed(list, "audioinput", "Headset"), true);
  assert.equal(isListed(list, "audioinput", "Microphone 2"), true);
  assert.equal(isListed(list, "audiooutput", "Headset"), false);
  assert.equal(isListed(list, "audiooutput", null), true);
});

test("the chosen output: gone is said once, back is said, and no labels says nothing", () => {
  const with_ = [dev("audiooutput", "Default"), dev("audiooutput", "Headset")];
  const without = [dev("audiooutput", "Default")];
  assert.equal(outputChange(without, "Headset", null), "gone");
  assert.equal(outputChange(without, "Headset", "Headset"), null);
  assert.equal(outputChange(with_, "Headset", "Headset"), "back");
  assert.equal(outputChange(with_, "Headset", null), null);
  assert.equal(outputChange(without, null, null), null);
  // Before a microphone grant every label is empty: nothing can be judged
  assert.equal(outputChange([dev("audiooutput", ""), dev("audiooutput", "")], "Headset", null), null);
});

test("a capture moves to the chosen microphone only when it opened on the default and the chosen one is back", () => {
  const back = [dev("audioinput", "Default"), dev("audioinput", "Headset")];
  const gone = [dev("audioinput", "Default")];
  assert.equal(inputComesBack(back, "Headset", true, false), true);
  // Already on it, or nothing open (no microphone opens from a device change), or not back
  assert.equal(inputComesBack(back, "Headset", true, true), false);
  assert.equal(inputComesBack(back, "Headset", false, false), false);
  assert.equal(inputComesBack(gone, "Headset", true, false), false);
  // No choice: the default is the choice
  assert.equal(inputComesBack(back, null, true, false), false);
  // A capture on the chosen microphone that goes never moves to the default here
  assert.equal(inputComesBack(gone, "Headset", true, true), false);
});
