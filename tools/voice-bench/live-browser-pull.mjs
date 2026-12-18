// The browser live lane's DevTools pull: window.__voiceBench from one self-test page
// (client/src/web/selftest-bench.ts) into <prefix>.json (its info) and <prefix>.f32 (every
// chunk of float32 samples, in order: the listener's mixer tap or the talker's sent frames).
//
//   node live-browser-pull.mjs <cdp-port> <tap|sent> <prefix>
import { writeFileSync, openSync, writeSync, closeSync } from "node:fs";

const [port, kind, prefix] = process.argv.slice(2);
if (!port || !["tap", "sent"].includes(kind) || !prefix) {
  console.error("usage: live-browser-pull.mjs <cdp-port> <tap|sent> <prefix>");
  process.exit(2);
}
const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
const tab = tabs.find((t) => t.type === "page" && t.url.includes("selftest=1"));
if (!tab) {
  console.error(`no self-test page on ${port}`);
  process.exit(1);
}
const ws = new WebSocket(tab.webSocketDebuggerUrl);
await new Promise((ok, fail) => {
  ws.onopen = ok;
  ws.onerror = fail;
});
let next = 0;
const waiting = new Map();
ws.onmessage = (m) => {
  const d = JSON.parse(m.data);
  const w = waiting.get(d.id);
  if (!w) return;
  waiting.delete(d.id);
  if (d.error || d.result?.exceptionDetails) w.fail(new Error(JSON.stringify(d.error ?? d.result.exceptionDetails)));
  else w.ok(d.result.result.value);
};
const evaluate = (expression) =>
  new Promise((ok, fail) => {
    const id = ++next;
    waiting.set(id, { ok, fail });
    ws.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, returnByValue: true } }));
  });

const info = await evaluate("window.__voiceBench ? { ready: window.__voiceBench.ready, ...window.__voiceBench.info() } : null");
if (!info) {
  console.error("the page has no window.__voiceBench (not a bench=1 self-test?)");
  process.exit(1);
}
const count = kind === "tap" ? info.tap.length : info.sent_blocks;
const fd = openSync(`${prefix}.f32`, "w");
let samples = 0;
for (let i = 0; i < count; i++) {
  const b64 = await evaluate(`window.__voiceBench.${kind === "tap" ? "tapPcm" : "sentPcm"}(${i})`);
  const buf = Buffer.from(b64, "base64");
  writeSync(fd, buf);
  samples += buf.length / 4;
}
closeSync(fd);
writeFileSync(`${prefix}.json`, JSON.stringify(info));
console.log(`pulled ${kind}: ${count} chunks, ${samples} samples, ready=${info.ready}`);
ws.close();
process.exit(0);
