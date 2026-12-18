// Push-to-talk keeps the browser's microphone open between presses (1.15, T2.4), and the mic
// privacy rule settled in 1.14 holds by capture time: nothing that reached the graph while the
// key was up, or before a press, leaves; mute, deafen and leave stop the tracks.
//
// The engine's device open is stood in for (as d6-mic.test.ts does), the graph clock is a
// number the test moves, and frames go into `onCaptureFrame` the way the capture worklet posts
// them: 960 samples and the graph time of the first.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({ buildEotPacket: () => new Uint8Array(1) });", shortCircuit: true };
    }
    // Transform, not strip: these hold parameter properties (Capture's constructor)
    if (/\/web\/backend\/(audio|capture)\.ts$/.test(url)) {
      const source = stripTypeScriptTypes(readFileSync(fileURLToPath(url), "utf8"), { mode: "transform" });
      return { format: "module", source, shortCircuit: true };
    }
    return next(url, context);
  },
});
const { AudioEngine } = await import("./audio.ts");

(globalThis as any).AudioEncoder ??= class {};
(globalThis as any).AudioData ??= class {
  init: { data: Float32Array };
  constructor(init: { data: Float32Array }) {
    this.init = init;
  }
  close() {}
};

const FS = 48_000;
const FRAME = 960;

/** An engine in a voice room: what it encodes, the ends it sends, the microphones it opens. */
function room(reportedLatencyS = 0.02) {
  Object.defineProperty(navigator, "mediaDevices", {
    value: { enumerateDevices: async () => [{ label: "Mic", deviceId: "m", kind: "audioinput" }] },
    configurable: true,
  });
  const e = new AudioEngine() as any;
  const eots: number[] = [];
  const clock = { currentTime: 0 };
  e.ctx = {
    channelId: 5,
    sessionId: 1,
    nextVoiceSequence: () => 0,
    sendDatagram: (p: Uint8Array) => {
      if (p.length === 1) eots.push(clock.currentTime);
    },
    emit: () => {},
  };
  e.audioContext = clock;
  e.ensureGraph = async () => clock;
  const encoded: Float32Array[] = [];
  const encoders: { closed: boolean }[] = [];
  e.ensureEncoder = () => {
    if (!e.encoder) {
      const enc = {
        state: "configured",
        closed: false,
        encode: (d: any) => encoded.push(Float32Array.from(d.init.data)),
        flush: () => Promise.resolve(),
        close() {
          this.closed = true;
        },
      };
      encoders.push(enc);
      e.encoder = enc;
    }
    return e.encoder;
  };
  const opens: { closed: boolean; close(): void; latencyS(): number | null; onended: (() => void) | null }[] = [];
  e.openDevice = async () => {
    const cap = { closed: false, onended: null, close() { this.closed = true; }, latencyS: () => reportedLatencyS };
    opens.push(cap);
    return cap;
  };
  /** Frames from graph time `from` to `to` (s), each sample `f(t)`. */
  const play = (from: number, to: number, f: (t: number) => number) => {
    for (let t = from; t < to - 1e-9; t += FRAME / FS) {
      const pcm = new Float32Array(FRAME);
      for (let i = 0; i < FRAME; i++) pcm[i] = f(t + i / FS);
      e.onCaptureFrame({ pcm, levelDb: -20, t });
    }
  };
  return { e, eots, clock, encoded, encoders, opens, play };
}

const flush = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r));
};

test("a tone while the key is up never leaves, and a press opens after its latency", async () => {
  const { e, eots, clock, encoded, encoders, opens, play } = room();
  // first press: the microphone opens for it, all it captures is after the press
  await e.startTransmit();
  play(0, 0.2, () => 0.3);
  assert.equal(encoded.length, 10, "the press went out");
  // released at 0.2 s: the microphone and the encoder stay open
  clock.currentTime = 0.2;
  await e.stopTransmit();
  assert.equal(opens.length, 1);
  assert.ok(!opens[0].closed, "kept open between presses");
  // a loud tone (0.9) while the key is up
  const sentBefore = encoded.length;
  play(0.2, 1.0, () => 0.9);
  await flush();
  assert.equal(encoded.length, sentBefore, "nothing went out while the key was up");
  assert.equal(eots.length, 1, "the end, once the release's last frame was out");
  // second press at 1.0 s: the input's latency (20 ms reported, 50 ms at
  // least) and the margin first
  clock.currentTime = 1.0;
  await e.startTransmit();
  assert.equal(opens.length, 1, "no new getUserMedia for a press");
  const open = 1.0 + 0.05 + 0.01;
  // the tone goes on until the press's open point, then the voice (0.1)
  play(1.0, 1.3, (t) => (t < open ? 0.9 : 0.1));
  const press = encoded.slice(sentBefore);
  assert.ok(press.length > 0, "the press went out");
  const all = press.flatMap((f) => Array.from(f));
  assert.ok(all.every((s) => s <= 0.1 + 1e-6), "something from before the press went out");
  assert.ok(all.some((s) => s > 0.099), "the voice after it did");
  assert.equal(encoders.length, 1, "one encoder for both presses");
});

test("an under-reported input latency lets nothing from before the press out", async () => {
  // The browser says 10 ms; the samples really take 40 ms from the device to
  // the graph, so what reaches the graph until 1.04 s was captured before the
  // press at 1.0 s (review F3)
  const { e, clock, encoded, play } = room(0.01);
  await e.startTransmit();
  play(0, 0.2, () => 0.3);
  clock.currentTime = 0.2;
  await e.stopTransmit();
  play(0.2, 1.0, () => 0.9);
  await flush();
  const sentBefore = encoded.length;
  clock.currentTime = 1.0;
  await e.startTransmit();
  play(1.0, 1.3, (t) => (t < 1.04 ? 0.9 : 0.1));
  const all = encoded.slice(sentBefore).flatMap((f) => Array.from(f));
  assert.ok(all.length > 0, "the press went out");
  assert.ok(all.every((s) => s <= 0.1 + 1e-6), "audio captured before the press went out");
});

test("a release mid-frame: what reached the graph before it goes out, then the end", async () => {
  const { e, eots, clock, encoded, play } = room();
  await e.startTransmit();
  play(0, 0.1, () => 0.3);
  // the release comes in 5 ms into the next frame
  clock.currentTime = 0.105;
  await e.stopTransmit();
  // that frame: 0.3 before the release, 0.9 after it
  play(0.1, 0.2, (t) => (t < 0.105 ? 0.3 : 0.9));
  await flush();
  const last = encoded.at(-1)!;
  assert.equal(encoded.length, 6, "the release's frame went out, and none after it");
  assert.ok(Array.from(last).every((s) => s <= 0.3 + 1e-6), "nothing from after the release");
  assert.ok(last[0] > 0.29, "what came before it did");
  assert.equal(eots.length, 1);
});

test("mute stops the microphone even under a held key; unmute opens nothing until a press", async () => {
  const { e, eots, opens } = room();
  await e.startTransmit();
  await e.toggleMute();
  assert.ok(opens[0].closed, "muted: the microphone is off");
  assert.equal(e.encoder, null, "and its encoder");
  assert.equal(eots.length, 1, "the phrase ended");
  await e.toggleMute();
  assert.equal(opens.length, 1, "unmute alone opens nothing");
  await e.stopTransmit();
  await e.startTransmit();
  assert.equal(opens.length, 2, "the next press opens it again (cold)");
  assert.ok(!opens[1].closed);
});

test("deafen and leave stop an open microphone between presses", async () => {
  const { e, clock, opens } = room();
  await e.startTransmit();
  clock.currentTime = 0.5;
  await e.stopTransmit();
  assert.ok(!opens[0].closed);
  await e.toggleDeafen();
  assert.ok(opens[0].closed, "deafened: closed between presses");
  await e.toggleDeafen();
  await e.startTransmit();
  clock.currentTime = 1.0;
  await e.stopTransmit();
  assert.ok(!opens[1].closed);
  await e.closeForLeave();
  assert.ok(opens[1].closed, "leaving closes it");
});

test("voice activation keeps 1.14's rules: a stop closes the microphone", async () => {
  const { e, opens } = room();
  await e.setVoiceMode("vad");
  await e.startTransmit();
  await e.stopTransmit();
  assert.ok(opens[0].closed);
});
