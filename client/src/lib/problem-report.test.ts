// The report's text: what goes in with and without the details, and what is blanked in it.

import assert from "node:assert/strict";
import { test } from "node:test";

await import("./stores/node-stores.mjs");
// What Vite writes in (build-info.ts)
Object.assign(globalThis, { __APP_VERSION__: "1.18.0", __BUILD_HASH__: "abc", __BUILD_TIME__: "2026-12-23T09:00:00Z" });
const { bareReport, reportText } = await import("./problem-report.ts");

const g = {
  ...bareReport("a test"),
  details: "== App log ==\nthe log",
  known: [{ kind: "user" as const, values: ["Ada"] }],
};
const said = { words: "ada cannot hear me", about: "Ada is gone", contact: "ada@example.org", details: false };
const now = new Date("2026-12-23T10:00:00Z");

test("the details go along only when they are picked", () => {
  assert.doesNotMatch(reportText(g, said, now), /the log/);
  assert.match(reportText(g, { ...said, details: true }, now), /the log/);
});

test("names are blanked in the words, and the contact stays as it was typed", () => {
  const text = reportText(g, said, now);
  assert.match(text, /user-1 cannot hear me/);
  assert.match(text, /user-1 is gone/);
  assert.match(text, /== Contact ==\nada@example\.org/);
  assert.doesNotMatch(reportText(g, { ...said, contact: " " }, now), /Contact/);
});
