// Dive 6, the browser's microphone (audio.ts), with the browser's device open stood in for,
// and the voice seat rule (types.ts):
//
//   F7   the relay carrying the call could move the open microphone into another of its rooms
//        unasked;
//   F9   after a device loss, a push-to-talk release and press while the retry was opening
//        the microphone left one capture open that nothing could close;
//   F8   the chosen microphone gone, the retry opened the system's default within a second
//        and said nothing;
//   F10  "Leave voice" closed the microphone only when the relay answered.
//
// audio.ts uses TypeScript that Node's type stripping does not run (parameter properties), so
// this file loads it through `stripTypeScriptTypes` in transform mode, and wasm.ts as a
// stand-in (the end-of-talk packet is all a stop asks of it).

import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { registerHooks, stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

await import("../../lib/stores/node-stores.mjs");
registerHooks({
  load(url, context, next) {
    if (url.endsWith("/web/backend/wasm.ts")) {
      return { format: "module", source: "export const wasm = () => ({ buildEotPacket: () => new Uint8Array(1) });", shortCircuit: true };
    }
    // Transform, not strip: these hold parameter properties (Capture's constructor)
    if (/\/web\/backend\/(audio|capture)\.ts$/.test(url)) {
      const source = stripTypeScriptTypes(readFileSync(fileURLToPath(url), "utf8"), { mode: "transform" });
      return { format: "module", source, shortCircuit: true };
    }
    return next(url, context);
  },
});
const { AudioEngine } = await import("./audio.ts");
const { seatNeedsAsk } = await import("./types.ts");
const { subscribe } = await import("./events.ts");
const { readFileSync: read } = await import("node:fs");

(globalThis as any).AudioEncoder ??= class {};

interface Open {
  /** The device id asked for; undefined is "whatever the system's default is". */
  device: string | undefined;
  cap: { closed: boolean; close(): void; onended: (() => void) | null };
  land(): void;
  fail(e?: Error): void;
}

/** An engine in a voice room, with `devices` listed, and every device open held until landed. */
function inRoom(devices: { label: string; deviceId: string }[], chosen: string | null = null) {
  const list = { now: devices };
  Object.defineProperty(navigator, "mediaDevices", {
    value: { enumerateDevices: async () => list.now.map((d) => ({ ...d, kind: "audioinput" })) },
    configurable: true,
  });
  const e = new AudioEngine() as any;
  e.ctx = { channelId: 5, sessionId: 1, nextVoiceSequence: () => 0, sendDatagram: () => {}, emit: () => {} };
  e.audioContext = {};
  e.ensureGraph = async () => e.audioContext;
  e.inputDevice = chosen;
  const opens: Open[] = [];
  e.openDevice = (_ac: unknown, device: string | undefined) =>
    new Promise((resolve, reject) => {
      const cap = { closed: false, onended: null, close() { this.closed = true; }, latencyS: () => null };
      const busy = new DOMException("Could not start audio source", "NotReadableError");
      opens.push({ device, cap, land: () => resolve(cap), fail: (e = busy) => reject(e) });
    });
  return { e, opens, list };
}

const flush = async () => {
  for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r));
};

/** What the engine said, by event. */
function told() {
  const said: { name: string; payload: any }[] = [];
  const off = [
    subscribe("audio-device-error", (p) => said.push({ name: "error", payload: p })),
    subscribe("audio-device-restored", (p) => said.push({ name: "restored", payload: p })),
  ];
  // Each names its device: a toast nobody can take back would stand for good (WEB-4)
  const stop = () => {
    for (const f of off) f();
    for (const s of said) assert.ok(["mic", "speaker"].includes(s.payload?.device), JSON.stringify(s));
  };
  return { said, stop };
}

async function start(e: any, opens: Open[]): Promise<void> {
  const p = e.startTransmit();
  await flush();
  opens.at(-1)!.land();
  await p;
}

test("F9: a release and a press while the retry opens the device leave no capture open", async () => {
  const { e, opens } = inRoom([{ label: "Mic", deviceId: "m" }]);
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await start(e, opens);
    // The device goes away; the retry comes a second later and its open is slow
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    assert.equal(opens.length, 2, "the retry is opening the device");
    // The key goes up, and down again: a second open, which lands first
    await e.stopTransmit();
    await start(e, opens);
    // The retry's open lands now
    opens[1].land();
    await flush();
    // The key goes up for good: push-to-talk keeps the one microphone the engine holds open
    // for the next press (1.15), and nothing else
    await e.stopTransmit();
    assert.deepEqual(
      opens.map((o) => o.cap.closed),
      [true, true, false],
      "a microphone is still open with the key up and nothing left to close it",
    );
    assert.equal(e.capture, opens[2].cap, "the one left open is the engine's own");
    await e.closeForLeave();
    assert.ok(opens.every((o) => o.cap.closed), "leaving closes it");
  } finally {
    mock.timers.reset();
  }
});

test("F8: the chosen microphone gone, the retry opens no other, says so, and takes it back", async () => {
  const headset = { label: "Headset", deviceId: "hs" };
  const builtIn = { label: "Built-in", deviceId: "bi" };
  const { e, opens, list } = inRoom([headset, builtIn], "Headset");
  const { said, stop } = told();
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await start(e, opens);
    assert.equal(opens[0].device, "hs");
    // Unplugged
    list.now = [builtIn];
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    mock.timers.tick(1000);
    await flush();
    assert.deepEqual(opens.map((o) => o.device), ["hs"], "the retry opened another microphone than the one chosen");
    assert.ok(
      said.some((s) => s.name === "error" && /Headset/.test(s.payload.error) && s.payload.retrying),
      `the user is told the chosen one is gone: ${JSON.stringify(said)}`,
    );
    // Plugged back in: the retry takes it, and says so
    list.now = [headset, builtIn];
    mock.timers.tick(1000);
    await flush();
    assert.deepEqual(opens.map((o) => o.device), ["hs", "hs"]);
    opens[1].land();
    await flush();
    assert.equal(e.capture, opens[1].cap);
    assert.ok(said.some((s) => s.name === "restored"));
    await e.stopTransmit();
  } finally {
    mock.timers.reset();
    stop();
  }
});

test("F8: while the chosen one is gone, another chosen in Settings opens at once, in the retry's place", async () => {
  const builtIn = { label: "Built-in", deviceId: "bi" };
  const { e, opens, list } = inRoom([{ label: "Headset", deviceId: "hs" }, builtIn], "Headset");
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await start(e, opens);
    list.now = [builtIn];
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    const pick = e.setInputDevice("Built-in");
    await flush();
    assert.deepEqual(opens.map((o) => o.device), ["hs", "bi"]);
    opens[1].land();
    await pick;
    mock.timers.tick(1000);
    await flush();
    assert.equal(opens.length, 2, "and the retry is over");
    await e.stopTransmit();
    assert.ok(opens[0].cap.closed);
    assert.equal(e.capture, opens[1].cap, "push-to-talk keeps the new one open between presses");
    await e.closeForLeave();
    assert.ok(opens.every((o) => o.cap.closed));
  } finally {
    mock.timers.reset();
  }
});

// Review of 1.18.0-rc.3: the retry opened on a graph whose worklets had not loaded. Every try
// failed after its microphone was open, and none was closed.
test("a retry after an audio graph that did not load makes the graph again first", async () => {
  const { e, opens } = inRoom([{ label: "Mic", deviceId: "m" }]);
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    e.voiceMode = "vad";
    await start(e, opens);
    let loads = false;
    e.ensureGraph = async () => {
      if (!loads) throw new Error("the worklet did not load");
      return e.audioContext;
    };
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    assert.equal(opens.length, 1, "no microphone without a graph to take it");
    loads = true;
    mock.timers.tick(1000);
    await flush();
    assert.equal(opens.length, 2);
    await e.stopTransmit();
    opens[1].land();
    await flush();
  } finally {
    mock.timers.reset();
  }
});

test("a microphone whose capture cannot be built is closed again", async () => {
  const { Capture } = await import("./capture.ts");
  const track = { stopped: false, stop() { this.stopped = true; } };
  const stream = { getTracks: () => [track], getAudioTracks: () => [track] };
  Object.defineProperty(navigator, "mediaDevices", { value: { getUserMedia: async () => stream }, configurable: true });
  const was = (globalThis as any).AudioWorkletNode;
  (globalThis as any).AudioWorkletNode = class {
    constructor() {
      throw new Error("no processor of that name");
    }
  };
  try {
    const ac = { createMediaStreamSource: () => ({}), createGain: () => ({ gain: {} }) };
    await assert.rejects(Capture.open(ac as any, undefined, false, 1, () => {}), /no processor/);
    assert.ok(track.stopped);
  } finally {
    (globalThis as any).AudioWorkletNode = was;
  }
});

// Review of 1.18.0-rc.2: the open that failed was never tried again, and as nothing was captured
// from then on, no later pick opened anything either. The page went on showing us live.
test("a microphone switch that fails is said and tried again, and another pick opens at once", async () => {
  const { e, opens } = inRoom([{ label: "Headset", deviceId: "hs" }, { label: "Built-in", deviceId: "bi" }], "Built-in");
  e.voiceMode = "vad";
  const { said, stop } = told();
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await start(e, opens);
    const pick = e.setInputDevice("Headset");
    await flush();
    opens[1].fail();
    await pick;
    assert.deepEqual(said.map((s) => [s.name, s.payload?.retrying]), [["error", true]]);
    mock.timers.tick(1000);
    await flush();
    assert.deepEqual(opens.map((o) => o.device), ["bi", "hs", "hs"], "tried again a second later");
    opens[2].fail();
    await flush();
    // Back to the one that worked: now, not at the next try
    const back = e.setInputDevice("Built-in");
    await flush();
    assert.deepEqual(opens.map((o) => o.device), ["bi", "hs", "hs", "bi"]);
    opens[3].land();
    await back;
    assert.equal(e.capture, opens[3].cap);
    mock.timers.tick(5000);
    await flush();
    assert.equal(opens.length, 4, "nothing is tried any more");
    e.voiceMode = "ptt";
    await e.closeForLeave();
    assert.ok(opens.slice(3).every((o) => o.cap.closed));
  } finally {
    mock.timers.reset();
    stop();
  }
});

test("a second pick while the first is still opening is the one that is used", async () => {
  const { e, opens } = inRoom([
    { label: "Built-in", deviceId: "bi" },
    { label: "Slow", deviceId: "s" },
    { label: "Headset", deviceId: "hs" },
  ]);
  e.voiceMode = "always_on";
  await start(e, opens);
  const slow = e.setInputDevice("Slow");
  await flush();
  const headset = e.setInputDevice("Headset");
  await flush();
  assert.deepEqual(opens.map((o) => o.device), [undefined, "s", "hs"]);
  opens[2].land();
  await headset;
  opens[1].land();
  await slow;
  assert.equal(e.capture, opens[2].cap, "Settings shows the headset, and it is what we are heard through");
  assert.deepEqual(opens.map((o) => o.cap.closed), [true, true, false]);
  // The same while the call's first open is on its way
  await e.closeForLeave();
  e.onChannelChanged("off");
  const first = e.startTransmit();
  await flush();
  const pick = e.setInputDevice("Built-in");
  await flush();
  opens[4].land();
  await pick;
  opens[3].land();
  await first;
  assert.deepEqual(opens.map((o) => o.device).slice(3), ["hs", "bi"]);
  assert.equal(e.capture, opens[4].cap);
  assert.ok(opens[3].cap.closed);
  await e.closeForLeave();
});

test("push-to-talk pressed while the microphone is opening again is heard once it is there", async () => {
  const { e, opens } = inRoom([{ label: "Built-in", deviceId: "bi" }, { label: "Headset", deviceId: "hs" }], "Built-in");
  e.audioContext.currentTime = 10;
  await start(e, opens);
  await e.stopTransmit(); // between presses: the microphone stays open
  const pick = e.setInputDevice("Headset");
  await flush();
  await e.startTransmit();
  assert.ok(e.pttHeld, "the press counts, though nothing is captured yet");
  opens[1].land();
  await pick;
  const pcm = new Float32Array(960).fill(0.5);
  assert.ok(!e.pttGate(pcm.slice(), 9.99), "nothing from before the press");
  assert.ok(e.pttGate(pcm, 10.1), "what comes after it goes out");
  await e.closeForLeave();
});

test("F8: at a start, a chosen microphone that is not there gives way to the default, and is said", async () => {
  const { e, opens } = inRoom([{ label: "Built-in", deviceId: "bi" }], "Headset");
  const { said, stop } = told();
  try {
    await start(e, opens);
    assert.deepEqual(opens.map((o) => o.device), [undefined], "the default, as the user is starting to talk");
    assert.ok(
      said.some((s) => s.name === "error" && /Headset/.test(s.payload.error) && /default/.test(s.payload.error)),
      `the switch is said: ${JSON.stringify(said)}`,
    );
    await e.stopTransmit();
  } finally {
    stop();
  }
});

test("F8, review R3: each new call says again that the chosen microphone is missing", async () => {
  const { e, opens } = inRoom([{ label: "Built-in", deviceId: "bi" }], "Headset");
  const { said, stop } = told();
  try {
    await start(e, opens);
    await e.stopTransmit();
    // The call ends and another begins
    const ctx = e.ctx;
    e.detach();
    e.attach(ctx);
    await start(e, opens);
    await e.stopTransmit();
    const notices = said.filter((s) => s.name === "error" && /Headset/.test(s.payload.error));
    assert.equal(notices.length, 2, `said once a call: ${JSON.stringify(said)}`);
  } finally {
    // attach starts the engine's timers: let them go
    e.detach();
    stop();
  }
});

test("F8: labels the browser hides until a grant do not make the chosen microphone gone", async () => {
  // Firefox without a kept grant lists devices with no labels until something asks for one
  const { e, opens } = inRoom([], "Headset");
  let granted = false;
  const devices = [{ label: "Headset", deviceId: "hs" }, { label: "Built-in", deviceId: "bi" }];
  Object.defineProperty(navigator, "mediaDevices", {
    value: {
      enumerateDevices: async () => devices.map((d) => ({ ...d, label: granted ? d.label : "", kind: "audioinput" })),
      getUserMedia: async () => {
        granted = true;
        return { getTracks: () => [{ stop() {} }] };
      },
    },
    configurable: true,
  });
  const { said, stop } = told();
  try {
    await start(e, opens);
    assert.deepEqual(opens.map((o) => o.device), ["hs"], "the chosen one, which is there");
    assert.deepEqual(said, [], "and nothing said about it being gone");
    await e.stopTransmit();
  } finally {
    stop();
  }
});

test("F8, the control: with the default chosen, a loss reopens the default, as it always did", async () => {
  const { e, opens } = inRoom([{ label: "Built-in", deviceId: "bi" }]);
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    await start(e, opens);
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    assert.deepEqual(opens.map((o) => o.device), [undefined, undefined]);
    opens[1].land();
    await flush();
    assert.equal(e.capture, opens[1].cap);
    await e.stopTransmit();
  } finally {
    mock.timers.reset();
  }
});

test("F10: leaving closes the microphone at once, and nothing opens it before the answer", async () => {
  const { e, opens } = inRoom([{ label: "Mic", deviceId: "m" }]);
  await start(e, opens);
  await e.closeForLeave();
  assert.equal(opens[0].cap.closed, true, "closed before any answer from the relay");
  await assert.rejects(e.startTransmit(), "a press or voice activation before the answer");
  assert.equal(opens.length, 1, "and opened nothing");
  // The relay's answer: the lobby (detach), or a seat somewhere new (onChannelChanged)
  e.onChannelChanged("off");
  await start(e, opens);
  assert.equal(opens.length, 2, "a new seat opens it again");
  await e.closeForLeave();
  e.detach();
  e.ctx = { channelId: 6, sessionId: 1, nextVoiceSequence: () => 0, sendDatagram: () => {}, emit: () => {} };
  await start(e, opens);
  assert.equal(opens.length, 3, "and so does the next call");
  await e.stopTransmit();
});

test("F7: a move to another room needs an ask on the connection carrying the call too", () => {
  // [channel the relay seats us in, this connection holds voice, the room it stands in]
  assert.equal(seatNeedsAsk(2, true, 1), true, "the relay moves the call to a room nobody asked for");
  assert.equal(seatNeedsAsk(2, false, 0), true, "a seat on a connection in no call (0.10.0)");
  assert.equal(seatNeedsAsk(1, true, 1), false, "a list for the room the call stands in");
  assert.equal(seatNeedsAsk(0, true, 1), false, "the lobby: a kick, or the answer to a leave");
  assert.equal(seatNeedsAsk(0, false, 0), false);
});

// 1.18.0-rc.2 (ivy, 2026-12-22): a second click on the room's row sent its join again. The relay
// took it as a leave and a join, which exited our seat in the room's keys: no voice, camera or
// share to or from us for the rest of the call, and nothing on screen said so.
test("a join of the room the call stands in moves nobody and is not sent", async () => {
  const { joinMovesNobody } = await import("./types.ts");
  assert.equal(joinMovesNobody(7, true, 7), true);
  assert.equal(joinMovesNobody(8, true, 7), false, "another room");
  assert.equal(joinMovesNobody(0, true, 0), false, "the lobby is the leave");
  assert.equal(joinMovesNobody(7, false, 7), false, "the way back to a call held elsewhere");
  const commands = read(new URL("./commands/channels.ts", import.meta.url), "utf8");
  assert.match(commands, /join_channel: async[^]*?if \(standsIn\(s, channel\)\) return;[^]*?s\.sendControl\(\{ JoinChannel:/, "asked before anything is sent or ended");
  const call = read(new URL("./call.ts", import.meta.url), "utf8");
  assert.match(call, /return joinMovesNobody\(channelId, voiceOwner === s, s\.channelId\);/);
});

test("F10 and F7: the browser closes the microphone at a leave, and at a move it refused", () => {
  const commands = read(new URL("./commands/channels.ts", import.meta.url), "utf8");
  assert.match(commands, /join_channel: async[^]*?if \(channel !== 0\) s\.askVoice\(\);[^]*?else if \(voiceSession\(\) === s\) await audio\.closeForLeave\(\);/);
  const roster = read(new URL("./roster.ts", import.meta.url), "utf8");
  assert.match(roster, /if \(seatNeedsAsk\(channelId, voiceOwner === this\.s, this\.s\.channelId\) && !this\.s\.takeVoiceAsk\(\)\) \{\n.*\n\s*if \(voiceOwner === this\.s\) void audio\.closeForLeave\(\);/);
});

test("a refused start says the same words as its event, which the page's rules know", async () => {
  const { e, opens } = inRoom([]);
  const heard = told();
  const p = e.startTransmit();
  await flush();
  opens[0].fail(new DOMException("Permission denied", "NotAllowedError"));
  await assert.rejects(p, { message: "Microphone access denied" });
  heard.stop();
  assert.equal(heard.said[0].payload.error, "Microphone access denied");
});

test("the permission taken back in a call: the retry stops and says so, instead of asking for ever", async () => {
  const { e, opens } = inRoom([]);
  mock.timers.enable({ apis: ["setTimeout"] });
  const heard = told();
  try {
    await start(e, opens);
    opens[0].cap.onended!();
    mock.timers.tick(1000);
    await flush();
    opens[1].fail(new DOMException("Permission denied", "NotAllowedError"));
    await flush();
    mock.timers.tick(60_000);
    await flush();
  } finally {
    mock.timers.reset();
    heard.stop();
  }
  assert.equal(opens.length, 2, "nothing asks again by itself");
  assert.deepEqual(heard.said.at(-1)!.payload, { device: "mic", error: "Microphone access denied", retrying: false });
  // Allowed again: the next press opens it, it does not find a call "sending" from nothing
  const again = e.startTransmit();
  await flush();
  opens[2].land();
  await again;
  assert.equal(e.capture, opens[2].cap);
});
