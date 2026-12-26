import assert from "node:assert/strict";
import test from "node:test";

await import("./stores/node-stores.mjs");
const { deviceWords } = await import("./device-notice-rules.ts");

const mic = (error: string, more = {}) => ({ device: "mic" as const, error, ...more });

test("a microphone that did not open says why and what happens next", () => {
  // cpal's own words on Windows and Linux, and the browser's (web/backend/capture.ts)
  const busy = "failed to build input stream: The requested device is temporarily busy. Another application or stream may be using it.";
  assert.equal(deviceWords(mic(busy), false).text, "Another program is using your microphone. VoIPC keeps trying.");
  assert.equal(deviceWords(mic("Microphone is in use by another application"), true).text, "Another program is using your microphone. Press the talk key to try again.");
  assert.equal(deviceWords(mic("No microphone found"), false).text, "VoIPC found no microphone. VoIPC keeps trying.");
  assert.equal(deviceWords(mic("snd_pcm_open: -5"), false).text, "Your microphone did not open. VoIPC keeps trying.");
});

test("a refusal is told apart, and says where to allow it", () => {
  const windows = "Windows is blocking the microphone: Settings → Privacy & security → Microphone, and let desktop apps use it";
  assert.deepEqual(deviceWords(mic(windows), false), { text: windows, refused: true });
  const browser = deviceWords(mic("Microphone access denied"), false);
  assert.ok(browser.refused);
  assert.match(browser.text, /address bar/);
  // Lost in the middle of a call because it was taken away: still a refusal
  assert.ok(deviceWords(mic("Android is blocking the microphone: allow it", { retrying: true }), false).refused);
});

test("a lost device says it comes back by itself", () => {
  assert.match(deviceWords(mic("capture device error", { retrying: true }), false).text, /as soon as it is back/);
  assert.match(deviceWords({ device: "speaker", error: "x", retrying: true }, false).text, /speakers or headset/);
});

test("the backends' own sentences stay as they are", () => {
  const own = "Yeti is not connected: using the default microphone";
  assert.equal(deviceWords(mic(own, { fallback: true }), false).text, own);
  // l4f-audio's, for a chosen microphone that is not there
  const native = 'the microphone "Yeti" is not connected: plug it back in, or choose another one in Settings';
  assert.equal(deviceWords(mic(native), false).text, `T${native.slice(1)}`);
});
