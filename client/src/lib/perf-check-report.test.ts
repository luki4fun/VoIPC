import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";
import {
  NOT_COVERED,
  keepPerfCheck,
  perfCheckJson,
  perfCheckSummary,
  perfCheckText,
  type ClipResult,
  type PerfCheckRun,
} from "./perf-check-report.ts";
import { lastPerfCheck } from "./stores/perf-check.ts";
import type { DrawWindow } from "./perf-check-rules.ts";

const fig = (mean: number, p95: number, max: number) => ({ mean, p95, max });

const share: ClipResult = {
  encoder: "h264_nvenc",
  tried: [{ name: "h264_qsv", why: "could not open C:\\Users\\alice\\AppData\\x.dll" }],
  width: 1920,
  height: 1080,
  fps: 60,
  kbps: 7500,
  frames: 240,
  delay: 0,
  convert_ms: fig(1.2, 2.0, 3.1),
  encode_ms: fig(2.3, 3.0, 4.5),
  key_bytes: 120_000,
  mean_bytes: 15_000,
  key_params: true,
};
const camera: ClipResult = {
  encoder: "libx264",
  width: 640,
  height: 360,
  fps: 30,
  kbps: 600,
  frames: 60,
  delay: 0,
  convert_ms: fig(0.5, 0.7, 1),
  encode_ms: fig(2.5, 3.5, 5),
  key_bytes: 9_000,
  mean_bytes: 2_500,
  key_params: true,
};
const w = (kind: "A" | "B", fps: number, mostEvery = 1): DrawWindow => ({
  kind,
  fps,
  tileFps: kind === "B" ? 119 : 0,
  refreshHz: 60,
  hidden: false,
  mostEvery,
});

function run(more: Partial<PerfCheckRun> = {}): PerfCheckRun {
  return {
    version: "VoIPC 1.17.0",
    host: "desktop (Windows)",
    at: new Date("2026-12-17T20:31:00Z"),
    probe: { refreshHz: 60, gpu: "ANGLE (NVIDIA GeForce RTX 4080)", hardwareH264: true, cores: 16 },
    encode: { share, camera },
    draw: { windows: [w("A", 59.8), w("B", 59.0, 2), w("A", 59.6), w("B", 58.8)], restarts: 0, skipped: null },
    webcam: {
      label: "Alice's Phone Camera",
      width: 640,
      height: 360,
      pixels: "Yuyv",
      full_range: false,
      frames: 150,
      fps: 29.9,
      interval_ms: fig(33.4, 36.1, 50),
      longest_gap_ms: 50,
      convert_ms: fig(0.3, 0.4, 0.6),
      encode_ms: fig(2.1, 2.9, 4),
      encoder_error: null,
    },
    ...more,
  };
}

test("the result says each figure, the verdicts and what the check does not cover", () => {
  const t = perfCheckText(run());
  assert.match(t, /^VoIPC performance check, 2026-12-17T20:31:00\.000Z\nBuild: VoIPC 1\.17\.0\nWhere: desktop \(Windows\)\n/);
  assert.ok(t.includes(NOT_COVERED));
  assert.match(t, /Share encoder: h264_nvenc, 1920x1080 at 60 fps, 7500 kbps, 240 frames/);
  assert.match(t, /encode 2\.3\/3\.0\/4\.5 ms/);
  assert.match(t, /keeps 60 fps: yes/);
  assert.match(t, /one camera costs 9 % of one CPU core/);
  assert.match(t, /B, share \+ tiles: 59\.0 fps drawn \(page 60\.0 Hz\), tiles 119\.0 pictures\/s, gave way: 1 picture in 2 shown/);
  assert.match(t, /result: PASS, with the tiles giving way: the tiles cost the share 0\.8 fps/);
  assert.match(t, /29\.9 fps delivered .*: fine/);
  // The scorer's block parses, and carries the verdict
  const block = t.slice(t.indexOf("```json\n") + 8, t.lastIndexOf("\n```"));
  const json = JSON.parse(block);
  assert.equal(json.draw.rule6.verdict, "pass");
  assert.equal(json.encode.share.encoder, "h264_nvenc");
});

test("the result names no one: not the webcam, not a home folder in an encoder's error", () => {
  const t = perfCheckText(run());
  assert.ok(!t.includes("Alice"), "the webcam's name stays on screen");
  assert.ok(!t.includes("alice"), "a home folder in an error is blanked");
  assert.match(t, /not usable first: h264_qsv \(could not open C:\\Users\\<user>/);
  assert.equal((perfCheckJson(run()) as { webcam: { label?: string } }).webcam.label, undefined);
});

test("a skipped draw step, a failed encode and a refused webcam each say so", () => {
  const t = perfCheckText(
    run({
      encode: { error: "No share encoder opened: no device" },
      draw: { windows: [], restarts: 0, skipped: "the app decodes video itself on this system, and this step times this window's own decoder" },
      webcam: { error: "No camera was found." },
    }),
  );
  assert.match(t, /Encoding: failed: No share encoder opened: no device/);
  assert.match(t, /skipped: the app decodes video itself on this system/);
  assert.doesNotMatch(t, /WEBKIT_DISABLE_DMABUF_RENDERER/);
  assert.match(t, /Webcam: No camera was found\./);
  assert.ok(!t.includes("result:"), "no verdict without windows");
});

test("a hidden window shows in the result as not decided", () => {
  const r = run();
  r.draw!.windows[2].hidden = true;
  assert.match(perfCheckText(r), /result: not decided: the window was hidden or minimized/);
  assert.match(perfCheckSummary(r), /^rule 6 not decided \(0\.8 fps\)/);
});

test("the one-line summary for the issue form", () => {
  assert.equal(
    perfCheckSummary(run()),
    "rule 6 PASS (0.8 fps); share encoder h264_nvenc p95 3.0 ms; camera 9 % of a core; webcam 29.9 fps",
  );
  assert.equal(perfCheckSummary(run({ draw: null, encode: null, webcam: null })), "");
});

test("the result is kept for the problem report", () => {
  keepPerfCheck("the text");
  assert.deepEqual(get(lastPerfCheck), { text: "the text" });
});
