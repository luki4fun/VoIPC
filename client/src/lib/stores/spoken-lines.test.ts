// What a screen reader is told of the open conversation (stores/spoken-lines.ts).

import { test, beforeEach, mock } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { sayNew, spokenLines } = await import("./spoken-lines.ts");

let open = true;
const say = (from: string, content: string) => sayNew(() => open, from, { content });

beforeEach(() => {
  open = true;
});

test("one line at once, the next ones together once it was heard, then nothing is left (DAY-7)", (t) => {
  mock.timers.enable({ apis: ["setTimeout"] });
  t.after(() => mock.timers.reset());
  say("tom#1234", "**hi**");
  assert.deepEqual(get(spokenLines), ["tom: hi"]);
  say("tom#1234", "are you there?");
  say("ann#0002", "the end is ||he dies||");
  assert.deepEqual(get(spokenLines), ["tom: hi"], "not over the one being said");
  mock.timers.tick(3000);
  assert.deepEqual(get(spokenLines), ["tom: are you there?", "ann: the end is spoiler"]);
  // A message with a timer must not stay on the page after it is gone
  mock.timers.tick(3000);
  assert.deepEqual(get(spokenLines), []);
  // The same words twice are two messages: said twice
  let told = 0;
  const stop = spokenLines.subscribe(() => told++);
  say("tom#1234", "ok");
  mock.timers.tick(3000);
  say("tom#1234", "ok");
  stop();
  assert.equal(told, 4, "the first look, ok, nothing, ok");
  mock.timers.tick(3000);
});

test("a busy channel is counted, not read out", (t) => {
  mock.timers.enable({ apis: ["setTimeout"] });
  t.after(() => mock.timers.reset());
  for (let i = 0; i < 9; i++) say(i % 2 ? "tom#0001" : "ann#0002", `line ${i}`);
  mock.timers.tick(3000);
  assert.deepEqual(get(spokenLines), ["8 new messages, the last from ann"]);
  mock.timers.tick(3000);
});

test("nothing of a conversation that is not on screen, nor of one left meanwhile", (t) => {
  mock.timers.enable({ apis: ["setTimeout"] });
  t.after(() => mock.timers.reset());
  open = false;
  say("tom#0001", "elsewhere");
  assert.deepEqual(get(spokenLines), []);
  open = true;
  say("tom#0001", "one");
  say("tom#0001", "two");
  open = false;
  mock.timers.tick(3000);
  assert.deepEqual(get(spokenLines), []);
});
