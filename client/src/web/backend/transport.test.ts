// How long the link waits for a server gone quiet, on both carriers, and a viewer's link
// to a media edge. A stand-in for each: the browsers themselves run in test-provider.mjs,
// and through an edge in test-web.sh EDGE=1.

import { afterEach, beforeEach, mock, test } from "node:test";
import assert from "node:assert/strict";
import { cannotRun, connect, LINK_BREAK_MS, MEDIA_MAX_AGE_MS, openEdgeView, type EdgeViewCodec, type Transport } from "./transport.ts";
import { CUT_FACTOR, PACE_GATE_MS, PROBE_LOST_MS } from "../../lib/video-pacer.ts";

const USUAL = 150_000;

/** One empty control frame from the server. */
const FRAME = new Uint8Array(4);

class FakeSocket {
  static last: FakeSocket;
  binaryType = "";
  bufferedAmount = 0;
  onopen: (() => void) | null = null;
  onclose: ((ev: { code: number }) => void) | null = null;
  onmessage: ((ev: { data: ArrayBuffer }) => void) | null = null;
  /** What was written, in order. */
  sent: Uint8Array[] = [];
  constructor() {
    FakeSocket.last = this;
    queueMicrotask(() => this.onopen?.());
  }
  send(data: Uint8Array) {
    this.sent.push(data);
  }
  close() {}
}

class FakeWebTransport {
  static last: FakeWebTransport;
  control!: ReadableStreamDefaultController<Uint8Array>;
  ready = Promise.resolve();
  closed = new Promise<void>(() => {});
  datagrams = { readable: new ReadableStream(), writable: new WritableStream() };
  incomingUnidirectionalStreams = new ReadableStream();
  constructor() {
    FakeWebTransport.last = this;
  }
  close() {}
  async createBidirectionalStream() {
    const readable = new ReadableStream<Uint8Array>({ start: (c) => void (this.control = c) });
    return { readable, writable: new WritableStream() };
  }
}

test("WebTransport: a control frame counts until the stream has taken it", async () => {
  let release = () => {};
  const held = new Promise<void>((r) => void (release = r));
  const realWire = FakeWebTransport.prototype.createBidirectionalStream;
  FakeWebTransport.prototype.createBidirectionalStream = async function () {
    const { readable } = await realWire.call(this);
    return { readable, writable: new WritableStream({ write: () => held }) };
  };
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    assert.equal(link.controlBacklog(), 0);
    link.sendControl(new Uint8Array(1));
    assert.equal(link.controlBacklog(), 1);
    release();
    await settle();
    assert.equal(link.controlBacklog(), 0);
  } finally {
    FakeWebTransport.prototype.createBidirectionalStream = realWire;
  }
});

test("WebTransport: a datagram counts as pending until the browser's connection has taken it (P4b)", async () => {
  const held: (() => void)[] = [];
  class HeldTransport extends FakeWebTransport {
    override datagrams = {
      readable: new ReadableStream(),
      writable: new WritableStream<Uint8Array>({ write: () => new Promise<void>((r) => void held.push(r)) }, { highWaterMark: 1 }),
    };
  }
  const { link } = await open({ WebTransport: HeldTransport, search: "", tcp: false });
  assert.equal(link.datagramsPending(), 0);
  for (let i = 0; i < 5; i++) link.sendDatagram(new Uint8Array([0x15, i]));
  assert.equal(link.datagramsPending(), 5, "the congestion window took none of them yet");
  for (let i = 0; i < 5; i++) {
    await settle();
    held.shift()?.();
  }
  for (let i = 0; i < 3; i++) await settle();
  assert.equal(link.datagramsPending(), 0);
});

test("WebTransport: a browser with createWritable() in place of datagrams.writable (Safari's) sends its datagrams; one with neither gets its session closed", async () => {
  const sent: number[] = [];
  class NewerTransport extends FakeWebTransport {
    override datagrams = {
      readable: new ReadableStream(),
      createWritable: () => new WritableStream<Uint8Array>({ write: (d) => void sent.push(d[1]) }),
    } as any;
  }
  const { link } = await open({ WebTransport: NewerTransport, search: "", tcp: false });
  link.sendDatagram(new Uint8Array([0x05, 7]));
  await settle();
  assert.deepEqual(sent, [7]);
  await link.close();
  let closed = 0;
  class NoDatagrams extends FakeWebTransport {
    override datagrams = { readable: new ReadableStream() } as any;
    override close() {
      closed++;
    }
  }
  await assert.rejects(open({ WebTransport: NoDatagrams, search: "", tcp: false }));
  assert.equal(closed, 1, "not left open at the relay with no page behind it");
});

test("the TCP fallback: no datagram is pending there (its sendDatagram drops behind its own backlog)", async () => {
  const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
  link.sendDatagram(new Uint8Array([0x15, 1]));
  assert.equal(link.datagramsPending(), 0);
});

test("the TCP fallback: a control frame's backlog is what voice would not go behind", async () => {
  const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
  FakeSocket.last.bufferedAmount = 64 * 1024;
  assert.equal(link.controlBacklog(), 0, "video and voice share this queue, and it may never be empty");
  FakeSocket.last.bufferedAmount = 64 * 1024 + 1;
  assert.equal(link.controlBacklog(), 1);
});

test("WebTransport: the datagram age limit stays the browser's own, which is tighter than MEDIA_MAX_AGE_MS", async () => {
  // Chromium's datagram stream has outgoingMaxAge; null means its default, max(1.25 x min RTT,
  // 4 ms). Setting MEDIA_MAX_AGE_MS there would hold voice longer on any link under 160 ms RTT.
  class AgingTransport extends FakeWebTransport {
    override datagrams = {
      readable: new ReadableStream(),
      writable: new WritableStream(),
      outgoingMaxAge: null as number | null,
    };
  }
  const { link } = await open({ WebTransport: AgingTransport, search: "", tcp: false });
  link.sendDatagram(new Uint8Array([0x05, 1]));
  assert.equal((FakeWebTransport.last as AgingTransport).datagrams.outgoingMaxAge, null);
});

test("the TCP fallback: voice is not queued behind a socket that took nothing for MEDIA_MAX_AGE_MS; a ping is", async () => {
  const perf = performance as unknown as { now: () => number };
  const realNow = perf.now;
  let now = 1_000_000;
  perf.now = () => now;
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    const socket = FakeSocket.last;
    const voice = (n: number) => new Uint8Array([0x05, n]);
    const sent = () => socket.sent.map((b) => b[1]);
    link.sendDatagram(voice(1));
    // The link stalls with that packet still in the socket
    socket.bufferedAmount = 151;
    now += 100;
    link.sendDatagram(voice(2));
    socket.bufferedAmount = 302;
    assert.deepEqual(sent(), [1, 2], "a socket stalled this briefly still takes voice");
    now += MEDIA_MAX_AGE_MS;
    link.sendDatagram(voice(3));
    link.sendDatagram(new Uint8Array([0x03, 4]));
    assert.deepEqual(sent(), [1, 2, 4], "voice behind a stalled socket is dropped, a ping is not");
    // It moves again: voice goes
    socket.bufferedAmount = 151;
    now += 20;
    link.sendDatagram(voice(5));
    assert.deepEqual(sent(), [1, 2, 4, 5]);
  } finally {
    perf.now = realNow;
  }
});

/** A frame body of `n` records of 1200 bytes, each filled with `fill`. */
function frameOf(n: number, fill = 0): Uint8Array {
  const record = [1200 >> 8, 1200 & 0xff, ...new Array(1200).fill(fill)];
  return Uint8Array.from(Array.from({ length: n }, () => record).flat());
}

/** WebTransport's video streams, held: what each was written, and its close to answer (the ack). */
function holdStreams() {
  const written: number[][] = [];
  const writes: number[] = [];
  const acks: (() => void)[] = [];
  (FakeWebTransport.prototype as any).createUnidirectionalStream = async function () {
    const frame = written.length;
    written.push([]);
    writes.push(0);
    return new WritableStream<Uint8Array>({
      write: (chunk) => {
        written[frame].push(...chunk);
        writes[frame]++;
      },
      close: () => new Promise<void>((r) => void (acks[frame] = r)),
    });
  };
  return { written, writes, acks, done: () => delete (FakeWebTransport.prototype as any).createUnidirectionalStream };
}

test("WebTransport: while the link shows no queue a delta goes out at once, whole, in one write", async () => {
  const streams = holdStreams();
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    link.uplinkPong(1, 40);
    const big = frameOf(90, 3);
    assert.ok(link.sendVideoFrame(big, false));
    assert.ok(link.sendVideoFrame(frameOf(1, 7), false));
    assert.equal(link.videoQueuedMs(), 0, "nothing waits: unpaced");
    for (let i = 0; i < 5; i++) await settle();
    assert.deepEqual(streams.writes, [1, 1]);
    assert.deepEqual(streams.written[0], [...big]);
    assert.equal(link.videoBacklog(), 2, "in flight until acked");
    streams.acks.forEach((ack) => ack());
    for (let i = 0; i < 5; i++) await settle();
    assert.equal(link.videoBacklog(), 0);
    assert.equal(link.uplinkQueuedAt(), 0);
  } finally {
    streams.done();
  }
});

test("WebTransport: unpaced, a keyframe leaves over two of the link's round trips, the frame behind it after it; voice meanwhile at once; a share's first key at once", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  const streams = holdStreams();
  const voice: number[] = [];
  class VoiceTransport extends FakeWebTransport {
    override datagrams = {
      readable: new ReadableStream(),
      writable: new WritableStream<Uint8Array>({ write: (d) => void voice.push(d[1]) }),
    };
  }
  try {
    const { link } = await open({ WebTransport: VoiceTransport, search: "", tcp: false });
    link.uplinkPong(1, 40); // the keepalive: the link's least, 40 ms
    // The share's first key: no frames to weigh it against, so at once (rc.3), then small frames
    const first = frameOf(90, 1);
    assert.ok(link.sendVideoFrame(first, true));
    for (let i = 0; i < 3; i++) await settle();
    assert.deepEqual([streams.writes[0], streams.written[0].length], [1, first.length], "a share's first key: at once, whole");
    link.uplinkReset(); // the share starts: what was handed before is no rate of this share
    for (const fill of [4, 5, 6]) {
      assert.ok(link.sendVideoFrame(frameOf(2, fill), fill === 4));
      clock += 33;
      for (let i = 0; i < 3; i++) await settle();
    }
    assert.equal(streams.written.length, 4, "the small key and deltas went at once");
    const key = frameOf(90, 3); // 108 KB among 2.4 KB frames: a burst
    assert.ok(link.sendVideoFrame(key, true));
    assert.ok(link.sendVideoFrame(frameOf(2, 9), false));
    for (let i = 0; i < 3; i++) await settle();
    assert.equal(streams.written.length, 5, "the delta waits behind the key");
    assert.ok(streams.written[4].length < key.length / 4, `no burst: ${streams.written[4].length} bytes at once`);
    assert.ok(link.videoQueuedMs() > 0 && link.videoQueuedMs() <= 80, `${link.videoQueuedMs()} ms left of it`);
    let keyDoneAt = -1;
    let sentVoice = 0;
    const keyAt = clock;
    for (let k = 0; k < 20 && streams.written.length < 6; k++) {
      clock += 10;
      link.sendDatagram(new Uint8Array([0x05, k]));
      sentVoice++;
      for (let i = 0; i < 3; i++) await settle();
      assert.equal(voice.length, sentVoice, "voice went at once, never behind the key");
      link.uplinkTick();
      for (let i = 0; i < 3; i++) await settle();
      if (keyDoneAt < 0 && streams.written[4].length === key.length) keyDoneAt = clock - keyAt;
    }
    for (let i = 0; i < 5; i++) await settle();
    assert.deepEqual(streams.written[4], [...key], "the key whole, in order");
    assert.ok(keyDoneAt >= 70 && keyDoneAt <= 80, `over two round trips: done at ${keyDoneAt} ms`);
    assert.deepEqual(streams.written[5], [...frameOf(2, 9)], "then the delta, whole");
    streams.acks.forEach((ack) => ack());
    for (let i = 0; i < 5; i++) await settle();
  } finally {
    streams.done();
    now.mock.restore();
  }
});

test("WebTransport: a camera frame goes whole on a stream of its own under the share's, only while nothing of the share waits, as many on their way as its cap (1.17)", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  const orders: (number | undefined)[] = [];
  const written: number[][] = [];
  const acks: (() => void)[] = [];
  (FakeWebTransport.prototype as any).createUnidirectionalStream = async function (o?: { sendOrder?: number }) {
    const i = written.length;
    orders.push(o?.sendOrder);
    written.push([]);
    return new WritableStream<Uint8Array>({
      write: (chunk) => void written[i].push(...chunk),
      close: () => new Promise<void>((r) => void (acks[i] = r)),
    });
  };
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    link.uplinkPong(1, 40);
    const cam = frameOf(2, 5);
    assert.ok(link.cameraRoom(3), "an idle link has room");
    assert.ok(link.sendCameraFrame(cam));
    for (let i = 0; i < 5; i++) await settle();
    assert.deepEqual(orders, [-1], "under the share's send order (0)");
    assert.deepEqual(written[0], [...cam], "whole");
    assert.ok(link.sendCameraFrame(cam) && link.sendCameraFrame(cam));
    for (let i = 0; i < 5; i++) await settle();
    assert.ok(!link.cameraRoom(3), "three on their way, its cap: the next yields");
    assert.ok(link.cameraRoom(8), "a cap for a longer round trip has room for more (cam-a F1)");
    acks.forEach((ack) => ack());
    for (let i = 0; i < 5; i++) await settle();
    assert.ok(link.cameraRoom(3), "acked: room again");
    // A share's large keyframe is spread over two round trips (since rc.3 only one at least twice the share's recent
    // frames; its first key and small ones go at once): while it waits for the pacer the camera yields
    for (const [fill, key] of [[1, true], [4, false], [6, false]] as const) {
      assert.ok(link.sendVideoFrame(frameOf(2, fill), key));
      clock += 33;
      for (let i = 0; i < 3; i++) await settle();
    }
    assert.equal(written.length, 6, "the share's first key and its small frames went at once");
    assert.ok(link.sendVideoFrame(frameOf(90, 3), true));
    for (let i = 0; i < 3; i++) await settle();
    assert.ok(link.videoQueuedMs() > 0, "a key 45 times the share's frames waits for the pacer");
    assert.ok(!link.cameraRoom(3), "the share's key waits: no camera frame");
    for (let k = 0; k < 20 && link.videoQueuedMs() > 0; k++) {
      clock += 10;
      link.uplinkTick();
      for (let i = 0; i < 3; i++) await settle();
    }
    assert.deepEqual(orders.slice(3), [undefined, undefined, undefined, undefined], "the share's streams at its default order");
    assert.ok(link.cameraRoom(3), "the key is out: room again");
    acks.forEach((ack) => ack());
    for (let i = 0; i < 5; i++) await settle();
  } finally {
    delete (FakeWebTransport.prototype as any).createUnidirectionalStream;
    now.mock.restore();
  }
});

test("WebTransport: a share's stream that only just opens is no queue: the camera yields once the relay grants none or a second frame waits behind it (1.18)", async () => {
  // A camera and a share at one rate drift into step, and then every camera frame meets the share's stream
  // opening (0.3 ms on a good link): five in a second walked the camera down to its pause
  const now = mock.method(performance, "now", () => 10_000);
  const opens: ((stream: WritableStream<Uint8Array>) => void)[] = [];
  (FakeWebTransport.prototype as any).createUnidirectionalStream = () => new Promise((open) => opens.push(open));
  const opened = (i: number) => opens[i](new WritableStream<Uint8Array>({}));
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    link.uplinkPong(1, 40);
    assert.ok(link.sendVideoFrame(frameOf(2, 1), true));
    for (let i = 0; i < 3; i++) await settle();
    assert.equal(opens.length, 1, "the share's stream is asked for, and not open yet");
    assert.ok(link.cameraRoom(3), "it opens: no queue, the camera's frame goes");
    assert.ok(link.sendVideoFrame(frameOf(2, 2), false));
    for (let i = 0; i < 3; i++) await settle();
    assert.ok(!link.cameraRoom(3), "a second frame waits behind it: the camera yields");
    opened(0);
    for (let i = 0; i < 3; i++) await settle();
    opened(1);
    for (let i = 0; i < 5; i++) await settle();
    assert.ok(link.cameraRoom(3), "both open: room again");
  } finally {
    delete (FakeWebTransport.prototype as any).createUnidirectionalStream;
    now.mock.restore();
  }
});

test("the TCP fallback: a camera frame goes a record a message while the socket holds 8 KiB at most; a camera's records coming in are video (1.17)", async () => {
  const video: number[] = [];
  const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true }, (b) => void video.push(b[0]));
  const ws = FakeSocket.last;
  assert.ok(link.cameraRoom(3));
  const before = ws.sent.length;
  assert.ok(link.sendCameraFrame(frameOf(2, 5)));
  assert.deepEqual(ws.sent.slice(before).map((m) => m.length), [1200, 1200], "one message per record");
  ws.bufferedAmount = 8 * 1024 + 1;
  assert.ok(!link.cameraRoom(3), "behind more than 8 KiB the camera yields to voice and the share");
  ws.bufferedAmount = 0;
  for (const type of [0x16, 0x17, 0x13]) ws.onmessage?.({ data: new Uint8Array([type, 0, 0, 0, 1]).buffer });
  assert.deepEqual(video, [0x16, 0x17, 0x13]);
});

test("WebTransport: a camera stream leaves the share KEY_RESERVE of the relay's 21 frame streams, at its encode and at its send (cam-a F5)", async () => {
  const acks: (() => void)[] = [];
  const orders: (number | undefined)[] = [];
  (FakeWebTransport.prototype as any).createUnidirectionalStream = async function (o?: { sendOrder?: number }) {
    const i = orders.length;
    orders.push(o?.sendOrder);
    return new WritableStream<Uint8Array>({ close: () => new Promise<void>((r) => void (acks[i] = r)) });
  };
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    link.uplinkPong(1, 40);
    // Twelve of the share's frames on their way, unacked
    for (let i = 0; i < 12; i++) assert.ok(link.sendVideoFrame(frameOf(1, i), false));
    for (let i = 0; i < 5; i++) await settle();
    // The camera's cap would let eight go; the grant lets it take five: 12 + 5 + 4 = 21
    let sent = 0;
    while (link.cameraRoom(8) && sent < 10) {
      assert.ok(link.sendCameraFrame(frameOf(1, 9)));
      sent++;
    }
    assert.equal(sent, 5, "twelve of the share's, five of the camera's, four left for the share's keyframe");
    assert.ok(!link.sendCameraFrame(frameOf(1, 9)), "a frame out of the encoder past it is not sent either");
    for (let i = 0; i < 5; i++) await settle();
    assert.equal(orders.filter((o) => o === -1).length, 5);
    acks.forEach((ack) => ack());
    for (let i = 0; i < 5; i++) await settle();
    assert.ok(link.cameraRoom(8), "acked: room again");
  } finally {
    delete (FakeWebTransport.prototype as any).createUnidirectionalStream;
  }
});

test("the TCP fallback: a camera keyframe goes into the socket a little at a time behind the share's frames, voice between (cam-a F3)", async () => {
  const now = mock.method(performance, "now", () => 10_000);
  const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
  const ws = FakeSocket.last;
  // A socket that holds what it was given until the link takes it
  const realSend = ws.send.bind(ws);
  ws.send = (data: Uint8Array) => {
    realSend(data);
    ws.bufferedAmount += data.length;
  };
  const kinds = () => ws.sent.map((m) => (m[0] === 0x05 ? "voice" : m[0] === 0x00 ? "control" : `cam${m.length}`));
  const records = () => ws.sent.filter((m) => m.length === 1200).length;
  const key = frameOf(20, 0x17); // 24 KB
  assert.ok(link.cameraRoom(3));
  assert.ok(link.sendCameraFrame(key));
  const first = records();
  assert.ok(ws.bufferedAmount <= 8 * 1024 + 1200, `${ws.bufferedAmount} bytes in the socket, not the whole key`);
  assert.ok(first >= 6 && first < 20, `${first} of its 20 records at once`);
  assert.ok(!link.cameraRoom(3), "one camera frame at a time");
  assert.ok(!link.sendCameraFrame(frameOf(1, 0x16)), "nor a second behind it");
  // Voice goes now, behind what the socket holds of the key and not the rest of it
  link.sendDatagram(new Uint8Array([0x05, 1]));
  assert.equal(kinds().at(-1), "voice");
  // The link takes what the socket held: the next records go on the next look
  for (let n = 0; n < 10 && records() < 20; n++) {
    ws.bufferedAmount = 0;
    link.uplinkTick();
  }
  assert.equal(records(), 20, "the key whole");
  assert.ok(link.cameraRoom(3), "out: room for the next");
  now.mock.restore();
});

test("the TCP fallback: a camera frame waits while a ping still out shows the link queued past its least (rule 6)", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    link.uplinkPong(1, 40); // the keepalive, nothing shared: the link's least, 40 ms
    link.uplinkReset(); // a share starts
    assert.ok(link.cameraRoom(3));
    link.sendProbe(new Uint8Array([0x03, 7]), 7);
    clock += 40 + 50;
    assert.ok(link.cameraRoom(3), "50 ms past the least: no queue yet");
    clock += 20;
    assert.ok(!link.cameraRoom(3), "the ping waits behind a queue: the camera yields");
    link.uplinkPong(7, 110);
    assert.ok(link.cameraRoom(3), "answered: room again");
  } finally {
    now.mock.restore();
  }
});

test("the TCP fallback: a camera alone is timed as a share is, and its keepalives behind it are no least of the link", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    link.uplinkPong(1, 40); // the keepalive, nothing sent: the link's least, 40 ms
    assert.equal(link.uplinkTick(), false, "no video, no ping");
    clock += 5_000;
    assert.ok(link.sendCameraFrame(frameOf(2, 5)));
    assert.equal(link.uplinkTick(), true, "a ping is due");
    link.sendProbe(new Uint8Array([0x03, 7]), 7);
    clock += 40 + 110;
    assert.ok(!link.cameraRoom(3), "it waits behind the camera's bytes: the camera yields to voice");
    link.uplinkPong(7, 150);
    assert.ok(link.cameraRoom(3), "answered: room again");
    // A keepalive that waited behind the camera's frames says nothing of the link's least
    link.uplinkPong(2, 20);
    assert.equal(link.uplinkLeast(), 40);
    clock += 1_000;
    assert.equal(link.uplinkTick(), false, "the camera went quiet: no ping");
  } finally {
    now.mock.restore();
  }
});

test("WebTransport: frames acked late one after another pace what follows; a big frame then goes in slices, in order, whole", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  const streams = holdStreams();
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    link.uplinkPong(1, 40); // the keepalive, nothing shared yet: the link's least
    // Frames of 12 KB at 30 fps into a link 40 ms away that carries 2.4 Mbit/s: each acked a
    // round trip after the link is done with it and every frame before it, 40 ms each. A queue
    // grows: each ack later than the one before (one that is late by the same each time is a
    // longer path, no queue of ours)
    let linkFree = clock;
    const due: number[] = [];
    let acked = 0;
    for (let i = 0; i < 40 && link.uplinkQueuedAt() === 0; i++) {
      assert.ok(link.sendVideoFrame(frameOf(10, i), i === 0));
      for (let k = 0; k < 3; k++) await settle();
      linkFree = Math.max(linkFree, clock) + 40;
      due.push(linkFree + 40);
      clock += 33;
      while (acked < due.length && due[acked] <= clock) {
        streams.acks[acked++]();
        for (let k = 0; k < 3; k++) await settle();
      }
    }
    assert.ok(link.uplinkQueuedAt() > 0, "the queue was found");
    const [[, delivered, paced]] = link.uplinkFinds();
    assert.ok(delivered > 2_000_000 && delivered < 4_000_000, `delivered ${delivered} bps`);
    assert.ok(Math.abs(paced - delivered * 0.85) < 2, "paced at 0.85 of it once drained");
    // Paced now: a 108 KB frame waits for the pacer and goes in more than one write
    const first = streams.written.length;
    const big = frameOf(90, 5);
    assert.ok(link.sendVideoFrame(big, true));
    assert.ok(link.sendVideoFrame(frameOf(2, 9), false));
    assert.ok(link.videoQueuedMs() > 100, `${link.videoQueuedMs()} ms wait`);
    for (let k = 0; k < 400 && link.videoQueuedMs() > 0; k++) {
      clock += 10;
      link.uplinkTick();
      await settle();
    }
    for (let k = 0; k < 5; k++) await settle();
    assert.equal(link.videoQueuedMs(), 0);
    assert.deepEqual(streams.written[first], [...big], "whole, in order");
    assert.deepEqual(streams.written[first + 1], [...frameOf(2, 9)]);
    assert.ok(streams.writes[first] >= 2, `in ${streams.writes[first]} slices`);
    streams.acks.forEach((ack) => ack());
    for (let k = 0; k < 5; k++) await settle();
  } finally {
    streams.done();
    now.mock.restore();
  }
});

/** Real time passing (setTimeout is mocked here; the pace clock runs on setInterval). */
const elapse = (ms: number) =>
  new Promise<void>((r) => {
    const t = setInterval(() => {
      clearInterval(t);
      r();
    }, ms);
  });

test("WebTransport: after a break in the link a frame past the relay's stream grant waits for it, in frame order; at a share's start and on a full link it is lost (P4c)", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  const streams = holdStreams();
  const opens = (FakeWebTransport.prototype as any).createUnidirectionalStream;
  // The relay's grant of streams (24 uni, three of them HTTP/3's): Chromium refuses one past
  // it at once, as here, instead of waiting for it
  let grant = 2;
  let refused = 0;
  (FakeWebTransport.prototype as any).createUnidirectionalStream = function (this: unknown) {
    if (grant === 0) {
      refused++;
      return Promise.reject(new TypeError("stream limit"));
    }
    grant--;
    return opens.call(this);
  };
  const order = () => streams.written.map((w) => w[2]);
  const turn = async () => {
    for (let i = 0; i < 5; i++) await settle();
  };
  let opened: Transport | undefined;
  try {
    const { link } = await open({ WebTransport: FakeWebTransport, search: "", tcp: false });
    opened = link;
    link.uplinkPong(1, 40);
    link.uplinkReset();
    // A share's start: nothing acked yet, however long ago it began. Past the grant there the
    // frames are the link's queue (a capped link's start key), and a refused one is lost
    for (let i = 1; i <= 3; i++) assert.ok(link.sendVideoFrame(frameOf(1, i), false));
    clock += LINK_BREAK_MS;
    await turn();
    assert.deepEqual(order(), [1, 2]);
    assert.equal(link.videoBacklog(), 2, "the third lost, not waiting");
    streams.acks[0]();
    await turn();
    // A break: nothing acked for LINK_BREAK_MS since, and the grant is out
    clock += LINK_BREAK_MS;
    for (let i = 4; i <= 5; i++) assert.ok(link.sendVideoFrame(frameOf(1, i), false), `frame ${i} taken`);
    await turn();
    assert.deepEqual(order(), [1, 2], "the frames past the grant wait");
    assert.equal(link.videoBacklog(), 3, "a frame waiting for its stream is in flight");
    // Asked again a look at a time, not in a loop
    const before = refused;
    await elapse(45);
    assert.ok(refused - before <= 8, `${refused - before} refusals in 45 ms`);
    // The relay read frame 2 and grants another stream: frame 4 gets it at the ack
    grant++;
    streams.acks[1]();
    await turn();
    assert.deepEqual(order(), [1, 2, 4], "the oldest waiting frame first");
    // A grant that comes after the acks: the pace clock finds it, though an ack came lately
    grant++;
    await elapse(30);
    assert.deepEqual(order(), [1, 2, 4, 5]);
    assert.deepEqual(streams.written[3], [...frameOf(1, 5)], "whole");
    streams.acks.forEach((ack) => ack());
    await turn();
    assert.equal(link.videoBacklog(), 0);
    // A full link: acks still come (the last LINK_BREAK_MS - 1 ago) and the grant is out. The
    // refused frame is lost, as before: held, it adds a burst to a full link
    clock += LINK_BREAK_MS - 1;
    assert.ok(link.sendVideoFrame(frameOf(1, 6), false));
    await turn();
    assert.equal(link.videoBacklog(), 0, "lost, not waiting");
    grant++;
    await elapse(30);
    assert.equal(streams.written.length, 4, "and never written");
    // A new share starts again: the last share's acks say nothing of its link
    link.uplinkReset();
    grant = 0;
    clock += LINK_BREAK_MS;
    assert.ok(link.sendVideoFrame(frameOf(1, 7), false));
    await turn();
    assert.equal(link.videoBacklog(), 0, "lost at the new share's start");
    // Frames still waiting when the link closes leave the backlog
    grant = 1;
    assert.ok(link.sendVideoFrame(frameOf(1, 8), false));
    await turn();
    streams.acks[4]();
    await turn();
    clock += LINK_BREAK_MS;
    assert.ok(link.sendVideoFrame(frameOf(1, 9), false));
    await turn();
    assert.equal(link.videoBacklog(), 1, "waits: the link broke");
    const closing = link.close();
    mock.timers.tick(500);
    await closing;
    await turn();
    assert.equal(link.videoBacklog(), 0, "released at the close");
    assert.deepEqual(order(), [1, 2, 4, 5, 8], "and never written");
  } finally {
    // A failed check leaves frames waiting: closed, the pace clock stops looking
    void opened?.close();
    streams.done();
    now.mock.restore();
  }
});

test("the TCP fallback: a delta goes while the socket's own backlog is 64 KiB at most, a keyframe 512 KiB", async () => {
  const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
  FakeSocket.last.bufferedAmount = 64 * 1024;
  assert.ok(link.sendVideoFrame(frameOf(60), false), "60 records go, nothing else is counted");
  assert.ok(link.sendVideoFrame(frameOf(60), false), "...and the next: the socket's backlog is what counts");
  FakeSocket.last.bufferedAmount = 64 * 1024 + 1;
  assert.ok(!link.sendVideoFrame(frameOf(1), false));
  assert.ok(link.sendVideoFrame(frameOf(1), true));
  FakeSocket.last.bufferedAmount = 512 * 1024 + 1;
  assert.ok(!link.sendVideoFrame(frameOf(1), true));
});

test("the TCP fallback: while video goes out a ping times the socket; behind a link at its limit its pongs measure it, and a queue paces video at that rate", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    const sent: Uint8Array[] = [];
    FakeSocket.last.send = (b: Uint8Array) => void sent.push(b);
    link.uplinkPong(1, 2); // the keepalive with nothing shared: 2 ms
    assert.equal(link.uplinkTick(), false, "no video, no ping");
    assert.ok(link.sendVideoFrame(frameOf(5), true));
    assert.equal(link.uplinkTick(), true, "a ping is due");
    // It goes even past the backlog sendDatagram drops voice behind
    FakeSocket.last.bufferedAmount = 200_000;
    link.sendProbe(Uint8Array.of(3, 0, 0, 0, 1, 0, 0, 0, 7), 7);
    assert.deepEqual([...sent[sent.length - 1]], [3, 0, 0, 0, 1, 0, 0, 0, 7]);
    FakeSocket.last.bufferedAmount = 0;
    assert.equal(link.uplinkTick(), false, "not again within PROBE_EVERY_MS");
    clock += 5;
    assert.equal(link.uplinkPong(7, 5), true, "its Pong is the probe's, not the latency shown");
    assert.equal(link.uplinkQueuedAt(), 0);
    // Then a link that carries 1 Mbit/s, one queue in send order, 1 ms each way: a ping's pong
    // comes once all before it crossed. Video every 33 ms (1.45 Mbit/s) while the sharer's gate
    // lets it, a ping whenever one is due
    let linkDone = clock;
    let ping = -1;
    const pongs: [number, number][] = [];
    FakeSocket.last.send = (b: Uint8Array) => {
      linkDone = Math.max(linkDone, clock) + (b.length * 8000) / 1_000_000;
      if (ping >= 0) pongs.push([linkDone + 2, ping]);
      ping = -1;
    };
    let stamp = 100;
    let gated = 0;
    for (let t = 0; t < 8_000 && link.uplinkQueuedAt() === 0; t++) {
      clock++;
      while (pongs.length > 0 && pongs[0][0] <= clock) link.uplinkPong(pongs.shift()![1], 0);
      if (t % 33 !== 0) continue;
      if (link.videoQueuedMs() > PACE_GATE_MS) gated++;
      else link.sendVideoFrame(frameOf(5), false);
      if (link.uplinkTick()) {
        ping = stamp;
        link.sendProbe(Uint8Array.of(3), stamp++);
      }
    }
    assert.ok(link.uplinkQueuedAt() > 0, "found");
    assert.ok(gated > 0, "the gate held the encoder before");
    const [, delivered, paced] = link.uplinkFinds()[0];
    assert.ok(Math.abs(delivered / 1_000_000 - 1) < 0.1, `delivered ${delivered}`);
    assert.ok(Math.abs(paced / (CUT_FACTOR * 1_000_000) - 1) < 0.1, `paced at ${paced}`);
    // Paced: a big frame waits for the pacer
    assert.ok(link.sendVideoFrame(frameOf(60), true));
    assert.ok(link.videoQueuedMs() > 0);
    for (let k = 0; k < 2000 && link.videoQueuedMs() > 0; k++) {
      clock += 10;
      while (pongs.length > 0 && pongs[0][0] <= clock) link.uplinkPong(pongs.shift()![1], 0);
      link.uplinkTick();
    }
    assert.equal(link.videoQueuedMs(), 0);
  } finally {
    now.mock.restore();
  }
});

test("the TCP fallback: video waiting in the socket ahead of a ping holds the sharer's gate, before any rate is found", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    link.uplinkPong(1, 20); // the keepalive: the link's least is 20 ms
    // A share's first keyframe, 240 KB, all of it in the socket at once, and a ping behind it
    link.uplinkReset();
    assert.ok(link.sendVideoFrame(frameOf(200), true));
    assert.equal(link.uplinkTick(), true);
    link.sendProbe(Uint8Array.of(3), 50);
    clock += 100;
    assert.equal(link.videoQueuedMs(), 80, "out 100 ms: 80 past the least");
    assert.ok(link.videoQueuedMs() <= PACE_GATE_MS, "a frame may go");
    clock += 50;
    assert.ok(link.videoQueuedMs() > PACE_GATE_MS, "out 150 ms: the encoder waits");
    assert.equal(link.uplinkQueuedAt(), 0, "and nothing is found: nothing measured the link");
    // Its pong: nothing waits ahead of a ping any more
    link.uplinkPong(50, 0);
    assert.equal(link.videoQueuedMs(), 0);
    // A ping the relay dropped holds it no longer than PROBE_LOST_MS
    assert.ok(link.sendVideoFrame(frameOf(5), false));
    clock += 400;
    link.sendProbe(Uint8Array.of(3), 51);
    clock += PROBE_LOST_MS - 1;
    assert.ok(link.videoQueuedMs() > PACE_GATE_MS);
    clock += 1;
    assert.equal(link.videoQueuedMs(), 0);
    // Nor does one from before a new share's video started
    link.sendProbe(Uint8Array.of(3), 52);
    clock += 500;
    link.uplinkReset();
    assert.equal(link.videoQueuedMs(), 0);
  } finally {
    now.mock.restore();
  }
});

test("the TCP fallback: a ping whose pong never came times nothing past PROBE_LOST_MS, nor once a new share's video starts", async () => {
  let clock = 10_000;
  const now = mock.method(performance, "now", () => clock);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    link.uplinkPong(1, 2);
    let stamp = 100;
    const ping = (answered: boolean) => {
      const s = stamp++;
      link.sendProbe(Uint8Array.of(3), s);
      if (answered) link.uplinkPong(s, 1);
    };
    // 6 s of video, each ping answered at once
    for (let k = 0; k < 180; k++) {
      clock += 33;
      link.sendVideoFrame(frameOf(5), false);
      if (link.uplinkTick()) ping(true);
    }
    assert.equal(link.uplinkQueuedAt(), 0);
    // Two pings the relay dropped, then a still screen: no frames, the sharer's tick goes on
    for (let sent = 0; sent < 2; ) {
      clock += 33;
      link.sendVideoFrame(frameOf(5), false);
      if (link.uplinkTick()) (ping(false), sent++);
    }
    for (let k = 0; k < 300; k++) {
      clock += 33;
      link.uplinkTick();
    }
    // Found once they were out past the threshold, and once more paced after the drain; then
    // they are PROBE_LOST_MS old and time nothing (round 2 found again every second)
    assert.ok(link.uplinkFinds().length <= 2, `${link.uplinkFinds().length} finds over 10 s of a still screen`);
    // Two more dropped just before a new share's video starts: its link is judged afresh
    for (let sent = 0; sent < 2; ) {
      clock += 33;
      link.sendVideoFrame(frameOf(5), false);
      if (link.uplinkTick()) (ping(false), sent++);
    }
    clock += 200;
    link.uplinkReset();
    for (let k = 0; k < 30; k++) {
      clock += 33;
      link.sendVideoFrame(frameOf(5), false);
      if (link.uplinkTick()) ping(true);
    }
    assert.equal(link.uplinkQueuedAt(), 0, "nothing from before the share");
  } finally {
    now.mock.restore();
  }
});

/**
 * A tunnel that carries `bps`, one queue in send order, `oneWay` ms each way: a ping's pong comes
 * once all handed before it crossed. The sharer hands a 5-record delta every 33 ms (a keyframe
 * of 20 records first) while its gate lets it, and a ping whenever uplinkTick says one is due.
 * While `dropping.on` the relay drops each ping (no pong comes).
 */
function tunnelAt(link: Transport, clock: { t: number }, bps: number, oneWay: number, dropping = { on: false }) {
  let linkDone = clock.t;
  let ping = -1;
  const pongs: [number, number][] = [];
  FakeSocket.last.send = (b: Uint8Array) => {
    linkDone = Math.max(linkDone, clock.t) + (b.length * 8000) / bps;
    if (ping >= 0 && !dropping.on) pongs.push([linkDone + 2 * oneWay, ping]);
    ping = -1;
  };
  let stamp = 1000;
  const answer = () => {
    while (pongs.length > 0 && pongs[0][0] <= clock.t) link.uplinkPong(pongs.shift()![1], 0);
  };
  /** Shares for up to `ms`; ms from its start to its first find (-1 none), or on to the end. */
  const share = (ms: number, untilFound = true): number => {
    const from = clock.t;
    const before = link.uplinkFinds().length;
    for (let k = 0; k < ms; k++) {
      clock.t++;
      answer();
      if (untilFound && link.uplinkFinds().length > before) return clock.t - from;
      if (k % 33 !== 0) continue;
      if (link.videoQueuedMs() <= PACE_GATE_MS) link.sendVideoFrame(frameOf(k === 0 ? 20 : 5), k === 0);
      if (link.uplinkTick()) {
        ping = stamp;
        link.sendProbe(Uint8Array.of(3), stamp++);
      }
    }
    return -1;
  };
  /** Nothing shared (no ticks, no frames): what is out comes back, the keepalive gives the least. */
  const idle = (ms: number) => {
    for (let k = 0; k < ms; k++) {
      clock.t++;
      answer();
      if (k % 10_000 === 9_999) link.uplinkPong(1, 2 * oneWay);
    }
  };
  return { share, idle };
}

test("the TCP fallback: a share started again (a viewer left, another came) finds a link at its limit as soon as the first did", async () => {
  const clock = { t: 10_000 };
  const now = mock.method(performance, "now", () => clock.t);
  try {
    const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
    link.uplinkPong(1, 2);
    const { share, idle } = tunnelAt(link, clock, 1_000_000, 1);
    link.uplinkReset();
    const first = share(8_000);
    assert.ok(first > 0, "the first share finds the link's limit");
    // Paced a while; the last viewer leaves (the capture stops: no ticks, no frames, so the last
    // frames went after the last ping) and one comes 30 s later: the share starts again
    share(3_000, false);
    idle(30_000);
    link.uplinkReset();
    const again = share(8_000);
    // rc.2: 2.4 s against 1.0 s, the new share's first measure spanning back to the old one's last frames
    assert.ok(again > 0 && again <= first + 500, `the first share found at ${first} ms, the one started again ${again > 0 ? `at ${again} ms` : "not in 8 s"}`);
    await link.close();
  } finally {
    now.mock.restore();
  }
});

// The same, with the pongs of the old share's last pings dropped by the relay: those pings stay
// out, never answered, and are older than the new share's video (half a second older at least:
// none of them says anything of it, however short the time between the shares)
for (const [lost, between] of [
  [400, 500],
  [1_500, 30_000],
]) {
  test(`the TCP fallback: a share started again ${between / 1000} s after the relay dropped the pongs of the old share's last ${lost} ms finds a link at its limit as soon as the first did`, async () => {
    const clock = { t: 10_000 };
    const now = mock.method(performance, "now", () => clock.t);
    try {
      const { link } = await open({ WebTransport: undefined, search: "?transport=tcp", tcp: true });
      link.uplinkPong(1, 2);
      const dropping = { on: false };
      const { share, idle } = tunnelAt(link, clock, 1_000_000, 1, dropping);
      link.uplinkReset();
      const first = share(8_000);
      assert.ok(first > 0, "the first share finds the link's limit");
      share(3_000, false);
      dropping.on = true;
      share(lost, false);
      dropping.on = false;
      idle(between);
      link.uplinkReset();
      const again = share(8_000);
      // The merged fix round: 2.4 s against 1.0 s, the new share's first measure taking its
      // first video from an old share's ping that never got its pong
      assert.ok(again > 0 && again <= first + 500, `the first share found at ${first} ms, the one started again ${again > 0 ? `at ${again} ms` : "not in 8 s"}`);
      await link.close();
    } finally {
      now.mock.restore();
    }
  });
}

const carriers = [
  {
    name: "WebTransport",
    wire: { WebTransport: FakeWebTransport, search: "", tcp: false },
    says: () => FakeWebTransport.last.control.enqueue(FRAME),
  },
  {
    name: "the TCP fallback",
    wire: { WebTransport: undefined, search: "?transport=tcp", tcp: true },
    says: () => FakeSocket.last.onmessage?.({ data: new Uint8Array([0, ...FRAME]).buffer }),
  },
];

/** Lets the stream readers run: the timers are mocked, this is not one of them. */
const settle = () => new Promise((r) => setImmediate(r));

async function open(
  wire: (typeof carriers)[number]["wire"],
  onVideoPacket: (bytes: Uint8Array) => void = () => {},
): Promise<{ link: Transport; closed: () => string | null }> {
  const g = globalThis as any;
  g.location = { search: wire.search };
  g.WebTransport = wire.WebTransport;
  g.WebSocket = FakeSocket;
  g.fetch = async () => new Response(JSON.stringify({ port: 1, hash: "00".repeat(32), tcp: wire.tcp }));
  let reason: string | null = null;
  const link = await connect("127.0.0.1", 1, {
    onControl: () => {},
    onDatagram: () => {},
    onVideoPacket,
    onClosed: (r) => void (reason = r),
  });
  await settle();
  return { link, closed: () => reason };
}

beforeEach(() => mock.timers.enable({ apis: ["setTimeout"] }));
afterEach(() => mock.timers.reset());

for (const { name, wire, says } of carriers) {
  test(`${name}: a server gone quiet ends the link after the usual bound`, async () => {
    const { closed } = await open(wire);
    mock.timers.tick(USUAL - 1);
    assert.equal(closed(), null);
    mock.timers.tick(1);
    assert.match(closed() ?? "", /no data from server/);
  });

  test(`${name}: a person's wait holds the link for that long, and no longer`, async () => {
    const { link, closed } = await open(wire);
    link.allowQuiet(291_000);
    mock.timers.tick(291_000 - 1);
    assert.equal(closed(), null, "the sign-in promised a person this long");
    mock.timers.tick(1);
    assert.match(closed() ?? "", /no data from server/);
  });

  test(`${name}: each wait counts from when it starts, not from the server's last word`, async () => {
    const { link, closed } = await open(wire);
    link.allowQuiet(291_000);
    // 100 s at the choice, and then the relay's own two minutes at the other device
    mock.timers.tick(100_000);
    link.allowQuiet(151_000);
    mock.timers.tick(151_000 - 1);
    assert.equal(closed(), null);
    mock.timers.tick(1);
    assert.match(closed() ?? "", /no data from server/);
  });

  test(`${name}: what the server says in a wait leaves the wait as long`, async () => {
    const { link, closed } = await open(wire);
    link.allowQuiet(291_000);
    mock.timers.tick(10_000);
    says();
    await settle();
    mock.timers.tick(291_000 - 1);
    assert.equal(closed(), null);
    mock.timers.tick(1);
    assert.match(closed() ?? "", /no data from server/);
  });

  test(`${name}: past the sign-in the usual bound is back, whatever the last wait was`, async () => {
    const { link, closed } = await open(wire);
    link.allowQuiet(291_000);
    link.allowQuiet(0);
    mock.timers.tick(USUAL - 1);
    assert.equal(closed(), null);
    mock.timers.tick(1);
    assert.match(closed() ?? "", /no data from server/);
  });

  test(`${name}: a wait on a closed link starts nothing`, async () => {
    const { link, closed } = await open(wire);
    const closing = link.close();
    mock.timers.tick(500);
    await closing;
    link.allowQuiet(291_000);
    mock.timers.tick(291_000);
    assert.equal(closed(), null, "close() does not report itself");
  });
}

// A changed network leaves a WebSocket open with nothing coming: nobody tells the page
const TUNNEL = carriers[1];
const PING_DATAGRAM = new Uint8Array([0x03, 1]);

test("the TCP fallback: a ping nothing answers ends the link in about 20 s, however often the next ones go", async () => {
  const { link, closed } = await open(TUNNEL.wire);
  link.sendDatagram(PING_DATAGRAM);
  for (let s = 10; s <= 20; s += 10) {
    mock.timers.tick(10_000);
    link.sendDatagram(PING_DATAGRAM);
  }
  assert.equal(closed(), null, "one more look, a second later");
  mock.timers.tick(1_000);
  assert.match(closed() ?? "", /no data from server/);
});

test("the TCP fallback: whatever comes answers a ping, a moment after a frozen page wakes too", async () => {
  const { link, closed } = await open(TUNNEL.wire);
  // A pong the relay dropped, and then somebody's voice
  link.sendDatagram(PING_DATAGRAM);
  mock.timers.tick(19_000);
  FakeSocket.last.onmessage?.({ data: new Uint8Array([0x05, 1]).buffer });
  mock.timers.tick(60_000);
  assert.equal(closed(), null);
  // The page wakes from a freeze: its timer runs before the messages that waited
  link.sendProbe(PING_DATAGRAM, 1);
  mock.timers.tick(20_000);
  TUNNEL.says();
  mock.timers.tick(100_000);
  assert.equal(closed(), null);
});

test("the TCP fallback: a ping not sent, one in a person's wait and one before a close end nothing", async () => {
  const { link, closed } = await open(TUNNEL.wire);
  FakeSocket.last.bufferedAmount = 64 * 1024 + 1; // past what voice goes behind: dropped here
  link.sendDatagram(PING_DATAGRAM);
  mock.timers.tick(60_000);
  assert.equal(closed(), null);
  FakeSocket.last.bufferedAmount = 0;
  link.sendDatagram(PING_DATAGRAM);
  link.allowQuiet(291_000);
  link.sendDatagram(PING_DATAGRAM);
  mock.timers.tick(200_000);
  assert.equal(closed(), null, "the sign-in promised a person this long");
  link.allowQuiet(0);
  link.sendDatagram(PING_DATAGRAM);
  await link.close();
  mock.timers.tick(60_000);
  assert.equal(closed(), null, "close() does not report itself");
});

// ── The edge link (protocol 26) ──────────────────────────────────────────────

/**
 * `ViewerMsg::Hello { ticket: [1, 2, 3] }` with its length prefix, as golden.rs pins it
 * (`what_says_wrong_pool_version_never_changes`). The app has it from wasm, whose bytes
 * voipc-web's `a_viewer_hello_from_wasm_is_the_native_one` holds to the native ones:
 * here it is what the stand-in codec gives, and what must go out unchanged.
 */
const FROZEN_HELLO = "000000050003010203";
/** `EdgeViewMsg::Ready`, framed. */
const READY = "0000000100";

const fromHex = (h: string) => Uint8Array.from(h.match(/../g)!.map((b) => parseInt(b, 16)));
const toHex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");

/** `EdgeViewMsg::Ended { reason }`, framed. */
const ended = (reason: string) => {
  const text = new TextEncoder().encode(reason);
  const body = Uint8Array.of(1, text.length, ...text);
  return Uint8Array.of(0, 0, 0, body.length, ...body);
};

class FakeEdge {
  static last: FakeEdge;
  url: string;
  options: { serverCertificateHashes: { algorithm: string; value: Uint8Array }[] };
  answer!: ReadableStreamDefaultController<Uint8Array>;
  datagramsIn!: ReadableStreamDefaultController<Uint8Array>;
  streamsIn!: ReadableStreamDefaultController<ReadableStream<Uint8Array>>;
  written: string[] = [];
  closedByApp = false;
  ready: Promise<void> = Promise.resolve();
  end = () => {};
  closed = new Promise<void>((r) => void (this.end = r));
  datagrams = {
    readable: new ReadableStream<Uint8Array>({ start: (c) => void (this.datagramsIn = c) }),
    writable: new WritableStream(),
  };
  incomingUnidirectionalStreams = new ReadableStream<ReadableStream<Uint8Array>>({
    start: (c) => void (this.streamsIn = c),
  });
  constructor(url: string, options: FakeEdge["options"]) {
    FakeEdge.last = this;
    this.url = url;
    this.options = options;
  }
  close() {
    this.closedByApp = true;
  }
  async createBidirectionalStream() {
    const readable = new ReadableStream<Uint8Array>({ start: (c) => void (this.answer = c) });
    const writable = new WritableStream<Uint8Array>({ write: (chunk) => void this.written.push(toHex(chunk)) });
    return { readable, writable };
  }
}

/** Stands in for wasm's pool codec, and writes down what it was given. */
function standInCodec() {
  const tickets: number[][] = [];
  const decoded: string[] = [];
  const codec: EdgeViewCodec = {
    encodeViewerHello: (ticket) => {
      tickets.push([...ticket]);
      return fromHex(FROZEN_HELLO);
    },
    decodeEdgeViewMsg: (bytes) => {
      decoded.push(toHex(bytes));
      if (bytes.length === 1 && bytes[0] === 0) return "Ready";
      if (bytes[0] === 1) return { Ended: { reason: new TextDecoder().decode(bytes.subarray(2, 2 + bytes[1])) } };
      throw new Error("not an EdgeViewMsg");
    },
  };
  return { codec, tickets, decoded };
}

/** An edge view opening against a FakeEdge, and what its handlers were told. */
async function openEdge(host = "edge-1.example.org", ready?: Promise<void>) {
  const g = globalThis as any;
  g.WebTransport = class extends FakeEdge {
    ready = ready ?? Promise.resolve();
  };
  const told = { video: [] as string[], audio: [] as string[], closed: [] as string[] };
  const stand = standInCodec();
  let outcome: "open" | Error | null = null;
  const opening = openEdgeView(
    host,
    9991,
    [Array(32).fill(0xab), new Uint8Array(32).fill(0xcd)],
    [1, 2, 3],
    {
      onVideoPacket: (b) => void told.video.push(toHex(b)),
      onDatagram: (b) => void told.audio.push(toHex(b)),
      onClosed: (r) => void told.closed.push(r),
    },
    stand.codec,
  );
  opening.then(
    () => void (outcome = "open"),
    (e) => void (outcome = e),
  );
  await settle();
  return { opening, told, ...stand, edge: () => FakeEdge.last, outcome: () => outcome };
}

test("an edge view writes the frozen ViewerHello bytes, and is open at the edge's Ready", async () => {
  const t = await openEdge("2001:db8::7");
  const edge = t.edge();
  assert.equal(edge.url, "https://[2001:db8::7]:9991/voipc-view", "an IPv6 host goes in brackets");
  assert.deepEqual(
    edge.options.serverCertificateHashes.map((h) => [h.algorithm, toHex(h.value)]),
    [
      ["sha-256", "ab".repeat(32)],
      ["sha-256", "cd".repeat(32)],
    ],
    "trusting only the edge's certificates",
  );
  assert.deepEqual(t.tickets, [[1, 2, 3]]);
  assert.deepEqual(edge.written, [FROZEN_HELLO], "the hello as wasm built it: no second prefix, nothing else");
  assert.equal(t.outcome(), null, "not open before the Ready");
  edge.answer.enqueue(fromHex(READY));
  await settle();
  assert.equal(t.outcome(), "open");
  assert.deepEqual(t.decoded, ["00"], "the edge's answer reaches wasm without its prefix");
  assert.equal(edge.closedByApp, false);
});

test("an edge that answers Ended instead of Ready refuses the view", async () => {
  const t = await openEdge();
  t.edge().answer.enqueue(ended("ticket refused"));
  await settle();
  assert.match(String(t.outcome()), /ticket refused/);
  assert.equal(t.edge().closedByApp, true);
  assert.deepEqual(t.told.closed, [], "a refused view was never open, so it does not end");
});

test("each step of an edge connect has 5 s", async () => {
  // The handshake
  const slow = await openEdge("edge-1.example.org", new Promise(() => {}));
  mock.timers.tick(5_000 - 1);
  await settle();
  assert.equal(slow.outcome(), null);
  mock.timers.tick(1);
  await settle();
  assert.match(String(slow.outcome()), /handshake/);

  // The hello's Ready
  const quiet = await openEdge();
  mock.timers.tick(5_000 - 1);
  await settle();
  assert.equal(quiet.outcome(), null);
  mock.timers.tick(1);
  await settle();
  assert.match(String(quiet.outcome()), /Ready/);
  assert.equal(quiet.edge().closedByApp, true);
  // A Ready after that opens nothing
  quiet.edge().answer.enqueue(fromHex(READY));
  await settle();
  assert.match(String(quiet.outcome()), /Ready/);
});

test("past its Ready the edge's records and screen audio come through, and its end is told once", async () => {
  const t = await openEdge();
  const edge = t.edge();
  edge.answer.enqueue(fromHex(READY));
  await settle();
  // One frame's stream: [u16 length][packet] records, as from the relay
  edge.streamsIn.enqueue(
    new ReadableStream({
      start: (c) => {
        c.enqueue(Uint8Array.of(0, 3, 0x13, 1, 2, 0, 2, 0x14, 9));
        c.close();
      },
    }),
  );
  edge.datagramsIn.enqueue(Uint8Array.of(0x15, 7));
  await settle();
  assert.deepEqual(t.told.video, ["130102", "1409"]);
  assert.deepEqual(t.told.audio, ["1507"]);
  edge.answer.enqueue(ended("share ended"));
  await settle();
  edge.end();
  await settle();
  assert.equal(t.told.closed.length, 1);
  assert.match(t.told.closed[0], /share ended/);
  assert.equal(edge.closedByApp, true);
});

test("an edge view the app closes reports nothing", async () => {
  const t = await openEdge();
  t.edge().answer.enqueue(fromHex(READY));
  await settle();
  const link = await t.opening;
  link.close();
  assert.equal(t.edge().closedByApp, true);
  t.edge().end();
  await settle();
  assert.deepEqual(t.told.closed, []);
});

test("nobody on an iPhone or iPad is sent off to another browser", () => {
  const says = (userAgent: string, maxTouchPoints = 0) => cannotRun("lacks X (needs Chrome 97+)", { userAgent, maxTouchPoints });
  for (const text of [
    says("Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 CriOS/126.0"),
    says("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 Version/17.5 Safari/605.1.15", 5),
  ]) {
    assert.match(text, /Use a computer or an Android phone/);
    assert.doesNotMatch(text, /Chrome/);
  }
  assert.equal(says("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Version/17.5 Safari/605.1.15"), "This browser lacks X (needs Chrome 97+)");
  assert.equal(says("Mozilla/5.0 (X11; Linux x86_64) Firefox/120.0"), "This browser lacks X (needs Chrome 97+)");
});
