import { test } from "node:test";
import assert from "node:assert/strict";
import { PageLog } from "./page-log.ts";

const AT = new Date("2026-12-17T20:31:05.000Z");

test("warnings and errors are kept and still printed as they were", () => {
  const printed: unknown[][] = [];
  const target = {
    warn: (...a: unknown[]) => void printed.push(["warn", ...a]),
    error: (...a: unknown[]) => void printed.push(["error", ...a]),
  };
  const log = new PageLog(500, () => AT);
  log.wrapConsole(target);
  const obj = { fps: 59.8 };
  target.warn("decoder slow:", obj);
  target.error(new TypeError("no frame"));
  assert.deepEqual(printed[0], ["warn", "decoder slow:", obj], "the very same arguments");
  assert.equal(printed[1][0], "error");
  assert.ok(printed[1][1] instanceof TypeError);
  const lines = log.lines();
  assert.equal(lines[0], '2026-12-17T20:31:05.000Z WARN page: decoder slow: {"fps":59.8}');
  assert.ok(lines[1].startsWith("2026-12-17T20:31:05.000Z ERROR page: TypeError: no frame"), lines[1]);
});

test("only the last lines are kept", () => {
  const log = new PageLog(3, () => AT);
  for (let i = 0; i < 5; i++) log.note("WARN", [`w${i}`]);
  assert.deepEqual(
    log.lines().map((l) => l.split(" ").pop()),
    ["w2", "w3", "w4"],
  );
});

test("a long line is cut, an odd argument does not throw", () => {
  const log = new PageLog(10, () => AT);
  log.note("ERROR", ["x".repeat(5000)]);
  assert.ok(log.lines()[0].endsWith(" [cut]"));
  const loop: Record<string, unknown> = {};
  loop.self = loop;
  log.note("WARN", [loop, undefined, null, 3, Symbol("s")]);
  assert.equal(log.lines()[1], "2026-12-17T20:31:05.000Z WARN page: [object Object] undefined null 3 Symbol(s)");
});

test("uncaught errors and rejections are kept", () => {
  const listeners = new Map<string, (e: Event) => void>();
  const target = { addEventListener: (type: string, fn: (e: Event) => void) => void listeners.set(type, fn) };
  const log = new PageLog(10, () => AT);
  log.listen(target as unknown as EventTarget);
  listeners.get("error")!({ message: "boom", filename: "app.js", lineno: 3, colno: 9 } as unknown as Event);
  listeners.get("unhandledrejection")!({ reason: "refused" } as unknown as Event);
  assert.deepEqual(log.lines(), [
    "2026-12-17T20:31:05.000Z ERROR page: uncaught: boom at app.js:3:9",
    "2026-12-17T20:31:05.000Z ERROR page: unhandled rejection: refused",
  ]);
});

test("without the console option the console stays as it is; uncaught errors are kept anyway", () => {
  const error = () => {};
  const warn = () => {};
  const con = { warn, error };
  const listeners = new Map<string, (e: Event) => void>();
  const win = { addEventListener: (type: string, fn: (e: Event) => void) => void listeners.set(type, fn) };
  const log = new PageLog(10, () => AT);
  log.install(con, win as unknown as EventTarget, { console: false });
  // A self-test build: the lanes judge a console error by its top frame (main.ts)
  assert.equal(con.error, error, "console.error not wrapped");
  assert.equal(con.warn, warn, "console.warn not wrapped");
  con.error("not kept");
  listeners.get("unhandledrejection")!({ reason: "refused" } as unknown as Event);
  assert.deepEqual(log.lines(), ["2026-12-17T20:31:05.000Z ERROR page: unhandled rejection: refused"]);
  // The control: with it, both are wrapped and a call is kept
  const other = { warn, error };
  const kept = new PageLog(10, () => AT);
  kept.install(other, win as unknown as EventTarget, { console: true });
  assert.notEqual(other.error, error);
  other.error("kept");
  assert.equal(kept.lines()[0], "2026-12-17T20:31:05.000Z ERROR page: kept");
});
