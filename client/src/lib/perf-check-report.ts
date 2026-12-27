// The performance check's result as text a volunteer saves and attaches to an issue: what this
// device measured, the verdicts (perf-check-rules.ts), what the check does not cover, and a
// fenced JSON block for the owner's scorer. Figures only, as share-diagnostics.ts: no names, no
// ids, no addresses (the webcam's name stays on screen). `keepPerfCheck` hands it to the
// problem report (stores/perf-check.ts).

import {
  FRAME_MS_AT_60,
  RULE6_MOST_LOSS_FPS,
  WEBCAM_LEAST_FPS,
  cameraCorePercent,
  encoderKeeps60,
  rule6,
  rule6Words,
  webcamFine,
  type DrawWindow,
} from "./perf-check-rules.ts";
import { redact } from "./problem-report-rules.ts";
import { lastPerfCheck } from "./stores/perf-check.ts";

/** Mean, 95th percentile and max of a series, in ms. */
export interface Figures {
  mean: number;
  p95: number;
  max: number;
}

/** One encoded clip (`perf_check_encode`, both backends). */
export interface ClipResult {
  /** The encoder that made it: FFmpeg's name on the desktop, the WebCodecs codec string in a
   *  browser. */
  encoder: string;
  /** Encoders tried before it that did not open, and why (the desktop's share only). */
  tried?: { name: string; why: string }[];
  forced_failed?: boolean;
  width: number;
  height: number;
  fps: number;
  kbps: number;
  frames: number;
  /** Pictures taken before the first frame came out, past the first. */
  delay: number;
  convert_ms: Figures;
  encode_ms: Figures;
  /** What `encode_ms` timed: the encoder's work per picture (the desktop, absent), or from a
   *  picture going in to its frame coming out (`latency`: WebCodecs, which keeps several
   *  pictures in flight, so its frame rate is not one over its time per picture). */
  encode_timed?: "work" | "latency";
  key_bytes: number;
  mean_bytes: number;
  key_params: boolean;
}

export interface EncodeResult {
  share: ClipResult;
  camera: ClipResult;
}

/** The webcam step (`perf_check_webcam`). */
export interface WebcamResult {
  label: string;
  width: number;
  height: number;
  pixels: string;
  full_range: boolean;
  frames: number;
  fps: number;
  interval_ms: Figures;
  longest_gap_ms: number;
  convert_ms: Figures;
  encode_ms: Figures;
  encoder_error: string | null;
}

/** What one run of the check found. */
export interface PerfCheckRun {
  version: string;
  /** "desktop (Windows)", "desktop (Linux)", "browser (Chromium)", … */
  host: string;
  at: Date;
  probe: {
    refreshHz: number;
    gpu: string | null;
    /** The page has an H.264 decoder in hardware; null where it cannot tell. */
    hardwareH264: boolean | null;
    cores: number | null;
  };
  encode: EncodeResult | { error: string } | null;
  draw: {
    windows: DrawWindow[];
    /** Streams started over because a decoder waited for a keyframe. */
    restarts: number;
    /** Why the draw step did not run here; null when it ran. */
    skipped: string | null;
  } | null;
  webcam: WebcamResult | { error: string } | null;
}

/** What the check does not measure, said in every result. */
export const NOT_COVERED =
  "Not covered: the network, decryption and putting frames together (the check hands the viewer whole frames).";

const ms = (f: Figures) => `${f.mean.toFixed(1)}/${f.p95.toFixed(1)}/${f.max.toFixed(1)} ms`;
const kb = (bytes: number) => `${(bytes / 1024).toFixed(1)} KB`;
const yesNo = (b: boolean | null) => (b === null ? "not known" : b ? "yes" : "no");
const fixed1 = (n: number) => (Math.round(n * 10) / 10).toFixed(1);

function isError<T extends object>(v: T | { error: string } | null): v is { error: string } {
  return v !== null && "error" in v;
}

/** An encoder's reason, with anything that has the shape of an address or a home folder
 *  blanked (an FFmpeg error never should, but a path can). */
const plain = (why: string) => redact(why, []);

function encodeLines(e: PerfCheckRun["encode"]): string[] {
  if (e === null) return ["Encoding: not run"];
  if (isError(e)) return [`Encoding: failed: ${plain(e.error)}`];
  const s = e.share;
  const c = e.camera;
  const lines = [`Share encoder: ${s.encoder}, ${s.width}x${s.height} at ${s.fps} fps, ${s.kbps} kbps, ${s.frames} frames`];
  for (const t of s.tried ?? []) lines.push(`  not usable first: ${t.name} (${plain(t.why)})`);
  if (s.forced_failed) lines.push("  the forced encoder (VOIPC_VIDEO_ENCODER) did not open");
  lines.push(
    `  per frame: convert ${ms(s.convert_ms)}, encode ${ms(s.encode_ms)} (mean/p95/max)`,
    `  answers ${s.delay === 0 ? "each picture at once" : `${s.delay} picture${s.delay === 1 ? "" : "s"} late`}; first frame ${kb(s.key_bytes)}${
      s.key_params ? " (a keyframe a decoder starts on)" : " (NOT a keyframe a decoder starts on)"
    }, mean frame ${kb(s.mean_bytes)}`,
    `  keeps 60 fps: ${encoderKeeps60(s.encode_ms, s.encode_timed) ? "yes" : "no"} (encode ${
      s.encode_timed === "latency" ? `mean ${s.encode_ms.mean.toFixed(1)} ms, picture in to frame out` : `p95 ${s.encode_ms.p95.toFixed(1)} ms`
    }, a frame has ${FRAME_MS_AT_60})`,
    `Camera encoder: ${c.encoder}, ${c.width}x${c.height} at ${c.fps} fps, ${c.kbps} kbps, ${c.frames} frames`,
    `  per frame: convert ${ms(c.convert_ms)}, encode ${ms(c.encode_ms)} (mean/p95/max)`,
    `  one camera costs ${cameraCorePercent(c.convert_ms.mean, c.encode_ms.mean, c.fps)} % of one CPU core`,
  );
  return lines;
}

function drawLines(d: PerfCheckRun["draw"]): string[] {
  const head = `Drawing (rule 6: four camera tiles beside a watched 1080p60 share cost it at most ${RULE6_MOST_LOSS_FPS} fps):`;
  if (d === null) return [head, "  not run"];
  if (d.skipped) return [head, `  skipped: ${d.skipped}`];
  const lines = [head];
  for (const w of d.windows) {
    const what = w.kind === "A" ? "A, share alone:  " : "B, share + tiles:";
    const gaveWay = w.mostEvery > 1 ? `, gave way: 1 picture in ${w.mostEvery} shown` : "";
    const tiles = w.kind === "B" ? `, tiles ${fixed1(w.tileFps)} pictures/s${gaveWay}` : "";
    lines.push(`  ${what} ${fixed1(w.fps)} fps drawn (page ${fixed1(w.refreshHz)} Hz)${tiles}${w.hidden ? ", HIDDEN" : ""}`);
  }
  if (d.restarts > 0) lines.push(`  decoders asked for a keyframe: ${d.restarts} times`);
  lines.push(`  result: ${rule6Words(rule6(d.windows))}`);
  return lines;
}

function webcamLines(w: PerfCheckRun["webcam"]): string[] {
  if (w === null) return ["Webcam: not tried"];
  if (isError(w)) return [`Webcam: ${plain(w.error)}`];
  const lines = [
    `Webcam: ${w.width}x${w.height} ${w.pixels}, ${w.full_range ? "full" : "limited"} range, ${w.frames} pictures`,
    `  ${fixed1(w.fps)} fps delivered (interval p95 ${w.interval_ms.p95.toFixed(1)} ms, longest gap ${w.longest_gap_ms.toFixed(1)} ms): ${
      webcamFine(w.fps) ? "fine" : `under ${WEBCAM_LEAST_FPS} fps, as the camera sent them (dim light slows most cameras)`
    }`,
  ];
  if (w.encoder_error) lines.push(`  its encoder failed: ${plain(w.encoder_error)}`);
  else lines.push(`  per picture: convert ${ms(w.convert_ms)}, encode ${ms(w.encode_ms)} (mean/p95/max)`);
  return lines;
}

/** The block the owner's scorer reads: every figure, no webcam name, the reasons blanked as
 *  the text's are. */
export function perfCheckJson(r: PerfCheckRun): object {
  const webcam =
    r.webcam && !isError(r.webcam)
      ? { ...r.webcam, label: undefined, encoder_error: r.webcam.encoder_error && plain(r.webcam.encoder_error) }
      : r.webcam && { error: plain(r.webcam.error) };
  const encode =
    r.encode && !isError(r.encode)
      ? {
          ...r.encode,
          share: { ...r.encode.share, tried: r.encode.share.tried?.map((t) => ({ name: t.name, why: plain(t.why) })) },
        }
      : r.encode && { error: plain(r.encode.error) };
  return {
    v: 1,
    version: r.version,
    host: r.host,
    probe: r.probe,
    encode,
    draw: r.draw && { ...r.draw, rule6: r.draw.skipped ? null : rule6(r.draw.windows) },
    webcam,
  };
}

/** The whole result as text. */
export function perfCheckText(r: PerfCheckRun): string {
  const p = r.probe;
  const lines = [
    `VoIPC performance check, ${r.at.toISOString()}`,
    `Build: ${r.version}`,
    `Where: ${r.host}`,
    "Measured on this device only; nothing was sent anywhere.",
    NOT_COVERED,
    "",
    `Screen: the page drew ${fixed1(p.refreshHz)} times a second`,
    `Graphics: ${p.gpu ?? "not known"}`,
    `H.264 decoding in hardware: ${yesNo(p.hardwareH264)}`,
    ...(p.cores ? [`CPU threads the page sees: ${p.cores}`] : []),
    "",
    ...encodeLines(r.encode),
    "",
    ...drawLines(r.draw),
    "",
    ...webcamLines(r.webcam),
    "",
    "```json",
    JSON.stringify(perfCheckJson(r)),
    "```",
  ];
  return lines.join("\n");
}

/** The result in one line, for an issue's form. */
export function perfCheckSummary(r: PerfCheckRun): string {
  const parts: string[] = [];
  if (r.draw && !r.draw.skipped) {
    const v = rule6(r.draw.windows);
    parts.push(`rule 6 ${v.verdict === "not_decided" ? "not decided" : v.verdict.toUpperCase()}${v.loss !== null ? ` (${v.loss} fps)` : ""}`);
  } else if (r.draw?.skipped) {
    parts.push("drawing skipped");
  }
  if (r.encode && !isError(r.encode)) {
    parts.push(`share encoder ${r.encode.share.encoder} p95 ${r.encode.share.encode_ms.p95.toFixed(1)} ms`);
    const c = r.encode.camera;
    parts.push(`camera ${cameraCorePercent(c.convert_ms.mean, c.encode_ms.mean, c.fps)} % of a core`);
  } else if (r.encode) {
    parts.push("encoding failed");
  }
  if (r.webcam && !isError(r.webcam)) parts.push(`webcam ${fixed1(r.webcam.fps)} fps`);
  return parts.join("; ");
}

/** The result kept for the problem report, in memory until the app closes. */
export function keepPerfCheck(text: string): void {
  lastPerfCheck.set({ text });
}
