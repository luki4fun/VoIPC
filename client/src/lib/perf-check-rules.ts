// The performance check's verdicts, pure: rule 6 (four camera tiles beside a watched 1080p60
// share cost it at most 1.1 frames a second drawn) from the draw step's windows, or why it cannot
// be decided on this run; whether the share's encoder keeps 60 fps; what the camera's encoder
// costs of one core; whether the webcam delivers enough. perf-check.ts runs the check,
// perf-check-report.ts writes them down.

/** Rule 6: what four tiles may cost the share, frames a second drawn. */
export const RULE6_MOST_LOSS_FPS = 1.1;
/** The page must draw at least this often for a 60 fps share to show every frame. */
export const LEAST_REFRESH_HZ = 58;
/** The two "share alone" windows agree within this much, or the machine was busy elsewhere. */
export const MOST_A_SPREAD_FPS = 1.5;
/** The share alone must draw this much: 93 % of 60, where the tiles start giving way
 *  (share_first.rs `BEHIND_PERMILLE`). */
export const LEAST_A_FPS = 55.8;
/** A 60 fps share has this long per frame. */
export const FRAME_MS_AT_60 = 16.7;
/** A webcam at this rate or more looks fluid in a tile. */
export const WEBCAM_LEAST_FPS = 24;

/** One measured window of the draw step: the share alone (A) or beside four tiles (B). */
export interface DrawWindow {
  kind: "A" | "B";
  /** Share pictures drawn a second. */
  fps: number;
  /** Camera pictures drawn a second, all tiles together (B only). */
  tileFps: number;
  /** How often the page drew at all (animation frames a second). */
  refreshHz: number;
  /** The page was hidden or its window minimized at some point. */
  hidden: boolean;
  /** The most the tiles gave way during it: every how many pictures they handed on. */
  mostEvery: number;
}

export type Rule6Verdict = "pass" | "fail" | "not_decided";

export interface Rule6 {
  verdict: Rule6Verdict;
  /** mean(A) − mean(B), null when either is missing. */
  loss: number | null;
  meanA: number | null;
  meanB: number | null;
  /** The tiles gave way to the share (handed on fewer pictures) during a B window. */
  gaveWay: boolean;
  /** Why it is not decided, in plain words; empty when it is. */
  reasons: string[];
}

const round1 = (n: number) => Math.round(n * 10) / 10;
const mean = (xs: number[]) => (xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : null);

/** Rule 6 from the draw step's windows (A B A B). */
export function rule6(windows: DrawWindow[]): Rule6 {
  const a = windows.filter((w) => w.kind === "A");
  const b = windows.filter((w) => w.kind === "B");
  const meanA = mean(a.map((w) => w.fps));
  const meanB = mean(b.map((w) => w.fps));
  const loss = meanA !== null && meanB !== null ? round1(meanA - meanB) : null;
  const gaveWay = b.some((w) => w.mostEvery > 1);
  const reasons: string[] = [];
  if (a.length === 0 || b.length === 0) reasons.push("the draw step did not finish");
  if (windows.some((w) => w.hidden)) reasons.push("the window was hidden or minimized while it measured");
  const slowest = Math.min(...windows.map((w) => w.refreshHz));
  if (windows.length > 0 && slowest < LEAST_REFRESH_HZ) {
    reasons.push(`the screen drew only ${round1(slowest)} times a second (a 60 Hz screen draws 60)`);
  }
  if (a.length >= 2) {
    const spread = Math.max(...a.map((w) => w.fps)) - Math.min(...a.map((w) => w.fps));
    if (spread > MOST_A_SPREAD_FPS) {
      reasons.push(`the two "share alone" measurements differ by ${round1(spread)} fps: something else was busy`);
    }
  }
  if (meanA !== null && meanA < LEAST_A_FPS) {
    reasons.push(`the share alone drew only ${round1(meanA)} fps (under ${LEAST_A_FPS}), so the tiles' cost cannot be told apart`);
  }
  const verdict: Rule6Verdict =
    reasons.length > 0 || loss === null ? "not_decided" : loss <= RULE6_MOST_LOSS_FPS ? "pass" : "fail";
  return {
    verdict,
    loss,
    meanA: meanA === null ? null : round1(meanA),
    meanB: meanB === null ? null : round1(meanB),
    gaveWay,
    reasons,
  };
}

/** Rule 6's verdict in words. */
export function rule6Words(r: Rule6): string {
  if (r.verdict === "not_decided") return `not decided: ${r.reasons.join("; ")}`;
  const cost = `the tiles cost the share ${r.loss} fps (at most ${RULE6_MOST_LOSS_FPS})`;
  if (r.verdict === "fail") return `FAIL: ${cost}`;
  return r.gaveWay ? `PASS, with the tiles giving way: ${cost}` : `PASS: ${cost}`;
}

/** The share's encoder keeps 60 fps. Timed as its work per picture (the desktop): its 95th
 *  percentile picture fits in a frame's time. Timed as latency (WebCodecs, several pictures in
 *  flight): its mean does, since a share there skips a picture only once more than two wait,
 *  and the 95th percentile of a latency sat on the line and flipped from run to run (18.0 then
 *  16.2 ms in Chromium on the Linux test rig). */
export function encoderKeeps60(encode: { mean: number; p95: number }, timed: "work" | "latency" = "work"): boolean {
  return (timed === "latency" ? encode.mean : encode.p95) <= FRAME_MS_AT_60;
}

/** What one camera's convert and encode take of one CPU core, in %, at `fps`. */
export function cameraCorePercent(convertMeanMs: number, encodeMeanMs: number, fps: number): number {
  return round1(((convertMeanMs + encodeMeanMs) * fps) / 10);
}

/** The webcam delivers enough frames for a fluid tile. */
export function webcamFine(fps: number): boolean {
  return fps >= WEBCAM_LEAST_FPS;
}

/** What the check says of the webcam's rate. The rate is what the camera sent, timed before any
 *  work of ours, so a low one is the camera's own: most cameras slow down in dim light to expose
 *  longer (a camera at 15-20 of the 30 fps asked, on the Linux test machine in an evening room). */
export function webcamWords(fps: number): string {
  return webcamFine(fps)
    ? "fine"
    : "fewer frames than a fluid picture needs. The camera itself sent no more: most cameras slow down in dim light, so more light usually helps";
}
