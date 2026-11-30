// Dive 5, finding F1, end to end through the real transport.ts (d5-sim.ts: the real transport,
// pacer and ladder rules on a fake clock; the sharer and the link are modelled). A link with
// unlimited room whose round trip rises mid-share: nothing queues anywhere, yet the share is
// found queued again and again, each time at the rate it was itself sending after the cut
// before, and the picture nearly stops for about 20 s. These tests fail today.

import { test } from "node:test";
import assert from "node:assert/strict";
import { fpsIn, simulate } from "./d5-sim.ts";

const START = 12_000;
const RISE_AT = START + 30_000;

for (const tcp of [false, true]) {
  const carrier = tcp ? "the TCP fallback" : "WebTransport";
  for (const [from, to] of [
    [40, 140],
    [40, 240],
  ]) {
    test(`d5 F1, ${carrier}: a link with room whose round trip rises from ${from} to ${to} ms still carries the share at its frame rate`, async () => {
      const r = await simulate({
        tcp,
        link: { bps: () => Infinity, rttMs: (t) => (t < RISE_AT ? from : to) },
        // 720p30 of a moving picture: 13 KB a frame, 3.2 Mbit/s, as the encoder bench had it
        share: { frameBytes: (_t, key) => (key ? 120_000 : 13_000) },
        startAt: START,
        ms: RISE_AT + 60_000,
      });
      const finds = r.link.uplinkFinds();
      const before = fpsIn(r.made, RISE_AT - 10_000, RISE_AT);
      const after = fpsIn(r.made, RISE_AT, RISE_AT + 20_000);
      const worst = Math.max(...r.timeline.backlogMs);
      // The link never held more than the frame just handed to it
      assert.ok(worst < 5, `the link queued ${worst} ms`);
      assert.ok(before > 29, `${before} frames a second before the rise`);
      assert.ok(
        after > 25,
        `${after.toFixed(1)} frames a second in the 20 s after the rise (${before.toFixed(1)} before); found queued ${finds.length} times, ` +
          `paced at ${finds.map((f) => Math.round(f[2] / 1000)).join(", ")} kbit/s; the ladder went ${r.steps.map((s) => s.level).join(" > ")}`,
      );
      assert.equal(finds.length, 0, "found queued on a link that queued nothing");
    });
  }
}

test("d5 F1 control: with a steady round trip the same share is never found, on either carrier", async () => {
  for (const tcp of [false, true]) {
    for (const ms of [40, 240]) {
      const r = await simulate({
        tcp,
        link: { bps: () => Infinity, rttMs: () => ms },
        share: { frameBytes: (_t, key) => (key ? 120_000 : 13_000) },
        startAt: START,
        ms: START + 60_000,
      });
      assert.equal(r.link.uplinkFinds().length, 0, `${tcp ? "tcp" : "wt"} ${ms} ms`);
      assert.ok(fpsIn(r.made, START + 10_000, START + 60_000) > 29);
    }
  }
});

for (const tcp of [false, true]) {
  test(`d5 F1, ${tcp ? "the TCP fallback" : "WebTransport"}: a link with room whose round trip wanders (40 ms for 2 s, 140 ms for 1 s) carries the share at its frame rate`, async () => {
    const from = START + 15_000;
    const ms = START + 90_000;
    const r = await simulate({
      tcp,
      link: { bps: () => Infinity, rttMs: (t) => (t >= from && (t - START) % 3_000 >= 2_000 ? 140 : 40), ordered: true },
      share: { frameBytes: (_t, key) => (key ? 120_000 : 13_000) },
      startAt: START,
      ms,
    });
    const finds = r.link.uplinkFinds();
    const worst = Math.max(...r.timeline.backlogMs);
    assert.ok(worst < 5, `the link queued ${worst} ms`);
    const late = fpsIn(r.made, ms - 30_000, ms);
    assert.ok(
      late > 25,
      `${late.toFixed(1)} frames a second in the share's last 30 s (${fpsIn(r.made, START + 5_000, from).toFixed(1)} before the round trip began to wander); ` +
        `found queued ${finds.length} times; the ladder went ${r.steps.map((s) => s.level).join(" > ")}`,
    );
  });
}

// Eight frames out and more past the least (a 60 fps share, or a big rise at 30 fps): while the
// step's first acks are on their way, what is out climbs as behind a queue (rc.2 took it for
// growth: 5-6 finds after the rise, 13-27 frames a second)
for (const [fps, to, bytes] of [
  [60, 400, 8_000],
  [30, 600, 13_000],
]) {
  test(`WebTransport: a ${fps} fps share on a link with room whose round trip rises from 40 to ${to} ms keeps its frame rate`, async () => {
    const rise = START + 15_000;
    const ms = rise + 30_000;
    const r = await simulate({
      tcp: false,
      link: { bps: () => 1e9, rttMs: (t) => (t < rise ? 40 : to) },
      share: { fps, frameBytes: (_t, key) => (key ? bytes * 1.2 : bytes), talkFrom: START },
      startAt: START,
      ms,
    });
    const finds = r.link.uplinkFinds().filter((f) => f[0] >= rise);
    const after = fpsIn(r.made, rise, ms);
    assert.ok(
      finds.length === 0 && after >= 0.9 * fps,
      `${finds.length} finds after the rise, first ${JSON.stringify(finds[0])}; ${after.toFixed(1)} frames a second after it (${fps} before)`,
    );
  });
}

// The same rise with one frame acked half-way, as netem steps a path (a rise spread over that
// frame's time): its ack ends the step's own ack gap, and the full step's first ack comes after a
// gap about as long, not twice it (merged fix round: 2-5 finds after the rise, 12-31 frames a second)
for (const [fps, to, bytes, over] of [
  [60, 300, 8_000, 17],
  [60, 400, 8_000, 17],
  [30, 400, 13_000, 67],
  [30, 600, 13_000, 67],
]) {
  test(`WebTransport: a ${fps} fps share on a link with room whose round trip rises from 40 to ${to} ms over ${over} ms keeps its frame rate`, async () => {
    const rise = START + 15_000;
    const ms = rise + 30_000;
    const r = await simulate({
      tcp: false,
      link: { bps: () => 1e9, rttMs: (t) => (t < rise ? 40 : t < rise + over ? 40 + ((to - 40) * (t - rise)) / over : to) },
      share: { fps, frameBytes: (_t, key) => (key ? bytes * 1.2 : bytes), talkFrom: START },
      startAt: START,
      ms,
    });
    const finds = r.link.uplinkFinds().filter((f) => f[0] >= rise);
    const after = fpsIn(r.made, rise, ms);
    assert.ok(
      finds.length === 0 && after >= 0.9 * fps,
      `${finds.length} finds after the rise, first ${JSON.stringify(finds[0])}; ${after.toFixed(1)} frames a second after it (${fps} before)`,
    );
  });
}

// ...and a queue's acks are no step: on a link that carries half the share each ack comes a
// frame's time on the wire after the last (69 ms for 13 KB at 1.5 Mbit/s), past PENDING_GROW_MS
// but never twice the gap before, so what is out keeps its lowest and grows against it. Were
// each such ack to start the lowest over, the find came 0.82 s into the share, behind 1.1 s of video
test("WebTransport: a share more than twice what its 1.5 Mbit/s link carries is found before a second of video waits", async () => {
  const r = await simulate({
    tcp: false,
    link: { bps: () => 1.5e6, rttMs: () => 40 },
    share: { frameBytes: (_t, key) => (key ? 15_000 : 13_000), talkFrom: START },
    startAt: START,
    ms: START + 6_000,
  });
  const finds = r.link.uplinkFinds();
  const backlog = r.timeline.backlogMs.slice(START / 100, (START + 4_000) / 100);
  const first = finds.length ? finds[0][0] - START : Infinity;
  assert.ok(
    first < 750 && Math.max(...backlog) < 1_000,
    `first find ${first} ms into the share; the link's backlog ${Math.max(...backlog)} ms at most in its first 4 s`,
  );
});

// ...nor are a queue's acks a step's where each frame takes PENDING_GROW_MS more than the frame
// gap to cross (13 KB at 0.5 Mbit/s: 208 ms, 175 ms past a 30 fps frame gap; 8 KB at 0.7 Mbit/s:
// 91 ms, 75 ms past a 60 fps one): each ack's round trip is that much past the one before. Only
// the ack right after one that ended a gap of its own counts as a step's; were each such ack to
// start the lowest over, the find came 858 and 663 ms into the share, against 792 and 595
for (const [fps, bytes, bps, by] of [
  [30, 13_000, 0.5e6, 825],
  [60, 8_000, 0.7e6, 630],
]) {
  test(`WebTransport: a ${fps} fps share of ${bytes / 1000} KB frames on a ${bps / 1e6} Mbit/s link is found within ${by} ms`, async () => {
    const r = await simulate({
      tcp: false,
      link: { bps: () => bps, rttMs: () => 40 },
      share: { fps, frameBytes: (_t, key) => (key ? bytes * 1.2 : bytes), talkFrom: START },
      startAt: START,
      ms: START + 6_000,
    });
    const finds = r.link.uplinkFinds();
    const first = finds.length ? finds[0][0] - START : Infinity;
    assert.ok(first < by, `first find ${first} ms into the share`);
  });
}

// ...and after a gap's end only the ack right after it counts: a link that drops from 20 to 0.8
// Mbit/s under a 60 fps share of 8 KB frames sends its first acks after a gap of their own (80 ms
// on the wire against 17 ms between acks), and from then on each is 63 ms past the one before, a
// queue's. Were every ack after the first gap's end to count as a step's, the find came 659 ms
// after the drop, against 591
test("WebTransport: a 60 fps share whose 20 Mbit/s link drops to 0.8 Mbit/s is found within 625 ms of the drop", async () => {
  const drop = START + 10_000;
  const r = await simulate({
    tcp: false,
    link: { bps: (t) => (t >= drop ? 0.8e6 : 20e6), rttMs: () => 40 },
    share: { fps: 60, frameBytes: (_t, key) => (key ? 9_600 : 8_000), talkFrom: START },
    startAt: START,
    ms: drop + 6_000,
  });
  const finds = r.link.uplinkFinds().filter((f) => f[0] >= drop);
  const first = finds.length ? finds[0][0] - drop : Infinity;
  assert.ok(first < 625, `first find ${first} ms after the drop`);
});
