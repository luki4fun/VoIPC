// The share bench's pull (lane_browser.sh): takes what selftest-share-bench.ts left on
// window.__shareBench of one page, over DevTools, into OUT_DIR:
//   info.json                       captures / draws / recorder chunk index / output stamps
//   rec-<node>.f32                  each recorder's stereo samples, interleaved L R float32
//   pics/<side>-<k>-n<number>.png   the picture run's frames
//   node pull.mjs CDP_PORT OUT_DIR
import { mkdirSync, writeFileSync, appendFileSync, rmSync } from "node:fs";
import { join } from "node:path";

const [port, out] = process.argv.slice(2);
mkdirSync(out, { recursive: true });
const tab = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === "page");
const ws = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((r, j) => {
  ws.onopen = r;
  ws.onerror = j;
});
let id = 0;
const waiting = new Map();
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  if (d.id && waiting.has(d.id)) {
    waiting.get(d.id)(d);
    waiting.delete(d.id);
  }
};
const evaluate = (expression) =>
  new Promise((resolve, reject) => {
    const i = ++id;
    waiting.set(i, (d) => {
      if (d.error || d.result?.exceptionDetails) reject(new Error(JSON.stringify(d.error ?? d.result.exceptionDetails)));
      else resolve(d.result.result.value);
    });
    ws.send(JSON.stringify({ id: i, method: "Runtime.evaluate", params: { expression, returnByValue: true, awaitPromise: true } }));
  });

const ready = await evaluate("!!(window.__shareBench && window.__shareBench.ready)");
if (!ready) console.error("pull: the page's share bench is not ready (pulled anyway)");
const info = await evaluate("window.__shareBench ? window.__shareBench.info() : null");
if (!info) {
  console.error("pull: no window.__shareBench");
  process.exit(1);
}
writeFileSync(join(out, "info.json"), JSON.stringify(info));
const files = new Set();
for (let i = 0; i < info.rec.length; i++) {
  const l = Buffer.from(await evaluate(`window.__shareBench.recLeft(${i})`), "base64");
  const r = Buffer.from(await evaluate(`window.__shareBench.recRight(${i})`), "base64");
  const L = new Float32Array(l.buffer, l.byteOffset, l.byteLength / 4);
  const R = new Float32Array(r.buffer, r.byteOffset, r.byteLength / 4);
  const inter = new Float32Array(L.length * 2);
  for (let k = 0; k < L.length; k++) {
    inter[2 * k] = L[k];
    inter[2 * k + 1] = R[k];
  }
  const f = join(out, `rec-${info.rec[i].node}.f32`);
  if (!files.has(f)) {
    rmSync(f, { force: true });
    files.add(f);
  }
  appendFileSync(f, Buffer.from(inter.buffer));
}
if (info.pics.length > 0) mkdirSync(join(out, "pics"), { recursive: true });
for (let i = 0; i < info.pics.length; i++) {
  const p = info.pics[i];
  const b64 = await evaluate(`window.__shareBench.pic(${i})`);
  if (b64) writeFileSync(join(out, "pics", `${p.side}-${String(i).padStart(3, "0")}-n${p.n}.png`), Buffer.from(b64, "base64"));
}
console.log(`pull ${out}: ${info.captures.length} captures, ${info.draws.length} draws, ${info.rec.length} audio chunks, ${info.pics.length} pictures`);
ws.close();
process.exit(0);
