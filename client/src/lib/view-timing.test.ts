// The `share view:` line's WebView half counts what the path that draws now drew: a watch the
// WebView's decoder hands back to the JPEG path mid-watch numbers its frames from the app's other
// counter, far below the decoder's, and its paints went uncounted until those numbers passed the
// decoder's (the Windows rows of 1.17 row 2.6: 2-31 fps "drawn" of 58 arriving for 10-20 s).

import { test, mock } from "node:test";
import assert from "node:assert/strict";

Object.assign(globalThis, { requestAnimationFrame: (f: (t: number) => void) => (f(0), 0) });
const { invoked } = await import("./stores/node-stores.mjs");
const { frameArrived, frameCame, frameDrawn, framePainted, latestFrame, setViewResolution } = await import(
  "./view-timing.ts"
);

/** Nothing comes for a whole report: the module stops its clock, under the mock that made it (a
 *  mock interval cleared under the next test's mock takes that test's clock with it). */
function watchEnds(): void {
  mock.timers.tick(2000);
  mock.timers.reset();
}

test("a share handed back to the JPEG path mid-watch counts what that path draws, under its name", () => {
  mock.timers.enable({ apis: ["setInterval"] });
  for (let seq = 5000; seq < 5010; seq++) {
    frameCame(seq, Date.now(), "decoder");
    frameDrawn(seq);
  }
  // The JPEG path's frames, drawn as the stream view draws them (the newest that came)
  for (let seq = 1; seq <= 10; seq++) {
    frameArrived({ url: "data:", seq, at_ms: Date.now() });
    framePainted(latestFrame());
  }
  mock.timers.tick(2000);
  const reports = invoked()
    .filter(([command]: [string]) => command === "report_view_timing")
    .map(([, a]: [string, { report: { drawn_by: string; arrived: number; drawn: number } }]) => a.report)
    .map((r: { drawn_by: string; arrived: number; drawn: number }) => [r.drawn_by, r.arrived, r.drawn]);
  assert.deepEqual(reports, [
    ["decoder", 10, 10],
    ["jpeg", 10, 10],
  ]);
  watchEnds();
});

// The share's stats take a report's picture size as the share's (report_view_timing): the
// JPEG path's reports carried the WebView decoder's last size after a fallback, over the size
// the app's decoder draws, or the last share's into the next one's watch (1.17 review F5)
test("a path's reports carry only the size its own decoder drew", () => {
  mock.timers.enable({ apis: ["setInterval"] });
  const before = invoked().length;
  for (let seq = 7000; seq < 7025; seq++) {
    frameCame(seq, Date.now(), "decoder");
    frameDrawn(seq);
  }
  setViewResolution((1920 << 16) | 1080);
  // Handed back to the JPEG path
  for (let seq = 1; seq <= 25; seq++) {
    frameArrived({ url: "data:", seq, at_ms: Date.now() });
    framePainted(latestFrame());
  }
  // A late draw of the decoder's after it gave the share back says no size of the JPEG path's
  setViewResolution((1920 << 16) | 1080);
  mock.timers.tick(2000);
  // And the decoder again (another watch), before it drew anything
  for (let seq = 9000; seq < 9025; seq++) frameCame(seq, Date.now(), "decoder");
  mock.timers.tick(2000);
  const reports = invoked()
    .slice(before)
    .filter(([command]: [string]) => command === "report_view_timing")
    .map(([, a]: [string, { report: { drawn_by: string; resolution: number } }]) => [
      a.report.drawn_by,
      a.report.resolution,
    ]);
  assert.deepEqual(reports, [
    ["decoder", (1920 << 16) | 1080],
    ["jpeg", 0],
    ["decoder", 0],
  ]);
  watchEnds();
});

// The same, with no report between the paths: the decoder's size went with its path, not only
// with a report that found nothing (a share given back to the JPEG path, then another share the
// WebView decodes, within one report)
test("a size the decoder drew goes with its path, within one report", () => {
  mock.timers.enable({ apis: ["setInterval"] });
  const before = invoked().length;
  for (let seq = 7000; seq < 7025; seq++) {
    frameCame(seq, Date.now(), "decoder");
    frameDrawn(seq);
  }
  setViewResolution((1920 << 16) | 1080);
  for (let seq = 1; seq <= 5; seq++) frameArrived({ url: "data:", seq, at_ms: Date.now() });
  for (let seq = 9000; seq < 9025; seq++) frameCame(seq, Date.now(), "decoder");
  mock.timers.tick(2000);
  const sizes = invoked()
    .slice(before)
    .filter(([command]: [string]) => command === "report_view_timing")
    .map(([, a]: [string, { report: { drawn_by: string; resolution: number } }]) => [
      a.report.drawn_by,
      a.report.resolution,
    ]);
  assert.deepEqual(sizes, [
    ["decoder", (1920 << 16) | 1080],
    ["jpeg", 0],
    ["decoder", 0],
  ]);
  watchEnds();
});
