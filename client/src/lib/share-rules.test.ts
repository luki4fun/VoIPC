// The browser sharer's pacing and keyframe rules, and a viewer's on a media edge.
// Pure functions only.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  KEYFRAME_INTERVAL_MS,
  paceFrame,
  shouldForceKey,
  frameTooLarge,
  MAX_DECODE_PIXELS,
  MAX_FRAME_BYTES,
  VIDEO_WIRE,
  EDGE_SILENT_MS,
  EDGE_STALLED_MS,
  edgeFailedDue,
  validEdgeView,
  BOTTOM_LEVEL,
  CLIMB_AFTER_MS,
  HELD_BLOCKS_CLIMB_MS,
  ROOM_SHOWN_MS,
  FIRST_CLIMB_MS,
  climbHeld,
  startLevel,
  CLIMB_MAX_MS,
  VIDEO_LEVELS,
  rungOf,
  rungSize,
  shareContentOf,
  LossTally,
  climbWaitAfter,
  linkCountsStepDown,
  reportsStepDown,
  lossMajority,
  LEVELS,
  START_LEVEL,
  nextLevel,
  DecodeBacklog,
  gapHoldsForKey,
  MAX_DECODE_QUEUE,
  MAX_DECODE_WAIT_MS,
  START_KEY_GRACE_MS,
  StartKey,
  tickEncode,
  IDLE_MS,
  TOP_UPS,
  HEARTBEAT_MS,
  refusedFrame,
  nextEncoder,
} from "./share-rules.ts";

/** One frame at 60 fps, in µs. */
const I = 16667;

test("frames are paced on the capture clock", () => {
  assert.equal(paceFrame(-Infinity, 5000, I), 5000, "the first frame is always on time");
  // A little early is on time, and the deadline steps from the last one
  assert.equal(paceFrame(100000, 96000, I), 116667);
  assert.equal(paceFrame(100000, 90000, I), null, "too early: held back");
  // Late: the deadline restarts from the frame, not a run of catch-up frames
  assert.equal(paceFrame(100000, 150000, I), 150000);
  assert.equal(paceFrame(5000000, 1000, I), 1000, "a clock that went back is a new clock");
});

test("a backed-up uplink gets one keyframe a second, not one a frame", () => {
  assert.equal(shouldForceKey(false, 1000, 5000, 0), false, "nothing asked, nothing due");
  assert.equal(shouldForceKey(true, 1000, 200, 0), true, "asked, uplink clear");
  assert.equal(shouldForceKey(true, 1000, 200, 12), false, "the storm");
  assert.equal(shouldForceKey(true, 1000, 1000, 12), true, "spaced out, still sent");
  assert.equal(shouldForceKey(false, KEYFRAME_INTERVAL_MS, 5000, 3), true, "the periodic IDR");
});

test("2.3: the periodic key is a 30 s safety net, and a frame encoded again never takes it", () => {
  assert.equal(KEYFRAME_INTERVAL_MS, 30_000);
  assert.equal(shouldForceKey(false, 4_000, 5000, 0), false, "no key every 4 s");
  assert.equal(shouldForceKey(false, 0, 60_000, 0), false, "again: sinceKey 0");
});

test("2.3: one key at a watch's start: the request the start causes is answered by its key", () => {
  const k = new StartKey();
  assert.equal(k.answers(0), false, "no watch started: every request counts");
  k.watchStarted();
  assert.equal(k.answers(5), true, "the start's key is still owed");
  k.sent(10);
  assert.equal(k.answers(300), false, "the start's own came already: the next is a real one");

  const far = new StartKey();
  far.watchStarted();
  far.sent(10);
  assert.equal(far.answers(10 + START_KEY_GRACE_MS - 1), true, "the viewer's own, a round trip after the key");
  const late = new StartKey();
  late.watchStarted();
  late.sent(10);
  assert.equal(late.answers(10 + START_KEY_GRACE_MS), false, "past the grace: a real request");
});

test("R2: after the start key, only the start's own request is answered: a later viewer gets its key", () => {
  const k = new StartKey();
  k.watchStarted();
  k.sent(0);
  assert.equal(k.answers(250), true, "the first viewer's own, from far");
  assert.equal(k.answers(400), false, "a viewer who started watching after the key went out");
  assert.equal(k.answers(450), false, "and its relay's ask, or a loss: every one counts");
});

test("2.3: the tick encodes a wanted key only on a source quiet for two intervals (M8)", () => {
  const base = { encoded: true, keyWanted: true, intervalMs: 33.3, idleEncodes: 0, sinceEncodeMs: 40 };
  assert.equal(tickEncode({ ...base, quietMs: 40 }), "none", "a source a few ms late: its next frame takes the key");
  assert.equal(tickEncode({ ...base, quietMs: 67 }), "key", "quiet: the held frame as a key");
  assert.equal(tickEncode({ ...base, encoded: false, keyWanted: false, quietMs: 34 }), "held", "held back by pacing: after one interval");
});

test("2.3: a still screen is refined with deltas, then kept alive each second, and never sent a periodic key", () => {
  // The source went quiet at 0; the tick runs every 33 ms; what goes out, and when
  const out: [number, string][] = [];
  let idle = 0;
  let lastEncode = 0;
  for (let t = 0; t <= 20_000; t += 33) {
    const what = tickEncode({
      encoded: true,
      keyWanted: false,
      quietMs: t,
      intervalMs: 33.3,
      idleEncodes: idle,
      sinceEncodeMs: t - lastEncode,
    });
    if (what === "none") continue;
    out.push([t, what]);
    idle++;
    lastEncode = t;
  }
  assert.ok(out.every(([, w]) => w === "refine"), "deltas only");
  const at = out.map(([t]) => t);
  assert.equal(at.slice(0, TOP_UPS).every((t, i) => i === 0 || t - at[i - 1] >= IDLE_MS && t - at[i - 1] < IDLE_MS + 34), true, `top-ups ${IDLE_MS} ms apart: ${at}`);
  assert.ok(at[0] >= IDLE_MS && at[0] < IDLE_MS + 34, "the first once the screen counts as still");
  const beats = at.slice(TOP_UPS);
  assert.ok(beats.length >= 15 && beats.length <= 18, `then one a second: ${beats.length} in ~18 s`);
  assert.ok(beats.every((t, i) => i === 0 || t - beats[i - 1] >= HEARTBEAT_MS), "a heartbeat each second");
});

test("W1-R3: a frame that does not go out owes a key; only a full uplink or an oversized frame is loss", () => {
  assert.deepEqual(refusedFrame("seal-failed"), { oweKey: true, loss: false, stepDown: false });
  assert.deepEqual(refusedFrame("no-media-key"), { oweKey: true, loss: false, stepDown: false });
  assert.deepEqual(refusedFrame("not-sent"), { oweKey: true, loss: true, stepDown: false });
  assert.deepEqual(refusedFrame("too-large"), { oweKey: true, loss: true, stepDown: true });
});

test("3.3: an encoder that keeps failing falls to the next of the probe list with the same codec", () => {
  // web/backend/video-encode.ts ENCODER_CANDIDATES (the share's and the camera's)
  const list = [
    { codec: "H264", webCodec: "avc1.640033" },
    { codec: "H264", webCodec: "avc1.4d0033" },
    { codec: "Vp9", webCodec: "vp09.00.10.08" },
    { codec: "Vp8", webCodec: "vp8" },
  ];
  assert.equal(nextEncoder(list, "avc1.640033")?.webCodec, "avc1.4d0033", "High falls to Main");
  // Viewers decode the codec they were told when they started watching: never another one
  assert.equal(nextEncoder(list, "avc1.4d0033"), null);
  assert.equal(nextEncoder(list, "vp09.00.10.08"), null);
  assert.equal(nextEncoder(list, "vp8"), null);
  assert.equal(nextEncoder(list, "av01.0.08M.08"), null, "not in the list");
  // The probe list as video-encode.ts has it: every fall stays on the share's codec
  const src = readFileSync(new URL("../web/backend/video-encode.ts", import.meta.url), "utf8");
  const listed = [...src.matchAll(/\{ codec: "(\w+)", webCodec: "([^"]+)" \}/g)].map((m) => ({ codec: m[1], webCodec: m[2] }));
  assert.deepEqual(listed, list, "video-encode.ts's probe list");
});

test("the sharer's frame limit is the wire's: every larger frame would fail to seal", () => {
  // The numbers it is made of, read from voipc_protocol::video as declared there
  const rust = readFileSync(new URL("../../../crates/voipc-protocol/src/video.rs", import.meta.url), "utf8");
  const declared = (name: string) => {
    const m = rust.match(new RegExp(`pub const ${name}: usize = (\\d+);`));
    assert.ok(m, `${name} is declared in video.rs`);
    return Number(m[1]);
  };
  for (const [name, value] of Object.entries(VIDEO_WIRE)) assert.equal(value, declared(name), name);
  assert.ok(
    rust.includes("MAX_VIDEO_PACKET_SIZE - ENCRYPTED_VIDEO_HEADER_SIZE - 16;"),
    "a sealed fragment's payload is the packet less its header and the 16-byte tag",
  );
  // build_video_frame_stream (voipc-web media.rs): needed = div_ceil(len, payload), at most 255
  const payload = VIDEO_WIRE.MAX_VIDEO_PACKET_SIZE - VIDEO_WIRE.ENCRYPTED_VIDEO_HEADER_SIZE - 16;
  const seals = (len: number) => Math.ceil(len / payload) <= VIDEO_WIRE.MAX_FRAGMENTS_PER_FRAME;
  assert.equal(MAX_FRAME_BYTES, 316_965);
  assert.ok(seals(MAX_FRAME_BYTES), "the largest frame let through seals");
  assert.ok(!seals(MAX_FRAME_BYTES + 1), "one byte more does not");
  // The frames a 17-byte header let through, which then failed to seal
  for (const len of [316_966, 317_500, 317_985]) {
    assert.ok(len > MAX_FRAME_BYTES, `${len} bytes are over the limit`);
    assert.ok(!seals(len), `${len} bytes do not seal`);
  }
});

test("a viewer stops on a picture larger than the desktop viewer decodes", () => {
  const frame = (cw: number, ch: number, dw = cw, dh = ch) => ({ codedWidth: cw, codedHeight: ch, displayWidth: dw, displayHeight: dh });
  // Every share resolution, either way up, and the coded padding of 1080p
  for (const [w, h] of [[1920, 1080], [1080, 1920], [1920, 1088], [1280, 720], [2048, 2048]]) {
    assert.equal(frameTooLarge(frame(w, h)), false, `${w}x${h}`);
  }
  assert.equal(frameTooLarge(frame(2049, 2048)), true);
  assert.equal(frameTooLarge(frame(4096, 2160)), true);
  assert.equal(frameTooLarge(frame(16, 16384)), false, "counted by its pixels, as FFmpeg's max_pixels is");
  assert.equal(frameTooLarge(frame(1024, 4097)), true);
  // Small in pixels, but asking for a huge canvas
  assert.equal(frameTooLarge(frame(1920, 1080, 8192, 4320)), true);
  assert.equal(MAX_DECODE_PIXELS, 2048 * 2048);
});

test("edgeFailedDue: 10 s without a first whole frame, 45 s after one, and again 10 s after the last word", () => {
  const ready = 1_000;
  assert.equal(edgeFailedDue(ready + EDGE_SILENT_MS - 1, ready, false, true), false);
  assert.equal(edgeFailedDue(ready + EDGE_SILENT_MS, ready, false, true), true, "silent since the Ready");
  // A frame moved the mark, and the edge that sent it is given longer
  const frame = ready + 8_000;
  assert.equal(edgeFailedDue(frame + EDGE_STALLED_MS - 1, frame, true, true), false);
  assert.equal(edgeFailedDue(frame + EDGE_STALLED_MS, frame, true, true), true, "silent since its last frame");
  // The caller moves the mark to its last EdgeFailed too
  const told = frame + EDGE_STALLED_MS;
  assert.equal(edgeFailedDue(told + EDGE_SILENT_MS - 1, told, false, true), false, "no more often than every 10 s");
  assert.equal(edgeFailedDue(told + EDGE_SILENT_MS, told, false, true), true, "the relay did not answer: again");
  assert.equal(edgeFailedDue(ready + 60_000, ready, false, false), false, "a connect has bounds of its own");
  assert.ok(EDGE_STALLED_MS > KEYFRAME_INTERVAL_MS + 10_000, "a slow link's next keyframe has time to arrive");
  const rust = readFileSync(new URL("../../src-tauri/src/edge_view.rs", import.meta.url), "utf8");
  for (const [name, ours] of Object.entries({ EDGE_SILENT_MS, EDGE_STALLED_MS })) {
    const native = rust.match(new RegExp(`pub const ${name}: u64 = ([\\d_]+);`));
    assert.equal(ours, Number(native?.[1].replaceAll("_", "")), `the desktop app's ${name}`);
  }
});

/** An edge the app connects to: every field at a bound it may reach. */
const edge = () => ({
  host: "edge-1.example.org",
  port: 9991,
  cert_hashes: [Array(32).fill(7), new Uint8Array(32)],
  ticket: Array(256).fill(1),
});

test("validEdgeView takes a host name or IP, a port, 1 to 4 hashes and a short ticket", () => {
  assert.equal(validEdgeView(edge()), true);
  for (const host of ["localhost", "a", "x-1.y", "192.0.2.10", "0.0.0.0", "::1", "2001:db8::7", "::ffff:192.0.2.1", `${"a".repeat(63)}.org`]) {
    assert.equal(validEdgeView({ ...edge(), host }), true, host);
  }
  assert.equal(validEdgeView({ ...edge(), port: 1 }), true);
  assert.equal(validEdgeView({ ...edge(), port: 65535 }), true);
  assert.equal(validEdgeView({ ...edge(), cert_hashes: Array(4).fill(Array(32).fill(0)) }), true);
  assert.equal(validEdgeView({ ...edge(), ticket: [] }), true, "the edge refuses it, not the app");
});

test("validEdgeView refuses what no connect could use, so the app says the edge failed", () => {
  const bad: [string, Record<string, unknown>][] = [
    ["no host", { host: "" }],
    ["brackets", { host: "[::1]" }],
    ["a path in the host", { host: "edge.example.org/x" }],
    ["a port in the host", { host: "edge.example.org:9991" }],
    ["a URL closing its brackets", { host: "::1]/x?[" }],
    ["a zone", { host: "fe80::1%eth0" }],
    ["not IPv6", { host: "1:2:3" }],
    ["an octet past 255", { host: "192.0.2.256" }],
    ["three octets", { host: "192.0.2" }],
    ["a leading zero", { host: "192.0.2.010" }],
    ["a number as top-level name", { host: "edge.123" }],
    ["a label past 63", { host: `${"a".repeat(64)}.org` }],
    ["a name past 253", { host: `${"a.".repeat(127)}org` }],
    ["a dash at a label's end", { host: "edge-.example.org" }],
    ["an empty label", { host: "edge..org" }],
    ["not ASCII", { host: "bücher.example" }],
    ["a space", { host: "edge example" }],
    ["not a string", { host: 7 }],
    ["port 0", { port: 0 }],
    ["port past 65535", { port: 65536 }],
    ["a fractional port", { port: 9991.5 }],
    ["no hash", { cert_hashes: [] }],
    ["five hashes", { cert_hashes: Array(5).fill(Array(32).fill(0)) }],
    ["a short hash", { cert_hashes: [Array(31).fill(0)] }],
    ["a long hash", { cert_hashes: [new Uint8Array(33)] }],
    ["a hash of no bytes", { cert_hashes: [Array(32).fill(256)] }],
    ["hashes not a list", { cert_hashes: "00" }],
    ["a ticket past 256 bytes", { ticket: Array(257).fill(0) }],
    ["a ticket of no bytes", { ticket: [1, -1] }],
    ["no ticket", { ticket: undefined }],
  ];
  for (const [why, change] of bad) assert.equal(validEdgeView({ ...edge(), ...change }), false, why);
  assert.equal(validEdgeView(null), false);
  assert.equal(validEdgeView("edge.example.org"), false);
});

test("lossMajority: more than half of the viewers step the share down; one of two is not a majority (row 4.1)", () => {
  assert.equal(lossMajority(1, 1), true);
  assert.equal(lossMajority(1, 2), false, "one of two is that viewer's own link");
  assert.equal(lossMajority(2, 2), true);
  assert.equal(lossMajority(1, 3), false);
  assert.equal(lossMajority(2, 3), true);
  assert.equal(lossMajority(2, 5), false);
  assert.equal(lossMajority(3, 5), true);
  assert.equal(lossMajority(1, 0), true, "no count yet: a single report");
  assert.equal(lossMajority(0, 0), false);
  assert.equal(lossMajority(4, 9), false);
  assert.equal(lossMajority(5, 9), true);
  assert.equal(lossMajority(500, 1000), false);
  assert.equal(lossMajority(501, 1000), true);
});

test("row 4.1: one viewer's report steps the share only with the relay's link counts; the counts alone when most are dropped for or behind", () => {
  const t = new LossTally();
  assert.equal(t.report(7, 1000), 1);
  assert.equal(t.report(7, 1500), 1, "a viewer counts once");
  assert.equal(t.report(8, 2000), 2);
  assert.equal(t.report(9, 3600), 2, "7's report is older than LOSS_REPORT_TTL_MS");
  // One viewer: its loss is its own link's, unless the relay counts it dropped for or behind
  assert.equal(reportsStepDown(1, 1, true, false), false);
  assert.equal(reportsStepDown(1, 1, true, true), true);
  assert.equal(reportsStepDown(1, 1, false, false), true, "a relay before 28 counts nothing: as before");
  // Two viewers, one lossy: not a majority, with or without counts
  assert.equal(reportsStepDown(1, 2, true, true), false);
  assert.equal(reportsStepDown(2, 2, true, false), true, "both: the share's own rate");
  assert.equal(reportsStepDown(2, 3, true, false), true);
  // The relay's counts: the one viewer, or most of them
  assert.equal(linkCountsStepDown(1, 1, 0), true);
  assert.equal(linkCountsStepDown(1, 0, 1), true);
  assert.equal(linkCountsStepDown(2, 1, 1), false, "one slow viewer of two pays alone (4.2)");
  assert.equal(linkCountsStepDown(3, 2, 0), true);
  assert.equal(linkCountsStepDown(3, 1, 1), false);
  assert.equal(linkCountsStepDown(0, 0, 0), false);
});

test("nextLevel: the ladder steps down on loss with a hold, and climbs after quiet", () => {
  // Fresh loss, long since the last change: one step down
  assert.equal(nextLevel(0, 100, 10_000, "down", 30_000), 1);
  // A burst of reports within the hold is one step, not many
  assert.equal(nextLevel(1, 100, 500, "down", 30_000), 1);
  assert.equal(nextLevel(3, 100, 10_000, "down", 30_000), 4, "two rungs under the old four (row 4.3)");
  assert.equal(nextLevel(BOTTOM_LEVEL, 100, 10_000, "down", 30_000), BOTTOM_LEVEL, "never past the last level");
  assert.equal(nextLevel(2, 5_000, 5_000, "down", 30_000), 2, "loss just stopped: hold the level");
  assert.equal(nextLevel(2, 31_000, 31_000, "down", 30_000), 1, "quiet long enough: climb one level");
  assert.equal(nextLevel(2, 31_000, 1_000, "down", 30_000), 2, "not right after a change");
  assert.equal(nextLevel(0, Number.MAX_SAFE_INTEGER, 60_000, "up", 30_000), 0, "level 0 stays put");
  for (const [scale, divisor] of LEVELS) assert.ok(scale > 0 && divisor >= 1);
});

test("nextLevel: a share starts one level low, climbs after 5 s without loss, and a climb that meets loss goes back at once", () => {
  assert.equal(START_LEVEL, 1);
  const never = Number.MAX_SAFE_INTEGER;
  assert.equal(nextLevel(START_LEVEL, never, 4_999, "start", 30_000), 1, "not before 5 s");
  assert.equal(nextLevel(START_LEVEL, never, 5_000, "start", 30_000), 0, "5 s without loss: climb");
  // A loss after the start, 3 s ago and over now: no quick climb on that link
  assert.equal(nextLevel(START_LEVEL, 3_000, 6_000, "start", 30_000), 1);
  // A loss from before this video started (the share was watched earlier) does not count
  assert.equal(nextLevel(START_LEVEL, 9_000, 6_000, "start", 30_000), 0);
  // Loss at the start level steps down with the hold, as any loss does
  assert.equal(nextLevel(START_LEVEL, 100, 1_000, "start", 30_000), 1);
  assert.equal(nextLevel(START_LEVEL, 100, 3_000, "start", 30_000), 2);
  // The climb met loss: back at once, without the hold
  assert.equal(nextLevel(0, 100, 200, "up", 30_000), 1);
  // A step down after that waits for the hold again
  assert.equal(nextLevel(1, 100, 200, "down", 30_000), 1);
  // After a climb back from loss, the next climb waits the long quiet
  assert.equal(nextLevel(1, 10_000, 10_000, "down", 30_000), 1);
  assert.equal(nextLevel(1, 30_000, 30_000, "down", 30_000), 0);
  // A loss in the start's first second, none since: the long quiet, never stuck at 60 %
  assert.equal(nextLevel(START_LEVEL, 40_000, 41_000, "start", 30_000), 0);
  assert.equal(nextLevel(START_LEVEL, 599_500, 600_000, "start", 30_000), 0);
  assert.equal(nextLevel(START_LEVEL, 29_999, 30_500, "start", 30_000), 1);
  // A loss at the very moment the video started counts as before it
  assert.equal(nextLevel(START_LEVEL, 5_000, 5_000, "start", 30_000), 0);
  // Start at level 0 (a native rebuild at the video's start failed): nothing to climb
  assert.equal(nextLevel(0, never, 60_000, "start", 30_000), 0);
  assert.equal(nextLevel(0, 100, 3_000, "start", 30_000), 1);
  // After a successful climb above level 0, the next one waits the long quiet
  assert.equal(nextLevel(2, 10_000, 10_000, "up", 30_000), 2);
  assert.equal(nextLevel(2, 30_000, 30_000, "up", 30_000), 1);
});

test("nextLevel gives share-ladder-grid.txt, which the native sharer's next_level is held to too", () => {
  // The same grid, in the same order, as voipc-share ladder/tests.rs: a change to one sharer's
  // rule alone fails here or there. After a change to both, regenerate the file from this.
  const AGES = [100, 1_999, 2_000, 3_000, 4_999, 5_000, 6_000, 14_999, 15_000, 30_000, 1_000_000_000_000];
  let got = "";
  for (let level = 0; level < LEVELS.length; level++)
    for (const age of AGES)
      for (const since of AGES)
        for (const change of ["start", "up", "down"] as const) got += String(nextLevel(level, age, since, change, CLIMB_AFTER_MS));
  const want = readFileSync(new URL("./share-ladder-grid.txt", import.meta.url), "utf8").trim();
  assert.equal(got, want);
});

test("row 4.1: climbs probe: doubling on a failed climb to CLIMB_MAX_MS, started over by one that held (ladder.rs the same)", () => {
  const w0 = CLIMB_AFTER_MS;
  assert.ok(w0 < 30_000, "faster than the old fixed 30 s");
  assert.equal(nextLevel(2, w0, w0, "down", w0), 1);
  assert.equal(nextLevel(2, w0 - 1, w0, "down", w0), 2);
  assert.equal(nextLevel(1, 100, 2_000, "up", w0), 2, "a climb that met loss: back at once");
  let w = climbWaitAfter(w0, 1, "up", "down", 2_000);
  assert.equal(w, 2 * w0);
  assert.equal(nextLevel(2, w - 1, w - 1, "down", w), 2);
  assert.equal(nextLevel(2, w, w, "down", w), 1);
  w = climbWaitAfter(w, 1, "up", "down", 5_000);
  assert.equal(w, CLIMB_MAX_MS);
  assert.equal(climbWaitAfter(w, 1, "up", "down", 5_000), CLIMB_MAX_MS);
  assert.equal(climbWaitAfter(CLIMB_MAX_MS, 0, "up", "down", CLIMB_MAX_MS), w0);
  assert.equal(climbWaitAfter(2 * w0, 1, "up", "up", 2 * w0), w0);
  assert.equal(climbWaitAfter(2 * w0, 2, "down", "down", 3_000), 2 * w0);
  assert.equal(climbWaitAfter(2 * w0, 1, "start", "down", 1_000), 2 * w0);
  assert.equal(climbWaitAfter(w0, START_LEVEL, "start", "up", 5_000), w0, "the plain start's climb keeps it");
});

test("row 4.3: two rungs under 25 %: text keeps its size and drops frames, video keeps its frames and shrinks (ladder.rs the same)", () => {
  assert.equal(LEVELS.length, 6);
  assert.equal(VIDEO_LEVELS.length, 6);
  assert.equal(BOTTOM_LEVEL, 5);
  assert.deepEqual(rungOf("text", 4), [0.15, 3, 1], "10 fps at 30");
  assert.deepEqual(rungOf("text", 5), [0.08, 6, 1], "5 fps at 30");
  assert.deepEqual(rungOf("video", 3), [0.25, 1, 0.5], "every frame, half the size");
  assert.deepEqual(rungOf("video", 5), [0.08, 2, 1 / 3]);
  for (let l = 0; l <= START_LEVEL; l++) assert.deepEqual(rungOf("video", l), rungOf("text", l), "the top two are the same");
  assert.deepEqual(rungSize(1920, 1080, 1), [1920, 1080]);
  assert.deepEqual(rungSize(1920, 1080, 2 / 3), [1280, 720]);
  assert.deepEqual(rungSize(1920, 1080, 0.5), [960, 540]);
  assert.deepEqual(rungSize(1920, 1080, 1 / 3), [640, 360]);
  assert.deepEqual(rungSize(1366, 768, 1 / 3), [454, 256], "even sides");
  assert.equal(nextLevel(4, 100, 10_000, "down", CLIMB_AFTER_MS), 5);
  assert.equal(nextLevel(5, 100, 10_000, "down", CLIMB_AFTER_MS), 5, "never past the bottom rung");
  assert.equal(shareContentOf("video"), "video");
  assert.equal(shareContentOf(undefined), "text");
  assert.equal(shareContentOf("x"), "text");
});

test("row 4.4: frames held back block a climb for 2 s; the TCP fallback starts a level lower (ladder.rs start_level the same)", () => {
  assert.equal(startLevel(false), START_LEVEL);
  assert.equal(startLevel(true), START_LEVEL + 1);
  assert.equal(climbHeld(2, 1, 500), true, "a climb within 2 s of a held frame waits");
  assert.equal(climbHeld(2, 1, HELD_BLOCKS_CLIMB_MS), false);
  assert.equal(climbHeld(1, 2, 0), false, "a step down never waits");
  assert.equal(climbHeld(2, 2, 0), false);
  assert.equal(climbHeld(2, 1, Infinity), false, "nothing held back yet");
});

test("item 1 (P4b): the TCP fallback's start climbs to the plain start once the path showed room, the next climb 5 s later; that climb is a climb (review R2; ladder.rs the same)", () => {
  const tunnel = startLevel(true);
  const never = Number.MAX_SAFE_INTEGER;
  assert.equal(ROOM_SHOWN_MS, HELD_BLOCKS_CLIMB_MS);
  assert.equal(nextLevel(tunnel, never, ROOM_SHOWN_MS - 1, "start", CLIMB_AFTER_MS), tunnel, "not before the path showed room");
  assert.equal(nextLevel(tunnel, never, ROOM_SHOWN_MS, "start", CLIMB_AFTER_MS), START_LEVEL, "2 s of frames out without loss");
  // A delta refused right after the start key (4 ms in) is no reason to wait the 15 s quiet
  assert.equal(nextLevel(tunnel, ROOM_SHOWN_MS - 4, ROOM_SHOWN_MS - 4, "start", CLIMB_AFTER_MS), tunnel);
  assert.equal(nextLevel(tunnel, ROOM_SHOWN_MS, ROOM_SHOWN_MS + 4, "start", CLIMB_AFTER_MS), START_LEVEL);
  // Loss at the tunnel's start steps it down with the hold, as at any start
  assert.equal(nextLevel(tunnel, 100, 1_000, "start", CLIMB_AFTER_MS), tunnel);
  assert.equal(nextLevel(tunnel, 100, 3_000, "start", CLIMB_AFTER_MS), tunnel + 1);
  // After that climb the next one comes as the plain start's first: 5 s later, not CLIMB_AFTER_MS
  const wait = climbWaitAfter(CLIMB_AFTER_MS, tunnel, "start", "up", ROOM_SHOWN_MS);
  assert.equal(wait, FIRST_CLIMB_MS);
  assert.equal(nextLevel(START_LEVEL, never, 4_999, "up", wait), START_LEVEL);
  assert.equal(nextLevel(START_LEVEL, never, 5_000, "up", wait), 0, "full quality 7 s in, not 20 s");
  // ...which held, so the wait starts over at CLIMB_AFTER_MS, as after the plain start's
  assert.equal(climbWaitAfter(wait, START_LEVEL, "up", "up", 5_000), CLIMB_AFTER_MS);
  // A loss 100 ms after that climb: back at once, not after the start's 3 s hold (review R2)...
  assert.equal(nextLevel(START_LEVEL, 100, 100, "up", wait), tunnel);
  // ...and the next try waits twice the wait after a step down, as before P4b
  assert.equal(climbWaitAfter(wait, START_LEVEL, "up", "down", 100), 2 * CLIMB_AFTER_MS);
  // A step down below the tunnel's start is no start: climbs from there wait the quiet
  assert.equal(nextLevel(tunnel, never, 5_000, "down", CLIMB_AFTER_MS), tunnel);
});

test("a burst of frames is decoded, not cut: the decoder is behind only when chunks wait too long", () => {
  // A keyframe and the 12 frames queued behind it, given back at once: decodeQueueSize reads
  // 0..12 before each decode() within one task (Chromium 158, fa1-findings F7)
  const b = new DecodeBacklog();
  for (let i = 0; i < 13; i++) {
    assert.equal(b.behind(i, 1000), false, `chunk ${i} of the burst`);
    b.submitted(1000);
  }
  // The decoder took them all 17 ms later: nothing waits
  assert.equal(b.behind(0, 1017), false);
  // A decoder slower than real time: 30 fps in, one out every 50 ms. The oldest chunk it
  // holds ages until it is past the wait, about 1.5 s in
  const slow = new DecodeBacklog();
  let held = 0;
  let firstBehind = -1;
  for (let t = 0; t < 3000; t += 33) {
    held = Math.max(0, held - (t % 50 < 33 ? 1 : 0));
    if (slow.behind(held, t)) {
      firstBehind = t;
      break;
    }
    slow.submitted(t);
    held++;
  }
  assert.ok(firstBehind > MAX_DECODE_WAIT_MS && firstBehind < 2500, `behind at ${firstBehind} ms`);
  // A queue past its count is behind however fresh
  const full = new DecodeBacklog();
  assert.equal(full.behind(MAX_DECODE_QUEUE - 1, 0), false);
  assert.equal(full.behind(MAX_DECODE_QUEUE, 0), true);
  // A reset decoder holds nothing
  slow.clear();
  assert.equal(slow.behind(0, 10_000), false);
});

test("R10: a frame after a lost one holds the picture and asks for a key, unless it is a key", () => {
  assert.equal(gapHoldsForKey(false), true, "a delta after a loss: its references are gone");
  assert.equal(gapHoldsForKey(true), false, "a keyframe needs nothing before it: no other key asked");
});
