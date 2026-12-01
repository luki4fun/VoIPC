// A share a little over its uplink, over WebTransport, end to end through the real transport.ts
// (d5-sim.ts: the real transport, pacer and ladder rules on a fake clock; the sharer and the
// link are modelled). The queue of ours grows by the share's excess, 5-37 ms a second at 0.5-4 %
// over: under UPLINK_GROW_MS in LEARN_MS. rc.2 learnt each such late spell as a longer path,
// the threshold doubling with each, found nothing, and voice waited behind 0.3-0.9 s of video
// for 30 s and more. rc.1 found these links in 1-12 s; a queue must be found, and voice not
// wait behind it.

import { test } from "node:test";
import assert from "node:assert/strict";
import { simulate } from "./d5-sim.ts";

const START = 12_000;
/** The share's 13 KB deltas as wasm frames them (11 records of 1282 B) at 30 fps, and its voice. */
const ENC = 30 * 14_102 * 8 + 44_000;

/** Of the voice packets sent from `from` on, the share (%) that waited past 150 ms in the link's queue. */
function voiceLate(delays: [number, number][], rtt: number, from: number): number {
  const waits = delays.filter(([t]) => t >= from).map(([, d]) => d - rtt / 2);
  return (100 * waits.filter((d) => d > 150).length) / waits.length;
}

for (const [over, rtt] of [
  [1.02, 40],
  [1.03, 150],
]) {
  test(`WebTransport: a link with room that drops to ${Math.round((over - 1) * 100)} % under the share (${rtt} ms) keeps voice on time`, async () => {
    const drop = START + 15_000;
    const ms = drop + 30_000;
    const r = await simulate({
      tcp: false,
      link: { bps: (t) => (t < drop ? 20e6 : ENC / over), rttMs: () => rtt },
      share: { frameBytes: (_t, key) => (key ? 15_000 : 13_000), talkFrom: START },
      startAt: START,
      ms,
    });
    const finds = r.link.uplinkFinds().filter((f) => f[0] >= drop);
    const late = voiceLate(r.queue.voiceDelays, rtt, drop);
    const backlog = r.timeline.backlogMs.slice(drop / 100, ms / 100);
    const mean = backlog.reduce((a, b) => a + b, 0) / backlog.length;
    // rc.1: found 1.7 s (40 ms) and 4.5 s (150 ms) after the drop, backlog 34-51 ms on average
    assert.ok(
      late < 20 && mean < 150,
      `voice waited past 150 ms for ${late.toFixed(1)} % of its packets in the 30 s after the drop; the link's backlog ` +
        `${Math.round(mean)} ms on average, ${Math.max(...backlog)} ms at most; first find ` +
        `${finds.length ? `${((finds[0][0] - drop) / 1000).toFixed(2)} s after the drop, least ${finds[0][3]} ms` : "never"}`,
    );
  });
}

for (const [over, rtt] of [
  [0.01, 40],
  [0.02, 40],
  [0.01, 150],
]) {
  test(`WebTransport: an encoder ${over * 100} % over a ${rtt} ms uplink is found, and voice does not wait behind it`, async () => {
    const r = await simulate({
      tcp: false,
      link: { bps: () => ENC / (1 + over), rttMs: () => rtt },
      share: { frameBytes: (_t, key) => (key ? 15_000 : 13_000), talkFrom: START },
      startAt: START,
      ms: START + 60_000,
    });
    const finds = r.link.uplinkFinds();
    const late = voiceLate(r.queue.voiceDelays, rtt, START);
    // rc.1: 0.0-0.9 %, found 1.6-10.2 s in
    assert.ok(
      late <= 5,
      `voice waited past 150 ms for ${late.toFixed(1)} % of its packets; the link queued up to ${Math.max(...r.timeline.backlogMs.slice(START / 100))} ms; ` +
        `found ${finds.length} times, first ${finds.length ? `${((finds[0][0] - START) / 1000).toFixed(1)} s` : "never"}`,
    );
    assert.ok(finds.length > 0 && finds[0][0] - START < 15_000, `first find ${finds.length ? finds[0][0] - START : "never"}`);
  });
}

test("WebTransport: the same with frame sizes that wander (+-18 %, the mean kept)", async () => {
  let seed = 1;
  const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
  const r = await simulate({
    tcp: false,
    link: { bps: () => ENC / 1.005, rttMs: () => 40 },
    share: { frameBytes: (_t, key) => (key ? 15_000 : 1280 * (9 + Math.floor(rnd() * 5))), talkFrom: START },
    startAt: START,
    ms: START + 60_000,
  });
  const late = voiceLate(r.queue.voiceDelays, 40, START);
  assert.ok(late <= 5, `voice waited past 150 ms for ${late.toFixed(1)} % of its packets; found ${r.link.uplinkFinds().length} times`);
});

test("control: an encoder 5 % under the same uplink is never found, and voice never waits", async () => {
  const r = await simulate({
    tcp: false,
    link: { bps: () => ENC * 1.05, rttMs: () => 40 },
    share: { frameBytes: (_t, key) => (key ? 15_000 : 13_000), talkFrom: START },
    startAt: START,
    ms: START + 60_000,
  });
  assert.equal(r.link.uplinkFinds().length, 0);
  assert.equal(voiceLate(r.queue.voiceDelays, 40, START), 0);
});
