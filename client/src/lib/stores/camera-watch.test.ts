// The cameras a page asks for follow whether it is on a screen: a desktop window minimized or in
// the tray asks for none, though its WebView2 page stays "visible" (cam-b-win W-2: the senders
// kept encoding for it), and back on screen its tiles on screen are asked for again.

import { test } from "node:test";
import assert from "node:assert/strict";

// A page whose one IntersectionObserver the test drives, and whose visibility it sets
type Entry = { target: object; isIntersecting: boolean };
let observerSaw: ((entries: Entry[]) => void) | null = null;
class StandInObserver {
  constructor(seen: (entries: Entry[]) => void) {
    observerSaw = seen;
  }
  observe(): void {}
  unobserve(): void {}
}
const visibilityListeners = new Set<() => void>();
let visibility = "visible";
Object.assign(globalThis, {
  IntersectionObserver: StandInObserver,
  Node: { DOCUMENT_POSITION_FOLLOWING: 4 },
  document: {
    get visibilityState() {
      return visibility;
    },
    addEventListener: (name: string, f: () => void) => name === "visibilitychange" && visibilityListeners.add(f),
    removeEventListener: (name: string, f: () => void) => name === "visibilitychange" && visibilityListeners.delete(f),
  },
});

const { invoked } = await import("./node-stores.mjs");
const { voice } = await import("./channels.ts");
const { cameraSupport } = await import("./camera.ts");
const { cameraTile } = await import("./camera-watch.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");

const settle = () => new Promise((r) => setTimeout(r, 0));
/** What the page last asked the backend to watch. */
const lastWatched = () =>
  invoked()
    .filter(([command]: [string]) => command === "watch_cameras")
    .map(([, args]: [string, { userIds: number[] }]) => args.userIds)
    .at(-1);
const windowShown = (shown: boolean) =>
  pageShownAppListeners["window-shown"]({ event: "window-shown", id: 0, payload: { shown } } as never);

function tileOnScreen(user: number): object {
  const node = { dataset: {} as Record<string, string>, compareDocumentPosition: () => 4 };
  cameraTile(node as never, user);
  observerSaw?.([{ target: node, isIntersecting: true }]);
  return node;
}

test("a desktop window minimized or in the tray watches no camera, and watches again once back", async () => {
  cameraSupport.set({ send: true, view: true });
  voice.set({ server: "relay.example:9987", channelId: 5 });
  tileOnScreen(7);
  await settle();
  assert.deepEqual(lastWatched(), [7], "the tile on screen is watched");

  // Minimized (or closed to the tray): the backend says so, the page itself stays "visible"
  windowShown(false);
  await settle();
  assert.equal(visibility, "visible");
  assert.deepEqual(lastWatched(), [], "none while the window is on no screen");

  windowShown(true);
  await settle();
  assert.deepEqual(lastWatched(), [7], "back on screen: its tiles are watched again");
});

test("a page its host hides watches none too, whatever its window", async () => {
  visibility = "hidden";
  for (const f of visibilityListeners) f();
  await settle();
  assert.deepEqual(lastWatched(), [], "the phone app in the background, a tab not shown");
  visibility = "visible";
  for (const f of visibilityListeners) f();
  await settle();
  assert.deepEqual(lastWatched(), [7]);
});
