// A <video> that shows a MediaStream (`use:mediaStream={stream}`): `srcObject` has no attribute,
// so markup cannot set it. Our own camera's preview and tile use it.

export function mediaStream(node: HTMLVideoElement, stream: MediaStream | null) {
  const show = (s: MediaStream | null) => {
    if (node.srcObject !== s) node.srcObject = s;
    if (s) void node.play().catch(() => {});
  };
  show(stream);
  return {
    update: show,
    destroy() {
      // The element lets go of the stream; the camera itself is the backend's to close
      node.srcObject = null;
    },
  };
}
