import { test } from "node:test";
import assert from "node:assert/strict";
import { composing, enterSends } from "./ime.ts";

test("the Enter that picks an input method's word is not ours, in either engine (CHAT-9)", () => {
  assert.equal(composing({ isComposing: false, keyCode: 13 }), false, "a plain Enter sends");
  assert.equal(composing({ isComposing: true, keyCode: 229 }), true, "Chromium: still composing");
  assert.equal(composing({ isComposing: false, keyCode: 229 }), true, "WebKit: the word just ended");
});

test("Enter sends on a computer; on a phone it is a new line, and only the button sends", () => {
  const enter = { key: "Enter", shiftKey: false, isComposing: false, keyCode: 13 };
  const cases: [string, Partial<typeof enter>, boolean, boolean][] = [
    ["a computer", {}, false, true],
    ["a phone, which has no Shift+Enter", {}, true, false],
    ["Shift+Enter", { shiftKey: true }, false, false],
    ["picking a word", { isComposing: true, keyCode: 229 }, false, false],
    ["another key", { key: "a", keyCode: 65 }, false, false],
  ];
  for (const [what, press, mobile, sends] of cases) assert.equal(enterSends({ ...enter, ...press }, mobile), sends, what);
});
