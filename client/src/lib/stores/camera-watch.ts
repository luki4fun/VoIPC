// Which cameras this page asks for (1.17): the tiles on screen that can show one, in the page's
// order (the big tile's person first only when the cap would leave them out: stores/call-focus.ts),
// handed to the backend (`watch_cameras`), which asks the relay for those whose camera is on (at
// most nine). An off-screen tile is not asked for; none is while the data saver is on or while the
// page is on no screen (the phone app in the background, a tab not shown, the desktop window
// minimized or in the tray: stores/page-shown.ts).

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { voice, voiceServer } from "./channels.js";
import { cameraSupport, camerasOn, incomingCameras } from "./camera.js";
import { userId } from "./connection.js";
import { pageShown } from "./page-shown.js";
import { callFocus } from "./call-focus.js";
import { tilesToWatch } from "../camera-stage-rules.js";
import { focusedPerson } from "../call-view-rules.js";

/** Our own id in the call. */
const ownId = userId.at(voiceServer);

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
  const big = { user: focusedPerson(get(callFocus)), on: get(camerasOn), own: get(ownId) };
  const userIds = tilesToWatch(ordered, get(incomingCameras), support.view, get(pageShown), big);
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
pageShown.subscribe(() => tellSoon());
// The big tile's person is kept when the cap would leave them out
callFocus.subscribe(() => tellSoon());
camerasOn.subscribe(() => tellSoon());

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
