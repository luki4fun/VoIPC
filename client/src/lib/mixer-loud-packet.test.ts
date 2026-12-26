// The real MixerProcessor (mixer-worklet.js): a packet that decodes to far over full scale, which
// only a changed client sends, plays no louder than a real voice can, so turning that person down
// helps and the limiter leaves everybody else alone (l4f-audio `decoder::MAX_SAMPLE` in the apps).
//
// Run: node --test src/lib/mixer-loud-packet.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = Record<string, unknown>;
interface Proc {
  onMessage(m: Msg): void;
  opusDecode(src: unknown, bytes: Uint8Array | null, mode: number): Float32Array | null;
  pullFrame(): void;
  mixL: Float32Array;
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

/** A stand-in for voipc-opus-wasm: a packet is one byte, which names the frame it decodes to. */
function fakeOpus(frames: Record<number, number[]>) {
  const memory = { buffer: new ArrayBuffer(1 << 16) };
  return {
    memory,
    opus_new: () => 1,
    opus_free() {},
    opus_input: () => 0,
    opus_output: () => 4096,
    opus_decode() {
      const frame = frames[new Uint8Array(memory.buffer)[0]];
      const out = new Float32Array(memory.buffer, 4096, FRAME);
      for (let i = 0; i < FRAME; i++) out[i] = frame[i % frame.length];
      return FRAME;
    },
  };
}

test("a decoded frame is bounded and otherwise left alone", () => {
  const p = new Processor!({ processorOptions: {} });
  p.opusWasm = fakeOpus({ 1: [0, 0.5, -1, 1.75, 1000, -1e9, NaN, Infinity] });
  for (const mode of [0, 1, 2]) {
    const pcm = p.opusDecode({ opus: 0, share: false }, mode === 2 ? null : new Uint8Array([1]), mode)!;
    assert.deepEqual([...pcm.slice(0, 8)], [0, 0.5, -1, 1.75, 2, -2, 0, 0], `mode ${mode}`);
  }
});

test("somebody a thousand times too loud, turned down, leaves the others as they were", () => {
  const LOUD = 7;
  const QUIET = 8;
  const p = new Processor!({ processorOptions: {} });
  p.opusWasm = fakeOpus({ [LOUD]: [1000], [QUIET]: [0.1] });
  p.onMessage({ type: "user-volume", userId: LOUD, gain: 0.01 });
  for (let s = 0; s < 12; s++) {
    for (const source of [LOUD, QUIET]) {
      p.onMessage({ type: "packet", source, sequence: s, opus: new Uint8Array([source]) });
    }
    p.pullFrame();
    (g.currentTime as number) += 0.02;
  }
  // 0.1 of the quiet one and 2 x 0.01 of the loud one: nothing for the limiter to do
  assert.ok(Math.abs(p.mixL[480] - 0.12) < 1e-6, `the mix is at ${p.mixL[480]}`);
});

test("a frame the page decoded itself (WebCodecs, no wasm decoder) is bounded as well", () => {
  const LOUD = 7;
  const QUIET = 8;
  const p = new Processor!({ processorOptions: {} });
  p.opusWasm = null;
  p.onMessage({ type: "user-volume", userId: LOUD, gain: 0.01 });
  for (let s = 0; s < 12; s++) {
    for (const [source, level] of [[LOUD, 1000], [QUIET, 0.1]]) {
      p.onMessage({ type: "frame", source, sequence: s, pcm: new Float32Array(FRAME).fill(level) });
    }
    p.pullFrame();
    (g.currentTime as number) += 0.02;
  }
  assert.ok(Math.abs(p.mixL[480] - 0.12) < 1e-6, `the mix is at ${p.mixL[480]}`);
});
