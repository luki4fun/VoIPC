// The real MixerProcessor (mixer-worklet.js): a share's sound tells the page which sender time
// it is playing (row 5.6), so the page can hold the share's picture to it.
//
// Run: node --test src/lib/mixer-share-sync.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = Record<string, unknown>;
interface Proc {
  onMessage(m: Msg): void;
  pullFrame(): void;
}
const g = globalThis as unknown as Record<string, unknown>;
const sent: Msg[] = [];
let Processor: (new (o: unknown) => Proc) | undefined;
g.AudioWorkletProcessor = class {
  port = { postMessage: (m: Msg) => sent.push(m), onmessage: null };
};
g.registerProcessor = (_n: string, cls: new (o: unknown) => Proc) => {
  Processor = cls;
};
g.currentTime = 5;
g.sampleRate = 48000;
await import("../web/backend/worklets/mixer-worklet.js");

const SCREEN = (0x80000000 | 7) >>> 0;

test("row 5.6: a share's sound reports the sender time of the frame it plays, at its graph time", () => {
  const p = new Processor!({ processorOptions: {} });
  const plays: Msg[] = [];
  for (let s = 0; s < 14; s++) {
    // Sender time 1 000 + 20 per frame
    p.onMessage({ type: "frame", source: SCREEN, sequence: s, ts: 1_000 + 20 * s, pcm: new Float32Array(960).fill(0.01) });
    sent.length = 0;
    p.pullFrame();
    for (const m of sent) if (m.type === "share-playing") plays.push({ ...m, now: g.currentTime });
    (g.currentTime as number) += 0.02;
  }
  assert.ok(plays.length >= 2, `reports: ${plays.length}`);
  for (const m of plays) {
    assert.equal(m.source, SCREEN);
    assert.equal(m.at, m.now, "stamped with the graph time it plays at");
  }
  // Consecutive reports five frames apart: 100 ms of sender time for 100 ms of graph time
  const [a, b] = plays;
  assert.equal((b.ts as number) - (a.ts as number), 100);
  assert.ok(Math.abs(((b.at as number) - (a.at as number)) * 1000 - 100) < 1e-6);
  // A voice lane never reports
  sent.length = 0;
  for (let s = 0; s < 8; s++) {
    p.onMessage({ type: "frame", source: 9, sequence: s, ts: 50 * s, pcm: new Float32Array(960).fill(0.01) });
    p.pullFrame();
  }
  assert.ok(!sent.some((m) => m.type === "share-playing" && m.source === 9));
});
