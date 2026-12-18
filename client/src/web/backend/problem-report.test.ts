// The browser's half of the problem report (problem-report.ts): its device list reads what the
// browser lists and never asks for the microphone, which would raise a prompt and open it.

import { test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    // The camera's and the wasm's modules hold the call and the codec, which the list needs not
    if (url.endsWith("/web/backend/camera.ts")) {
      return { format: "module", source: "export class Camera { static support() { return null; } }", shortCircuit: true };
    }
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const loadWasm = async () => ({});", shortCircuit: true };
    }
    return next(url, context);
  },
});
const { problemReportDevices, HIDDEN_NAME } = await import("./problem-report.ts");

/** A browser whose devices are `list`; counts each ask for a device. */
function browser(list: Partial<MediaDeviceInfo>[]): { asked: number } {
  const seen = { asked: 0 };
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      mediaDevices: {
        enumerateDevices: async () => list,
        getUserMedia: async () => {
          seen.asked++;
          throw new Error("no device in a test");
        },
      },
    },
  });
  return seen;
}

test("names the browser hides say so, and no device is asked for", async () => {
  // Chromium before a microphone or camera was allowed: one entry each, no ids, no names
  const seen = browser([
    { kind: "audioinput", deviceId: "", label: "" },
    { kind: "audiooutput", deviceId: "", label: "" },
    { kind: "videoinput", deviceId: "", label: "" },
  ]);
  const got = await problemReportDevices();
  assert.deepEqual(got, {
    inputs: [{ name: HIDDEN_NAME, is_default: true }],
    outputs: [{ name: HIDDEN_NAME, is_default: true }],
    cameras: [{ label: HIDDEN_NAME }],
  });
  assert.equal(seen.asked, 0, "getUserMedia never runs for a report");
});

test("names the browser gives are listed as they are, the default marked", async () => {
  const seen = browser([
    { kind: "audioinput", deviceId: "default", label: "Default - Headset" },
    { kind: "audioinput", deviceId: "a1", label: "Headset" },
    { kind: "audiooutput", deviceId: "o1", label: "Speakers" },
    { kind: "videoinput", deviceId: "v1", label: "Webcam" },
  ]);
  const got = await problemReportDevices();
  assert.deepEqual(got.inputs, [
    { name: "Default - Headset", is_default: true },
    { name: "Headset", is_default: false },
  ]);
  assert.deepEqual(got.outputs, [{ name: "Speakers", is_default: true }]);
  assert.deepEqual(got.cameras, [{ label: "Webcam" }]);
  assert.equal(seen.asked, 0);
});

test("a browser that lists nothing gives empty lists", async () => {
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: {} });
  assert.deepEqual(await problemReportDevices(), { inputs: [], outputs: [], cameras: [] });
});
