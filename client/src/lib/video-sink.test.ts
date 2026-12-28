// The sink's keyframe gate on a decoder the test turns: after a loss, no picture decoded from
// before the mending keyframe is drawn, whatever numbers the feeder hands in. The browser's
// feeder (web/backend/video.ts) hands in the sharer's header timestamp, which is not
// authenticated: a relay can rewrite it (P4c E3).

import { test } from "node:test";
import assert from "node:assert/strict";
import { CAMERA_VIEW_PIXELS_MAX } from "./camera-rules.ts";
import { VideoSink } from "./video-sink.ts";

/** The size of each picture that comes out. */
let picture: [number, number] = [64, 36];

/** Each chunk decoded waits here until the test lets its picture out, in decode order. */
const outputs: (() => void)[] = [];

class FakeDecoder {
  state = "configured";
  decodeQueueSize = 0;
  private readonly init: { output: (frame: unknown) => void; error: (e: Error) => void };
  constructor(init: { output: (frame: unknown) => void; error: (e: Error) => void }) {
    this.init = init;
  }
  configure(): void {}
  reset(): void {
    outputs.length = 0;
  }
  close(): void {
    this.state = "closed";
  }
  decode(chunk: { timestamp: number }): void {
    outputs.push(() =>
      this.init.output({
        timestamp: chunk.timestamp,
        displayWidth: picture[0],
        displayHeight: picture[1],
        codedWidth: picture[0],
        codedHeight: picture[1],
        close() {},
      }),
    );
  }
}

class FakeChunk {
  readonly timestamp: number;
  readonly type: string;
  constructor(init: { timestamp: number; type: string }) {
    this.timestamp = init.timestamp;
    this.type = init.type;
  }
}

let animationFrames: (() => void)[] = [];
const g = globalThis as Record<string, unknown>;
g.VideoDecoder = FakeDecoder;
g.EncodedVideoChunk = FakeChunk;
g.requestAnimationFrame = (f: () => void) => {
  animationFrames.push(f);
  return 0;
};

const canvas = { width: 0, height: 0, toggleAttribute() {}, getContext: () => ({ drawImage() {}, clearRect() {} }) };

/** A sink whose drawn pictures, by the number their feeder handed in, are collected. */
function sink(): { sink: VideoSink; drawn: number[]; asks: () => number } {
  outputs.length = 0;
  animationFrames = [];
  const drawn: number[] = [];
  let asks = 0;
  const s = new VideoSink(
    { requestKeyframe: () => void asks++, failed() {}, drawn: (timestamp: number) => void drawn.push(timestamp) },
    "avc1.640033",
  );
  s.setCanvas(canvas as unknown as HTMLCanvasElement);
  return { sink: s, drawn, asks: () => asks };
}

/** The decoder's next picture comes out, and the page draws what is due. */
function nextPicture(): void {
  outputs.shift()!();
  const run = animationFrames;
  animationFrames = [];
  for (const f of run) f();
}

const data = new Uint8Array(4);

/** As video.ts feeds it: the sharer's header ms, x 1000. */
function lossMendedBy(keyHeaderMs: number): number[] {
  const { sink: s, drawn } = sink();
  s.push(data, true, 1_000 * 1000); // a keyframe, shown
  nextPicture();
  s.lost(); // a frame went missing: the reference chain is broken
  s.push(data, false, 1_100 * 1000); // a delta after the gap: decodes to garbage
  s.push(data, true, keyHeaderMs * 1000); // the keyframe that mends it
  s.push(data, false, 1_166 * 1000); // a delta on the mended chain
  nextPicture(); // the broken delta's picture comes out first
  nextPicture(); // then the keyframe's
  nextPicture(); // then the delta after it
  s.close();
  return drawn;
}

test("after a loss the picture comes back at the mending keyframe, nothing decoded before it", () => {
  assert.deepEqual(lossMendedBy(1_133), [1_000_000, 1_133_000, 1_166_000]);
});

test("a keyframe's header timestamp the relay lowered or raised does not let a broken picture through (P4c E3)", () => {
  // The relay rewrites the keyframe's stamp, which is outside the AAD: before, the gate took
  // the stamp as the order, and the delta decoded on the broken chain (1_100_000) was drawn
  assert.deepEqual(lossMendedBy(0), [1_000_000, 0, 1_166_000]);
  assert.deepEqual(lossMendedBy(4_000_000), [1_000_000, 4_000_000_000, 1_166_000]);
});

test("the number a feeder hands in comes back in drawn, rising or not", () => {
  // native-view.ts hands in the app queue's frame number and reads it back (frameDrawn)
  const { sink: s, drawn } = sink();
  for (const [key, label] of [
    [true, 7_000],
    [false, 3_000],
    [false, 9_000],
  ] as const) {
    s.push(data, key, label);
    nextPicture();
  }
  s.close();
  assert.deepEqual(drawn, [7_000, 3_000, 9_000]);
});

test("a delta before any keyframe is not decoded and asks for one", () => {
  const { sink: s, drawn, asks } = sink();
  s.push(data, false, 1_000);
  assert.equal(outputs.length, 0);
  assert.equal(asks(), 1);
  s.push(data, true, 2_000);
  nextPicture();
  s.close();
  assert.deepEqual(drawn, [2_000]);
});

test("a frame its feeder says not to draw is decoded and its picture passed over", () => {
  // A camera tile giving way to a share drawn behind (view_queue.rs HIDE): every frame decoded, every 4th drawn
  const { sink: s, drawn } = sink();
  for (let n = 0; n < 8; n++) {
    s.push(data, n === 0, n, undefined, n % 4 === 0);
    nextPicture();
  }
  s.close();
  assert.deepEqual(drawn, [0, 4]);
});

test("a picture past the sink's own cap closes it: a camera's is lower than a share's", () => {
  const shownAt = (size: [number, number], most?: number) => {
    outputs.length = 0;
    animationFrames = [];
    const said: string[] = [];
    const s = new VideoSink(
      { requestKeyframe() {}, failed: (why) => void said.push(why), drawn: (_t: number, w: number, h: number) => void said.push(`${w}x${h}`) },
      "vp8",
      most,
    );
    s.setCanvas(canvas as unknown as HTMLCanvasElement);
    picture = size;
    s.push(data, true, 1_000);
    nextPicture();
    picture = [64, 36];
    s.close();
    return said;
  };
  assert.deepEqual(shownAt([2048, 2048]), ["2048x2048"], "a share's");
  assert.deepEqual(shownAt([2048, 2048], CAMERA_VIEW_PIXELS_MAX), ["too-large"]);
  assert.deepEqual(shownAt([720, 1280], CAMERA_VIEW_PIXELS_MAX), ["720x1280"]);
});
