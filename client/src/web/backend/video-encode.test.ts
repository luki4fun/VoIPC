// A scaled frame is drawn on one canvas kept between frames (video-encode.ts drawnAt).
import assert from "node:assert/strict";
import { test } from "node:test";
import { drawnAt } from "./video-encode.ts";

test("scaled frames share one canvas, resized only when the size changes", () => {
  let made = 0;
  let sized = 0;
  const drawn: number[][] = [];
  class Canvas {
    #w: number;
    #h: number;
    constructor(w: number, h: number) {
      made++;
      this.#w = w;
      this.#h = h;
    }
    get width() { return this.#w; }
    set width(w: number) { sized++; this.#w = w; }
    get height() { return this.#h; }
    set height(h: number) { this.#h = h; }
    getContext() {
      return { drawImage: (_: unknown, x: number, y: number, w: number, h: number) => drawn.push([x, y, w, h]) };
    }
  }
  class Frame {
    displayWidth: number;
    displayHeight: number;
    timestamp: number;
    constructor(from: { width: number; height: number }, init: { timestamp: number }) {
      this.displayWidth = from.width;
      this.displayHeight = from.height;
      this.timestamp = init.timestamp;
    }
  }
  Object.assign(globalThis, { OffscreenCanvas: Canvas, VideoFrame: Frame });
  const source = (t: number) => new Frame({ width: 640, height: 480 }, { timestamp: t }) as unknown as VideoFrame;

  assert.equal(drawnAt(source(0), 640, 480), null, "its own size: the frame itself goes out");
  for (let t = 1; t <= 30; t++) {
    const out = drawnAt(source(t), 480, 360)!;
    assert.deepEqual([out.displayWidth, out.displayHeight, out.timestamp], [480, 360, t]);
  }
  assert.deepEqual([made, sized], [1, 0]);
  assert.equal(drawnAt(source(31), 320, 240)!.displayWidth, 320);
  assert.deepEqual([made, sized], [1, 1]);
  assert.deepEqual(drawn.at(-1), [0, 0, 320, 240]);
});
