// The real capture worklet (capture-worklet.js): a share's stereo sound (row 5.3) comes out as
// 960 interleaved pairs, left then right, each side from its own input channel; the microphone
// stays 960 mono samples.
//
// Run: node --test src/lib/capture-stereo.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

interface Proc {
  process(inputs: Float32Array[][]): boolean;
  port: { postMessage(m: unknown): void };
}
const g = globalThis as unknown as Record<string, unknown>;
let Processor: (new (o?: unknown) => Proc) | undefined;
g.AudioWorkletProcessor = class {
  port = { postMessage(_m: unknown) {}, onmessage: null };
};
g.registerProcessor = (_n: string, cls: new (o?: unknown) => Proc) => {
  Processor = cls;
};
g.currentTime = 2;
g.sampleRate = 48000;
await import("../web/backend/worklets/capture-worklet.js");

/** Frames posted after feeding `quanta` render quanta of these two channels. */
function frames(options: unknown, left: number, right: number, quanta = 16): Float32Array[] {
  const p = new Processor!(options);
  const posted: Float32Array[] = [];
  p.port.postMessage = (m: unknown) => posted.push((m as { pcm: Float32Array }).pcm);
  for (let q = 0; q < quanta; q++) {
    p.process([[new Float32Array(128).fill(left), new Float32Array(128).fill(right)]]);
  }
  return posted;
}

test("row 5.3: a stereo capture posts interleaved pairs, each side from its own channel", () => {
  const stereo = frames({ processorOptions: { channels: 2 } }, 0.5, -0.25);
  assert.equal(stereo.length, 2, "2048 samples a side: two whole frames");
  assert.equal(stereo[0].length, 2 * 960);
  for (let i = 0; i < 960; i++) {
    assert.equal(stereo[0][2 * i], 0.5);
    assert.equal(stereo[0][2 * i + 1], -0.25);
  }
  // The microphone: mono, its first channel only
  const mono = frames(undefined, 0.5, -0.25);
  assert.equal(mono[0].length, 960);
  assert.ok(mono[0].every((s) => s === 0.5));
});
