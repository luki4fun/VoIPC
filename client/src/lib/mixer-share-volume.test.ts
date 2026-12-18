// The real MixerProcessor (mixer-worklet.js): a share's sound plays at the share sound's own
// volume (row 5.7), never at its sharer's voice volume.
//
// Run: node --test src/lib/mixer-share-volume.test.ts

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

const SHARER = 7;
const SCREEN = (0x80000000 | SHARER) >>> 0;
const LEVEL = 0.05;

/** What one source plays mid-frame after a steady few frames, with these volume messages. */
function played(source: number, volumes: Msg[]): number {
  const p = new Processor!({ processorOptions: {} });
  for (const m of volumes) p.onMessage(m);
  let out = 0;
  for (let s = 0; s < 12; s++) {
    p.onMessage({ type: "frame", source, sequence: s, pcm: new Float32Array(960).fill(LEVEL) });
    p.pullFrame();
    (g.currentTime as number) += 0.02;
    out = p.mixL[480];
  }
  return out;
}

test("row 5.7: a share's sound follows its own volume, not its sharer's voice volume", () => {
  const plain = played(SCREEN, []);
  assert.ok(plain > 0, "the share's sound plays");
  // The sharer's voice turned down: their share's sound is not
  const quietTalker = played(SCREEN, [{ type: "user-volume", userId: SHARER, gain: 0.25 }]);
  assert.ok(Math.abs(quietTalker - plain) < 1e-6, `${quietTalker} against ${plain}`);
  // The share's own volume moves it
  const halved = played(SCREEN, [{ type: "share-volume", gain: 0.5 }]);
  assert.ok(Math.abs(halved - plain * 0.5) < 1e-4, `${halved} against ${plain * 0.5}`);
  // And the sharer's voice keeps its own: the share's volume does not touch it
  const voice = played(SHARER, [{ type: "share-volume", gain: 0.5 }]);
  const voiceQuiet = played(SHARER, [{ type: "user-volume", userId: SHARER, gain: 0.25 }]);
  assert.ok(voice > 0 && Math.abs(voiceQuiet - voice * 0.25) < 1e-4, `${voiceQuiet} against ${voice * 0.25}`);
});
