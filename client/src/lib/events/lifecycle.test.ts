// The app's quit hands the backend what its debounces still hold before it exits: the desktop
// app's page dies with the app and never goes hidden first (what saves it in a browser), so a
// preference changed within 400 ms of a quit was lost (traced in the Windows VM: a toggle, then
// the tray's Quit 26 ms later, and settings.json still had the old value), and with it the read
// marks `flushMarks` hands over on the way out.

import { test } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("../stores/node-stores.mjs");
const { hydrateUiPrefs, startTheming, updateUiPrefs } = await import("../stores/ui-prefs.ts");
const { lifecycleAppListeners } = await import("./lifecycle.ts");

test("a quit writes the preferences changed just before it, then quits", async () => {
  hydrateUiPrefs({});
  startTheming();
  updateUiPrefs((p) => {
    p.show_stickers = false;
  });
  const before = invoked().length;
  await lifecycleAppListeners["quit-requested"]();
  const calls = invoked()
    .slice(before)
    .filter(([command]: [string]) => command === "set_ui_prefs" || command === "quit_app");
  assert.deepEqual(
    calls.map(([command]: [string]) => command),
    ["set_ui_prefs", "quit_app"],
    "the change is written before the app is let go",
  );
  assert.equal(calls[0][1].prefs.show_stickers, false);
});
