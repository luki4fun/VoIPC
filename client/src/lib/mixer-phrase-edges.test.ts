// The real MixerProcessor (mixer-worklet.js), tick by tick, at a phrase's
// edges: what the jitter buffer's own tests cannot see because the lane glue
// (end of transmission, decoder mode) lives in the processor.
//
// Run: node --test src/lib/mixer-phrase-edges.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = Record<string, unknown>;
interface Proc {
  onMessage(m: Msg): void;
  pullFrame(): void;
  mixL: Float32Array;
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

const S = 7;
/** A flat PCM frame whose level names its sequence (WebCodecs mode: no wasm decoder). */
const level = (seq: number) => 0.01 * ((seq % 50) + 1);
const frame = (seq: number) => new Float32Array(960).fill(level(seq));

function lane() {
  const p = new Processor!({ processorOptions: {} });
  const push = (seq: number) => p.onMessage({ type: "frame", source: S, sequence: seq, pcm: frame(seq) });
  const eot = (sequence: number) => p.onMessage({ type: "eot", source: S, sequence });
  /** One 20 ms tick: the level it played mid-frame (0: nothing). */
  const tick = () => {
    p.pullFrame();
    (g.currentTime as number) += 0.02;
    return Math.round(p.mixL[480] * 1000) / 1000;
  };
  return { push, eot, tick };
}

test("a late unsequenced end keeps the next phrase's cushion", () => {
  // A 1.14 desktop talker (its end carries 0) on VAD: the end of phrase 1
  // reaches us after phrase 2's first packet (QUIC datagrams reorder)
  const { push, eot, tick } = lane();
  for (let s = 0; s < 10; s++) {
    push(s);
    tick();
  }
  for (let k = 0; k < 6; k++) tick(); // dry: bridged, then re-buffering
  push(10);
  eot(0);
  const played = [tick(), tick()];
  for (let s = 11; s < 15; s++) {
    push(s);
    played.push(tick());
  }
  // Two frames of cushion, then 10, 11, 12, 13 in a row: no hole, no drain
  assert.deepEqual(played, [0, 0, level(10), level(11), level(12), level(13)]);
});

test("without the wasm decoder a late packet owes no silent frame", () => {
  const { push, tick } = lane();
  const played: number[] = [];
  push(0);
  push(1);
  played.push(tick());
  push(3);
  played.push(tick());
  played.push(tick()); // 2 is missing: silence (nothing conceals it)
  push(2); // 2 lands late: the target grows
  for (const s of [4, 5, 6]) {
    push(s);
    played.push(tick());
  }
  assert.deepEqual(played, [level(0), level(1), 0, level(3), level(4), level(5)]);
});
