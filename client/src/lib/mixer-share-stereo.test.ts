// The real MixerProcessor (mixer-worklet.js): a share's sound plays in stereo (row 5.3). Its
// lane decodes on a stereo slot of the Opus wasm and keeps its sides apart (a placement is a
// balance, never a fold to mono); a voice stays mono on both sides; where a stereo share stops,
// each side decays from its own last sample.
//
// Run: node --test src/lib/mixer-share-stereo.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = Record<string, unknown>;
interface Proc {
  onMessage(m: Msg): void;
  pullFrame(): void;
  mixL: Float32Array;
  mixR: Float32Array;
  opusWasm: unknown;
}
const g = globalThis as unknown as Record<string, unknown>;
let Processor: (new (o: unknown) => Proc) | undefined;
g.AudioWorkletProcessor = class {
  port = { postMessage() {}, onmessage: null };
};
g.registerProcessor = (_n: string, cls: new (o: unknown) => Proc) => {
  Processor = cls;
};
g.currentTime = 5;
g.sampleRate = 48000;
await import("../web/backend/worklets/mixer-worklet.js");

const FRAME = 960;
const SHARER = 7;
const SCREEN = (0x80000000 | SHARER) >>> 0;
const LEFT = 0.4;
const RIGHT = -0.1;

/**
 * A stand-in for voipc-opus-wasm: a packet is one byte; a stereo slot "decodes" it to LEFT on the
 * left and RIGHT on the right, a mono slot to their mean; concealment repeats the last frame.
 */
function fakeOpus() {
  const memory = { buffer: new ArrayBuffer(1 << 16) };
  const slots = new Map<number, number>(); // slot -> channels
  let next = 1;
  const INPUT = 0;
  const OUTPUT = 4096;
  return {
    stereoSlots: 0,
    memory,
    opus_new() {
      slots.set(next, 1);
      return next++;
    },
    opus_new_stereo() {
      this.stereoSlots++;
      slots.set(next, 2);
      return next++;
    },
    opus_free(slot: number) {
      slots.delete(slot);
    },
    opus_input: () => INPUT,
    opus_output: () => OUTPUT,
    opus_decode(slot: number, len: number, mode: number) {
      const ch = slots.get(slot)!;
      const out = new Float32Array(memory.buffer, OUTPUT, FRAME * ch);
      if (mode === 2 || len === 0) return FRAME; // concealment: the last frame again
      for (let i = 0; i < FRAME; i++) {
        if (ch === 2) {
          out[2 * i] = LEFT;
          out[2 * i + 1] = RIGHT;
        } else {
          out[i] = (LEFT + RIGHT) / 2;
        }
      }
      return FRAME;
    },
  };
}

/** Each frame's [left, right] at `at` while `source` plays `frames` packets, then nothing more. */
function play(source: number, frames: number, pulls: number, at = 480) {
  const p = new Processor!({ processorOptions: {} });
  const opus = fakeOpus();
  p.opusWasm = opus;
  const out: { l: number; r: number; l0: number; r0: number }[] = [];
  for (let s = 0; s < pulls; s++) {
    if (s < frames) p.onMessage({ type: "packet", source, sequence: s, opus: new Uint8Array([1]) });
    p.pullFrame();
    (g.currentTime as number) += 0.02;
    out.push({ l: p.mixL[at], r: p.mixR[at], l0: p.mixL[0], r0: p.mixR[0] });
  }
  return { out, opus };
}

test("row 5.3: a share's sound keeps its two sides; a voice stays mono on both", () => {
  const share = play(SCREEN, 12, 12);
  assert.equal(share.opus.stereoSlots, 1, "the share's lane decodes on a stereo slot");
  const last = share.out[11];
  assert.ok(Math.abs(last.l - LEFT) < 1e-6 && Math.abs(last.r - RIGHT) < 1e-6, JSON.stringify(last));
  // A placement is a balance: the left side's gain moves the left only
  const p = new Processor!({ processorOptions: {} });
  p.opusWasm = fakeOpus();
  p.onMessage({ type: "spatial", gains: [[SCREEN, 0.5, 1, 1]] });
  for (let s = 0; s < 6; s++) {
    p.onMessage({ type: "packet", source: SCREEN, sequence: s, opus: new Uint8Array([1]) });
    p.pullFrame();
    (g.currentTime as number) += 0.02;
  }
  assert.ok(Math.abs(p.mixL[480] - LEFT * 0.5) < 1e-6 && Math.abs(p.mixR[480] - RIGHT) < 1e-6);
  // A voice: one decoder, the same on both sides
  const voice = play(SHARER, 12, 12);
  assert.equal(voice.opus.stereoSlots, 0);
  const v = voice.out[11];
  assert.ok(Math.abs(v.l - (LEFT + RIGHT) / 2) < 1e-6 && v.l === v.r, JSON.stringify(v));
});

test("row 5.3: where a stereo share stops, each side decays from its own last sample", () => {
  const { out } = play(SCREEN, 6, 40);
  // The tail: the frame whose middle is silent but whose start still decays
  const tail = out.find((f) => f.l === 0 && f.l0 !== 0);
  assert.ok(tail, "the share stops with a tail");
  const g0 = 1 - 1 / 96;
  assert.ok(Math.abs(tail.l0 - LEFT * g0) < 1e-6, `left ${tail.l0}`);
  assert.ok(Math.abs(tail.r0 - RIGHT * g0) < 1e-6, `right ${tail.r0}`);
});
