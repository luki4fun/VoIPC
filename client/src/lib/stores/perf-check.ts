// The last performance check's result on this device, for the problem report to carry: the text the
// check wrote (perf-check-report.ts), or null when none ran since the app started. Kept in memory only.

import { writable } from "svelte/store";

/** A finished performance check: its result as text, figures and a JSON block. */
export interface PerfCheckResult {
  text: string;
}

export const lastPerfCheck = writable<PerfCheckResult | null>(null);
