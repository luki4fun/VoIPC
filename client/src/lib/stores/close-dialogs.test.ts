import assert from "node:assert/strict";
import { test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { closeAllDialogs } = await import("./close-dialogs.ts");
const { showAdminPanel } = await import("./admin-ui.ts");
const { confirmAction, pendingConfirm } = await import("./confirm.ts");
const { nsfwPrompt } = await import("./channel-ui.ts");

test("a dialog that cannot be drawn is gone after Close it, and a question is answered no", async () => {
  showAdminPanel.set(true);
  nsfwPrompt.set({ server: "s:1", name: "x", then: () => assert.fail("not a yes") });
  const answer = confirmAction({ title: "Delete it?", message: "", confirmLabel: "Delete" } as any);
  closeAllDialogs();
  assert.equal(get(showAdminPanel), false);
  assert.equal(get(nsfwPrompt), null);
  assert.equal(get(pendingConfirm), null);
  assert.equal(await answer, false);
});
