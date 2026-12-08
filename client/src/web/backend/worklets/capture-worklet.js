// Capture worklet: accumulates the (gain-adjusted) microphone signal into
// 960-sample mono frames (20 ms at 48 kHz, the Opus frame size) and posts each
// frame with its RMS level in dBFS and the graph time of its first sample
// (`t`, the AudioContext's clock: push-to-talk gates by it) to the main
// thread, which runs the VAD and the Opus encoder. Input gain is applied by a GainNode upstream; samples are
// clamped here like the native capture path (l4f-audio/src/capture.rs).
// A share's stereo sound (`processorOptions.channels` 2, row 5.3) comes out as 960 interleaved
// pairs, left, right, read from the input's first two channels (the node's input is set to two,
// so the graph downmixes a surround source by the speaker rules and doubles a mono one).

const FRAME = 960;

class CaptureProcessor extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.channels = options?.processorOptions?.channels === 2 ? 2 : 1;
    this.buf = new Float32Array(FRAME * this.channels);
    this.pos = 0;
    this.t = 0;
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const ch = input[0];
    // A stereo frame's right side: the input's second channel (the first again if the graph
    // gave one only)
    const right = this.channels === 2 ? (input[1] ?? ch) : null;
    for (let i = 0; i < ch.length; i++) {
      // eslint-disable-next-line no-undef -- AudioWorkletGlobalScope
      if (this.pos === 0) this.t = currentTime + i / sampleRate;
      const s = ch[i];
      this.buf[this.pos++] = s > 1 ? 1 : s < -1 ? -1 : s;
      if (right) {
        const r = right[i];
        this.buf[this.pos++] = r > 1 ? 1 : r < -1 ? -1 : r;
      }
      if (this.pos === this.buf.length) this.flush();
    }
    // Output stays silent; the node is only connected so the graph pulls it.
    return true;
  }

  flush() {
    const n = this.buf.length;
    let sumSq = 0;
    for (let i = 0; i < n; i++) sumSq += this.buf[i] * this.buf[i];
    const rms = Math.sqrt(sumSq / n);
    const levelDb = rms > 0 ? Math.max(-96, 20 * Math.log10(rms)) : -96;
    const pcm = this.buf;
    this.buf = new Float32Array(n);
    this.pos = 0;
    this.port.postMessage({ pcm, levelDb, t: this.t }, [pcm.buffer]);
  }
}

registerProcessor("voipc-capture", CaptureProcessor);
