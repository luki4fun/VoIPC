// Which cameras this page asks for (1.17): the tiles on screen that can show one, in the page's
// order, handed to the backend (`watch_cameras`), which asks the relay for those whose camera is on
// (at most nine). An off-screen tile is not asked for; none is while the data saver is on or while
// the page is hidden (the phone app in the background, a tab not shown).

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { voice } from "./channels.js";
import { cameraSupport, incomingCameras } from "./camera.js";
import { tilesToWatch } from "../camera-stage-rules.js";

/** Each tile that could show a camera and is on screen now: its element and its person. */
const onScreen = new Map<Element, number>();
let observer: IntersectionObserver | null = null;
let telling = false;
/** The list last handed to the backend, so an unchanged one is not sent again. */
let told: string | null = null;

function observe(): IntersectionObserver | null {
  if (observer || typeof IntersectionObserver === "undefined") return observer;
  observer = new IntersectionObserver((entries) => {
    for (const e of entries) {
      const user = Number((e.target as HTMLElement).dataset.cameraTile);
      if (e.isIntersecting && Number.isFinite(user)) onScreen.set(e.target, user);
      else onScreen.delete(e.target);
    }
    tellSoon();
  });
  return observer;
}

function tellSoon(): void {
  if (telling) return;
  telling = true;
  queueMicrotask(() => {
    telling = false;
    tell();
  });
}

/** The tiles on screen, in the page's order, to the backend: it asks the relay for the cameras
 *  among them (`WatchCameras`, at most nine). Off-screen tiles are not asked for. */
function tell(): void {
  const support = get(cameraSupport);
  if (!support.view || get(voice) === null) return;
  const ordered = [...onScreen.entries()]
    .sort(([a], [b]) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1))
    .map(([, user]) => user);
  const shown = typeof document === "undefined" || document.visibilityState !== "hidden";
  const userIds = tilesToWatch(ordered, get(incomingCameras), support.view, shown);
  const key = userIds.join(",");
  if (key === told) return;
  told = key;
  invoke("watch_cameras", { userIds }).catch(() => {
    told = null;
  });
}

// A new call (another room, another server, or none) starts with nothing told; the data saver
// and the host's answer change what is asked for
voice.subscribe(() => {
  told = null;
  tellSoon();
});
incomingCameras.subscribe(() => tellSoon());
cameraSupport.subscribe(() => tellSoon());
// Hidden, the page's tiles are on no screen; shown again, the ones on screen are asked for again
if (typeof document !== "undefined") document.addEventListener("visibilitychange", () => tellSoon());

/** A tile that can show `user`'s camera: watched while it is on screen (`use:cameraTile`). */
export function cameraTile(node: HTMLElement, user: number) {
  node.dataset.cameraTile = String(user);
  observe()?.observe(node);
  return {
    update(next: number) {
      node.dataset.cameraTile = String(next);
      if (onScreen.has(node)) {
        onScreen.set(node, next);
        tellSoon();
      }
    },
    destroy() {
      observer?.unobserve(node);
      if (onScreen.delete(node)) tellSoon();
    },
  };
}
