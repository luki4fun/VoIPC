// The settings panel's device tests: the microphone test (its level, and hearing yourself) and
// the output test tone. voice/device_tests.rs does the same on the desktop.

import { emit } from "./events";
import { testVoiceFrame } from "../../lib/spatial";
import { applySenderFx } from "./worklets/mixer-worklet.js";
import type { DeviceTestsApi } from "./types";
import type { AudioEngine } from "./audio";
import { SAMPLE_RATE, describeError, Capture } from "./capture";

const MIC_TEST_EMIT_MS = 45;
/** How long the output test spends in each ear (commands.rs OUTPUT_TEST_SIDE). */
const OUTPUT_TEST_SIDE_MS = 1_200;
/** Mixer key of the mic test's self-monitoring, one below the spatial test. */
const SIDETONE_KEY = 0x7fff_fffd;

export class DeviceTests implements DeviceTestsApi {
  readonly a: AudioEngine;

  constructor(a: AudioEngine) {
    this.a = a;
  }

  private micTestGen = 0;

  // Mic test
  micTestActive = false;

  private sidetoneSequence = 0;

  micTest: Capture | null = null;

  /** The output test, while it runs: its source, its panner, and its timer. */
  private outputTest: {
    source: AudioBufferSourceNode;
    panner: StereoPannerNode;
    timer: ReturnType<typeof setInterval>;
    left: boolean;
  } | null = null;

  /** Set while the graph is coming up for the output test (start is async). */
  private outputTestStarting = false;

  private lastMicLevelEmit = 0;

  async startMicTest(monitor = false): Promise<void> {
    // A push-to-talk microphone open between presses lends the device to the test
    if (this.a.transmitting && this.a.ctx && this.a.voiceMode === "ptt" && !this.a.pttHeld) this.a.closeMic(this.a.ctx);
    if (this.a.transmitting) throw new Error("Your microphone is in use by the call. Leave the voice channel to test it.");
    if (this.micTestActive) return;
    this.micTestActive = true;
    const gen = ++this.micTestGen;
    // The sequence deliberately carries on from the last test rather than
    // restarting at 0: the worklet keeps a source for SOURCE_IDLE_PRUNE (60 s)
    // and discards frames that arrive before the one it is waiting for, so a
    // second test inside a minute used to spend MAX_LATE_DISCARDS frames
    // (~500 ms of silence) re-syncing. A fresh source adopts whatever number
    // arrives first, so nothing needs the counter to start at zero.
    try {
      const ac = await this.a.ensureGraph();
      const cap = await this.a.openCapture(ac, ({ pcm, levelDb }) => {
        const now = performance.now();
        if (now - this.lastMicLevelEmit >= MIC_TEST_EMIT_MS) {
          this.lastMicLevelEmit = now;
          emit("mic-test-level", { db: levelDb });
        }
        // Self-monitoring: our own voice, through our own lane, into the mixer
        // that is already up. The same message a real source uses, so deafen
        // and the master volume apply as they should — and the whole lane, so
        // "hear myself" is what everybody else hears.
        if (monitor && this.a.mixerNode) {
          const frame = new Float32Array(pcm);
          applySenderFx(
            frame,
            this.a.senderFx,
            this.a.sidetoneFxState,
            true,
            this.a.senderMuffleA,
            this.a.sidetoneRoom,
            this.a.senderWater,
            this.a.senderReverb,
          );
          this.a.mixerNode.port.postMessage(
            { type: "frame", source: SIDETONE_KEY, sequence: this.sidetoneSequence++, pcm: frame },
            [frame.buffer],
          );
        }
      });
      if (!this.micTestActive || gen !== this.micTestGen) {
        cap.close();
        return;
      }
      this.micTest = cap;
    } catch (e) {
      if (gen !== this.micTestGen) return;
      this.micTestActive = false;
      emit("mic-test-error", { error: describeError(e) });
    }
  }

  stopMicTest(): void {
    this.micTestActive = false;
    this.micTestGen++;
    this.micTest?.close();
    this.micTest = null;
  }

  /**
   * The synthetic voice, hard left then hard right, until stopped.
   *
   * Answers the one question the spatial test cannot: *is my left ear my left
   * ear?* It plays through the graph rather than a bare `Audio` element so
   * `setSinkId` applies and the chosen output device is really the one being
   * tested. Emits `output-test-side` on every swap, because an answer the user
   * has to guess the sides of is not an answer.
   */
  async startOutputTest(): Promise<void> {
    if (this.outputTest || this.outputTestStarting) return;
    // Claimed before the first await: building the graph can take a moment on
    // the first run — which is exactly when this is used, in the setup, before
    // anybody has connected — and two clicks would otherwise start two looping
    // voices, of which Stop could only ever reach one.
    this.outputTestStarting = true;
    let ac: AudioContext;
    try {
      ac = await this.a.ensureGraph();
    } catch (e) {
      // Or the flag stays up and no later click can start the test again
      this.outputTestStarting = false;
      throw e;
    }
    if (!this.outputTestStarting) return; // stopped while the graph came up
    this.outputTestStarting = false;
    // One second of the voice, looped: it is periodic per second by design,
    // so the loop is seamless and there is nothing to schedule.
    const buffer = ac.createBuffer(1, SAMPLE_RATE, SAMPLE_RATE);
    buffer.copyToChannel(testVoiceFrame(0, SAMPLE_RATE), 0);
    const source = ac.createBufferSource();
    source.buffer = buffer;
    source.loop = true;
    const panner = ac.createStereoPanner();
    panner.pan.value = -1;
    source.connect(panner).connect(ac.destination);
    source.start();
    emit("output-test-side", { side: "left" });
    const timer = setInterval(() => {
      const test = this.outputTest;
      if (!test) return;
      test.left = !test.left;
      test.panner.pan.value = test.left ? -1 : 1;
      emit("output-test-side", { side: test.left ? "left" : "right" });
    }, OUTPUT_TEST_SIDE_MS);
    this.outputTest = { source, panner, timer, left: true };
  }

  stopOutputTest(): void {
    // Also cancels one that is still coming up, so a Stop during the graph's
    // first build is not lost.
    this.outputTestStarting = false;
    const test = this.outputTest;
    if (!test) return;
    this.outputTest = null;
    clearInterval(test.timer);
    try {
      test.source.stop();
    } catch {
      // already stopped
    }
    test.source.disconnect();
    test.panner.disconnect();
  }
}
