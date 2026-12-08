// The browser sender's half of the size side-channel check (1.15.0, from FA-3's
// fa3_webcodecs_probe.mjs): encodes 6 s of speech-like phrases WITH pauses through
// WebCodecs with the app's voice settings (audio.ts ensureEncoder) and prints the
// packet lengths, which must all be equal; and whether this browser's WebTransport
// datagram stream has outgoingMaxAge (the app leaves it at the browser's default:
// transport.ts MEDIA_MAX_AGE_MS says why). packetlossperc defaults to the app's (5).
//   node tools/voice-bench/webcodecs_cbr_probe.mjs [chromium binary] [packetlossperc]
import http from "node:http";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";

const chrome = process.argv[2] || "chromium";
const plp = Number(process.argv[3] || 5);
const page = `<!doctype html><title>probe</title><script>const PLP = ${plp};
function signal(seconds) {
  const fs = 48000, n = seconds * fs, x = new Float32Array(n);
  let seed = 7; const rnd = () => (seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296;
  let t = 0.3 * fs;
  while (t < n) {                       // phrases of syllables, pauses between
    const phraseEnd = Math.min(n, t + (1.2 + rnd() * 1.5) * fs);
    while (t < phraseEnd) {
      const len = Math.floor((0.08 + rnd() * 0.18) * fs), f0 = 100 + rnd() * 120, voiced = rnd() > 0.25;
      for (let i = 0; i < len && t + i < n; i++) {
        const env = Math.sin(Math.PI * i / len) ** 2 * 0.2;
        let s = 0;
        if (voiced) for (let h = 1; h <= 12; h++) s += Math.sin(2 * Math.PI * f0 * h * i / fs) / h;
        else s = rnd() * 2 - 1;
        x[t + i] += env * s;
      }
      t += len + Math.floor(rnd() * 0.05 * fs);
    }
    t += Math.floor((0.5 + rnd() * 0.8) * fs);
  }
  return x;
}
async function run(label, extra, opusExtra) {
  const config = { codec: "opus", sampleRate: 48000, numberOfChannels: 1, bitrate: 48000, ...extra,
    opus: { application: "voip", frameDuration: 20000, useinbandfec: true, packetlossperc: PLP, usedtx: false, ...opusExtra } };
  let support;
  try { support = await AudioEncoder.isConfigSupported(config); } catch (e) { return { label, error: String(e) }; }
  if (!support.supported) return { label, supported: false };
  const sizes = [], tocs = {};
  const enc = new AudioEncoder({ output: (c) => { const b = new Uint8Array(c.byteLength); c.copyTo(b); sizes.push(b.length); tocs[b[0] >> 3] = (tocs[b[0] >> 3] || 0) + 1; }, error: (e) => { sizes.push(-1); } });
  enc.configure(config);
  const x = signal(6), frames = Math.floor(x.length / 960);
  for (let k = 0; k < frames; k++) {
    const d = new AudioData({ format: "f32", sampleRate: 48000, numberOfFrames: 960, numberOfChannels: 1, timestamp: k * 20000, data: x.subarray(k * 960, (k + 1) * 960) });
    enc.encode(d); d.close();
  }
  await enc.flush(); enc.close();
  const mean = sizes.reduce((a, b) => a + b, 0) / sizes.length;
  const sd = Math.sqrt(sizes.reduce((a, b) => a + (b - mean) ** 2, 0) / sizes.length);
  return { label, supported: true, echoed: support.config, frames_in: frames, packets_out: sizes.length,
    min: Math.min(...sizes), max: Math.max(...sizes), mean: +mean.toFixed(1), sd: +sd.toFixed(1),
    distinct: new Set(sizes).size, toc_config_counts: tocs };
}
window.probe = async () => JSON.stringify({ ua: navigator.userAgent,
  outgoingMaxAge: typeof WebTransportDatagramDuplexStream !== "undefined" && "outgoingMaxAge" in WebTransportDatagramDuplexStream.prototype,
  runs: [
  await run("app before 1.15 (variable)", {}, {}),
  await run("app 1.15 (bitrateMode constant)", { bitrateMode: "constant" }, {}),
]});
</script>`;
const server = http.createServer((_, res) => { res.setHeader("content-type", "text/html"); res.end(page); });
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const url = `http://127.0.0.1:${server.address().port}/`;
const dir = mkdtempSync(join(process.env.TMPDIR || "/tmp", "cbr-probe-"));
const proc = spawn(chrome, ["--headless=new", "--no-sandbox", "--disable-gpu", `--user-data-dir=${dir}`, "--remote-debugging-port=0", "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
const ws = await new Promise((resolve, reject) => {
  let buf = "";
  proc.stderr.on("data", (d) => { buf += d; const m = buf.match(/DevTools listening on (ws:\/\/\S+)/); if (m) resolve(m[1]); });
  setTimeout(() => reject(new Error("no DevTools endpoint")), 20000);
});
const sock = new WebSocket(ws);
await new Promise((r) => (sock.onopen = r));
let id = 0; const pending = new Map();
sock.onmessage = (e) => { const m = JSON.parse(e.data); if (m.id && pending.has(m.id)) { pending.get(m.id)(m); pending.delete(m.id); } };
const call = (method, params = {}, sessionId) => new Promise((r) => { const i = ++id; pending.set(i, r); sock.send(JSON.stringify({ id: i, method, params, sessionId })); });
const { result: { targetId } } = await call("Target.createTarget", { url });
const { result: { sessionId } } = await call("Target.attachToTarget", { targetId, flatten: true });
await new Promise((r) => setTimeout(r, 1500));
const out = await call("Runtime.evaluate", { expression: "window.probe()", awaitPromise: true, returnByValue: true }, sessionId);
console.log(out.result?.result?.value ?? JSON.stringify(out));
sock.close(); proc.kill(); server.close();
setTimeout(() => { try { rmSync(dir, { recursive: true, force: true }); } catch {} process.exit(0); }, 500);
