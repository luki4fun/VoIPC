import { test } from "node:test";
import assert from "node:assert/strict";
import { composing } from "./ime.ts";

test("the Enter that picks an input method's word is not ours, in either engine (CHAT-9)", () => {
  assert.equal(composing({ isComposing: false, keyCode: 13 }), false, "a plain Enter sends");
  assert.equal(composing({ isComposing: true, keyCode: 229 }), true, "Chromium: still composing");
  assert.equal(composing({ isComposing: false, keyCode: 229 }), true, "WebKit: the word just ended");
});
