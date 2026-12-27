// A picture taller than it is wide (a phone's), marked on its element (`data-tall`): a wide tile
// shows such a one whole, where a wide picture fills it.

export function markTall(el: HTMLElement, width: number, height: number): void {
  el.toggleAttribute("data-tall", height > width);
}

/** Keeps an image's or a video's mark as its pictures come (`use:tallPicture`). */
export function tallPicture(el: HTMLImageElement | HTMLVideoElement) {
  const look = () =>
    el instanceof HTMLVideoElement
      ? markTall(el, el.videoWidth, el.videoHeight)
      : markTall(el, el.naturalWidth, el.naturalHeight);
  // An image's picture, a video's first and each time its size changes
  const events = ["load", "loadedmetadata", "resize"];
  for (const e of events) el.addEventListener(e, look);
  return {
    destroy() {
      for (const e of events) el.removeEventListener(e, look);
    },
  };
}
