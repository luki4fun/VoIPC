// Our own screen share's sound: the shared tab's or screen's audio captured, encoded to Opus and
// sent beside the video. Hearing someone's share is the playback in audio.ts.

import { wasm } from "./wasm";
import type { ScreenAudioApi } from "./types";
import type { AudioEngine } from "./audio";
import { SAMPLE_RATE, FRAME_US, type CaptureFrame, Capture } from "./capture";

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

  /**
   * Send the desktop audio of a share we are hosting. `stream` is the
   * getDisplayMedia stream; its audio track (when the browser gave one) is
   * encoded like voice but sent as screen audio (0x15). Chromium offers a
   * track for tab and system audio, Firefox on Linux offers none.
   */
  startScreenAudio(stream: MediaStream): void {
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
        this.screenEncoderFailed = false;
        this.screenCapture = Capture.fromStream(ac, stream, (f) => this.onScreenAudioFrame(f));
        this.screenCapture.onended = () => this.stopScreenAudio();
      })
      .catch((e) => console.warn("screen audio capture failed:", e))
      .finally(() => {
        this.screenAudioStarting = false;
      });
  }

  stopScreenAudio(): void {
    this.screenAudioStarting = false;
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

  private onScreenAudioFrame({ pcm }: CaptureFrame): void {
    const ctx = this.a.ctx;
    if (!ctx || !this.screenCapture) return;
    const enc = this.ensureScreenEncoder();
    if (!enc) return;
    const data = new AudioData({
      format: "f32",
      sampleRate: SAMPLE_RATE,
      numberOfFrames: pcm.length,
      numberOfChannels: 1,
      timestamp: this.screenEncodeTimestampUs,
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
      // 64 kbps mono, the native sharer's SCREEN_AUDIO_BITRATE (screenshare/mod.rs)
      enc.configure({
        codec: "opus",
        sampleRate: SAMPLE_RATE,
        numberOfChannels: 1,
        bitrate: 64_000,
        opus: { application: "audio", frameDuration: FRAME_US } as OpusEncoderConfig,
      });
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
    if (!ctx.mediaKeys.hasChannel(ctx.channelId)) return; // never send plaintext
    // The sequence never restarts within a connection (AES-GCM nonce)
    const sequence = ctx.nextScreenAudioSequence();
    const opus = new Uint8Array(chunk.byteLength);
    chunk.copyTo(opus);
    try {
      ctx.sendDatagram(
        wasm().buildScreenAudioPacket(
          ctx.mediaKeys,
          ctx.sessionId,
          sequence,
          Math.round(chunk.timestamp / 1000),
          opus,
        ),
      );
      this.a.screenAudioSent++;
    } catch (e) {
      console.warn(`screen audio encryption failed (seq ${sequence}):`, e);
    }
  }
}
