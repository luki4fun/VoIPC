// Notification cues for the web client. The desktop app can play user-chosen
// files; a browser has no file access and ships no assets, so the cues are
// short synthesised tones: one pitch pattern per event, ~120 ms each note.

import type { Note } from "../../lib/cues";
import { audio } from "./audio";

let ctx: AudioContext | null = null;
let gestureArmed = false;

/** Autoplay policy: a context created without a gesture stays suspended
 *  until the first click/key. */
function armResumeOnGesture(ac: AudioContext): void {
  if (gestureArmed) return;
  gestureArmed = true;
  const handler = () => {
    window.removeEventListener("pointerdown", handler, true);
    window.removeEventListener("keydown", handler, true);
    gestureArmed = false;
    ac.resume().catch(() => {});
  };
  window.addEventListener("pointerdown", handler, true);
  window.addEventListener("keydown", handler, true);
}

/** Play a cue, its notes from `lib/cues.ts`, on the output the call plays on. */
export async function playCue(cue: Note[]): Promise<void> {
  if (typeof AudioContext === "undefined") return;
  try {
    ctx ??= new AudioContext();
    if (ctx.state !== "running") {
      ctx.resume().catch(() => {});
      armResumeOnGesture(ctx);
    }
    // Each time: the choice changes, and so do the devices that are there
    await audio.toChosenOutput(ctx);
    const t0 = ctx.currentTime;
    for (const [freq, at] of cue) {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.value = freq;
      const start = t0 + at / 1000;
      gain.gain.setValueAtTime(0.0001, start);
      gain.gain.exponentialRampToValueAtTime(0.18, start + 0.01);
      gain.gain.exponentialRampToValueAtTime(0.0001, start + 0.12);
      osc.connect(gain).connect(ctx.destination);
      osc.start(start);
      osc.stop(start + 0.13);
    }
  } catch (e) {
    console.warn("sound cue failed:", e);
  }
}
