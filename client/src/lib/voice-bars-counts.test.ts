// The browser's connection-bar counts (mixer-worklet.js `countVoice`, 1.15.0), driven through
// the worklet's own pull loop with a stand-in for the wasm Opus decoder and the bench tap off,
// as in the app. The bars colour by what is heard: a frame rebuilt from the next packet's FEC
// is network loss but not concealed. Before 1.15.0 every such frame read as a hole, and a
// line that only knows FEC while the bench tap is on would bring that back without a sound.

import { test } from "node:test";
import assert from "node:assert/strict";

type Msg = Record<string, unknown>;
type Mixer = {
  opusWasm: unknown;
  tap: unknown;
  voiceCounts: number[];
  onMessage(m: Msg): void;
  pullFrame(): void;
};

// The worklet registers its processor on import; outside an AudioWorkletGlobalScope its base
// class is a stub, given here the message port the processor talks through.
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
const OPUS_PACKET = 0;
const OPUS_FEC = 1;
const OPUS_CONCEAL = 2;

/** A mixer with a decoder that always makes a frame and logs how it was asked to. */
function mixer(): { m: Mixer; modes: number[] } {
  assert.ok(MixerClass, "the worklet registered its processor");
  const m = new MixerClass({});
  const modes: number[] = [];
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
  assert.equal(m.tap, null, "the app's mixer has no bench tap");
  return { m, modes };
}

const packet = (source: number, sequence: number): Msg => ({
  type: "packet",
  source,
  sequence,
  opus: new Uint8Array([0x78, 1, 2, 3]),
});

/** Pulls until the source's queue is played out and the stall bridge has run. */
function playOut(m: Mixer, pulls = 12) {
  for (let i = 0; i < pulls; i++) m.pullFrame();
}

const count = (modes: number[], mode: number) => modes.filter((x) => x === mode).length;

test("a frame the next packet's FEC rebuilt is network loss, not concealed", () => {
  const { m, modes } = mixer();
  for (const seq of [1, 2, 3, 5, 6, 7]) m.onMessage(packet(7, seq)); // 4 never came
  playOut(m);
  const [frames, concealed, networkLost] = m.voiceCounts;
  assert.equal(count(modes, OPUS_FEC), 1, "packet 5 carried frame 4");
  assert.equal(networkLost, 1, "one packet was lost by the network");
  assert.equal(concealed, count(modes, OPUS_CONCEAL), "only what Opus concealed counts as heard");
  assert.ok(concealed >= 1, "the stall after the last packet is concealed (and not network loss)");
  assert.equal(frames, modes.length);
  assert.equal(count(modes, OPUS_PACKET), 6);
});

test("two packets lost in a row: the first is concealed, the second rebuilt; both are network loss", () => {
  const { m, modes } = mixer();
  for (const seq of [1, 2, 3, 6, 7, 8]) m.onMessage(packet(7, seq)); // 4 and 5 never came
  playOut(m);
  const [frames, concealed, networkLost] = m.voiceCounts;
  assert.equal(networkLost, 2);
  assert.equal(count(modes, OPUS_FEC), 1, "packet 6 carried frame 5; nothing carried frame 4");
  assert.equal(concealed, count(modes, OPUS_CONCEAL));
  assert.equal(frames, modes.length);
});

test("screen-share audio is not the call: it is never counted", () => {
  const { m, modes } = mixer();
  const share = 0x80000007;
  for (const seq of [1, 2, 3, 5, 6]) m.onMessage(packet(share, seq));
  playOut(m);
  assert.ok(modes.length > 0, "the share's audio was decoded");
  assert.deepEqual(m.voiceCounts, [0, 0, 0, 0, 0]);
});

// The call's stats panel (1.15 T5.1) reads the same pass: every lost frame is either
// rebuilt from the next packet's FEC or concealed, and a concealed frame with nothing
// buffered behind it is a stall rather than a loss. Counts only, and sent with the
// deepest voice lane's jitter target.
test("the stats panel's split: rebuilt or concealed, and a stall is a frame with nothing behind it", () => {
  const { m, modes } = mixer();
  const sent: Msg[] = [];
  (m as unknown as { port: { postMessage(x: Msg): void } }).port.postMessage = (x: Msg) => {
    sent.push(x);
  };
  for (const seq of [1, 2, 3, 6, 7, 8]) m.onMessage(packet(7, seq)); // 4 and 5 never came
  playOut(m, 25); // one stats report
  const [frames, concealed, networkLost, fec, stall] = m.voiceCounts;
  assert.equal(fec, count(modes, OPUS_FEC), "frame 5 rebuilt from packet 6");
  assert.equal(concealed, count(modes, OPUS_CONCEAL));
  assert.equal(networkLost, 2);
  assert.ok(stall >= 1, "the bridge after packet 8 is a stall");
  assert.ok(concealed - stall >= 1, "frame 4 is a loss concealed, not a stall");
  assert.ok(stall <= concealed && fec + concealed <= frames);
  const stats = sent.find((x) => x.type === "stats");
  assert.ok(stats, "the stats went out");
  assert.equal(stats.voiceFec, fec);
  assert.equal(stats.voiceStall, stall);
  assert.equal(typeof stats.jitter, "number");
});
