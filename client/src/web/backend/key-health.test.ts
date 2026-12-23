// ivy, 2026-12-22: twenty minutes of media that did not open, and a call view that looked
// healthy. Media that does not open is told once it has lasted longer than a join or a switch
// of epochs, and the room's keys are asked again while it does. The same rule, the same
// numbers, as the desktop app's `network/key_health/tests.rs`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync as read } from "node:fs";

const { Unreadable, UNREADABLE_AFTER_MS, ASK_EVERY_MS, QUIET_AFTER_MS } = await import("./key-health.ts");

test("media that does not open is told after three seconds and the keys asked every five", () => {
  const u = new Unreadable();
  assert.deepEqual(u.failed(4, 0), { told: false, ask: false }, "a switch of epochs");
  assert.deepEqual(u.failed(4, 2000), { told: false, ask: false });
  assert.equal(u.isTold(4), false);
  const at = UNREADABLE_AFTER_MS;
  assert.deepEqual(u.failed(4, at), { told: true, ask: true });
  assert.deepEqual(u.told(), [4]);
  assert.deepEqual(u.failed(4, at + 1000), { told: false, ask: false }, "told once, asked at its pace");
  assert.deepEqual(u.failed(4, at + ASK_EVERY_MS), { told: false, ask: true });
});

test("media that opens again ends it, and says so only if it was told", () => {
  const u = new Unreadable();
  u.failed(4, 0);
  assert.equal(u.opened(4), false, "never told: nothing to take back");
  u.failed(4, 0);
  u.failed(4, UNREADABLE_AFTER_MS);
  assert.equal(u.opened(4), true);
  assert.deepEqual(u.told(), []);
  assert.deepEqual(u.failed(4, UNREADABLE_AFTER_MS + 1000), { told: false, ask: false }, "its three seconds start over");
});

test("each sender is told by its own clock and the room is asked once", () => {
  const u = new Unreadable();
  u.failed(4, 0);
  u.failed(5, 1000);
  assert.deepEqual(u.failed(4, UNREADABLE_AFTER_MS), { told: true, ask: true });
  assert.deepEqual(u.failed(5, UNREADABLE_AFTER_MS + 1000), { told: true, ask: false });
  assert.deepEqual(u.told(), [4, 5]);
});

test("a sender gone quiet is let go, and another room forgets everyone", () => {
  const u = new Unreadable();
  u.failed(4, 0);
  const at = UNREADABLE_AFTER_MS;
  u.failed(4, at);
  assert.equal(u.sweep(at + 1000), false, "still coming");
  assert.equal(u.sweep(at + QUIET_AFTER_MS), true);
  assert.deepEqual(u.told(), []);
  u.failed(5, at);
  u.failed(5, at + UNREADABLE_AFTER_MS);
  assert.equal(u.forget(), true);
  assert.equal(u.forget(), false, "nobody left to take back");
  assert.equal(u.empty, true);
});

// Where the media modules report: every packet that does not open, and every one that does.
test("voice, share sound, the share and each camera tile report what does not open", () => {
  const src = (f: string) => read(new URL(f, import.meta.url), "utf8");
  const mixer = src("./mixer.ts");
  assert.match(mixer, /onVoicePacket[^]*?c\.keyHealth\.failed\(wasm\(\)\.mediaSender\(bytes\)[^]*?c\.keyHealth\.opened\(info\.session_id\)/);
  assert.match(mixer, /onScreenAudioPacket[^]*?c\.keyHealth\.failed\(wasm\(\)\.mediaSender\(bytes\)[^]*?c\.keyHealth\.opened\(info\.session_id\)/);
  const video = src("./video.ts");
  assert.match(video, /onVideoPacket[^]*?c\.keyHealth\.failed\(this\.sharerUserId[^]*?c\.keyHealth\.opened\(this\.sharerUserId\)/);
  // A share or a camera that does not open is asked for no keyframe: one would not open either
  assert.match(video, /requestKeyframe\(\): void \{[^}]*?if \(c\.keyHealth\.isTold\(this\.sharerUserId\)\) return;/);
  const cameras = src("./camera-view.ts");
  assert.match(cameras, /push\(bytes: Uint8Array\): void \{[^]*?s\.keyHealth\.failed\(this\.userId[^]*?s\.keyHealth\.opened\(this\.userId\)/);
  assert.match(cameras, /requestKeyframe\(\): void \{[^}]*?if \(this\.view\.s\.keyHealth\.isTold\(this\.userId\)\) return;/);
});
