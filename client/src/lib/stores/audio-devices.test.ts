// The audio setup's re-pick for a saved device that is not connected (d6: the saved
// microphone is never swapped for the default) came up with an empty box: the picker's value
// was the missing device's name, and no option had it.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";

await import("./node-stores.mjs");
const { deviceChoice, deviceLabel } = await import("./audio-devices.ts");

const list = [
  { name: "Built-in Audio", is_default: true },
  { name: "USB Headset", is_default: false },
];

test("a saved microphone that is not connected shows in the picker as such", () => {
  assert.deepEqual(deviceChoice(list, "Lane Headset Not Here", true), {
    value: "Lane Headset Not Here",
    missing: "Lane Headset Not Here",
  });
  // With no device at all, it is still what the box shows
  assert.deepEqual(deviceChoice([], "Lane Headset Not Here", true), {
    value: "Lane Headset Not Here",
    missing: "Lane Headset Not Here",
  });
});

test("ALSA's default is the system's default in words", () => {
  assert.equal(deviceLabel({ name: "default", is_default: true }), "System default");
  assert.equal(deviceLabel({ name: "USB Headset", is_default: true }), "USB Headset (Default)");
  assert.equal(deviceLabel({ name: "hw:CARD=PCH,DEV=0", is_default: false }), "hw:CARD=PCH,DEV=0");
});

test("a connected or unsaved device picks as before", () => {
  assert.deepEqual(deviceChoice(list, "USB Headset", true), { value: "USB Headset", missing: null });
  assert.deepEqual(deviceChoice(list, "", true), { value: "Built-in Audio", missing: null });
  assert.deepEqual(deviceChoice([], "", true), { value: "", missing: null });
});

// Review of the first-run mic item: the audio setup's input step shows before the lists have
// loaded, and a connected saved microphone flashed "is not connected" until they did.
test("nothing is missing before the lists have loaded", async () => {
  assert.deepEqual(deviceChoice([], "USB Headset", false), { value: "USB Headset", missing: null });
  assert.deepEqual(deviceChoice(list, "Lane Headset Not Here", false), {
    value: "Lane Headset Not Here",
    missing: null,
  });
  // `loadDevices` is what says they have
  const { devicesLoaded, loadDevices } = await import("./audio-devices.ts");
  const { get } = await import("svelte/store");
  const g = globalThis as { __answer?: (command: string) => unknown };
  g.__answer = () => list;
  try {
    assert.equal(get(devicesLoaded), false);
    await loadDevices();
    assert.equal(get(devicesLoaded), true);
  } finally {
    delete g.__answer;
  }
});

test("the audio setup lists a missing device and says it is not connected", () => {
  const src = readFileSync(join(import.meta.dirname, "../components/AudioSetup.svelte"), "utf8");
  for (const [pick, label] of [["mic", "Microphone"], ["speakers", "Speakers"]]) {
    const at = src.indexOf(`aria-label="${label}"`);
    assert.ok(at > 0, label);
    const select = src.slice(at, src.indexOf("</select>", at));
    assert.match(select, new RegExp(`value=\\{${pick}\\.value\\}`), label);
    assert.match(select, new RegExp(`<option value=\\{${pick}\\.missing\\} disabled>\\{${pick}\\.missing\\} \\(not connected\\)</option>`), label);
    assert.match(src, new RegExp(`\\{#if ${pick}\\.missing\\}\\s*<p class="hint warn">“\\{${pick}\\.missing\\}” is not connected`), label);
  }
  assertLoadedRule(src);
});

/** Both pickers ask `deviceChoice` with the lists' own "loaded". */
function assertLoadedRule(src: string): void {
  assert.match(src, /const mic = \$derived\(deviceChoice\(\$inputDevices, \$inputDevice, \$devicesLoaded\)\)/);
  assert.match(src, /const speakers = \$derived\(deviceChoice\(\$outputDevices, \$outputDevice, \$devicesLoaded\)\)/);
}

// Review of the first-run mic item: the backend's "the microphone … is not connected: … choose
// another one in Settings" sent the user to a Settings box as blank as the audio setup's was.
test("Settings lists a missing device and says it is not connected", () => {
  const src = readFileSync(join(import.meta.dirname, "../components/settings/VoiceTab.svelte"), "utf8");
  for (const [pick, change] of [["mic", "changeInputDevice"], ["speakers", "changeOutputDevice"]]) {
    const at = src.indexOf(`onchange={${change}}`);
    assert.ok(at > 0, change);
    const open = src.lastIndexOf("<select", at);
    const select = src.slice(open, src.indexOf("</select>", at));
    assert.match(select, new RegExp(`^<select value=\\{${pick}\\.value\\}`), pick);
    assert.match(select, new RegExp(`<option value=\\{${pick}\\.missing\\} disabled>\\{${pick}\\.missing\\} \\(not connected\\)</option>`), pick);
    const before = src.slice(src.lastIndexOf("<h4>", open), open);
    assert.match(before, new RegExp(`\\{#if ${pick}\\.missing\\}\\s*<span class="toggle-hint device-missing" role="note">“\\{${pick}\\.missing\\}” is not connected`), pick);
  }
  assertLoadedRule(src);
});
