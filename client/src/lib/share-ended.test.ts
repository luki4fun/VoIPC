// W-3: the toast for a screen share that ended under us says why in words, never the relay's
// code ("Screen share ended: sharer_stopped" since 0.10.0).

import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { shareEndedLine } from "./share-ended.ts";

test("a share that ended under the viewer says why in plain words", () => {
  assert.equal(shareEndedLine("sharer_stopped"), "Screen share ended: the sharer stopped sharing");
  assert.equal(shareEndedLine("sharer_left"), "Screen share ended: the sharer is no longer in the channel");
  assert.equal(shareEndedLine("edge_lost"), "Screen share ended: the server that carried it to you went away");
  assert.equal(shareEndedLine("unsupported"), "Screen share ended: this device cannot play it");
});

test("a watch the viewer ended themselves is not announced", () => {
  assert.equal(shareEndedLine("requested"), null);
});

test("a code this app does not know yet still reads as words", () => {
  assert.equal(shareEndedLine("edge_moved_away"), "Screen share ended: edge moved away");
  // The browser backend's own reason is words already
  assert.equal(
    shareEndedLine("its picture is larger than VoIPC shows"),
    "Screen share ended: its picture is larger than VoIPC shows",
  );
});

test("every code the relay sends has its words", () => {
  // The relay's codes, read from its source, so a new one is not left to the fallback
  // Every source file, wherever the code that ends a watch lives
  const root = join(import.meta.dirname, "../../../crates/voipc-server/src");
  const files = readdirSync(root, { recursive: true, encoding: "utf8" }).filter((f) => f.endsWith(".rs") && !f.includes("tests"));
  const codes = new Set<string>();
  for (const file of files) {
    const src = readFileSync(join(root, file), "utf8");
    for (const m of src.matchAll(/StoppedWatchingScreenShare\s*\{\s*reason:\s*"([a-z_]+)"/g)) codes.add(m[1]);
  }
  assert.ok(codes.has("sharer_stopped") && codes.has("edge_lost"), [...codes].join(","));
  for (const code of codes) {
    const line = shareEndedLine(code);
    if (code === "requested") continue;
    assert.ok(line && !line.includes("_"), `${code}: ${line}`);
    assert.notEqual(line, `Screen share ended: ${code.replace(/_/g, " ")}`, `${code} has no words of its own`);
  }
});

test("the app's toast goes through the words", () => {
  const app = readFileSync(join(import.meta.dirname, "events/share.ts"), "utf8");
  const at = app.indexOf('"stopped-watching-screenshare"');
  assert.ok(at > 0);
  const handler = app.slice(at, at + 600);
  assert.match(handler, /shareEndedLine\(data\.reason\)/);
  assert.doesNotMatch(handler, /"Screen share ended: " \+ data\.reason/);
});
