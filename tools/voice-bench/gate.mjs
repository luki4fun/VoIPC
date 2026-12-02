#!/usr/bin/env node
// The voice bench's CI gate (1.15 T5.3): reads each run's counters.json and timeline.json
// (the bench's own deterministic counts: no scorer, no WAV) and checks them against
// gate-limits.json. ci-gate.sh makes the runs.
//
//   node tools/voice-bench/gate.mjs OUT_DIR LIMITS_JSON     check; exit 1 on any breach
//   node tools/voice-bench/gate.mjs OUT_DIR --print         the measured figures, as JSON
//
// Per run it measures:
// - glitches: every way the bench saw the output go wrong without a network to blame:
//   playback underruns (partial and empty reads), short ring pushes, clipped output
//   samples, mixer stalls, decode and encode errors, capture overflow. Zero on every row
//   but one device (gate-limits.json says which and why).
// - holes: the timeline's underrun marks (partial and empty reads), the same holes counted
//   where they happened.
// - dropped: packets the jitter buffer threw away (overflow evictions after a burst, late
//   resyncs): the network's doing, limited per row.
// - concealed: frames Opus concealed (PLC, stall PLC, resync PLC); rebuilt frames are not.
// - rebuffers: stalls that ran past the bridge (the lane went quiet and buffered again).
// - jitterMax: the deepest jitter target the run reached, in frames (onset delay: how
//   late the first syllable after a pause plays).
// - sizes: the voice packet sizes sent (the size side channel: one fixed size).

import { readFileSync, readdirSync, existsSync } from "node:fs";
import { join } from "node:path";

const [outDir, limitsArg] = process.argv.slice(2);
if (!outDir || !limitsArg) {
  console.error("usage: gate.mjs OUT_DIR LIMITS_JSON|--print");
  process.exit(2);
}

const num = (v) => (typeof v === "number" && Number.isFinite(v) ? v : 0);

/** The figures of one run directory. */
function measure(dir) {
  const c = JSON.parse(readFileSync(join(dir, "counters.json"), "utf8"));
  const t = JSON.parse(readFileSync(join(dir, "timeline.json"), "utf8"));
  const p = c.playback ?? {};
  const r = c.receiver ?? {};
  const s = c.sender ?? {};
  const glitches =
    num(p.underrun_partial) +
    num(p.underrun_empty) +
    num(p.ring_push_short) +
    num(p.clipped_out_samples) +
    num(p.mixer_stalled_callbacks) +
    num(r.decode_errors) +
    num(s.encode_errors) +
    num(s.capture_overflow_samples);
  const holes = (t.marks ?? []).filter(([, kind]) => kind === "underrun_partial" || kind === "underrun_empty").length;
  return {
    glitches,
    holes,
    dropped: num(r.overflow_evictions) + num(r.late_resyncs),
    concealed: num(r.plc_frames) + num(r.stall_plc_frames) + num(r.resync_plc_frames),
    rebuffers: num(r.rebuffers),
    jitterMax: num(r.jitter_target_frames?.max),
    sizes: Object.keys(s.packet_sizes ?? {})
      .map(Number)
      .sort((a, b) => a - b),
    frames: num(r.frames_ready) + num(r.frames_lost),
  };
}

const runs = readdirSync(outDir, { withFileTypes: true })
  .filter((d) => d.isDirectory() && existsSync(join(outDir, d.name, "counters.json")))
  .map((d) => d.name)
  .sort();
const measured = Object.fromEntries(runs.map((name) => [name, measure(join(outDir, name))]));

if (limitsArg === "--print") {
  console.log(JSON.stringify(measured, null, 1));
  process.exit(0);
}

const limits = JSON.parse(readFileSync(limitsArg, "utf8"));
const failures = [];
const lines = [];
for (const [name, rowLimits] of Object.entries(limits.rows)) {
  const m = measured[name];
  if (!m) {
    failures.push(`${name}: no run (the gate's rows and ci-gate.sh disagree)`);
    continue;
  }
  const row = { ...limits.every, ...rowLimits };
  const check = (key, value, max) => {
    if (max !== undefined && value > max) failures.push(`${name}: ${key} ${value} > ${max}`);
  };
  check("glitches", m.glitches, row.glitches);
  check("holes", m.holes, row.holes);
  check("dropped", m.dropped, row.dropped);
  check("concealed", m.concealed, row.concealed);
  check("rebuffers", m.rebuffers, row.rebuffers);
  check("jitterMax", m.jitterMax, row.jitterMax);
  if (m.frames < (row.minFrames ?? 1)) failures.push(`${name}: only ${m.frames} frames played`);
  const allowed = new Set(row.sizes ?? []);
  const odd = m.sizes.filter((s) => !allowed.has(s));
  if (odd.length) failures.push(`${name}: voice packet sizes ${odd.join(", ")} not in ${[...allowed].join(", ")}`);
  lines.push(
    `${name.padEnd(20)} glitches ${m.glitches}/${row.glitches}  holes ${m.holes}/${row.holes}  ` +
      `dropped ${m.dropped}/${row.dropped}  ` +
      `concealed ${m.concealed}/${row.concealed}  rebuffers ${m.rebuffers}/${row.rebuffers}  ` +
      `jitter ${m.jitterMax}/${row.jitterMax}  sizes ${m.sizes.join(",")}`,
  );
}
console.log(lines.join("\n"));
if (failures.length) {
  console.error(`voice gate FAILED (${failures.length}):\n  ${failures.join("\n  ")}`);
  process.exit(1);
}
console.log(`voice gate passed: ${Object.keys(limits.rows).length} rows`);
