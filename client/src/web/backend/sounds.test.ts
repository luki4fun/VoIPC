// The cues play on the output chosen in Settings, as the call does.
//
// audio.ts holds parameter properties, which Node's type stripping does not run: loaded in
// transform mode, with wasm.ts as a stand-in (d6-mic.test.ts).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) return { format: "module", source: "export const wasm = () => ({});", shortCircuit: true };
    if (/\/web\/backend\/(audio|capture)\.ts$/.test(url)) {
      const source = stripTypeScriptTypes(readFileSync(fileURLToPath(url), "utf8"), { mode: "transform" });
      return { format: "module", source, shortCircuit: true };
    }
    return next(url, context);
  },
});

/** Where each cue came out: the sink its context was on as it started. */
const played: string[] = [];
let refuse = false;
class FakeContext {
  state = "running";
  currentTime = 0;
  sink = "";
  destination = {};
  async setSinkId(id: string) {
    if (refuse) throw new DOMException("no", "NotAllowedError");
    this.sink = id;
  }
  createOscillator() {
    return { frequency: {}, connect: (n: unknown) => n, start: () => played.push(this.sink), stop() {} };
  }
  createGain() {
    return { gain: { setValueAtTime() {}, exponentialRampToValueAtTime() {} }, connect: (n: unknown) => n };
  }
}
(globalThis as any).AudioContext = FakeContext;
let outputs = [{ label: "Speakers", deviceId: "s" }, { label: "Headset", deviceId: "h" }];
Object.defineProperty(navigator, "mediaDevices", {
  value: { enumerateDevices: async () => outputs.map((d) => ({ ...d, kind: "audiooutput" })) },
  configurable: true,
});

const { audio } = await import("./audio.ts");
const { playCue } = await import("./sounds.ts");
const cue = async () => {
  played.length = 0;
  await playCue([[440, 0]]);
  return played[0];
};

test("a cue follows the chosen output, and the default where there is none", async () => {
  assert.equal(await cue(), "", "nothing chosen");
  await audio.setOutputDevice("Headset");
  assert.equal(await cue(), "h");
  await audio.setOutputDevice("Speakers");
  assert.equal(await cue(), "s", "the choice changed");
  outputs = outputs.slice(1);
  assert.equal(await cue(), "", "unplugged");
});

test("a browser that cannot, or will not, still plays it", async (t) => {
  t.mock.method(console, "warn", () => {});
  await audio.setOutputDevice("Headset");
  refuse = true;
  assert.equal(await cue(), "");
  delete (FakeContext.prototype as any).setSinkId;
  assert.equal(await cue(), "");
});
