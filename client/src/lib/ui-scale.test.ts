// The interface scale: the document told, and window px into page px, with a stand-in for the
// document. What the engines themselves answer was measured in Chromium 159, Firefox 161 and
// WebKitGTK 2.52 and 2.54: pointers and boxes in window px, `offsetWidth` in page px.

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";

const props = new Map<string, string>();
/** An engine without CSS zoom drops the property (Firefox before 126). */
let knowsZoom = true;
/** An engine from before CSS zoom was standardised: its boxes are in page px. */
let boxesInPagePx = false;
let bodyHeight = 640;
const attributes = new Set<string>();
const zoom = () => Number(props.get("zoom") ?? 1);
const resized: (() => void)[] = [];
/** The shells' width at each layout asked for by hand. */
const laidOut: (string | undefined)[] = [];
const box = (left: number, top: number, width: number, height: number) => ({ left, top, width, height, right: left + width, bottom: top + height });

Object.assign(globalThis, {
  innerWidth: 1000,
  innerHeight: 640,
  /** `(max-height: …px)`, the one question asked. */
  matchMedia: (q: string) => ({ matches: innerHeight <= Number(/^\(max-height: ([\d.]+)px\)$/.exec(q)![1]) }),
  addEventListener: (_: string, f: () => void) => resized.push(f),
  document: {
    documentElement: {
      style: {
        setProperty: (k: string, v: string) => {
          if (k === "zoom" && !knowsZoom) return;
          if (v === "") props.delete(k);
          else props.set(k, v);
        },
        getPropertyValue: (k: string) => props.get(k) ?? "",
        removeProperty: (k: string) => props.delete(k),
      },
      toggleAttribute: (k: string, on: boolean) => (on ? attributes.add(k) : attributes.delete(k)),
    },
    body: {
      get offsetWidth() {
        laidOut.push(props.get("--window-w"));
        return Math.round(1000 / zoom());
      },
      getBoundingClientRect: () => {
        const by = boxesInPagePx ? zoom() : 1;
        return box(0, 0, 1000 / by, bodyHeight / by);
      },
    },
  },
});
const { applyScale, boxScale, fitHeight, pageBox, pagePoint, pageView, pageWindow } = await import("./ui-scale.ts");

/** A button drawn at page px 200, 100 with 80 x 40, as the engine measures it. */
const button = {
  getBoundingClientRect: () => {
    const by = boxesInPagePx ? 1 : zoom();
    return box(200 * by, 100 * by, 80 * by, 40 * by);
  },
} as unknown as Element;

beforeEach(() => {
  knowsZoom = true;
  boxesInPagePx = false;
  bodyHeight = 640;
  Object.assign(globalThis, { innerWidth: 1000, innerHeight: 640, visualViewport: undefined });
  applyScale(1);
});

test("at 100 % nothing is set on the page, and every px is told as it is", () => {
  assert.equal(props.size, 0);
  assert.deepEqual(pagePoint({ clientX: 301, clientY: 77 }), { x: 301, y: 77 });
  assert.deepEqual(pageBox(button), box(200, 100, 80, 40));
  assert.deepEqual(pageWindow(), { width: 1000, height: 640 });
  assert.deepEqual(pageView(), { left: 0, top: 0, right: 1000, bottom: 640 });
});

test("at 125 % a pointer, a box and the window are told in page px", () => {
  applyScale(1.25);
  assert.equal(props.get("zoom"), "1.25");
  assert.deepEqual(pagePoint({ clientX: 500, clientY: 250 }), { x: 400, y: 200 });
  assert.deepEqual(pageBox(button), box(200, 100, 80, 40));
  assert.deepEqual(pageWindow(), { width: 800, height: 512 });
});

test("an engine whose boxes are in page px already is not divided again", () => {
  boxesInPagePx = true;
  for (const z of [0.8, 1.25, 1.5]) {
    applyScale(z);
    assert.deepEqual(pageBox(button), box(200, 100, 80, 40), `at ${z}`);
  }
});

test("which of the two an engine does is told from one box, whatever its rounding", () => {
  // The body's own width is rounded: 666.67 page px answer as 667
  assert.equal(boxScale(1.5, 1000, 667), 1.5);
  assert.equal(boxScale(1.5, 666.67, 667), 1);
  // One step of the slider, the closest the two come
  assert.equal(boxScale(1.05, 390, 371), 1.05);
  assert.equal(boxScale(0.95, 410.5, 411), 1);
  // Nothing laid out yet
  assert.equal(boxScale(1.25, 0, 0), 1.25);
});

test("an engine that knows no zoom stays at 100 %", () => {
  knowsZoom = false;
  applyScale(1.5);
  assert.equal(props.size, 0);
  assert.deepEqual(pagePoint({ clientX: 300, clientY: 30 }), { x: 300, y: 30 });
});

test("with a phone's keyboard up, what is visible ends above it", () => {
  Object.assign(globalThis, { visualViewport: { offsetLeft: 0, offsetTop: 10, width: 1000, height: 300 } });
  applyScale(1.25);
  assert.deepEqual(pageView(), { left: 0, top: 8, right: 800, bottom: 248 });
});

test("the window's size follows a resize, and goes with the scale", () => {
  applyScale(1.25);
  assert.equal(props.get("--window-h"), "512px");
  assert.equal(props.get("--window-w"), "800px");
  assert.equal(props.get("--ui-scale"), "1.25");
  // A phone's window is told wider while something reaches past it: the body is not
  Object.assign(globalThis, { innerWidth: 1500 });
  bodyHeight = 400;
  for (const f of resized) f();
  assert.equal(props.get("--window-h"), "320px");
  assert.equal(props.get("--window-w"), "800px");
  applyScale(1);
  assert.equal(props.size, 0);
  assert.equal(resized.length, 1, "one listener, however often it is set");
});

test("a new scale lays the shells out once a little narrower, which Firefox needs, and the same one does not", () => {
  const nudged = () => laidOut.splice(0).includes("99%");
  nudged();
  applyScale(1.25);
  assert.equal(nudged(), true);
  assert.equal(props.get("--window-w"), "800px");
  applyScale(1.25);
  assert.equal(nudged(), false);
  applyScale(1);
  assert.equal(nudged(), true);
  assert.equal(props.has("--window-w"), false);
});

test("a low window is told in page px, below 100 % in window px, and as it is turned", () => {
  const low = (height: number, scale: number) => {
    Object.assign(globalThis, { innerHeight: height });
    applyScale(scale);
    return attributes.has("data-low");
  };
  assert.deepEqual([low(521, 1), low(520, 1)], [false, true], "as the media query had it");
  assert.deepEqual([low(752, 1.5), low(781, 1.5)], [true, false], "a tablet at 150 %: 501 page px");
  assert.deepEqual([low(430, 0.8), low(521, 0.8)], [true, false], "a phone on its side at 80 %: still low");
  Object.assign(globalThis, { innerHeight: 390 });
  for (const f of resized) f();
  assert.ok(attributes.has("data-low"), "turned on its side");
  Object.assign(globalThis, { innerHeight: 640 });
});

test("a box as high as its text gets a pixel for the rounding, but none at 100 %", () => {
  assert.equal(fitHeight(36), 36);
  applyScale(0.8);
  assert.equal(fitHeight(36), 37);
});
