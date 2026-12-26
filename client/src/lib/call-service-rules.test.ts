import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { callService } from "./call-service-rules.ts";

const S = "h.example:9987";
const lounge = { server: S, name: "Lounge" };

test("the service stays up from the drop to the rejoin", () => {
  let up = callService(null, lounge, "connected");
  assert.deepEqual(up, { ...lounge, lost: false });
  up = callService(up, null, "reconnecting");
  assert.deepEqual(up, { ...lounge, lost: true });
  // Connected again, with the room's join still on its way
  up = callService(up, null, "connected");
  assert.deepEqual(up, { ...lounge, lost: true });
  assert.deepEqual(callService(up, lounge, "connected"), { ...lounge, lost: false });
});

test("it goes at once with a call that was left, or a server given up on", () => {
  const up = callService(null, lounge, "connected");
  assert.equal(callService(up, null, "connected"), null, "left");
  const lost = callService(up, null, "reconnecting");
  assert.equal(callService(lost, null, undefined), null, "Cancel, or five minutes with no answer");
  assert.equal(callService(lost, null, "disconnected"), null);
  assert.equal(callService(null, null, "reconnecting"), null, "no call, no service");
});

test("a call taken on another server meanwhile is the one it is up for", () => {
  const lost = callService(callService(null, lounge, "connected"), null, "reconnecting");
  const other = { server: "other:1", name: "Den" };
  assert.deepEqual(callService(lost, other, "reconnecting"), { ...other, lost: false });
});

test("a refused start can end nothing but itself", () => {
  // Android throws where an app in the background starts a service; uncaught, that ends the app
  const kt = readFileSync(join(import.meta.dirname, "../../src-tauri/gen/android/app/src/main/java/com/voipc/app/MainActivity.kt"), "utf8");
  const starts = [...kt.matchAll(/^.*\bstart(Foreground)?Service\(.*$/gm)].map((m) => m[0]).filter((l) => !/fun /.test(l));
  assert.ok(starts.length >= 2, "the calls were found at all");
  for (const line of starts) assert.match(line, /runCatching/, line);
});
