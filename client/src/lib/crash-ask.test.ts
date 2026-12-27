// The toast after a crash: only with proof and an inbox, and once per crash.

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";

await import("./stores/node-stores.mjs");
const { askAboutCrash } = await import("./crash-ask.ts");
const { notifications } = await import("./stores/notifications.ts");
const { uiPrefs } = await import("./stores/ui-prefs.ts");
const { defaultUiPrefs } = await import("./ui-prefs.ts");

const page = globalThis as { __answer?: (command: string) => unknown };
const answer = (inbox: unknown, crash: string | null) => {
  page.__answer = (command) => (command === "problem_report_inbox" ? inbox : command === "problem_report_crash" ? crash : null);
};
const PANIC = "PANIC thread 'main' at src/a.rs:1:2: boom";
const inbox = { host: "inbox.example", reader: "someone" };

beforeEach(() => {
  notifications.set([]);
  uiPrefs.set(defaultUiPrefs());
});

test("a crash is asked about once, however often the app starts", async () => {
  answer(inbox, `2026-12-22T10:00:00.000Z ${PANIC}`);
  await askAboutCrash();
  assert.equal(get(notifications).length, 1);
  notifications.set([]);
  answer(inbox, `2026-12-23T11:00:00.000Z ${PANIC}`);
  await askAboutCrash();
  assert.equal(get(notifications).length, 0, "the same one, a day later");
  answer(inbox, "2026-12-23T12:00:00.000Z PANIC thread 'main' at src/b.rs:1:2: other");
  await askAboutCrash();
  assert.equal(get(notifications).length, 1, "another one");
});

test("no proof, or no way to send: no question", async () => {
  answer(inbox, null);
  await askAboutCrash();
  answer(null, `2026-12-22T10:00:00.000Z ${PANIC}`);
  await askAboutCrash();
  assert.equal(get(notifications).length, 0);
});
