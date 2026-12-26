// `use:fit={up}` on a `position: fixed` pop-up placed at its opening point:
// once it is drawn, its real size moves it onto what is visible (place-rules).
// "Visible" is the visual viewport — a phone's keyboard takes the bottom of
// it (D2-13) — less the system bars an edge-to-edge web view draws under.
// All of it in page px, as the point it opens at is (ui-scale.ts).

import { place } from "../place-rules.js";
import { pageBox, pageView } from "../ui-scale.js";

const MARGIN = 8;

/** The safe-area insets as the page sees them (zero on a desktop). */
function insets(): { top: number; bottom: number } {
  const probe = document.createElement("div");
  probe.style.cssText =
    "position:fixed;top:0;left:0;visibility:hidden;pointer-events:none;" +
    "padding-top:var(--safe-top);padding-bottom:var(--safe-bottom)";
  document.body.append(probe);
  const s = getComputedStyle(probe);
  const out = { top: parseFloat(s.paddingTop) || 0, bottom: parseFloat(s.paddingBottom) || 0 };
  probe.remove();
  return out;
}

export function fit(node: HTMLElement, up: number) {
  const apply = (above: number) => {
    const r = pageBox(node);
    const v = pageView();
    const safe = insets();
    const at = place(
      { x: r.left, y: r.top, w: r.width, h: r.height, up: above },
      {
        left: v.left + MARGIN,
        top: v.top + MARGIN + safe.top,
        right: v.right - MARGIN,
        bottom: v.bottom - MARGIN - safe.bottom,
      },
    );
    node.style.left = `${at.x}px`;
    node.style.top = `${at.y}px`;
  };
  apply(up);
  return {
    update(next: number) {
      apply(next);
    },
  };
}
