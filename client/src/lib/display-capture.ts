// What the browser client asks getDisplayMedia for, and why it is not the same
// everywhere.
//
// Firefox has never shipped audio capture for getDisplayMedia — Mozilla bug
// 1541425 has been open since 2019 — and asking for it anyway is not free: the
// picker then offers browser tabs and nothing else, so a Firefox user cannot
// share a screen or a window at all. VoIPC therefore asks without audio there,
// and the share dialog says so rather than quietly downgrading.

/**
 * Whether this browser can put the shared screen's sound in the stream.
 *
 * bernd: user-agent sniffing. There is no feature test for a constraint the
 * browser accepts and then ignores, and `getDisplayMedia` cannot be probed
 * without opening a picker in the user's face. Ceiling: a Firefox fork that
 * rewrites its user agent gets the Chromium request, and at worst is back to
 * being offered tabs only.
 */
export function canShareDisplayAudio(
  ua: string = globalThis.navigator?.userAgent ?? "",
): boolean {
  return !/firefox|fxios/i.test(ua);
}

/**
 * The share's sound as it plays, without VoIPC's own playback in it (row 5.1, op F1): with
 * system audio, or with the VoIPC tab itself shared, the call's voices were in the share's
 * sound and every viewer heard each speaker twice. `restrictOwnAudio` removes the audio of
 * the document that asks; the processing a microphone gets (echo cancelling, noise
 * suppression, gain control) is off, since this is music, a film or a game, and both
 * channels are asked for. A browser that does not list `restrictOwnAudio` gets the plain
 * request it always got: its other constraints would be the processing flags alone, which
 * Chromium already leaves off for display audio.
 *
 * bernd: what `restrictOwnAudio` removes from Windows system audio is Chromium's to say
 * (the capturing tab, or every tab of the browser). A tab share is unaffected either way:
 * it carries that tab only.
 */
export function displayAudio(
  supported: Partial<Record<string, boolean>>,
): boolean | MediaTrackConstraints {
  if (!supported.restrictOwnAudio) return true;
  return {
    restrictOwnAudio: true,
    echoCancellation: false,
    noiseSuppression: false,
    autoGainControl: false,
    channelCount: 2,
  } as MediaTrackConstraints;
}

/** getDisplayMedia's options: the TS DOM types lack `systemAudio`. */
export interface DisplayOptions extends MediaStreamConstraints {
  /** Offer the system's sound beside a screen (Chromium on Windows and ChromeOS). */
  systemAudio?: "include" | "exclude";
}

function supportedConstraints(): Partial<Record<string, boolean>> {
  try {
    return (globalThis.navigator?.mediaDevices?.getSupportedConstraints?.() ?? {}) as Partial<
      Record<string, boolean>
    >;
  } catch {
    return {};
  }
}

export interface DisplayCaptureQuality {
  width: number;
  height: number;
  fps: number;
}

/** The constraints handed to `navigator.mediaDevices.getDisplayMedia`. */
export function displayConstraints(
  quality: DisplayCaptureQuality,
  ua?: string,
  supported: Partial<Record<string, boolean>> = supportedConstraints(),
): DisplayOptions {
  const video = {
    width: { ideal: quality.width },
    height: { ideal: quality.height },
    frameRate: { ideal: quality.fps },
  };
  if (!canShareDisplayAudio(ua)) return { video, audio: false };
  return { video, audio: displayAudio(supported), systemAudio: "include" };
}

/**
 * What the browser's picker failed with, in words. A person who closed it changed their mind: the
 * one text the page says nothing about (failure-rules.ts), the desktop app's too
 * (screenshare/linux.rs `CHOICE_CANCELLED`). The browser says a block by the system in the same
 * breath, and only its message tells the two apart ("Permission denied by system", on macOS).
 */
export function shareRefusal(e: unknown): unknown {
  if (!(e instanceof DOMException) || e.name !== "NotAllowedError") return e;
  return new Error(
    /system/i.test(e.message)
      ? "Your system blocks screen recording for this browser. Allow it in the system's privacy settings, then share again."
      : "Screen choice cancelled.",
  );
}
