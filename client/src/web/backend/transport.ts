// Link to the server's browser bridge (crates/voipc-server/src/web.rs).
//
// WebTransport first: one bidirectional stream carries the control channel in
// the native TCP framing (u32 big-endian length prefix + postcard payload),
// QUIC datagrams carry raw media packets, and each server->client
// unidirectional stream is one video frame as a sequence of
// [u16 big-endian length][packet] records.
//
// When something on the way drops UDP and the server has its TCP fallback on
// (`/wt.json` says `tcp`), the same session runs through a WebSocket on the
// page's own port instead (crates/voipc-server/src/tunnel.rs): every binary
// message is either 0x00 + a chunk of the control byte stream, or one media
// packet exactly as it would travel as a datagram or video record. QUIC gets a
// head start, then the two race. Encoding and decoding of the payloads is the
// session's job either way.
//
// A viewer the relay placed on a media edge (protocol 26) also opens a second
// WebTransport session, to the edge, for that share's frames alone
// (`openEdgeView`): it shows the ticket the relay sent and gets the same video
// streams and screen-audio datagrams as from the relay. The edge has no TCP
// fallback.
//
// A sharer's frames go out as they come while the link carries them, on either carrier. Once
// its uplink queues (lib/video-pacer.ts UplinkControl: a frame's ack on WebTransport, a ping
// through the tunnel), they go out paced at what the link delivers, a big frame spread over
// time, until a spell with no queue lets them go as they come again; a keyframe that is a burst
// among the share's frames leaves over about two round trips (keySpreadMs); voice and control
// never wait behind the pacer. Its clock is a worker's, as a hidden tab clamps the page's own
// timers. After a break in the link a frame past the relay's grant of streams waits for it, in
// frame order, as the native sender's does (P4c).

import {
  HandedFrames,
  keySpreadMs,
  PACE_LOOK_MS,
  PROBE_EVERY_MS,
  PROBE_LOST_MS,
  UPLINK_FLOOR_FRAMES,
  UPLINK_FLOOR_PROBES,
  UplinkControl,
  VideoPacer,
} from "../../lib/video-pacer.ts";
import { CAMERA_ACK_MARGIN_MS } from "../../lib/camera-rules.ts";
import { ReadyClock } from "./live.ts";
import { traceWriteStage, traceWriteStart } from "./share-trace.ts";

/** A test build's trace (share-trace.ts); Node's tests of this module define no __SELFTEST__. */
const TRACED = typeof __SELFTEST__ !== "undefined" && __SELFTEST__;

/** Same bound as voipc_protocol::codec::MAX_MSG_SIZE. */
const MAX_MSG_SIZE = 65_536;
/** Largest per-frame video stream we buffer (a 1080p keyframe is well under 1 MiB). */
const MAX_FRAME_STREAM_BYTES = 8 * 1024 * 1024;
/** Same bound as voipc_protocol::video::MAX_STREAM_RECORD_SIZE. */
const MAX_STREAM_RECORD_SIZE = 1500;
/** Bound for each connect phase, like network.rs CONNECT_TIMEOUT. */
const CONNECT_TIMEOUT_MS = 10_000;
/** The server pings every 60 s on the control channel; two missed pings plus margin. */
const IDLE_TIMEOUT_MS = 150_000;
/**
 * On the TCP fallback nothing at all this long after a ping of ours went out is a dead link: a
 * changed network leaves the WebSocket open with nobody to tell the page, where QUIC gives up by
 * itself. The keepalive's ping every 10 s makes it 30 s at most (native: transport.rs
 * TUNNEL_IDLE_TIMEOUT). By the ping and not by the clock alone, since a hidden tab's pings can
 * be a minute apart.
 */
const PING_ANSWER_MS = 20_000;
/** ...and one more look after this: a page that wakes from a freeze runs its timers before what
 *  came meanwhile. */
const PING_ANSWER_AGAIN_MS = 1_000;
/**
 * Video frames allowed to be in flight at once while sharing. About a second
 * at 30 fps, matching the native sender's queue depth (network.rs): past it the
 * uplink is the bottleneck and dropping a frame beats growing a backlog.
 */
const MAX_FRAMES_IN_FLIGHT = 30;
/**
 * Slots past the cap that only a keyframe may take. Deltas stop at the cap, so
 * the keyframe that ends a drop always has room (native: must_block).
 */
const KEY_RESERVE = 4;
/**
 * How long WebTransport has the connect to itself before the TCP fallback joins
 * the race (native: transport.rs TCP_HEAD_START). With UDP blocked it never
 * finishes, and this is what that costs every connect.
 */
const TCP_HEAD_START_MS = 2_000;
/** Where an app fetches a share from a media edge (voipc_protocol::pool::VIEW_PATH). */
const VIEW_PATH = "/voipc-view";
/** Bound for each step of an edge connect: the handshake, then the hello and its Ready. */
const EDGE_STEP_MS = 5_000;
/** Control bytes per tunnel message (the server takes up to 64 KiB + the tag). */
const TUNNEL_CONTROL_CHUNK = 16 * 1024;
/**
 * A WebSocket is one queue in send order, where QUIC sent datagrams ahead of
 * video. So a delta frame goes out only while little is queued, or the voice
 * behind it waits for the whole backlog.
 */
const TUNNEL_MAX_DELTA_BACKLOG = 64 * 1024;
/** ...and a keyframe, which ends a drop, while a little more is. */
const TUNNEL_MAX_KEY_BACKLOG = 512 * 1024;
/**
 * Our voice older than this is not sent on the TCP fallback (1.15.0): it is not queued behind a
 * socket that has not moved for this long, since after a stall it would only reach listeners as
 * speech a second late, or be evicted there (native: transport.rs TUNNEL_MEDIA_MAX_AGE).
 * WebTransport is left alone on purpose: Chromium already drops a queued datagram after
 * max(1.25 x min RTT, 4 ms) when `outgoingMaxAge` is unset (QUICHE QuicDatagramQueue), so setting
 * it to this would let voice wait longer on every link under 160 ms RTT, not shorter. That age
 * counts only once QUICHE has the datagram: before that, the writable keeps what the congestion
 * window has not taken, without limit (a lossy uplink held 350 datagrams, 4 s, of a share's sound,
 * P4b), which `datagramsPending` counts and a share's sound is not written behind (share-sound-rules.ts).
 */
export const MEDIA_MAX_AGE_MS = 200;
/**
 * A sharer's link that acked no frame for this long has a break in it, not a queue (P4c): a frame
 * the relay grants no stream past it waits for one (`wrapSession`). On the share bench a capped
 * link's refused frames came 0-60 ms after an ack, a 300 ms hole's 341-432 ms.
 */
export const LINK_BREAK_MS = 200;

/**
 * Whether a sharer's link that last acked a frame at `lastAckAt` has a break in it at `now`
 * (`LINK_BREAK_MS`). One that acked no frame of this share yet (-Infinity) has none: at a share's
 * start the frames before the first ack are the link's queue (a capped link's start key), and
 * held there they went out in a burst that cost a capped viewer 18 s of frozen picture (P4c).
 */
function linkBroke(lastAckAt: number, now: number): boolean {
  return Number.isFinite(lastAckAt) && now - lastAckAt >= LINK_BREAK_MS;
}

/** A media ping's packet type (voipc_protocol VoicePacketType::Ping). */
const PING = 0x03;
/** A camera's fragment types (protocol 28): routed as video, kept apart by the session. */
const CAMERA_DELTA = 0x16;
const CAMERA_KEY = 0x17;
/**
 * Frames our camera's encoder may still hand over after its last look at `cameraRoom` (its queue
 * is let grow to three, camera.ts): past its cap by this many a frame is not sent at all.
 */
const CAMERA_ENCODER_SLACK = 2;
/**
 * The frame streams the relay grants at once (`unopened` below: 24 uni streams, less HTTP/3's
 * three). A camera frame takes one only while the share's frames and the camera's, this one
 * included, leave KEY_RESERVE of them free (cam-a review F5).
 */
const FRAME_STREAMS_GRANTED = 21;
/**
 * A camera's send order on WebTransport, under the share's (0, the default) and so under its
 * sound and voice (datagrams): a camera's bytes leave only when the share's have.
 */
const CAMERA_SEND_ORDER = -1;
/** On the TCP fallback a camera frame goes only while the socket holds less than this. */
const TUNNEL_CAMERA_BACKLOG = 8 * 1024;

/**
 * Lets out what `letOut` has due now, and looks again on the pace clock until nothing waits:
 * one look per tick for a transport, however many frames wait.
 */
function paceOn(letOut: () => boolean): () => void {
  let waiting = false;
  const look = () => {
    const done = letOut();
    if (done) waiting = false;
    return done;
  };
  return () => {
    if (letOut() || waiting) return;
    waiting = true;
    void paceClock.until(look);
  };
}

/**
 * The pacers' one clock: a worker's while any frame waits (worklets/tick-worker.js), since a
 * sharer's tab is mostly hidden and a hidden tab clamps its own timers to a second. A frame
 * taken also goes out at once as far as the bucket allows, so the ticks only spread the rest.
 */
let paceTicks: Worker | undefined;
const paceClock = new ReadyClock((tick) => {
  if (typeof Worker === "undefined") {
    const timer = setInterval(tick, PACE_LOOK_MS);
    return () => clearInterval(timer);
  }
  paceTicks ??= new Worker(new URL("./worklets/tick-worker.js", import.meta.url), { type: "module" });
  paceTicks.onmessage = tick;
  paceTicks.postMessage({ type: "start", intervalMs: PACE_LOOK_MS });
  return () => paceTicks?.postMessage({ type: "stop" });
});

export interface TransportHandlers {
  /** One complete control frame payload (postcard ServerMessage, no length prefix). */
  onControl(payload: Uint8Array): void;
  /** One raw media datagram (byte 0 = packet type). */
  onDatagram(bytes: Uint8Array): void;
  /** One raw video packet (0x13/0x14, a camera's 0x16/0x17) from a per-frame unidirectional stream. */
  onVideoPacket(bytes: Uint8Array): void;
  /** The session ended for any reason other than close(); called at most once. */
  onClosed(reason: string): void;
}

export interface Transport {
  /** Whether this is the TCP fallback (a WebSocket) rather than WebTransport. */
  readonly tcp: boolean;
  /** Frame and queue one control payload (postcard ClientMessage). */
  sendControl(payload: Uint8Array): void;
  /** Control frames not written out yet (only ever compared to 0). */
  controlBacklog(): number;
  sendDatagram(bytes: Uint8Array): void;
  /**
   * Datagrams written and not yet taken by the browser's connection (WebTransport: its writable
   * holds them until the congestion window does, with no age limit); 0 on the TCP fallback, whose
   * `sendDatagram` drops behind its own backlog.
   */
  datagramsPending(): number;
  /**
   * Write one encoded video frame on a unidirectional stream of its own, the
   * shape the server relays (see `pump_video_in` in voipc-server/src/web.rs).
   * `body` is the wasm-built `[u16 len][packet]…` record sequence.
   *
   * Returns false when the frame was dropped because too many earlier frames
   * are still in flight — our uplink is the bottleneck, and the caller should
   * count that as loss and ask its encoder for a keyframe. A keyframe (`key`)
   * may use a few reserved slots past that point.
   *
   * Taken frames go out whole and in order: as they come, or paced once the uplink queued.
   */
  sendVideoFrame(body: Uint8Array, key: boolean): boolean;
  /**
   * Whether our camera's next frame would go now (1.17): the camera yields to the share and to
   * voice (rule 6). Not while the share's pacer holds anything or its frames wait for a stream
   * (`shareWaits`), nor past `inFlight` of the camera's own (camera-rules.ts cameraInFlightCap),
   * nor where its stream would leave the share less than KEY_RESERVE of the relay's grant; on the
   * TCP fallback, not while its last frame still waits to go nor behind more than
   * TUNNEL_CAMERA_BACKLOG in the socket.
   */
  cameraRoom(inFlight: number): boolean;
  /**
   * Our camera's frame, `body` as `sendVideoFrame`'s (0x16/0x17 records): on a stream of its own
   * under the share's in send order; on the TCP fallback, its records into the socket behind the
   * share's, while the socket holds TUNNEL_CAMERA_BACKLOG at most. Its encode asked `cameraRoom`
   * first; false only past a hard bound (the cap given there and CAMERA_ENCODER_SLACK, or the
   * share's grant; on the TCP fallback, a frame still waiting).
   */
  sendCameraFrame(body: Uint8Array): boolean;
  /** Frames whose stream has not finished writing (only ever compared to 0). */
  videoBacklog(): number;
  /**
   * How long the video still waiting for the pacer takes to go out, in ms (0 unpaced); on the
   * TCP fallback with what waits in the socket ahead of the oldest ping still out.
   */
  videoQueuedMs(): number;
  /** When our own uplink was last found queued (performance.now() ms), 0 never. */
  uplinkQueuedAt(): number;
  /** The least round trip the link showed lately (ms; Infinity before any). */
  uplinkLeast(): number;
  /** A share's video starts: unpaced, its link judged afresh (UplinkControl.reset). */
  uplinkReset(): void;
  /**
   * The sharer's clock, a worker's: judges what is still out and applies the pacer's rate.
   * True when a ping is due through this link to time it (`sendProbe`), while the share's or
   * our camera's video goes: the TCP fallback, whose queue is the socket's and shows in no ack.
   */
  uplinkTick(): boolean;
  /** A ping (`Ping` datagram) to time the uplink with; `stamp` is the sequence its Pong echoes. */
  sendProbe(bytes: Uint8Array, stamp: number): void;
  /** A Pong came back after `rttMs`: true if it was a probe's; else the keepalive's (the
   *  link's least, if no video was on the way). */
  uplinkPong(stamp: number, rttMs: number): boolean;
  /** Each time this share found its uplink queued (self-test): UplinkControl.finds. */
  uplinkFinds(): number[][];
  /**
   * The server may say nothing for this long from now on, as a sign-in waiting on a person:
   * none of its pings run yet. Never under the usual bound, so 0 puts that back.
   */
  allowQuiet(ms: number): void;
  /** Flush queued control frames and close the session. onClosed is not called. */
  close(): Promise<void>;
}

/** What comes of an edge link (`openEdgeView`), from its Ready on. */
export interface EdgeViewHandlers {
  /** One raw video packet (0x13/0x14), as `TransportHandlers.onVideoPacket`. */
  onVideoPacket(bytes: Uint8Array): void;
  /** One raw media datagram, as `TransportHandlers.onDatagram`. */
  onDatagram(bytes: Uint8Array): void;
  /** The edge ended the link (its `Ended`, or a close); at most once, never after close(). */
  onClosed(reason: string): void;
}

export interface EdgeViewLink {
  /** Leave the edge; onClosed is not called. */
  close(): void;
}

/** The pool messages a viewer speaks, from wasm (`WasmApi`): never written out here. */
export interface EdgeViewCodec {
  /** `ViewerMsg::Hello { ticket }`, with its length prefix. */
  encodeViewerHello(ticket: Uint8Array): Uint8Array;
  /** An `EdgeViewMsg` from its postcard bytes (no length prefix): `"Ready"` or `{ Ended: { reason } }`. */
  decodeEdgeViewMsg(bytes: Uint8Array): unknown;
}

interface BridgeInfo {
  port: number;
  hash: Uint8Array<ArrayBuffer>;
  /** The server has its TCP fallback on. */
  tcp: boolean;
}

/** "This browser …", and what to use instead. Every browser on an iPhone or an iPad runs on the
 *  same engine, and an iPad calls itself a Mac with a touch screen: naming others there sends
 *  people off to install one that fails the same way. */
export function cannotRun(why: string, nav: { userAgent: string; maxTouchPoints?: number } = navigator): string {
  const apple = /iPhone|iPad|iPod/.test(nav.userAgent) || (/Macintosh/.test(nav.userAgent) && (nav.maxTouchPoints ?? 0) > 1);
  return apple
    ? "This browser cannot run VoIPC, and another browser on an iPhone or iPad will not help. Use a computer or an Android phone."
    : `This browser ${why}`;
}

type Opened = { tcp: false; wt: WebTransport } | { tcp: true; ws: WebSocket };

/**
 * Fetch the bridge port + certificate hash from the server's page port and
 * open the session: WebTransport, or the TCP fallback when that does not get
 * through. `?transport=tcp` skips WebTransport, to test the fallback.
 */
export async function connect(host: string, port: number, handlers: TransportHandlers): Promise<Transport> {
  const urlHost = host.includes(":") ? `[${host}]` : host;
  const origin = `https://${urlHost}:${port}`;
  const info = await fetchBridgeInfo(origin);

  const noWebTransport = typeof WebTransport === "undefined";
  if (noWebTransport || new URLSearchParams(location.search).get("transport") === "tcp") {
    if (!info.tcp) {
      throw new Error(
        noWebTransport
          ? cannotRun("has no WebTransport support (VoIPC needs Chrome 97+, Edge 98+ or Firefox 130+)")
          : `${origin} has no TCP fallback (its operator can turn on tcp_fallback)`,
      );
    }
    return wrapSocket(await openSocket(urlHost, port), handlers);
  }

  if (!info.tcp) return wrapSession(await openQuic(urlHost, origin, info), handlers);

  let opened: Opened;
  try {
    opened = await firstOpen(
      openQuic(urlHost, origin, info).then((wt): Opened => ({ tcp: false, wt })),
      () => openSocket(urlHost, port).then((ws): Opened => ({ tcp: true, ws })),
    );
  } catch (e) {
    // Both failed: QUIC's reason (UDP blocked, most likely) and the tunnel's
    const [quicError, tcpError] = e instanceof AggregateError ? e.errors : [e, e];
    throw new Error(`${message(quicError)} TCP fallback: ${message(tcpError)}`);
  }
  return opened.tcp ? wrapSocket(opened.ws, handlers) : wrapSession(opened.wt, handlers);
}

/**
 * QUIC alone for TCP_HEAD_START_MS, or until it fails; then the tunnel too,
 * and the first to open wins. One that opens after the winner is closed again.
 * Rejects with an AggregateError of both reasons, QUIC's first.
 */
async function firstOpen(quic: Promise<Opened>, startTcp: () => Promise<Opened>): Promise<Opened> {
  const early = await Promise.race([
    quic.then(
      () => "open",
      () => "failed",
    ),
    new Promise((resolve) => setTimeout(() => resolve("slow"), TCP_HEAD_START_MS)),
  ]);
  if (early === "open") return quic;
  const attempts = [quic, startTcp()];
  const winner = await Promise.any(attempts);
  for (const attempt of attempts) {
    attempt.then(
      (other) => {
        if (other !== winner) closeOpened(other);
      },
      () => {},
    );
  }
  return winner;
}

function closeOpened(opened: Opened): void {
  try {
    if (opened.tcp) opened.ws.close();
    else opened.wt.close();
  } catch {
    // already closed
  }
}

/** The WebTransport handshake, retried once with a fresh certificate hash. */
async function openQuic(urlHost: string, origin: string, info: BridgeInfo): Promise<WebTransport> {
  try {
    return await openSession(urlHost, info.port, "/voipc", [info.hash], CONNECT_TIMEOUT_MS);
  } catch {
    // The bridge certificate rotates every 7 days: a hash fetched just before
    // a rotation is stale by the time the handshake runs. Refetch once.
    const fresh = await fetchBridgeInfo(origin);
    try {
      return await openSession(urlHost, fresh.port, "/voipc", [fresh.hash], CONNECT_TIMEOUT_MS);
    } catch (e) {
      // Getting here means /wt.json came back over TCP, so the server is up and
      // reachable — only the UDP/QUIC path failed. The browser keeps the real
      // reason (blocked port, path MTU) in its own console and out of this
      // error, so name the two causes worth checking.
      throw new Error(
        `WebTransport handshake with ${urlHost}:${fresh.port} failed: ${message(e)}. ` +
          `The server answered on TCP, so UDP port ${fresh.port} is either blocked, ` +
          `or the path cannot carry a 1278-byte packet — a VPN with a small MTU does that. ` +
          `The browser console has the exact reason (ERR_MSG_TOO_BIG means the MTU).`,
      );
    }
  }
}

/** The session over an open WebTransport: its control stream, datagrams and video streams. */
async function wrapSession(wt: WebTransport, handlers: TransportHandlers): Promise<Transport> {
  let bidi: WebTransportBidirectionalStream;
  let datagramWriter: WritableStreamDefaultWriter<Uint8Array>;
  try {
    bidi = await withTimeout(wt.createBidirectionalStream(), CONNECT_TIMEOUT_MS, "Timed out opening the control stream");
    // The specification's createWritable() took the place of `writable`: Safari has only the
    // new one, Chromium and Firefox so far only the old
    const datagrams = wt.datagrams as { createWritable?(): WritableStream<Uint8Array>; writable: WritableStream<Uint8Array> };
    datagramWriter = (datagrams.createWritable?.() ?? datagrams.writable).getWriter();
  } catch (e) {
    wt.close();
    throw e;
  }
  const controlWriter = (bidi.writable as WritableStream<Uint8Array>).getWriter();
  /** Datagrams written and not taken by the connection yet (`datagramsPending`). */
  let datagramsPending = 0;

  let closed = false;
  let watchdog: ReturnType<typeof setTimeout> | undefined;
  let idleMs = IDLE_TIMEOUT_MS;
  /** Frames whose stream has not finished writing (send-side backpressure), the paced included. */
  let framesInFlight = 0;
  /** Our camera's frames whose stream has not finished writing (`cameraRoom`'s cap). */
  let camerasInFlight = 0;
  /** The camera's cap its encode last looked at (`cameraRoom`). */
  let cameraCap = 0;
  /** Whether one more stream of the camera's leaves the share KEY_RESERVE of the relay's grant. */
  const cameraGranted = () => framesInFlight + camerasInFlight + 1 + KEY_RESERVE <= FRAME_STREAMS_GRANTED;
  /** A frame on its way: its stream's writer once open (`opened` gives it), its writes so far in
   *  order, and when its last bytes left the pacer (0 not yet). */
  type Paced = {
    writer: Promise<WritableStreamDefaultWriter<Uint8Array> | null>;
    opened: (writer: WritableStreamDefaultWriter<Uint8Array> | null) => void;
    writes: Promise<void>;
    traced: number[] | null;
    bytes: number;
    outAt: number;
  };
  /**
   * Frames whose stream is not open yet, oldest first. One opens at a time, so the relay gets
   * them in frame order (it reads a sharer's streams in that order). The relay grants 21 frame
   * streams at once (24 uni streams, server web/quic.rs, less the three HTTP/3 keeps), and
   * Chromium refuses one past the grant at once where quinn's open_uni waits for it (the native
   * sender, network/send.rs). After a break in the link (`LINK_BREAK_MS`) a refused frame is not
   * lost: it and the frames behind it wait for the grant, tried again when a frame is acked (the
   * relay read it and grants another) and on the pace clock. Lost, after a 300 ms hole at 60 fps
   * the five frames past the grant each cost a viewer its reorder window's wait and a keyframe's
   * round trip (P4b). While acks still come the link is full, not broken, and a refused frame is
   * lost as before: frames held there went out in a burst once granted, and the relay dropped
   * a capped viewer's frames for its window 2-40 times as often (P4c).
   */
  const unopened: Paced[] = [];
  /** A stream is being asked for (the head of `unopened`). */
  let opening = false;
  /** Frames wait for the grant (a refusal after a break), until none waits any more. */
  let waitForGrant = false;
  /** When a frame of this share was last acked (performance.now() ms; -Infinity: none yet). */
  let lastAckAt = -Infinity;
  const openNext = (): void => {
    if (opening) return;
    if (closed) {
      for (const frame of unopened.splice(0)) frame.opened(null);
      return;
    }
    const frame = unopened[0];
    if (!frame) return;
    opening = true;
    (wt.createUnidirectionalStream() as Promise<WritableStream<Uint8Array>>).then(
      (stream) => {
        opening = false;
        unopened.shift();
        if (TRACED && frame.traced) traceWriteStage(frame.traced, 1);
        frame.opened(stream.getWriter());
        openNext();
      },
      () => {
        opening = false;
        if (waitForGrant || linkBroke(lastAckAt, performance.now())) {
          // No grant yet: asked again at the next ack, or the pace clock's next look
          if (!waitForGrant) lookForGrant();
          return;
        }
        // Refused on a full link: the frame is lost, the viewers ask for a keyframe
        unopened.shift();
        frame.opened(null);
        openNext();
      },
    );
  };
  const lookForGrant = (): void => {
    waitForGrant = true;
    let first = true;
    void paceClock.until(() => {
      // Not in the same turn as the refusal: a look per tick, never a loop of refusals
      if (first) return (first = false);
      if (closed || unopened.length === 0) {
        waitForGrant = false;
        openNext();
        return true;
      }
      openNext();
      return false;
    });
  };
  const pacer = new VideoPacer<Paced>(performance.now());
  // Each frame's ack measures what the link delivers: a find needs it steady
  const uplink = new UplinkControl(UPLINK_FLOOR_FRAMES, true);
  // The share's frames lately: a key spread only if it is a burst among them (keySpreadMs)
  const handed = new HandedFrames();
  /** Frames out of the pacer and not acked yet, oldest first. */
  const out = new Set<Paced>();
  /** Video the peer acked so far, bytes. */
  let delivered = 0;
  /** When a frame last came to be sent. */
  let lastFrameAt = -Infinity;
  /** Whatever the pacer has due now goes to its streams; true once nothing waits. */
  const letOut = (): boolean => {
    if (closed) return true;
    const now = performance.now();
    const rate = uplink.rate(now);
    if (rate !== pacer.rateBps()) {
      if (TRACED && rate === 0 && uplink.paced() === false && uplink.probeCount > 0) {
        console.info(`uplink probe ${uplink.probeCount}: unpaced again after ${Math.round(pacer.rateBps() / 1000)} kbps`);
      }
      pacer.setRate(rate, now);
    }
    for (const slice of pacer.take(now)) {
      const frame = slice.tag;
      if (slice.last) {
        frame.outAt = now;
        out.add(frame);
      }
      if (slice.first) {
        // Its stream after the frames before it got theirs (`unopened`)
        unopened.push(frame);
        openNext();
      }
      frame.writes = frame.writes.then(async () => {
        try {
          const writer = await frame.writer;
          if (!writer) return;
          await writer.write(slice.bytes);
          if (slice.last) {
            if (TRACED && frame.traced) traceWriteStage(frame.traced, 2);
            // Resolves once the peer acked all of it: a round trip, and whatever queue is on
            // the way, ours in the browser included
            await writer.close();
            const acked = performance.now();
            lastAckAt = acked;
            delivered += frame.bytes;
            uplink.sample(acked - frame.outAt, delivered, acked);
            if (TRACED && frame.traced) traceWriteStage(frame.traced, 3);
          }
        } catch {
          // Stream reset: the frame is lost, the viewers ask for a keyframe. The
          // session's own error handling reports a dead link.
          frame.writer = Promise.resolve(null);
        }
      });
      if (slice.last) {
        void frame.writes.finally(() => {
          framesInFlight--;
          out.delete(frame);
          // The relay read it: a frame waiting for a stream may get one now
          openNext();
        });
      }
    }
    if (!pacer.empty()) uplink.binding(now);
    return pacer.empty();
  };
  /** Whether the share's frames wait: for the pacer, for the relay's grant, or behind one whose
   *  stream opens. One that opens alone is no queue (0.3 ms on a good link): a camera in step with
   *  the share met it with every frame, and stepped down to its pause. */
  const shareWaits = () => !pacer.empty() || waitForGrant || unopened.length > 1;
  const pace = paceOn(letOut);
  /** Control frames handed to the stream and not taken yet. */
  let controlInFlight = 0;

  const finish = (reason: string) => {
    if (closed) return;
    closed = true;
    // Frames still waiting for a stream go nowhere now
    openNext();
    clearTimeout(watchdog);
    try {
      wt.close();
    } catch {
      // already closed
    }
    handlers.onClosed(reason);
  };
  const armWatchdog = () => {
    clearTimeout(watchdog);
    watchdog = setTimeout(() => finish("Connection timed out (no data from server)"), idleMs);
  };

  wt.closed.then(
    () => finish("Server closed connection"),
    (e) => finish(`Read error: ${message(e)}`),
  );
  void readControl(bidi.readable, controlFramer(handlers.onControl, finish), armWatchdog, finish);
  void readDatagrams(wt.datagrams.readable, handlers);
  void readVideoStreams(wt.incomingUnidirectionalStreams, handlers);
  armWatchdog();

  return {
    tcp: false,
    sendControl(payload) {
      if (closed) return;
      const frame = new Uint8Array(4 + payload.length);
      new DataView(frame.buffer).setUint32(0, payload.length);
      frame.set(payload, 4);
      controlInFlight++;
      controlWriter
        .write(frame)
        .catch((e) => finish(`Write error: ${message(e)}`))
        .finally(() => controlInFlight--);
    },
    controlBacklog: () => controlInFlight,
    sendDatagram(bytes) {
      if (closed) return;
      datagramsPending++;
      datagramWriter
        .write(bytes)
        .catch(() => {
          // Dropped: datagrams are unreliable by design.
        })
        .finally(() => datagramsPending--);
    },
    datagramsPending: () => datagramsPending,
    sendVideoFrame(body, key) {
      if (closed) return false;
      // A frame goes out whole or not at all: a half-written frame would
      // stall every viewer's assembler until the next keyframe.
      if (framesInFlight >= MAX_FRAMES_IN_FLIGHT + (key ? KEY_RESERVE : 0)) return false;
      framesInFlight++;
      const traced = TRACED ? traceWriteStart(body.length) : null;
      lastFrameAt = performance.now();
      let opened: Paced["opened"] = () => {};
      const writer = new Promise<WritableStreamDefaultWriter<Uint8Array> | null>((resolve) => (opened = resolve));
      // A keyframe that is a burst among the share's frames leaves over two of the link's round
      // trips (its frames' least ack delay), not at once
      pacer.push(
        body,
        { writer, opened, writes: Promise.resolve(), traced, bytes: body.length, outAt: 0 },
        key ? keySpreadMs(uplink.least(), body.length, handed.meanBytes(lastFrameAt)) : 0,
      );
      handed.add(body.length, lastFrameAt);
      pace();
      return true;
    },
    cameraRoom(inFlight) {
      cameraCap = inFlight;
      return !closed && camerasInFlight < inFlight && !shareWaits() && cameraGranted();
    },
    sendCameraFrame(body) {
      if (closed || camerasInFlight >= cameraCap + CAMERA_ENCODER_SLACK || !cameraGranted()) return false;
      camerasInFlight++;
      // A stream of its own, under the share's: written whole and closed, or lost (a refused
      // stream, a reset), which its viewers ask a keyframe for
      void (async () => {
        try {
          const stream = (await wt.createUnidirectionalStream({ sendOrder: CAMERA_SEND_ORDER })) as WritableStream<Uint8Array>;
          const writer = stream.getWriter();
          await writer.write(body);
          await writer.close();
        } catch {
          // lost
        } finally {
          camerasInFlight--;
        }
      })();
      return true;
    },
    videoBacklog: () => framesInFlight,
    videoQueuedMs: () => pacer.queuedMs(performance.now()),
    uplinkQueuedAt: () => uplink.queuedAt,
    uplinkLeast: () => uplink.least(),
    uplinkReset() {
      if (TRACED) console.info(`uplink reset: least ${uplink.least()} ms`);
      uplink.reset();
      lastAckAt = -Infinity;
      handed.reset();
    },
    uplinkTick() {
      if (closed) return false;
      const now = performance.now();
      // On a small link few frames a second come back: what is still out shows a queue first
      uplink.pending([...out].map((f) => now - f.outAt), now);
      pace();
      return false;
    },
    // Frames' acks time this link: a ping has nothing to add
    sendProbe() {},
    uplinkPong(_stamp, rttMs) {
      // The datagram path's round trip, with no video of ours on the way: the link's least
      if (TRACED) console.info(`uplink pong ${rttMs} ms, ${Math.round(performance.now() - lastFrameAt)} ms after video`);
      if (performance.now() - lastFrameAt > 2000) uplink.base(rttMs, performance.now());
      return false;
    },
    uplinkFinds: () => uplink.finds,
    allowQuiet(ms) {
      if (closed) return;
      idleMs = Math.max(ms, IDLE_TIMEOUT_MS);
      armWatchdog();
    },
    async close() {
      if (closed) return;
      closed = true;
      openNext();
      clearTimeout(watchdog);
      // Closing the send side flushes queued frames (the Disconnect message)
      // before the session goes away.
      try {
        await withTimeout(controlWriter.close(), 500, "flush");
      } catch {
        // best effort
      }
      try {
        wt.close();
      } catch {
        // already closed
      }
    },
  };
}

/** Open the TCP fallback's WebSocket on the page port (not the wt.json port: that one is UDP). */
function openSocket(urlHost: string, port: number): Promise<WebSocket> {
  const url = `wss://${urlHost}:${port}/voipc`;
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url);
    ws.binaryType = "arraybuffer";
    const timer = setTimeout(() => {
      ws.close();
      reject(new Error(`Timed out opening ${url}`));
    }, CONNECT_TIMEOUT_MS);
    ws.onopen = () => {
      clearTimeout(timer);
      ws.onopen = ws.onclose = null;
      resolve(ws);
    };
    // The browser tells a page nothing about why: an error event, then a
    // close with code 1006. Its console has the reason.
    ws.onclose = (ev) => {
      clearTimeout(timer);
      reject(new Error(`Could not open ${url} (code ${ev.code}) — the browser console has the reason`));
    };
  });
}

/**
 * The session over the TCP fallback's WebSocket. It keeps the WebTransport
 * semantics the session relies on: whole frames or none, loss reported as a
 * refused frame, and the Disconnect going out before the close.
 */
function wrapSocket(ws: WebSocket, handlers: TransportHandlers): Transport {
  let closed = false;
  let watchdog: ReturnType<typeof setTimeout> | undefined;
  let idleMs = IDLE_TIMEOUT_MS;
  /** Runs from the oldest ping nothing came after yet (`awaitAnswer`). */
  let unanswered: ReturnType<typeof setTimeout> | undefined;

  const finish = (reason: string) => {
    if (closed) return;
    closed = true;
    clearTimeout(watchdog);
    clearTimeout(unanswered);
    try {
      ws.close();
    } catch {
      // already closed
    }
    handlers.onClosed(reason);
  };
  const armWatchdog = () => {
    clearTimeout(watchdog);
    watchdog = setTimeout(() => finish("Connection timed out (no data from server)"), idleMs);
  };
  /** Something came (or the server may be quiet): no ping is waited for. */
  const answered = () => {
    clearTimeout(unanswered);
    unanswered = undefined;
  };
  /** A ping of ours went out. One already waited for goes on: the next must not push it out. */
  const awaitAnswer = () => {
    if (closed || unanswered !== undefined || idleMs > IDLE_TIMEOUT_MS) return;
    unanswered = setTimeout(() => {
      unanswered = setTimeout(() => finish("Connection timed out (no data from server)"), PING_ANSWER_AGAIN_MS);
    }, PING_ANSWER_MS);
  };
  const pushControl = controlFramer(handlers.onControl, finish);
  // A frame's packets, one message each as the relay forwards them, as the pacer lets them out
  const pacer = new VideoPacer<null>(performance.now());
  // The socket is one queue in send order, and the kernel's part of it shows in no counter
  // here: a ping through it waits behind every byte sent before, so its round trip is that queue
  const uplink = new UplinkControl(UPLINK_FLOOR_PROBES, false);
  // The share's frames lately: a key spread only if it is a burst among them (keySpreadMs)
  const handed = new HandedFrames();
  /** Video handed to the socket so far, bytes... */
  let sentVideo = 0;
  /** ...and when the first of it since the last ping was (NaN: none yet). */
  let firstSince = NaN;
  /** When a frame of the share's or our camera's last came to be sent. */
  let lastVideoAt = -Infinity;
  let lastProbeAt = -Infinity;
  /**
   * Pings out and not answered, oldest first: their stamp, when, the video sent before them,
   * and when the first of the video sent since the ping before them went (NaN: none).
   */
  const probes: { stamp: number; at: number; before: number; first: number }[] = [];
  /** Pings sent before this share's video started time no queue of this share (uplinkReset). */
  let probesFrom = -Infinity;
  /** The pings still out that time this share's link: sent since its video started, not given up. */
  const timing = (now: number) => probes.filter((p) => p.at >= probesFrom && now - p.at < PROBE_LOST_MS);
  /**
   * How long the oldest ping still out has waited past the link's least: video waits in the
   * socket ahead of it that long at least, which counts for the sharer's gate as the pacer's
   * own queue does. Before anything is found (a slow start, a link that carries less), it
   * keeps voice from going behind more than PACE_GATE_MS of video, rate or no rate.
   */
  const socketWaitMs = (now: number) => {
    const oldest = timing(now)[0];
    return oldest ? Math.max(0, now - oldest.at - uplink.least()) : 0;
  };
  /**
   * Our camera's frame on its way, its records let into the socket behind the share's and only
   * while the socket holds TUNNEL_CAMERA_BACKLOG at most (cam-a review F3): voice waits behind no
   * more of a camera than that, where a 20-30 KB keyframe in one go was 80-120 ms of it on a
   * 2 Mbit/s uplink. One frame at a time (`cameraRoom`); it goes whole, as the share's, and counts
   * in the video the pings time (`sentVideo`).
   */
  let cameraBody: Uint8Array | null = null;
  let cameraOff = 0;
  const camera = {
    empty: () => cameraBody === null,
    push(body: Uint8Array) {
      cameraBody = body;
      cameraOff = 0;
    },
    /** Its records while the socket has room for them; true once none is left. */
    letOut(): boolean {
      while (cameraBody !== null && ws.bufferedAmount <= TUNNEL_CAMERA_BACKLOG) {
        const body = cameraBody;
        const len = cameraOff + 2 <= body.length ? (body[cameraOff] << 8) | body[cameraOff + 1] : 0;
        if (len === 0 || cameraOff + 2 + len > body.length) {
          cameraBody = null;
          break;
        }
        send(body.subarray(cameraOff + 2, cameraOff + 2 + len));
        cameraOff += 2 + len;
        // On the link as the share's video is: what the pings time is the link's whole rate,
        // or the share would be paced under it by what the camera sends, yielding to the camera
        sentVideo += len;
        if (Number.isNaN(firstSince)) firstSince = performance.now();
        if (cameraOff >= body.length) cameraBody = null;
      }
      return cameraBody === null;
    },
  };
  const letOut = (): boolean => {
    if (closed) {
      pacer.clear();
      cameraBody = null;
      return true;
    }
    const now = performance.now();
    const rate = uplink.rate(now);
    if (rate !== pacer.rateBps()) {
      if (TRACED && rate === 0 && uplink.paced() === false && uplink.probeCount > 0) {
        console.info(`uplink probe ${uplink.probeCount}: unpaced again after ${Math.round(pacer.rateBps() / 1000)} kbps`);
      }
      pacer.setRate(rate, now);
    }
    for (const { bytes } of pacer.take(now)) {
      let off = 0;
      while (off + 2 <= bytes.length) {
        const len = (bytes[off] << 8) | bytes[off + 1];
        off += 2;
        if (len === 0 || off + len > bytes.length) break;
        send(bytes.subarray(off, off + len));
        off += len;
        sentVideo += len;
        if (Number.isNaN(firstSince)) firstSince = now;
      }
    }
    if (!pacer.empty()) {
      uplink.binding(now);
      return false;
    }
    // The camera behind the share's frames, whatever the pacer's rate
    return camera.letOut();
  };
  const pace = paceOn(letOut);

  ws.onmessage = (ev: MessageEvent<ArrayBuffer>) => {
    armWatchdog();
    answered();
    const bytes = new Uint8Array(ev.data);
    if (bytes.length === 0) return;
    if (bytes[0] === 0x00) pushControl(bytes.subarray(1));
    else if (bytes[0] === 0x13 || bytes[0] === 0x14 || bytes[0] === CAMERA_DELTA || bytes[0] === CAMERA_KEY) {
      handlers.onVideoPacket(bytes);
    }
    else handlers.onDatagram(bytes);
  };
  ws.onclose = (ev) => finish(ev.code === 1000 ? "Server closed connection" : `Connection lost (code ${ev.code})`);
  armWatchdog();

  /** The socket's backlog right after our last write, and when it was last seen to move: a
   *  socket that took nothing for MEDIA_MAX_AGE_MS would only deliver our voice stale. */
  let afterWrite = 0;
  let movedAt = performance.now();
  const send = (data: Uint8Array) => {
    try {
      // Frames are never over a SharedArrayBuffer; TypeScript 6 types send() for ArrayBuffer views only
      ws.send(data as Uint8Array<ArrayBuffer>);
      afterWrite = ws.bufferedAmount;
    } catch (e) {
      finish(`Write error: ${message(e)}`);
    }
  };
  /** Whether the socket has taken nothing for MEDIA_MAX_AGE_MS while holding a backlog. */
  const stuck = (now: number): boolean => {
    const backlog = ws.bufferedAmount;
    if (backlog === 0 || backlog < afterWrite) movedAt = now;
    afterWrite = Math.min(afterWrite, backlog);
    return now - movedAt > MEDIA_MAX_AGE_MS;
  };

  return {
    tcp: true,
    // Past what voice still goes behind: video and voice share this queue, so it may
    // never be quite empty during a share
    controlBacklog: () => (ws.bufferedAmount > TUNNEL_MAX_DELTA_BACKLOG ? 1 : 0),
    sendControl(payload) {
      if (closed) return;
      const framed = new Uint8Array(4 + payload.length);
      new DataView(framed.buffer).setUint32(0, payload.length);
      framed.set(payload, 4);
      // A control message may be 64 KiB: tagged chunks of the byte stream
      for (let off = 0; off < framed.length; off += TUNNEL_CONTROL_CHUNK) {
        const chunk = framed.subarray(off, off + TUNNEL_CONTROL_CHUNK);
        const message = new Uint8Array(1 + chunk.length);
        message.set(chunk, 1);
        send(message);
      }
    },
    sendDatagram(bytes) {
      // A WebSocket cannot send voice ahead of the video queued before it,
      // so behind more than a delta's backlog it is dropped instead — late
      // voice is lost voice, as on UDP. So is voice behind a socket that has
      // not moved for MEDIA_MAX_AGE_MS: a stalled link would otherwise hold
      // seconds of it and play them late (the backlog bound alone is 8 s of
      // voice when nothing else is sent)
      if (closed || ws.bufferedAmount > TUNNEL_MAX_DELTA_BACKLOG) return;
      // A ping goes anyway: it times the link, the stall included
      if (bytes[0] !== PING && stuck(performance.now())) return;
      send(bytes);
      if (bytes[0] === PING) awaitAnswer();
    },
    sendVideoFrame(body, key) {
      if (closed) return false;
      // The socket's own backlog only: what the pacer holds is bounded in time by the sharer
      // (PACE_GATE_MS), and counted in bytes it refused deltas on a link with room
      if (ws.bufferedAmount > (key ? TUNNEL_MAX_KEY_BACKLOG : TUNNEL_MAX_DELTA_BACKLOG)) return false;
      lastVideoAt = performance.now();
      // A keyframe that is a burst among the share's frames leaves over two of the link's round
      // trips (its pings' least), not at once
      pacer.push(body, null, key ? keySpreadMs(uplink.least(), body.length, handed.meanBytes(lastVideoAt)) : 0);
      handed.add(body.length, lastVideoAt);
      pace();
      return true;
    },
    datagramsPending: () => 0,
    // One queue for all: a camera's frame only into a socket that is near empty, with nothing
    // of the share's waiting for the pacer, nothing of its last frame still to go, and no ping
    // still out past the link's least by more than a camera's ack margin: the link is queued
    // there, as a camera frame acked that late is on WebTransport (camera-rules.ts
    // cameraInFlightCap), so the camera yields and steps down before the share has to
    cameraRoom: () =>
      !closed &&
      pacer.empty() &&
      camera.empty() &&
      ws.bufferedAmount <= TUNNEL_CAMERA_BACKLOG &&
      socketWaitMs(performance.now()) <= CAMERA_ACK_MARGIN_MS,
    sendCameraFrame(body) {
      if (closed || !camera.empty()) return false;
      lastVideoAt = performance.now();
      camera.push(body);
      pace();
      return true;
    },
    videoBacklog: () => (ws.bufferedAmount > 0 || !pacer.empty() ? 1 : 0),
    videoQueuedMs: () => pacer.queuedMs(performance.now()) + socketWaitMs(performance.now()),
    uplinkQueuedAt: () => uplink.queuedAt,
    uplinkLeast: () => uplink.least(),
    uplinkReset() {
      uplink.reset(sentVideo);
      handed.reset();
      probesFrom = performance.now();
      // The last share's video, sent after its last ping, is not this share's first
      firstSince = NaN;
    },
    uplinkTick() {
      if (closed) return false;
      const now = performance.now();
      // A ping or its pong the relay dropped is not coming: past PROBE_LOST_MS it times nothing
      // (a queue that long was found while it was younger). Kept to know its pong if it comes.
      uplink.pending(
        timing(now).map((p) => now - p.at),
        now,
      );
      pace();
      // Timed while video goes out, not over a still screen
      return now - lastVideoAt < 1000 && now - lastProbeAt >= PROBE_EVERY_MS;
    },
    sendProbe(bytes, stamp) {
      if (closed) return;
      // Never dropped behind a backlog, as sendDatagram drops voice: the backlog is what it times
      lastProbeAt = performance.now();
      probes.push({ stamp, at: lastProbeAt, before: sentVideo, first: firstSince });
      firstSince = NaN;
      if (probes.length > 16) probes.shift();
      send(bytes);
      awaitAnswer();
    },
    uplinkPong(stamp, rttMs) {
      const now = performance.now();
      const i = probes.findIndex((p) => p.stamp === stamp);
      if (i < 0) {
        // The keepalive's: with no video of ours ahead of it, the link's least
        if (now - lastVideoAt > 2000) uplink.base(rttMs, now);
        return false;
      }
      const probe = probes[i];
      // Answered in order: any older one is not coming (the relay may drop a ping). Each ping
      // since the one answered before says when video first went after the ping before it; an
      // older share's ping (its pong dropped) says nothing of this share's video
      const first = probes.slice(0, i + 1).find((p) => p.at >= probesFrom && !Number.isNaN(p.first))?.first ?? NaN;
      probes.splice(0, i + 1);
      if (probe.at >= probesFrom) uplink.sample(now - probe.at, probe.before, now, first);
      return true;
    },
    uplinkFinds: () => uplink.finds,
    allowQuiet(ms) {
      if (closed) return;
      idleMs = Math.max(ms, IDLE_TIMEOUT_MS);
      armWatchdog();
      answered();
    },
    async close() {
      if (closed) return;
      closed = true;
      clearTimeout(watchdog);
      clearTimeout(unanswered);
      // Messages already queued (the Disconnect) go out ahead of the Close
      ws.onclose = null;
      ws.close(1000);
    },
  };
}

/**
 * Fetch a share from a media edge: a WebTransport session to its `/voipc-view`,
 * trusting only a certificate of `hashes` (the relay named them with the edge),
 * then the viewer's hello with `ticket`. Resolves at the edge's `Ready`; rejects
 * when the handshake, the hello or the Ready fails or takes longer than its 5 s.
 *
 * From then on the edge's video streams and datagrams come as from the relay.
 * The app sends it nothing more: keyframe asks and loss reports go to the
 * relay. No watchdog here: what counts as a silent edge is the caller's
 * (edge-view.ts), by whole decrypted frames rather than bytes.
 */
export async function openEdgeView(
  host: string,
  port: number,
  hashes: ArrayLike<number>[],
  ticket: ArrayLike<number>,
  handlers: EdgeViewHandlers,
  codec: EdgeViewCodec,
): Promise<EdgeViewLink> {
  const urlHost = host.includes(":") ? `[${host}]` : host;
  // Copies: the decoded message is the relay's, and the hashes must be plain buffers
  const pins = hashes.map((h) => Uint8Array.from(h));
  const wt = await openSession(urlHost, port, VIEW_PATH, pins, EDGE_STEP_MS);

  let closed = false;
  let ready = false;
  let answered: { resolve(): void; reject(e: Error): void } = { resolve() {}, reject() {} };
  const readyAt = new Promise<void>((resolve, reject) => void (answered = { resolve, reject }));
  // Nobody waits on it once the hello step has given up
  readyAt.catch(() => {});

  const finish = (reason: string) => {
    if (closed) return;
    closed = true;
    try {
      wt.close();
    } catch {
      // already closed
    }
    if (ready) handlers.onClosed(reason);
    else answered.reject(new Error(reason));
  };
  const onFrame = (payload: Uint8Array) => {
    if (closed) return;
    let msg: unknown;
    try {
      msg = codec.decodeEdgeViewMsg(payload);
    } catch {
      return finish("The edge sent something this app cannot read");
    }
    if (msg === "Ready" && !ready) {
      ready = true;
      void readDatagrams(wt.datagrams.readable, handlers);
      void readVideoStreams(wt.incomingUnidirectionalStreams, handlers);
      answered.resolve();
      return;
    }
    const ended = (msg as { Ended?: { reason?: unknown } } | null)?.Ended;
    finish(ended ? `The edge ended the view: ${String(ended.reason)}` : "The edge said something out of turn");
  };

  wt.closed.then(
    () => finish("The edge closed the connection"),
    (e) => finish(`The edge's connection failed: ${message(e)}`),
  );
  try {
    await withTimeout(
      (async () => {
        const bidi: WebTransportBidirectionalStream = await wt.createBidirectionalStream();
        void readControl(bidi.readable, controlFramer(onFrame, finish), () => {}, finish, "The edge closed the view");
        // Its send side stays open: an edge may take a finished stream for a viewer gone
        const writer = (bidi.writable as WritableStream<Uint8Array>).getWriter();
        await writer.write(codec.encodeViewerHello(Uint8Array.from(ticket)));
        await readyAt;
      })(),
      EDGE_STEP_MS,
      "Timed out waiting for the edge's Ready",
    );
  } catch (e) {
    finish(message(e));
    throw e;
  }
  return {
    close() {
      if (closed) return;
      closed = true;
      try {
        wt.close();
      } catch {
        // already closed
      }
    },
  };
}

async function fetchBridgeInfo(origin: string): Promise<BridgeInfo> {
  let res: Response;
  try {
    res = await fetch(`${origin}/wt.json`, { cache: "no-store", signal: AbortSignal.timeout(CONNECT_TIMEOUT_MS) });
  } catch (e) {
    throw new Error(
      `Could not reach ${origin} (${message(e)}) — is the server's certificate trusted by this browser?`,
    );
  }
  if (!res.ok) throw new Error(`${origin}/wt.json returned HTTP ${res.status}`);
  let json: { port?: unknown; hash?: unknown; tcp?: unknown };
  try {
    json = await res.json();
  } catch {
    throw new Error(`Invalid wt.json from ${origin}`);
  }
  const { port, hash, tcp } = json ?? {};
  if (
    typeof port !== "number" || !Number.isInteger(port) || port < 1 || port > 65535 ||
    typeof hash !== "string" || !/^[0-9a-f]{64}$/i.test(hash)
  ) {
    throw new Error(`Invalid wt.json from ${origin}`);
  }
  // Absent on a server from before the fallback
  return { port, hash: hexToBytes(hash), tcp: tcp === true };
}

/** A WebTransport session to `path`, trusting only a certificate of these hashes. */
async function openSession(
  urlHost: string,
  port: number,
  path: string,
  hashes: Uint8Array<ArrayBuffer>[],
  timeoutMs: number,
): Promise<WebTransport> {
  const wt = new WebTransport(`https://${urlHost}:${port}${path}`, {
    serverCertificateHashes: hashes.map((value) => ({ algorithm: "sha-256", value })),
  });
  // A failed handshake also rejects `closed`; the caller attaches the real handler.
  wt.closed.catch(() => {});
  try {
    await withTimeout(wt.ready, timeoutMs, "Timed out in WebTransport handshake");
  } catch (e) {
    wt.close();
    throw e;
  }
  return wt;
}

/** Control-stream bytes in, whole control payloads out (u32 BE length prefix). */
function controlFramer(
  onFrame: (payload: Uint8Array) => void,
  finish: (reason: string) => void,
): (chunk: Uint8Array) => void {
  let buf: Uint8Array = new Uint8Array(0);
  return (chunk) => {
    buf = buf.length === 0 ? chunk : concat(buf, chunk);
    let off = 0;
    while (buf.length - off >= 4) {
      const len = readU32(buf, off);
      if (len > MAX_MSG_SIZE) {
        finish(`Protocol error: message too large (${len} bytes)`);
        return;
      }
      if (buf.length - off < 4 + len) break;
      onFrame(buf.subarray(off + 4, off + 4 + len));
      off += 4 + len;
    }
    if (off > 0) buf = buf.slice(off);
  };
}

async function readControl(
  readable: ReadableStream,
  pushControl: (chunk: Uint8Array) => void,
  armWatchdog: () => void,
  finish: (reason: string) => void,
  closedReason = "Server closed connection",
): Promise<void> {
  const reader = (readable as ReadableStream<Uint8Array>).getReader();
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) {
        finish(closedReason);
        return;
      }
      armWatchdog();
      pushControl(value);
    }
  } catch (e) {
    finish(`Read error: ${message(e)}`);
  }
}

async function readDatagrams(readable: ReadableStream, handlers: Pick<TransportHandlers, "onDatagram">): Promise<void> {
  const reader = (readable as ReadableStream<Uint8Array>).getReader();
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      if (value.length > 0) handlers.onDatagram(value);
    }
  } catch {
    // Session closed; `closed` reports the reason.
  }
}

async function readVideoStreams(streams: ReadableStream, handlers: Pick<TransportHandlers, "onVideoPacket">): Promise<void> {
  const reader = (streams as ReadableStream<ReadableStream<Uint8Array>>).getReader();
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      // Every frame stream is read as it comes, not after the one before it: the browser hands
      // streams over as their first bytes arrive, which is not frame order, and the assembler
      // puts frames back in order by id (it waits a bounded time for a missing one).
      void readVideoFrame(value, handlers);
    }
  } catch {
    // Session closed; `closed` reports the reason.
  }
}

/** Packets are handed on as they arrive: waiting for the frame's FIN would add
 *  its whole transmission time to the latency (voipc_protocol::video::RecordReader). */
async function readVideoFrame(
  stream: ReadableStream<Uint8Array>,
  handlers: Pick<TransportHandlers, "onVideoPacket">,
): Promise<void> {
  const reader = stream.getReader();
  let pending: Uint8Array<ArrayBufferLike> = new Uint8Array(0);
  let total = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      total += value.length;
      if (total > MAX_FRAME_STREAM_BYTES) {
        await reader.cancel();
        return;
      }
      const data = pending.length === 0 ? value : concat(pending, value);
      let off = 0;
      while (off + 2 <= data.length) {
        const len = (data[off] << 8) | data[off + 1];
        if (len === 0 || len > MAX_STREAM_RECORD_SIZE) {
          await reader.cancel(); // record boundaries are lost, the frame is junk
          return;
        }
        if (off + 2 + len > data.length) break; // the rest is still in flight
        handlers.onVideoPacket(data.subarray(off + 2, off + 2 + len));
        off += 2 + len;
      }
      pending = off === 0 ? data : data.slice(off);
    }
  } catch {
    // Stream reset by the server: the frame is lost, the assembler requests a keyframe.
  }
}

function withTimeout<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(what)), ms);
    p.then(
      (v) => {
        clearTimeout(timer);
        resolve(v);
      },
      (e) => {
        clearTimeout(timer);
        reject(e);
      },
    );
  });
}

function readU32(buf: Uint8Array, off: number): number {
  return ((buf[off] << 24) | (buf[off + 1] << 16) | (buf[off + 2] << 8) | buf[off + 3]) >>> 0;
}

function concat(a: Uint8Array, b: Uint8Array): Uint8Array {
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(2 * i, 2 * i + 2), 16);
  }
  return out;
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}
