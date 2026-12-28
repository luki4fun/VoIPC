// Wherever a message's writer is named, one that came as a member's copy says so: a quote, a search
// hit and the pinned list named the writer as firmly as a message received first hand.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

test("the shared mark stands beside the writer's name in each place that names one", () => {
  for (const [file, name, message] of [
    ["chat/MessageList.svelte", "quote-name", "target"],
    ["chat/SearchPane.svelte", "result-name", "hit.msg"],
    ["ChatPanel.svelte", "pin-who", "p"],
  ]) {
    const src = readFileSync(new URL(`components/${file}`, import.meta.url), "utf8");
    const at = src.indexOf(`<span class="${name}">`);
    assert.ok(at > 0, name);
    const beside = src.slice(at, at + 200).replace(/\s+/g, " ");
    const mark = `</span>{#if ${message}.kind === "shared"}<SharedTag />{/if}`;
    assert.ok(beside.replaceAll("> {#if", ">{#if").includes(mark), `${name}: ${beside}`);
  }
});
