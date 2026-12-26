// The interface scale (Settings, Appearance) on the page: it is CSS zoom on the root, and under it
// page px (what a style's left, width or transform counts in) are not window px (what a pointer's
// place, the window's size and a measured box are told in).
//
// So whatever is placed or dragged by a pointer or a measured box goes through here, once.
// Sizes that follow the window are % of a box that fills it, or --window-w and --window-h where
// there is none, never vh, dvh or vw alone: Chromium, Firefox and WebKitGTK from 2.54 on scale
// those with the page, older WebKitGTK does not, so no division is right in both.

/** Window px per page px. 1 as well where the engine knows no CSS zoom (Firefox before 126). */
let scale = 1;
let watching = false;

/** Page px of height at which a phone on its side, or a small window at a big scale, has no room for all of a call. */
const LOW = 520;

/** Whether the window is that low, as `data-low` on the root: CallView, StageShell and VoiceControls
 *  give the watched share its room then. A media query of theirs would ask in window px, and at
 *  150 % the shell took its phone shape while they kept everything: no picture was left.
 *  Below 100 % it stays window px, or a phone on its side would count as high enough. */
function tellLow(): void {
  const low = LOW * Math.max(1, scale);
  document.documentElement.toggleAttribute("data-low", matchMedia(`(max-height: ${low}px)`).matches);
}

/** The window's size for what no % reaches (a list inside a dialog, a box hung on the message
 *  box, whatever stands in a phone's three panes), and for the shells' width: WebKitGTK 2.52,
 *  which the Linux app brings, holds a container as wide as its parent against its queries in
 *  window px, and only one of a set width in page px. Unset at 100 %, where each use falls back to
 *  the unit it had.
 *  Measured on the body, which fills the window: a phone's `innerWidth` grows with anything that
 *  reaches past the window, and the shell it is told to would hold it there. */
function tellWindow(): void {
  tellLow();
  const { style } = document.documentElement;
  if (scale === 1) {
    style.removeProperty("--window-w");
    style.removeProperty("--window-h");
  } else {
    const { width, height } = pageBox(document.body);
    style.setProperty("--window-w", `${width}px`);
    style.setProperty("--window-h", `${height}px`);
  }
}

/** Scales the page. Its only caller is the appearance settings (stores/ui-prefs.ts). */
export function applyScale(zoom: number): void {
  const { style } = document.documentElement;
  const was = scale;
  // `zoom` rather than a transform: a transform would take the fixed-position overlays out of
  // the viewport and move every hit-test with them
  style.setProperty("zoom", zoom === 1 ? "" : String(zoom));
  scale = Number(style.getPropertyValue("zoom")) || 1;
  // The system bars do not grow with the page (app.css, --safe-top)
  if (scale === 1) style.removeProperty("--ui-scale");
  else style.setProperty("--ui-scale", String(scale));
  if (scale !== was) {
    // Firefox asks its container queries again only when a container's size on the screen changes,
    // which the scale alone does not do to the shell: a little narrower for one layout
    style.setProperty("--window-w", "99%");
    void document.body.offsetWidth;
  }
  tellWindow();
  if (watching) return;
  watching = true;
  addEventListener("resize", tellWindow);
}

/** What a measured box counts in, told by one whose width in page px is known: today's engines
 *  measure in window px, those before CSS zoom was standardised (Chromium 128) in page px. */
export function boxScale(zoom: number, measured: number, pageWidth: number): number {
  if (zoom === 1 || !(measured > 0 && pageWidth > 0)) return zoom;
  const seen = measured / pageWidth;
  return Math.abs(seen - zoom) < Math.abs(seen - 1) ? zoom : 1;
}

export type PageBox = Pick<DOMRectReadOnly, "left" | "top" | "right" | "bottom" | "width" | "height">;

/** Where a pointer is, in page px. */
export function pagePoint(e: { clientX: number; clientY: number }): { x: number; y: number } {
  return { x: e.clientX / scale, y: e.clientY / scale };
}

/** An element's box, in page px. */
export function pageBox(el: Element): PageBox {
  const r = el.getBoundingClientRect();
  if (scale === 1) return r;
  const by = boxScale(scale, document.body.getBoundingClientRect().width, document.body.offsetWidth);
  return {
    left: r.left / by,
    top: r.top / by,
    right: r.right / by,
    bottom: r.bottom / by,
    width: r.width / by,
    height: r.height / by,
  };
}

/** The height for a box that is as high as what it holds, from its `scrollHeight`: that one is
 *  rounded, and at any scale but 100 % often down, which gave the box a scroll bar for nothing. */
export function fitHeight(scrollHeight: number): number {
  return scale === 1 ? scrollHeight : scrollHeight + 1;
}

/** The window's size, in page px. */
export function pageWindow(): { width: number; height: number } {
  return { width: innerWidth / scale, height: innerHeight / scale };
}

/** What is visible of the window, in page px: a phone's keyboard takes the bottom of it. */
export function pageView(): { left: number; top: number; right: number; bottom: number } {
  const vv = globalThis.visualViewport;
  const left = (vv?.offsetLeft ?? 0) / scale;
  const top = (vv?.offsetTop ?? 0) / scale;
  return {
    left,
    top,
    right: left + (vv?.width ?? innerWidth) / scale,
    bottom: top + (vv?.height ?? innerHeight) / scale,
  };
}
