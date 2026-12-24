// One modal behaviour for every overlay (H5-04).
//
// Each dialog used to be a styled `div`: nothing announced it, focus stayed
// wherever it was behind the overlay, Tab walked out of it into the page
// underneath, and Escape did nothing. `use:dialog` on the dialog's box gives it
// the role, `aria-modal` and a name taken from its title; puts focus inside
// (on what asks for it, else the first control); keeps Tab inside; closes on
// Escape when it is given an `onclose`; and hands focus back on the way out.
// It is also a layer on the back stack (stores/back-stack.ts), so Android's
// Back closes it the way Escape does — or, with no `onclose`, does nothing,
// unless it is given `back: "leave"`.

import { pushLayer } from "../stores/back-stack.js";

export interface DialogOptions {
  /** What Escape does. Without it Escape is left alone: a step that must be answered. */
  onclose?: () => void;
  /**
   * "leave": with no `onclose`, Android's Back puts the app in the background
   * instead of doing nothing. For a dialog that is the app's own start (the
   * connect screen with no server, the unlock gate), where staying put is a
   * Back that seems broken.
   */
  back?: "leave";
}

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
const TITLE = "h1, h2, h3, h4, .dialog-title";

let titles = 0;

/** The dialogs that are open, the innermost last. */
const open: HTMLElement[] = [];

/** A backdrop's click handler: it closes only for a click on the backdrop
 *  itself, so the box on top needs no handler of its own to stop the click. */
export function backdrop(close: () => void) {
  return (e: MouseEvent) => {
    if (e.target === e.currentTarget) close();
  };
}

export function dialog(node: HTMLElement, opts: DialogOptions = {}) {
  let options = opts;
  const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;

  node.setAttribute("role", "dialog");
  node.setAttribute("aria-modal", "true");
  const named = node.hasAttribute("aria-label") || node.hasAttribute("aria-labelledby");
  // Named after its title, again whenever a step swaps the title out
  const label = () => {
    const title = node.querySelector<HTMLElement>(TITLE);
    if (!title) return node.removeAttribute("aria-labelledby");
    title.id ||= `dialog-title-${++titles}`;
    node.setAttribute("aria-labelledby", title.id);
  };
  const relabel = named ? null : new MutationObserver(label);
  if (relabel) {
    label();
    relabel.observe(node, { childList: true, subtree: true });
  }
  // Focusable itself, for a dialog with nothing else to focus
  if (!node.hasAttribute("tabindex")) node.tabIndex = -1;

  // What Tab stops on: not an item a group took out of the Tab order
  // (actions/roving.ts), which is still a button
  const focusables = () =>
    [...node.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((el) => el.tabIndex >= 0 && el.getClientRects().length > 0);

  // After the content's own autofocus has had its turn. Svelte's `autofocus`
  // only acts while nothing else has the focus, and a dialog opened by a click
  // finds the clicked button focused: `data-autofocus` names where to start
  // whatever had it (the picture's stage, so + − 0 zoom at once).
  queueMicrotask(() => {
    if (node.contains(document.activeElement)) return;
    (node.querySelector<HTMLElement>("[data-autofocus], [autofocus]") ?? focusables()[0] ?? node).focus();
  });

  function onkeydown(e: KeyboardEvent) {
    if (e.key === "Escape" && options.onclose) {
      e.preventDefault();
      e.stopPropagation(); // the innermost dialog only
      options.onclose();
      return;
    }
    if (e.key === "Tab") tab(e);
  }

  // Round the dialog's controls, then the buttons of the toasts that are up: they lie over the
  // dialog and outside it, and "Try again" is the way out of what they say. Only the steps from
  // one to the other are ours; the rest is the browser's
  const toasts = document.querySelector<HTMLElement>(".toast-container");
  function tab(e: KeyboardEvent) {
    const own = focusables();
    const ring = [...own, ...(toasts?.querySelectorAll<HTMLElement>("button") ?? [])];
    const active = document.activeElement;
    const at = ring.indexOf(active as HTMLElement);
    const steps = e.shiftKey
      ? at === 0 || at === own.length || active === node
      : at === own.length - 1 || at === ring.length - 1;
    if (!steps && ring.length > 0) return;
    e.preventDefault();
    ring[e.shiftKey ? (at <= 0 ? ring.length - 1 : at - 1) : (at + 1) % ring.length]?.focus();
  }
  const ontoastkey = (e: KeyboardEvent) => {
    if (e.key === "Tab" && open[open.length - 1] === node) tab(e);
  };
  open.push(node);
  toasts?.addEventListener("keydown", ontoastkey);
  node.addEventListener("keydown", onkeydown);
  // Read through `options` at close time: `update` can hand it a new onclose
  const offBack = pushLayer(
    () => options.onclose?.(),
    () => options.back === "leave" && !options.onclose,
  );

  return {
    update(next: DialogOptions) {
      options = next;
    },
    destroy() {
      offBack();
      relabel?.disconnect();
      node.removeEventListener("keydown", onkeydown);
      toasts?.removeEventListener("keydown", ontoastkey);
      open.splice(open.indexOf(node), 1);
      if (before?.isConnected) before.focus();
    },
  };
}
