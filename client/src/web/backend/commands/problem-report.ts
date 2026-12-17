// The problem report (1.17): this machine's facts, the log, its issue page. Each entry mirrors
// the Tauri command of the same name (problem_report.rs), but for `problem_report_devices`, the
// browser's own: the desktop's report asks its device commands.

import { problemReportDevices, problemReportFacts, problemReportLog, problemReportOpenIssue } from "../problem-report";
import { str } from "./args";
import type { Handler } from "./args";

export const problemReportCommands: Record<string, Handler> = {
  problem_report_facts: () => problemReportFacts(),
  problem_report_log: () => problemReportLog(),
  problem_report_devices: () => problemReportDevices(),
  problem_report_open_issue: ({ url }) => problemReportOpenIssue(str(url, "url")),
};
