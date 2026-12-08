// The browser's input gain and master volume ramp instead of stepping (1.15 T2.6, op F8): setting
// `.value` is an instant step since Chrome dropped AudioParam dezippering, so a slider moved
// during speech clicked and a drag buzzed.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({});", shortCircuit: true };
    }
    // Transform, not strip: these hold parameter properties (Capture's constructor)
    if (/\/web\/backend\/(audio|capture)\.ts$/.test(url)) {
      const source = stripTypeScriptTypes(readFileSync(fileURLToPath(url), "utf8"), { mode: "transform" });
      return { format: "module", source, shortCircuit: true };
    }
    return next(url, context);
  },
});
const { rampGain } = await import("./capture.ts");

/** An AudioParam that records what is scheduled on it. */
function param(start: number) {
  const calls: string[] = [];
  let v = start;
  return {
    calls,
    get value() {
      return v;
    },
    set value(x: number) {
      calls.push(`step ${x}`);
      v = x;
    },
    cancelScheduledValues: (t: number) => void calls.push(`cancel ${t}`),
    setValueAtTime: (x: number, t: number) => void calls.push(`hold ${x} ${t}`),
    setTargetAtTime: (x: number, t: number, tc: number) => void calls.push(`target ${x} ${t} ${tc}`),
  };
}

test("a gain change glides from where it is, never steps", () => {
  const p = param(1);
  rampGain(p as unknown as AudioParam, 0.5, 3);
  assert.deepEqual(p.calls, ["cancel 3", "hold 1 3", "target 0.5 3 0.01"]);
  assert.ok(!p.calls.some((c) => c.startsWith("step")), "no instant step");
});
