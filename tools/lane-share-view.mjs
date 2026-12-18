// What bob saw of alice's share in a test-web.sh lane, and the capped-link lane's limits on it (row 6.3): how
// long his picture stood still and how far behind her capture it was.
//
//   node tools/lane-share-view.mjs alice.txt bob.txt
//
// Reads alice's `SELFTEST share-ladder` line (each step's share-clock time `at` and wall clock `t`, which give the
// share's start on the wall clock) and bob's `SELFTEST trace-draws` lines (selftest.ts, trace=1: each picture drawn,
// [wall clock ms, its share-clock stamp ms]). Both browsers run on one machine, so one wall clock: a picture's lag
// is when it was drawn less when alice's page took it. Her picture moves every frame (SHARE_NOISE), so every gap
// between two drawn pictures past 200 ms is a freeze (the share bench's freezes_200). The wait for the first
// picture is not a freeze (its own figure, `first_ms`).
//
// Prints one JSON line, then a PASS or FAIL line per limit, as test-web.sh's capped-link block reads them.
import { readFileSync } from 'node:fs';

/** A gap between two drawn pictures this long is a freeze. */
const FREEZE_MS = 200;
// The limits catch a share that freezes or lags far beyond what 1.16 does, never its run-to-run spread or a slower
// runner. What 1.16 does (2026-12-06):
// - this lane, 5 runs as CI's twin runs it (netns netem, 4 E-cores): longest freeze 210-313 ms, 1-2 freezes, lag
//   p50 123-129 ms, p95 284-468 ms, max 593-741 ms; the 1.15 runners drew the same 150 pictures in each 10 s;
// - the share bench's capped rows (same netem, W2/W3, 3 runs each): code 0 freezes, lag p95 93-126 ms; motion
//   1080p60 2-9 freezes in 25 s, the longest 0.75-1.27 s, lag p50 119-201 ms, p95 287-385 ms.
// What they catch: gross breakage of what a viewer sees on a capped link, a picture that stands for seconds or runs
// seconds behind, at 6-12x this lane's worst. The breakage seen while 1.16 was made was of that kind (19.6 s and 12 s
// freezes, the picture 2.4-5.7 s behind), but on the bench's capped 1080p60 and lossy rows, not on this 720p30
// one-viewer lane. What they do not catch: losing what 1.16 gained here. 1.15 passes them too (the bench's capped rows
// on 1.15: longest freeze 0.67-1.1 s, 3-7 freezes in 25 s, lag p95 173-278 ms). Tighter limits want this lane's
// numbers from CI's own runners first: a gate that flakes is worse than none. Checked against doctored outputs (a 3 s
// freeze, 24 freezes, every picture 1.6 s late, a lag growing to 3 s), not against a broken build.
/** The longest freeze: 8x this lane's worst, 2x the bench's capped motion. */
const LONGEST_FREEZE_MS = 2500;
/** Freezes over the watch (about 40 s): 10x this lane's worst, the bench's worst rate on motion scaled to 40 s
 *  is 14. */
const MOST_FREEZES = 20;
/** How far behind alice's capture bob's picture is, at the median and at the 95th percentile: 6x and 3x this
 *  lane's worst, 3.7x and 3.9x the bench's. */
const LAG_P50_MS = 750;
const LAG_P95_MS = 1500;
/** Pictures with their stamps a run must have drawn (this lane: 566-575) for the figures to mean anything: fewer
 *  (or a bundle without the draw trace) fails and says so. */
const LEAST_DRAWS = 100;

const [aliceFile, bobFile] = process.argv.slice(2);
if (!aliceFile || !bobFile) {
  console.error('usage: node tools/lane-share-view.mjs alice.txt bob.txt');
  process.exit(2);
}
const lines = (f) => readFileSync(f, 'utf8').split('\n');
const json = (l) => JSON.parse(l.slice(l.indexOf('{'), l.lastIndexOf('}') + 1));
// A trace line: `SELFTEST trace-<what> [[...], ...] @<ms>`
const body = (l) => JSON.parse(l.slice(l.indexOf(' ', 9) + 1, l.lastIndexOf(' @')));

const ladder = lines(aliceFile).filter((l) => l.startsWith('SELFTEST share-ladder ')).map(json).pop();
const step = ladder?.steps?.[0];
const startedAt = step ? step.t - step.at : null;
const draws = lines(bobFile).filter((l) => l.startsWith('SELFTEST trace-draws ')).flatMap(body);
const shareAt = (lines(aliceFile).find((l) => l.startsWith('SELFTEST share-started')) ?? '').split(' @')[1];

const pick = (xs, q) => (xs.length ? xs[Math.min(xs.length - 1, Math.floor(q * xs.length))] : null);
const lag = startedAt === null ? [] : draws.map(([at, stamp]) => at - (startedAt + stamp)).sort((x, y) => x - y);
const gaps = draws.slice(1).map(([at], i) => at - draws[i][0]);
const freezes = gaps.filter((g) => g > FREEZE_MS);
const longest = Math.max(0, ...gaps);
const seen = {
  draws: draws.length,
  first_ms: draws.length && shareAt ? draws[0][0] - Number(shareAt) : null,
  freezes: freezes.length,
  longest_ms: longest,
  lag_ms: { p50: pick(lag, 0.5), p95: pick(lag, 0.95), max: pick(lag, 1) },
};
console.log(JSON.stringify(seen));

const verdict = (ok, what) => console.log(`${ok ? 'PASS' : 'FAIL'} ${what}`);
const enough = draws.length >= LEAST_DRAWS && startedAt !== null;
verdict(enough, `bob drew ${LEAST_DRAWS} pictures or more with their stamps (${draws.length}), and alice's share start was read`);
verdict(enough && longest <= LONGEST_FREEZE_MS, `bob's picture stood still at most ${LONGEST_FREEZE_MS} ms at a time (${longest} ms)`);
verdict(enough && freezes.length <= MOST_FREEZES, `bob's picture froze (over ${FREEZE_MS} ms) at most ${MOST_FREEZES} times (${freezes.length})`);
verdict(enough && seen.lag_ms.p50 <= LAG_P50_MS && seen.lag_ms.p95 <= LAG_P95_MS,
  `bob's picture was at most ${LAG_P50_MS} ms behind alice's capture at the median and ${LAG_P95_MS} ms at p95 (${seen.lag_ms.p50} / ${seen.lag_ms.p95} ms)`);
