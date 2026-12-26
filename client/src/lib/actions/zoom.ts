// Pinch, wheel and keyboard zoom with pan, for the box a picture is drawn in
// (the screen-share viewer). The maths is lib/zoom-rules.ts; this only turns
// input into it and hands the result back through `onchange` — the component
// owns the transform it draws with.
//
//   two fingers   pinch to zoom, move together to pan
//   one finger    pan, once zoomed in; a double tap zooms in or fits again
//   mouse         wheel zooms at the cursor; drag pans once zoomed in
//   keyboard      + and − zoom, 0 fits, arrows pan (the box is focusable)
//
// The box needs `touch-action: none`, or the browser takes the pinch for page
// zoom before any of this sees it.

import { FIT, clampView, containRect, panBy, toggleAt, zoomAt, type Rect, type View } from "../zoom-rules.js";
import { pageBox, pagePoint, type PageBox } from "../ui-scale.js";

export interface ZoomOptions {
  /** Changes when a different picture is shown: the view goes back to fit. */
  key?: unknown;
  onchange: (view: View) => void;
  /** Handed the box's own zoom, for buttons beside it: zoom about its middle
   *  by a factor, or fit it again. */
  controls?: (c: ZoomControls) => void;
  /** The picture's own size, where it is drawn fitted inside the box
   *  (`object-fit: contain`): panning stops at its edges, not the box's. */
  content?: () => { w: number; h: number } | null;
  /** The box shows the picture small (a tile of the call view): it fits, and its input is the
   *  page's (a click on the tile, the grid's scroll). */
  off?: boolean;
}

export interface ZoomControls {
  zoom: (factor: number) => void;
  fit: () => void;
}

/** One press of + or −, or of a zoom button. */
export const ZOOM_STEP = 1.25;
const DOUBLE_TAP_MS = 300;
const DOUBLE_TAP_SLOP = 24;
const MOVE_SLOP = 4;

export function zoomable(node: HTMLElement, opts: ZoomOptions) {
  let options = opts;
  let key = opts.key;
  let view: View = FIT;
  const pointers = new Map<number, { x: number; y: number }>();
  let moved = false;
  let lastTap = { t: 0, x: 0, y: 0 };

  // In page px, as the transform it ends in is
  const rect = () => pageBox(node);
  /** Where the picture is in a box of `r`'s size; undefined: the whole box. */
  const inside = (r: PageBox): Rect | undefined => {
    const n = options.content?.();
    return n && n.w > 0 && n.h > 0 ? containRect(n.w, n.h, r.width, r.height) : undefined;
  };
  const set = (v: View) => {
    view = v;
    options.onchange(v);
  };

  function down(e: PointerEvent) {
    if (options.off) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    try {
      node.setPointerCapture(e.pointerId);
    } catch {
      // A pointer the browser has already taken back; nothing to capture
    }
    pointers.set(e.pointerId, pagePoint(e));
    if (pointers.size === 1) moved = false;
  }

  function move(e: PointerEvent) {
    const prev = pointers.get(e.pointerId);
    if (!prev) return;
    const r = rect();
    if (pointers.size >= 2) {
      const [a, b] = [...pointers.values()];
      const before = { d: Math.hypot(a.x - b.x, a.y - b.y), mx: (a.x + b.x) / 2, my: (a.y + b.y) / 2 };
      pointers.set(e.pointerId, pagePoint(e));
      const [c, d] = [...pointers.values()];
      const after = { d: Math.hypot(c.x - d.x, c.y - d.y), mx: (c.x + d.x) / 2, my: (c.y + d.y) / 2 };
      if (before.d > 0) {
        const zoomed = zoomAt(view, after.d / before.d, after.mx - r.left, after.my - r.top, r.width, r.height, inside(r));
        set(panBy(zoomed, after.mx - before.mx, after.my - before.my, r.width, r.height, inside(r)));
      }
      moved = true;
      return;
    }
    const at = pagePoint(e);
    const dx = at.x - prev.x;
    const dy = at.y - prev.y;
    pointers.set(e.pointerId, at);
    if (Math.abs(dx) + Math.abs(dy) > MOVE_SLOP) moved = true;
    if (view.scale > 1 && (e.pointerType !== "mouse" || (e.buttons & 1) === 1)) {
      set(panBy(view, dx, dy, r.width, r.height, inside(r)));
    }
  }

  function up(e: PointerEvent) {
    const was = pointers.get(e.pointerId);
    if (!was) return;
    pointers.delete(e.pointerId);
    if (e.type !== "pointerup" || e.pointerType !== "touch" || moved || pointers.size > 0) return;
    const now = e.timeStamp;
    const at = pagePoint(e);
    if (now - lastTap.t < DOUBLE_TAP_MS && Math.hypot(at.x - lastTap.x, at.y - lastTap.y) < DOUBLE_TAP_SLOP) {
      const r = rect();
      set(toggleAt(view, at.x - r.left, at.y - r.top, r.width, r.height, inside(r)));
      lastTap = { t: 0, x: 0, y: 0 };
    } else {
      lastTap = { t: now, ...at };
    }
  }

  function wheel(e: WheelEvent) {
    if (options.off) return;
    e.preventDefault();
    const r = rect();
    const at = pagePoint(e);
    set(zoomAt(view, Math.exp(-e.deltaY * 0.0015), at.x - r.left, at.y - r.top, r.width, r.height, inside(r)));
  }

  const zoomMiddle = (factor: number) => {
    const r = rect();
    set(zoomAt(view, factor, r.width / 2, r.height / 2, r.width, r.height, inside(r)));
  };
  opts.controls?.({ zoom: zoomMiddle, fit: () => set(FIT) });

  function keydown(e: KeyboardEvent) {
    if (options.off) return;
    const r = rect();
    const cx = r.width / 2;
    const cy = r.height / 2;
    let next: View | null = null;
    if (e.key === "+" || e.key === "=") next = zoomAt(view, ZOOM_STEP, cx, cy, r.width, r.height, inside(r));
    else if (e.key === "-" || e.key === "_") next = zoomAt(view, 1 / ZOOM_STEP, cx, cy, r.width, r.height, inside(r));
    else if (e.key === "0") next = FIT;
    else if (view.scale > 1 && e.key.startsWith("Arrow")) {
      const step = 48;
      const dx = e.key === "ArrowLeft" ? step : e.key === "ArrowRight" ? -step : 0;
      const dy = e.key === "ArrowUp" ? step : e.key === "ArrowDown" ? -step : 0;
      next = panBy(view, dx, dy, r.width, r.height, inside(r));
    }
    if (next) {
      e.preventDefault();
      set(next);
    }
  }

  // A box that changes size (a window resize, the chat opening beside it)
  // keeps a view that still covers it
  const resize = new ResizeObserver(() => {
    const r = rect();
    const fitted = clampView(view, r.width, r.height, inside(r));
    if (fitted.x !== view.x || fitted.y !== view.y || fitted.scale !== view.scale) set(fitted);
  });
  resize.observe(node);

  node.addEventListener("pointerdown", down);
  node.addEventListener("pointermove", move);
  node.addEventListener("pointerup", up);
  node.addEventListener("pointercancel", up);
  node.addEventListener("lostpointercapture", up);
  node.addEventListener("wheel", wheel, { passive: false });
  node.addEventListener("keydown", keydown);

  return {
    update(next: ZoomOptions) {
      // Made small: back to fit, and a gesture under way is let go
      const turnedOff = next.off === true && options.off !== true;
      options = next;
      if (turnedOff) pointers.clear();
      if (next.key !== key || turnedOff) {
        key = next.key;
        set(FIT);
      }
    },
    destroy() {
      resize.disconnect();
      node.removeEventListener("pointerdown", down);
      node.removeEventListener("pointermove", move);
      node.removeEventListener("pointerup", up);
      node.removeEventListener("pointercancel", up);
      node.removeEventListener("lostpointercapture", up);
      node.removeEventListener("wheel", wheel);
      node.removeEventListener("keydown", keydown);
    },
  };
}
