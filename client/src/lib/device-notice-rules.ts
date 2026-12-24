// A microphone or speaker that does not work, in words that say what comes next.

import { failureOf } from "./failure-rules.js";

/** What both backends send with `audio-device-error`. */
export interface DeviceTrouble {
  device: "mic" | "speaker";
  error: string;
  /** It worked before, and the backend opens it again by itself. */
  retrying?: boolean;
  /** Another device does its job meanwhile: nothing is broken. */
  fallback?: boolean;
}

/** `pushToTalk`: the next press opens the microphone, nothing does before. */
export function deviceWords(trouble: DeviceTrouble, pushToTalk: boolean): { text: string; refused: boolean } {
  const { device, error, retrying } = trouble;
  // Ours already, with the device's name in it, or about the browser itself
  if (/ is not connected|^This browser /.test(error)) {
    return { text: error[0].toUpperCase() + error.slice(1), refused: false };
  }
  if (device === "speaker") {
    return {
      text: retrying
        ? "Your speakers or headset stopped working. The sound comes back as soon as they do."
        : "VoIPC could not start its sound. Reload the page to try again.",
      refused: false,
    };
  }
  const failure = failureOf(error);
  if (failure.code === "mic_refused") return { text: failure.text, refused: true };
  if (retrying) {
    return { text: "Your microphone stopped working. VoIPC opens it again as soon as it is back.", refused: false };
  }
  const what = /busy|in use/i.test(error)
    ? "Another program is using your microphone."
    : /no microphone|no input device|not available/i.test(error)
      ? "VoIPC found no microphone."
      : "Your microphone did not open.";
  const next = pushToTalk ? "Press the talk key to try again." : "VoIPC keeps trying.";
  return { text: `${what} ${next}`, refused: false };
}
