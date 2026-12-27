// One audio stream captured: a microphone, or a shared stream's sound, through the capture
// worklet in 20 ms frames with their level. The engine's microphone, the device tests and our
// share's sound each hold one.

export const SAMPLE_RATE = 48_000;

export const FRAME_US = 20_000;

export interface CaptureFrame {
  /**
   * Transferred from the worklet, so always backed by a plain ArrayBuffer. 960 samples, or 960
   * interleaved pairs (left, right) from a stereo `fromStream`.
   */
  pcm: Float32Array<ArrayBuffer>;
  levelDb: number;
  /** The graph time (AudioContext clock, s) of the frame's first sample. */
  t?: number;
}

export function describeError(e: unknown): string {
  if (e instanceof DOMException) {
    if (e.name === "NotAllowedError") return "Microphone access denied";
    if (e.name === "NotFoundError") return "No microphone found";
    if (e.name === "NotReadableError") return "Microphone is in use by another application";
  }
  return e instanceof Error ? e.message : String(e);
}

/**
 * Move a gain to `value` over about 10 ms instead of stepping it (1.15 T2.6,
 * op F8): setting `.value` is an instant step since Chrome dropped
 * AudioParam dezippering, and a slider moved during speech clicked (a drag
 * buzzed). The time constant reaches 99 % in about 46 ms.
 */
export function rampGain(param: AudioParam, value: number, now: number): void {
  param.cancelScheduledValues(now);
  param.setValueAtTime(param.value, now);
  param.setTargetAtTime(value, now, 0.01);
}

/** Microphone -> gain -> capture worklet, delivering 20 ms mono frames. */
export class Capture {
  onended: (() => void) | null = null;

  private constructor(
    private readonly stream: MediaStream,
    private readonly source: MediaStreamAudioSourceNode,
    private readonly gainNode: GainNode,
    private readonly node: AudioWorkletNode,
    /** Whether closing may stop the stream's tracks (false: it is borrowed). */
    private readonly ownsStream = true,
  ) {}

  static async open(
    ac: AudioContext,
    deviceId: string | undefined,
    noiseSuppression: boolean,
    gain: number,
    onFrame: (f: CaptureFrame) => void,
  ): Promise<Capture> {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        deviceId: deviceId ? { exact: deviceId } : undefined,
        channelCount: 1,
        echoCancellation: true,
        noiseSuppression,
        autoGainControl: true,
      },
    });
    let source: MediaStreamAudioSourceNode, gainNode: GainNode, node: AudioWorkletNode;
    try {
      source = ac.createMediaStreamSource(stream);
      gainNode = ac.createGain();
      gainNode.gain.value = gain;
      node = new AudioWorkletNode(ac, "voipc-capture", {
        numberOfInputs: 1,
        numberOfOutputs: 1,
        channelCount: 1,
        channelCountMode: "explicit",
      });
    } catch (e) {
      // No graph for it (its worklet never loaded): nobody else could stop this microphone
      for (const t of stream.getTracks()) t.stop();
      throw e;
    }
    source.connect(gainNode);
    gainNode.connect(node);
    // The worklet outputs silence; connecting it makes the graph pull it.
    node.connect(ac.destination);
    node.port.onmessage = (e: MessageEvent<CaptureFrame>) => onFrame(e.data);
    const cap = new Capture(stream, source, gainNode, node);
    for (const t of stream.getAudioTracks()) t.onended = () => cap.onended?.();
    return cap;
  }

  /** The input's latency in seconds, as the browser reports it (null: it does not). */
  latencyS(): number | null {
    const track = this.stream.getAudioTracks()[0] as any;
    const stats = track?.stats?.latency; // ms, Chromium 120+
    if (typeof stats === "number" && stats >= 0 && stats < 1000) return stats / 1000;
    const set = track?.getSettings?.().latency; // s
    return typeof set === "number" && set >= 0 && set < 1 ? set : null;
  }

  /**
   * Same 20 ms frames, but from a stream we already have: the desktop audio
   * getDisplayMedia handed us while sharing. The stream belongs to the caller,
   * so `close()` leaves its tracks running. With `channels` 2 (a share's stereo sound, row
   * 5.3) each frame is 960 interleaved pairs: the graph mixes the stream to two channels by
   * the speaker rules (a 5.1 source's centre and surrounds into both sides, its LFE left out).
   */
  static fromStream(
    ac: AudioContext,
    stream: MediaStream,
    onFrame: (f: CaptureFrame) => void,
    channels: 1 | 2 = 1,
  ): Capture {
    const source = ac.createMediaStreamSource(stream);
    const gainNode = ac.createGain();
    const node = new AudioWorkletNode(ac, "voipc-capture", {
      numberOfInputs: 1,
      numberOfOutputs: 1,
      channelCount: channels,
      channelCountMode: "explicit",
      channelInterpretation: "speakers",
      processorOptions: { channels },
    });
    source.connect(gainNode);
    gainNode.connect(node);
    node.connect(ac.destination);
    node.port.onmessage = (e: MessageEvent<CaptureFrame>) => onFrame(e.data);
    const cap = new Capture(stream, source, gainNode, node, false);
    for (const t of stream.getAudioTracks()) t.onended = () => cap.onended?.();
    return cap;
  }

  setGain(gain: number): void {
    rampGain(this.gainNode.gain, gain, this.gainNode.context.currentTime);
  }

  setNoiseSuppression(on: boolean): void {
    for (const t of this.stream.getAudioTracks()) {
      t.applyConstraints({ noiseSuppression: on }).catch(() => {});
    }
  }

  close(): void {
    this.onended = null;
    this.node.port.onmessage = null;
    this.source.disconnect();
    this.gainNode.disconnect();
    this.node.disconnect();
    for (const t of this.stream.getTracks()) {
      t.onended = null;
      if (this.ownsStream) t.stop();
    }
  }
}
