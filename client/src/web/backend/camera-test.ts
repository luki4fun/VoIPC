// The camera test in Settings (1.18), as the desktop app's camera_test.rs: a camera opened outside
// any call, its picture shown on this page only (the page reads its stream over the bridge), never
// encoded or sent. One test at a time; it is refused while the call's camera holds a device, and
// the call's camera closes it before it opens (camera.ts openPreview). A device that goes away
// ends it with `camera-test-error`.

import { emit } from "./events";
import { voiceSession } from "./call";
import { CAMERA_GONE, facingOf, type Facing } from "../../lib/camera-stage-rules";

let stream: MediaStream | null = null;
/** Bumped by every open and close: an open overtaken by either drops its stream. */
let gen = 0;

/** Opens `deviceId` (null: the browser's choice, looking `facing` where the page asks for it) for the
 *  test, in place of a test running. Answers which way it looks, where the browser says. */
export async function openCameraTest(deviceId: string | null, facing: Facing | null = null): Promise<Facing | null> {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error("This browser cannot open a camera");
  if (voiceSession()?.camera.previewStream) {
    throw new Error("Your camera is on in the call: its picture is your own tile.");
  }
  const mine = ++gen;
  const opened = await navigator.mediaDevices
    .getUserMedia({
      audio: false,
      video: {
        ...(deviceId ? { deviceId: { exact: deviceId } } : facing ? { facingMode: facing } : {}),
        width: { ideal: 640 },
        height: { ideal: 360 },
        frameRate: { ideal: 30 },
      },
    })
    .catch((e: unknown) => {
      // As the call's camera says it (camera.ts openPreview): the browser's error has no message
      if (deviceId && e instanceof Error && e.name === "OverconstrainedError") throw new Error(CAMERA_GONE);
      throw e;
    });
  if (mine !== gen) {
    stop(opened);
    throw new Error("The camera test was stopped meanwhile");
  }
  const track = opened.getVideoTracks()[0];
  if (!track) {
    stop(opened);
    throw new Error("The browser gave no camera picture");
  }
  track.addEventListener("ended", () => {
    if (stream !== opened) return;
    closeCameraTest();
    emit("camera-test-error", { reason: "The camera stopped (it was unplugged or taken by another app)." });
  });
  if (stream) stop(stream);
  stream = opened;
  return facingOf(track.getSettings().facingMode);
}

/** The test ends: its device closes. */
export function closeCameraTest(): void {
  gen++;
  if (stream) stop(stream);
  stream = null;
}

function stop(s: MediaStream): void {
  for (const t of s.getTracks()) t.stop();
}

// The bridge from the Svelte layer (components never import src/web): the test's picture
if (typeof window !== "undefined") {
  const w = window as unknown as { __voipc_web?: Record<string, unknown> };
  w.__voipc_web = { ...w.__voipc_web, cameraTestStream: (): MediaStream | null => stream };
}
