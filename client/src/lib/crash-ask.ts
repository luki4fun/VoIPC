// After a run that VoIPC broke in: one toast at the next start that offers to tell the developer,
// and never a second one for the same crash.

import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";

import { addNotification, tellDeveloper } from "./stores/notifications";
import { uiPrefs, updateUiPrefs } from "./stores/ui-prefs";

/** The crash without when it was, so the same one a day later reads the same. */
export const crashKey = (line: string) => line.replace(/^\S+Z\s+/, "").slice(0, 200);

/** Asked at the start, once the settings are read. Only a crash that left proof is one
 *  (problem_report.rs `problem_report_crash`), and only a build that can send asks. */
export async function askAboutCrash(): Promise<void> {
  const [inbox, crash] = await Promise.all([
    invoke<unknown>("problem_report_inbox"),
    invoke<string | null>("problem_report_crash"),
  ]).catch(() => [null, null] as const);
  if (!inbox || !crash || get(uiPrefs).crash_asked === crashKey(crash)) return;
  updateUiPrefs((p) => {
    p.crash_asked = crashKey(crash);
  });
  addNotification("Something in VoIPC broke the last time it ran. A short report helps to fix it.", "info", 0, {
    label: "Tell the developer",
    run: () => tellDeveloper.set(`Crash in the run before: ${crash}`),
  });
}
