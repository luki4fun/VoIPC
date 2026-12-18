// The browser's AudioContext and devices, watched (1.15 T5.2, op F13/P8).
//
// Before 1.15 nothing listened: an OS or browser interruption (another app
// taking audio, a Bluetooth reconnect, a phone browser losing focus) left the
// context "suspended" or "interrupted", and a call stayed silent until the
// next graph rebuild or gesture; an unplugged output stayed the sink. The
// rules live here, apart from audio.ts, so a Node test drives them with a
// stand-in context.

/** The part of an AudioContext the watch needs ("interrupted": Safari, and Chromium behind a flag). */
export interface ContextLike {
  readonly state: AudioContextState | "interrupted";
  resume(): Promise<void>;
  onstatechange: ((this: never, ev: Event) => unknown) | null;
}

/**
 * How long a resume() may take before the page asks for a click: without a
 * user gesture the browser neither resumes nor rejects (the promise waits for
 * one), so the answer is the state after this.
 */
export const RESUME_WAIT_MS = 400;

/**
 * Keeps a context running while it is wanted. A stop (suspended, interrupted)
 * is answered with resume(); when that is not allowed without a gesture,
 * `onBlocked(true)` (the page shows its resume banner) and `armGesture()` (the
 * next click or key resumes). `onBlocked(false)` once it runs again, or when it
 * is no longer wanted. A closed context is left alone.
 */
export class ContextWatch {
  private blocked = false;
  private gen = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private readonly ac: ContextLike;
  /** Whether anything should be heard now (in voice). */
  private readonly wanted: () => boolean;
  private readonly onBlocked: (blocked: boolean) => void;
  private readonly armGesture: () => void;
  private readonly waitMs: number;

  // No parameter properties: Node's type stripping (the tests) cannot run them
  constructor(
    ac: ContextLike,
    wanted: () => boolean,
    onBlocked: (blocked: boolean) => void,
    armGesture: () => void,
    waitMs = RESUME_WAIT_MS,
  ) {
    this.ac = ac;
    this.wanted = wanted;
    this.onBlocked = onBlocked;
    this.armGesture = armGesture;
    this.waitMs = waitMs;
    ac.onstatechange = () => this.check();
  }

  /** Look at the state now (also after a join, when nothing has changed yet). */
  check(): void {
    const s = this.ac.state;
    if (s === "running" || s === "closed" || !this.wanted()) {
      this.clearTimer();
      this.setBlocked(false);
      return;
    }
    // suspended or interrupted, and wanted: try, then judge by the state
    const gen = ++this.gen;
    this.ac.resume().catch(() => {});
    this.clearTimer();
    this.timer = setTimeout(() => {
      this.timer = null;
      if (gen !== this.gen) return;
      const now = this.ac.state;
      if (now === "running" || now === "closed" || !this.wanted()) {
        this.setBlocked(false);
      } else {
        this.armGesture();
        this.setBlocked(true);
      }
    }, this.waitMs);
  }

  /** Stop watching (the context is being replaced). */
  dispose(): void {
    this.gen++;
    this.clearTimer();
    if (this.ac.onstatechange) this.ac.onstatechange = null;
    this.setBlocked(false);
  }

  get isBlocked(): boolean {
    return this.blocked;
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
  }

  private setBlocked(b: boolean): void {
    if (this.blocked === b) return;
    this.blocked = b;
    this.onBlocked(b);
  }
}

/** One entry of enumerateDevices(), as far as the watch needs it. */
export interface DeviceLike {
  kind: MediaDeviceKind;
  label: string;
}

/** The name a device is chosen by in Settings: its label, else "Microphone N" / "Speaker N" (audio.ts). */
export function deviceName(kind: MediaDeviceKind, label: string, index: number): string {
  return label || `${kind === "audioinput" ? "Microphone" : "Speaker"} ${index + 1}`;
}

/** Whether the device chosen by `name` is in the list (null `name`: the default, always there). */
export function isListed(list: readonly DeviceLike[], kind: MediaDeviceKind, name: string | null): boolean {
  if (!name) return true;
  return list.filter((d) => d.kind === kind).some((d, i) => deviceName(kind, d.label, i) === name);
}

/**
 * What a device change means for the chosen output: "gone" (fall back to the
 * default and say so, once), "back" (on it again, said), or nothing new.
 * `saidGone` is the name last said to be missing.
 */
export function outputChange(
  list: readonly DeviceLike[],
  name: string | null,
  saidGone: string | null,
): "gone" | "back" | null {
  if (!name) return null;
  // Without a microphone grant the browser lists no labels, and no name can be
  // found: that says nothing about the device (applyOutputDevice is on the
  // default then anyway)
  if (!list.some((d) => d.kind === "audiooutput" && d.label)) return null;
  const listed = isListed(list, "audiooutput", name);
  if (!listed && saidGone !== name) return "gone";
  if (listed && saidGone === name) return "back";
  return null;
}

/**
 * Whether a device change should move the open voice capture onto the chosen
 * microphone: only when it opened on the default because the chosen one was
 * missing, and the chosen one is listed again. A capture that was on the
 * chosen microphone never moves to the default here: its loss is the track's
 * `ended` (audio.ts onCaptureEnded), which waits for that microphone, because
 * unplugging it is a way to stop talking (dive 6 F8).
 */
export function inputComesBack(
  list: readonly DeviceLike[],
  name: string | null,
  captureOpen: boolean,
  captureChosen: boolean,
): boolean {
  return !!name && captureOpen && !captureChosen && isListed(list, "audioinput", name);
}
