// Our own screen share's sound: the shared tab's or screen's audio captured, encoded to Opus and
// sent beside the video. Hearing someone's share is the playback in mixer.ts.

import { wasm } from "./wasm";
import type { ScreenAudioApi } from "./types";
import type { AudioEngine } from "./audio";
import { SAMPLE_RATE, FRAME_US, type CaptureFrame, Capture } from "./capture";
import {
  shareSoundEncoderConfig,
  shareSoundFits,
  shareSoundGoesOut,
  shareSoundStereo,
  soundCopies,
} from "../../lib/share-sound-rules";
import type { ShareClock } from "../../lib/share-clock";

export class ScreenAudio implements ScreenAudioApi {
  readonly a: AudioEngine;

  constructor(a: AudioEngine) {
    this.a = a;
  }

  /** Desktop-audio capture while sharing our screen (share.ts drives it). */
  private screenCapture: Capture | null = null;

  private screenEncoder: AudioEncoder | null = null;

  /** Set while the audio graph is coming up for a share (start is async). */
  private screenAudioStarting = false;

  /** An encoder that failed is not rebuilt every 20 ms; reported once instead. */
  private screenEncoderFailed = false;

  private screenEncodeTimestampUs = 0;

  /** The share's clock (share.ts): the sound is stamped on the picture's clock (row 5.6). */
  private clock: ShareClock | null = null;

  /** Channels this share's sound is captured and sent in (row 5.3: 2 towards a protocol-28 relay). */
  private channels: 1 | 2 = 1;

  /** How many watch our share (share.ts, from the relay's count): the sound goes out only to someone. */
  private viewers = 0;

  /** The share's viewer count changed (row 5.5): with none, its sound is not sent. */
  setViewers(viewers: number): void {
    this.viewers = viewers;
  }

  /** When a viewer last reported loss (page clock; -Infinity: never), and the packet sent last. */
  private lossAt = -Infinity;
  private lastSent: Uint8Array | null = null;

  /** A viewer of our share reported loss (row 5.4): its sound goes out twice for a while. */
  noteLoss(at: number): void {
    this.lossAt = at;
  }

  /**
   * Send the desktop audio of a share we are hosting. `stream` is the
   * getDisplayMedia stream; its audio track (when the browser gave one) is
   * encoded like voice but sent as screen audio (0x15). Chromium offers a
   * track for tab and system audio, Firefox on Linux offers none.
   */
  startScreenAudio(stream: MediaStream, clock: ShareClock): void {
    // The flag is set before the first await so two quick calls (share start
    // and an audio toggle) cannot build two captures on the same stream.
    if (this.screenCapture || this.screenAudioStarting) return;
    if (stream.getAudioTracks().length === 0) return;
    this.screenAudioStarting = true;
    void this.a.ensureGraph()
      .then((ac) => {
        // Sharing may have stopped while the graph was coming up
        if (!this.screenAudioStarting || stream.getAudioTracks().length === 0) return;
        this.screenEncodeTimestampUs = 0;
        this.clock = clock;
        this.screenEncoderFailed = false;
        // This page's relay is its own protocol: stereo on 28 and later (row 5.3)
        this.channels = shareSoundStereo(wasm().protocolVersion()) ? 2 : 1;
        this.screenCapture = Capture.fromStream(ac, stream, (f) => this.onScreenAudioFrame(f), this.channels);
        this.screenCapture.onended = () => this.stopScreenAudio();
      })
      .catch((e) => console.warn("screen audio capture failed:", e))
      .finally(() => {
        this.screenAudioStarting = false;
      });
  }

  stopScreenAudio(): void {
    this.screenAudioStarting = false;
    this.lastSent = null;
    this.screenCapture?.close();
    this.screenCapture = null;
    const enc = this.screenEncoder;
    this.screenEncoder = null;
    if (enc && enc.state !== "closed") {
      try {
        enc.close();
      } catch {
        // already closed
      }
    }
  }

  private onScreenAudioFrame({ pcm, t }: CaptureFrame): void {
    const ctx = this.a.ctx;
    if (!ctx || !this.screenCapture) return;
    const enc = this.ensureScreenEncoder();
    if (!enc) return;
    // Stamped at its first sample's capture, on the share's clock (row 5.6); the frame reaches
    // us after its last sample, 20 ms on. Without a graph time, the frame count as before.
    let timestampUs = this.screenEncodeTimestampUs;
    if (t !== undefined && this.clock) {
      this.clock.note("audio", t * 1000, performance.now(), FRAME_US / 1000);
      timestampUs = this.clock.stamp("audio", t * 1000) * 1000;
    }
    const data = new AudioData({
      format: "f32",
      sampleRate: SAMPLE_RATE,
      numberOfFrames: pcm.length / this.channels,
      numberOfChannels: this.channels,
      timestamp: timestampUs,
      data: pcm,
    });
    this.screenEncodeTimestampUs += FRAME_US;
    try {
      enc.encode(data);
    } catch (e) {
      console.warn("screen audio encode failed:", e);
    } finally {
      data.close();
    }
  }

  private ensureScreenEncoder(): AudioEncoder | null {
    if (this.screenEncoder && this.screenEncoder.state === "configured") return this.screenEncoder;
    if (this.screenEncoderFailed || typeof AudioEncoder === "undefined") return null;
    const enc = new AudioEncoder({
      output: (chunk) => this.onScreenAudioChunk(chunk),
      error: (e) => this.onScreenEncoderError(e.message),
    });
    try {
      enc.configure(shareSoundEncoderConfig(this.channels === 2));
    } catch (e) {
      this.onScreenEncoderError(e instanceof Error ? e.message : String(e));
      return null;
    }
    this.screenEncoder = enc;
    return enc;
  }

  /**
   * A browser without an Opus encoder would otherwise rebuild one (and warn)
   * for every 20 ms frame of the whole share. Report once and send video only.
   */
  private onScreenEncoderError(message: string): void {
    this.screenEncoder = null;
    if (this.screenEncoderFailed) return;
    this.screenEncoderFailed = true;
    console.warn("screen audio encoder failed, sharing video only:", message);
    this.a.ctx?.emit("screenshare-error", { reason: `Screen audio is not being sent: ${message}` });
  }

  private onScreenAudioChunk(chunk: EncodedAudioChunk): void {
    const ctx = this.a.ctx;
    if (!ctx || !this.screenCapture) return;
    // Nobody watches: the encoder keeps running, nothing is sent and no sequence is taken
    if (!shareSoundGoesOut(this.viewers)) return;
    if (!ctx.mediaKeys.hasChannel(ctx.channelId)) return; // never send plaintext
    // Not behind datagrams the connection has not taken yet (P4b): it would be heard that late,
    // and our voice would wait behind it
    if (!shareSoundFits(ctx.datagramsPending())) return;
    // The sequence never restarts within a connection (AES-GCM nonce)
    const sequence = ctx.nextScreenAudioSequence();
    const opus = new Uint8Array(chunk.byteLength);
    chunk.copyTo(opus);
    try {
      const packet = wasm().buildScreenAudioPacket(
        ctx.mediaKeys,
        ctx.sessionId,
        sequence,
        Math.round(chunk.timestamp / 1000),
        opus,
      );
      ctx.sendDatagram(packet);
      this.a.screenAudioSent++;
      // The previous packet again, one frame late, while a viewer reports loss: the same
      // sealed bytes (a retransmission, never a second encryption under a nonce)
      const copies = soundCopies(performance.now(), this.lossAt);
      if (copies && this.lastSent && shareSoundFits(ctx.datagramsPending())) ctx.sendDatagram(this.lastSent);
      this.lastSent = copies ? packet : null;
    } catch (e) {
      console.warn(`screen audio encryption failed (seq ${sequence}):`, e);
    }
  }
}
