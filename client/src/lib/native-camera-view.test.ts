// The apps' camera tiles their WebView decodes (1.17): one pull for every tile, one request in
// flight that names each tile and whether its sink waits for a keyframe. Each section's frames go
// to its own tile's sink and nobody else's; the app ends a tile alone; a tile that joins or leaves
// while a request is out is in or out of the next one; with no tile left the pull stops, and the
// next tile starts it again; a tile whose codec does not probe never joins; a scheme that keeps
// failing gives every tile back to the app's decoder, and an answer lost on the way breaks each
// tile's chain.

import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

/** Every decoder the page made, in order: what each was handed, and whether it closed. */
const decoders: StandInDecoder[] = [];

class StandInDecoder {
  static async isConfigSupported(c: { codec: string }): Promise<{ supported: boolean }> {
    return { supported: c.codec.startsWith("avc1") || c.codec === "vp8" };
  }
  state = "configured";
  decodeQueueSize = 0;
  /** The bytes of each chunk handed to it. */
  chunks: number[][] = [];
  output: (frame: unknown) => void;
  constructor(init: { output: (frame: unknown) => void }) {
    this.output = init.output;
    decoders.push(this);
  }
  configure(): void {}
  decode(chunk: { data: Uint8Array }): void {
    this.chunks.push([...chunk.data]);
  }
  reset(): void {}
  close(): void {
    this.state = "closed";
  }
}

class StandInChunk {
  data: Uint8Array;
  constructor(init: { data: Uint8Array }) {
    this.data = init.data;
  }
}

/** Every pull the page sent, and how the test answers it. */
interface Sent {
  url: string;
  answer(status: number, body?: number[]): void;
  fail(why: string): void;
}
const sent: Sent[] = [];

Object.assign(globalThis, {
  VideoDecoder: StandInDecoder,
  EncodedVideoChunk: StandInChunk,
  fetch: (url: string) =>
    new Promise((ok, no) =>
      sent.push({
        url,
        answer: (status, body = []) => ok({ status, arrayBuffer: async () => new Uint8Array(body).buffer }),
        fail: (why) => no(new TypeError(why)),
      }),
    ),
});

// The report every 2 s goes when the test says
mock.timers.enable({ apis: ["setInterval"] });
const { invoked } = await import("./stores/node-stores.mjs");
const { setNativeCameraCanvas, startCameraPull } = await import("./native-camera-view.ts");
const { camerasStalledOf } = await import("./stores/camera-stall.ts");
const { GAP, HIDE, KEY } = await import("./frame-records.ts");

/** A frame's record as view_queue.rs writes it. */
function record(flags: number, seq: number, data: number[]): number[] {
  const b = new Uint8Array(21);
  const v = new DataView(b.buffer);
  v.setUint32(0, data.length, true);
  v.setUint8(4, flags);
  v.setUint32(5, seq, true);
  return [...b, ...data];
}

/** A tile's section of a camera pull's answer: its frames' records, or none and gone. */
function section(gen: number, recs: number[], gone = false): number[] {
  const b = new Uint8Array(13);
  const v = new DataView(b.buffer);
  v.setBigUint64(0, BigInt(gen), true);
  v.setUint8(8, gone ? 1 : 0);
  v.setUint32(9, recs.length, true);
  return [...b, ...recs];
}

/** The `n`th pull the page sends (from 1), once it is out. */
async function pull(n: number): Promise<Sent> {
  for (let i = 0; i < 400 && sent.length < n; i++) await new Promise((r) => setTimeout(r, 5));
  assert.ok(sent.length >= n, `pull ${n} never went out`);
  return sent[n - 1];
}

/** Lets every probe, join and answer run. */
const settle = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setTimeout(r, 0));
};

/** The generations a pull names. */
const named = (url: string) =>
  url
    .slice("cameras?t=".length)
    .split(",")
    .map((t) => Number(t.split(".")[0]));

const fallbacks = () =>
  invoked()
    .filter(([c]: [string]) => c === "camera_view_fallback")
    .map(([, a]: [string, { userId: number; gen: number }]) => [a.userId, a.gen]);

test("one pull names every tile, and each tile's frames go to its own sink", async () => {
  startCameraPull(3, 101, "H264");
  startCameraPull(5, 102, "H264");
  const first = await pull(1);
  assert.equal(first.url, "cameras?t=101.1", "the first tile probed starts the pull");
  await settle();
  first.answer(204);
  // 5 joined while that pull was out: the next names both, each waiting for a key
  const second = await pull(2);
  assert.equal(second.url, "cameras?t=101.1,102.1");
  second.answer(200, [
    ...section(101, record(KEY, 1, [0xa1])),
    ...section(102, [...record(KEY, 1, [0xb1]), ...record(0, 2, [0xb2])]),
  ]);
  const [three, five] = decoders;
  const third = await pull(3);
  assert.deepEqual(three.chunks, [[0xa1]], "3's frame, and none of 5's");
  assert.deepEqual(five.chunks, [[0xb1], [0xb2]]);
  assert.equal(third.url, "cameras?t=101.0,102.0", "each has its key");
  // A frame went missing before 5's next: 5 alone waits for a key again
  third.answer(200, section(102, record(GAP, 4, [0xb4])));
  assert.equal((await pull(4)).url, "cameras?t=101.0,102.1");
  // What came, every tile together, in the page's report
  mock.timers.tick(2_000);
  const reports = invoked().filter(([c]: [string]) => c === "report_camera_view");
  assert.equal(reports.at(-1)[1].came, 4);
});

test("the app ends one tile, and the others go on", async () => {
  const [three, five] = decoders;
  sent[3].answer(200, [...section(101, [], true), ...section(102, record(KEY, 5, [0xb5]))]);
  const next = await pull(5);
  assert.equal(three.state, "closed", "3's sink closed");
  assert.equal(five.state, "configured");
  assert.deepEqual(five.chunks.at(-1), [0xb5]);
  assert.deepEqual(named(next.url), [102], "3 is no longer named");
  assert.deepEqual(fallbacks(), [], "an end the app made is not handed back to it");
});

test("a tile the page replaces leaves the next pull, and its late frames go nowhere", async () => {
  const five = decoders[1];
  // The app hands 5's tile over again under a new generation while a pull names the old one
  startCameraPull(5, 103, "H264");
  await settle();
  assert.equal(five.state, "closed");
  sent[4].answer(200, section(102, record(0, 6, [0xb6])));
  const next = await pull(6);
  assert.equal(next.url, "cameras?t=103.1");
  assert.ok(!decoders.some((d) => d.chunks.some((c) => c[0] === 0xb6)), "the old tile's frame reached no sink");
});

test("with no tile left the pull stops, and the next tile starts it again", async () => {
  sent[5].answer(200, section(103, [], true));
  await settle();
  await new Promise((r) => setTimeout(r, 50));
  assert.equal(sent.length, 6, "no pull without a tile");
  startCameraPull(7, 104, "Vp8");
  assert.equal((await pull(7)).url, "cameras?t=104.1");
});

test("a tile whose codec this WebView does not decode goes back to the app alone and is never named", async () => {
  startCameraPull(8, 105, "Vp9");
  await settle();
  assert.deepEqual(fallbacks(), [[8, 105]]);
  sent[6].answer(204);
  assert.equal((await pull(8)).url, "cameras?t=104.1");
});

test("a scheme that keeps failing gives every tile back, and an answer lost breaks each chain", async () => {
  startCameraPull(9, 106, "H264");
  await settle();
  sent[7].answer(200, section(104, record(KEY, 1, [0xc1])));
  assert.equal((await pull(9)).url, "cameras?t=104.0,106.1");
  // Lost on the way: whatever the app handed over is gone, so 7's sink waits for a key again
  sent[8].fail("connection reset");
  assert.equal((await pull(10)).url, "cameras?t=104.1,106.1");
  sent[9].fail("connection reset");
  // Two in a row, then one through: the count starts over
  (await pull(11)).answer(204);
  await pull(12);
  sent[11].fail("connection reset");
  await pull(13);
  sent[12].fail("connection reset");
  await pull(14);
  assert.deepEqual(fallbacks(), [[8, 105]], "not three in a row yet");
  sent[13].fail("connection reset");
  await settle();
  await new Promise((r) => setTimeout(r, 150));
  assert.deepEqual(fallbacks(), [
    [8, 105],
    [7, 104],
    [9, 106],
  ]);
  assert.equal(sent.length, 14, "no pull after every tile went back");
});

test("a tile whose frames stop is marked until one comes, or its canvas goes (WEB-8)", async (t) => {
  let clock = performance.now();
  t.mock.method(performance, "now", () => clock);
  const second = (n = 1) => {
    for (let i = 0; i < n; i++) {
      clock += 1000;
      mock.timers.tick(1000);
    }
  };
  const S = "relay.example:9987";
  const marked = () => [...get(camerasStalledOf.of(S))];
  setNativeCameraCanvas(S, 11, { width: 0, height: 0 } as HTMLCanvasElement, () => {});
  startCameraPull(11, 107, "H264");
  // A frame it holds back for the share drawn behind has come all the same
  second(2);
  (await pull(15)).answer(200, section(107, record(KEY | HIDE, 1, [0xd1])));
  await pull(16);
  second(2);
  assert.deepEqual(marked(), []);
  second(2);
  assert.deepEqual(marked(), [11]);
  sent[15].answer(200, section(107, record(0, 2, [0xd2])));
  await pull(17);
  assert.deepEqual(marked(), [], "at once with the next frame");
  second(4);
  assert.deepEqual(marked(), [11]);
  setNativeCameraCanvas(S, 11, null, () => {});
  assert.deepEqual(marked(), []);
});

test("a picture larger than a camera's goes back to the app, which says so", async () => {
  startCameraPull(12, 108, "H264");
  await settle();
  const size = { codedWidth: 2048, codedHeight: 2048, displayWidth: 2048, displayHeight: 2048 };
  decoders[decoders.length - 1].output({ timestamp: 1, ...size, close() {} });
  assert.deepEqual(fallbacks().at(-1), [12, 108]);
});
