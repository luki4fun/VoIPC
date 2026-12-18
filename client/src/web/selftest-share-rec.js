// The share bench's audio recorder (selftest-share-bench.ts, test builds only): copies what
// reaches its input, in stereo, to the main thread in 1 s chunks, with the render frame each
// chunk starts at and, per render quantum, the frame and the wall clock it was rendered at, so
// the driver can put every sample on the one clock both browsers share. It outputs silence.
// Nothing in the app loads this module: only selftest-share-bench.ts does, in a VOIPC_SELFTEST
// bundle with ?sharebench=1.

class ShareBenchRec extends AudioWorkletProcessor {
  constructor() {
    super();
    this.on = true;
    this.left = new Float32Array(sampleRate);
    this.right = new Float32Array(sampleRate);
    this.pos = 0;
    this.frame0 = 0;
    /** [frame, wall ms] per render quantum, flat. */
    this.walls = [];
    this.port.onmessage = (e) => {
      if (e.data === "stop" && this.on) {
        this.flush(true);
        this.on = false;
      }
    };
  }

  process(inputs) {
    if (!this.on) return false;
    const input = inputs[0] ?? [];
    const n = 128;
    if (this.pos === 0) this.frame0 = currentFrame;
    this.walls.push(currentFrame, Date.now());
    const l = input[0];
    const r = input[1] ?? input[0];
    if (l) this.left.set(l.subarray(0, n), this.pos);
    else this.left.fill(0, this.pos, this.pos + n);
    if (r) this.right.set(r.subarray(0, n), this.pos);
    else this.right.fill(0, this.pos, this.pos + n);
    this.pos += n;
    if (this.pos + n > this.left.length) this.flush(false);
    return true;
  }

  flush(done) {
    const left = this.left.slice(0, this.pos);
    const right = this.right.slice(0, this.pos);
    const walls = new Float64Array(this.walls);
    this.port.postMessage(
      { type: "share-bench-rec", frame: this.frame0, sampleRate, left, right, walls, done },
      [left.buffer, right.buffer, walls.buffer],
    );
    this.pos = 0;
    this.walls = [];
  }
}

registerProcessor("share-bench-rec", ShareBenchRec);
