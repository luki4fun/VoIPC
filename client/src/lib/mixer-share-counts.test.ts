// The browser's share-sound figures in the share's stats (row 6.1, W5 review R6): the real mixer
// worklet (mixer-worklet.js `countShare`) counts a watched share's sound on its own, driven
// through its pull loop with a stand-in for the wasm Opus decoder, and its "stats" message reaches
// `get_screen_share_stats`' fields through mixer.ts (`shareSoundOf`). The desktop's are
// network::tests' `the_call_stats_split_every_lost_frame_once`.
//
// Run: node --test src/lib/mixer-share-counts.test.ts

import { test } from "node:test";
import assert from "node:assert/strict";

import { shareSoundOf } from "./share-stats.ts";

type Msg = Record<string, unknown>;
type Mixer = {
  opusWasm: unknown;
  voiceCounts: number[];
  shareCounts: number[];
  port: { postMessage(x: Msg): void };
  onMessage(m: Msg): void;
  pullFrame(): void;
};

const scope = globalThis as unknown as Record<string, unknown>;
let MixerClass: (new (options: unknown) => Mixer) | null = null;
scope.AudioWorkletProcessor = class {
  port = { postMessage() {}, onmessage: null };
};
scope.registerProcessor = (_name: string, cls: new (options: unknown) => Mixer) => {
  MixerClass = cls;
};
await import("../web/backend/worklets/mixer-worklet.js");

const FRAME = 960;
const OPUS_CONCEAL = 2;
const SHARE = (0x80000000 | 7) >>> 0;

/** A mixer with a decoder that always makes a frame, logging how it was asked to, and the
 *  messages it posts. */
function mixer(): { m: Mixer; modes: number[]; sent: Msg[] } {
  assert.ok(MixerClass, "the worklet registered its processor");
  const m = new MixerClass({});
  const modes: number[] = [];
  const sent: Msg[] = [];
  m.opusWasm = {
    memory: { buffer: new ArrayBuffer(64 * 1024) },
    opus_new: () => 1,
    opus_free: () => {},
    opus_input: () => 0,
    opus_output: () => 8192,
    opus_decode: (_h: number, _len: number, mode: number) => {
      modes.push(mode);
      return FRAME;
    },
  };
  m.port.postMessage = (x: Msg) => {
    sent.push(x);
  };
  return { m, modes, sent };
}

const packet = (source: number, sequence: number): Msg => ({
  type: "packet",
  source,
  sequence,
  opus: new Uint8Array([0x78, 1, 2, 3]),
});

test("a watched share's sound is counted on its own: frames played, concealed, lost on the way", () => {
  const { m, modes, sent } = mixer();
  for (const seq of [1, 2, 3, 5, 6, 7]) m.onMessage(packet(SHARE, seq)); // 4 never came
  for (let i = 0; i < 25; i++) m.pullFrame(); // played out, and one stats report
  const [frames, concealed, netLost] = m.shareCounts;
  assert.equal(frames, modes.length, "every frame it played");
  assert.equal(netLost, 1, "packet 4, lost on the way");
  assert.equal(concealed, modes.filter((x) => x === OPUS_CONCEAL).length, "what Opus concealed");
  assert.ok(concealed >= 1, "the stall after the last packet");
  assert.deepEqual(m.voiceCounts, [0, 0, 0, 0, 0], "and none of it is the call's voice");
  // What the stats panel and "Copy diagnostics" read: the stats message, as mixer.ts maps it
  const stats = sent.filter((x) => x.type === "stats").pop();
  assert.ok(stats, "the stats went out");
  assert.deepEqual(shareSoundOf(stats as never), {
    sound_frames: frames,
    sound_lost: netLost,
    sound_concealed: concealed,
  });
});

test("a voice is not the share's sound, and a reset starts the share's counts afresh", () => {
  const { m } = mixer();
  for (const seq of [1, 2, 3]) m.onMessage(packet(7, seq));
  for (let i = 0; i < 12; i++) m.pullFrame();
  assert.deepEqual(m.shareCounts, [0, 0, 0], "the sharer's voice");
  for (const seq of [1, 2, 3]) m.onMessage(packet(SHARE, seq));
  for (let i = 0; i < 12; i++) m.pullFrame();
  assert.ok(m.shareCounts[0] > 0);
  m.onMessage({ type: "reset" });
  assert.deepEqual(m.shareCounts, [0, 0, 0]);
  // A worklet before 1.16 sends no share counts: none
  assert.deepEqual(shareSoundOf({}), { sound_frames: 0, sound_lost: 0, sound_concealed: 0 });
});
