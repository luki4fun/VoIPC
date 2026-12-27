// The apps' camera tiles (1.17): each camera we watch drawn on the canvas that person's tile handed
// over (stores/camera.ts `setCameraCanvas`). The app decodes a tile itself and sends a JPEG per
// picture (client/src-tauri/src/network/camera_view.rs, `camera-picture`: where the app's WebView
// does not decode, view_queue.rs `host_decodes`, and for a codec it does not decode); a tile in a
// codec the WebView offered (`set_view_decoder`) it announces instead (`camera-pull`), and the
// frames of every such tile come over the app's own URI scheme in one pull (view_queue.rs
// `/cameras`), each tile's into a VideoSink of its own, as the share's (native-view.ts). The
// browser draws its own (web/backend/camera-view.ts). Every 2 s the app is told what reached the
// page and what it drew, for its `camera view:` line, and what it drew of each tile it decodes,
// for that tile's stats.

import { markTall } from "./picture-shape.js";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { probeCodec, VideoSink, type ShareCodec, type SinkHost } from "./video-sink.js";
import { GAP, HIDE, KEY, records, tileSections } from "./frame-records.js";
import { CAMERA_VIEW_PIXELS_MAX } from "./camera-rules.js";
import { cameraStalled } from "./camera-stage-rules.js";
import { gapHoldsForKey } from "./share-rules.js";
import { setCameraStalled } from "./stores/camera-stall.js";
import { pageShown } from "./stores/page-shown.js";

/** How often each tile is looked at for a camera that stopped sending. */
const STALL_LOOK_MS = 1_000;
/** How often the page tells the app what it drew. */
const REPORT_MS = 2_000;
/** Pulls that failed in a row before the app's decoder takes every tile back: one scheme carries
 *  them all, so one that fails fails them all. */
const MOST_FAILED_PULLS = 3;

interface Tile {
  /** The server whose call this tile is in: a picture from another is never drawn on it. */
  server: string | null;
  canvas: HTMLCanvasElement;
  /** Its first picture is on the canvas: the tile shows it from then on. */
  drew: () => void;
  shown: boolean;
  /** A picture is being decoded for it; `next` waits behind it (only the newest). */
  busy: boolean;
  next: string | null;
  /** When its camera's latest picture came, drawn or not; before the first, when the canvas did. */
  last: number;
}

const tiles = new Map<number, Tile>();
/** The tiles this WebView decodes, by person. */
const pulls = new Map<number, Pull>();
/** The tiles the one pull names, by the generation the app gave each: those whose decoder opened. */
const pulled = new Map<number, Pull>();
/** The one pull runs: a tile that joins is in its next request. */
let pulling = false;
let listening = false;
let came = 0;
let drawn = 0;
let since = 0;

/**
 * Hands `user`'s tile canvas, in the call on `server`, to the drawer (null: the tile went). `drew`
 * is called once the first picture is on this canvas, as the browser backend's `camera-frame`.
 */
export function setNativeCameraCanvas(
  server: string | null,
  user: number,
  canvas: HTMLCanvasElement | null,
  drew: () => void,
): void {
  if (!canvas) {
    const gone = tiles.get(user);
    if (gone) tellStalled(gone, user, false);
    tiles.delete(user);
    pulls.get(user)?.sink?.setCanvas(null);
    return;
  }
  const t = tiles.get(user);
  if (t?.canvas === canvas && t.server === server) return;
  tiles.set(user, { server, canvas, drew, shown: false, busy: false, next: null, last: performance.now() });
  pulls.get(user)?.sink?.setCanvas(canvas);
  listenOnce();
}

/** The app hands `user`'s tile to this WebView (`camera-pull`): its frames, pulled under `gen`. */
export function startCameraPull(user: number, gen: number, codec: ShareCodec): void {
  pulls.get(user)?.stop();
  const pull = new Pull(user, gen, codec);
  pulls.set(user, pull);
  listenOnce();
  void pull.open();
}

function listenOnce(): void {
  if (listening) return;
  listening = true;
  since = performance.now();
  void listen<{ server: string; user_id: number; url: string }>("camera-picture", (e) =>
    picture(e.payload.server, e.payload.user_id, e.payload.url),
  );
  setInterval(report, REPORT_MS);
  setInterval(lookForStalled, STALL_LOOK_MS);
  // On no screen no camera is watched: each clock starts over when the page is back
  pageShown.subscribe(() => {
    for (const user of tiles.keys()) pictureCame(user);
  });
}

function lookForStalled(): void {
  if (!get(pageShown)) return;
  const now = performance.now();
  for (const [user, t] of tiles) tellStalled(t, user, cameraStalled(t.last, now));
}

/** A picture of `user`'s camera reached the page. */
function pictureCame(user: number): void {
  const t = tiles.get(user);
  if (!t) return;
  t.last = performance.now();
  tellStalled(t, user, false);
}

function tellStalled(t: Tile, user: number, stalled: boolean): void {
  if (t.server !== null) setCameraStalled(t.server, user, stalled);
}

/** The first picture on a tile's canvas: the tile shows it from then on. */
function shown(user: number): void {
  const t = tiles.get(user);
  if (t && !t.shown) {
    t.shown = true;
    t.drew();
  }
}

function picture(server: string, user: number, url: string): void {
  const t = tiles.get(user);
  // User ids are per server: a late picture of the call's last server is not this person's (EB E5)
  if (!t || t.server !== server) return;
  came++;
  pictureCame(user);
  if (t.busy) {
    // The picture still decoding is older: only the newest waits behind it
    t.next = url;
    return;
  }
  void draw(user, t, url);
}

async function draw(user: number, t: Tile, url: string): Promise<void> {
  t.busy = true;
  try {
    const img = new Image();
    img.src = url;
    await img.decode();
    // The tile went, or got another canvas, while it decoded
    if (tiles.get(user) !== t) return;
    const { canvas } = t;
    const w = img.naturalWidth;
    const h = img.naturalHeight;
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
      markTall(canvas, w, h);
    }
    canvas.getContext("2d")?.drawImage(img, 0, 0, w, h);
    drawn++;
    shown(user);
  } catch {
    // A picture that does not decode is skipped; the next one comes
  } finally {
    t.busy = false;
    const next = t.next;
    t.next = null;
    if (next !== null && tiles.get(user) === t) void draw(user, t, next);
  }
}

/**
 * The one pull of every tile this WebView decodes: one request in flight, which names each tile
 * and whether its sink waits for a keyframe; the answer holds a section per tile, its frames or
 * that the app ended it. A tile that joins or leaves meanwhile is in or out of the next request;
 * with no tile left it stops, and the next tile starts it again.
 */
async function pullCameras(): Promise<void> {
  pulling = true;
  const base = convertFileSrc("cameras", "voipcframe");
  let failed = 0;
  try {
    while (pulled.size > 0) {
      const asked = [...pulled.values()];
      let body: Uint8Array<ArrayBuffer> | null = null;
      try {
        const r = await fetch(`${base}?t=${asked.map((p) => p.ask()).join(",")}`, { cache: "no-store" });
        // A tile the app ended comes as its section; anything else (410: the app could read no tile
        // the pull named) is a failed pull, which hands the tiles back to the app if it lasts
        if (r.status !== 200 && r.status !== 204) throw new Error(`status ${r.status}`);
        if (r.status === 200) body = new Uint8Array(await r.arrayBuffer());
      } catch (e) {
        // Frames the app handed over and this page never got: each tile's chain is broken
        for (const p of asked) p.lost();
        if (++failed >= MOST_FAILED_PULLS) {
          for (const p of [...pulled.values()]) p.fallBack(`its frames do not come through: ${e}`);
          return;
        }
        await new Promise((ok) => setTimeout(ok, 100));
        continue;
      }
      failed = 0;
      if (!body) continue; // 204: the app waited for a frame already
      for (const s of tileSections(body)) {
        // A tile that left while the request was out takes nothing of it
        const p = pulled.get(s.gen);
        if (!p) continue;
        if (s.gone) p.end();
        else p.take(s.records);
      }
    }
  } finally {
    pulling = false;
  }
}

/**
 * One tile this WebView decodes: its codec probed, then a VideoSink of its own on the tile's
 * canvas, fed by the one pull (`pullCameras`). The app ends it (`gone`) when the tile closes: off
 * screen, the camera off, another room, the connection gone.
 */
class Pull implements SinkHost {
  sink: VideoSink | null = null;
  private stopped = false;
  readonly user: number;
  readonly gen: number;
  private readonly codec: ShareCodec;
  /** Pictures drawn since the last report, and `(width << 16) | height` of the last one. */
  drew = 0;
  resolution = 0;

  constructor(user: number, gen: number, codec: ShareCodec) {
    this.user = user;
    this.gen = gen;
    this.codec = codec;
  }

  /** Out of the one pull's next request, its sink closed. */
  stop(): void {
    this.stopped = true;
    if (pulled.get(this.gen) === this) pulled.delete(this.gen);
    this.sink?.close();
    this.sink = null;
  }

  end(): void {
    this.stop();
    if (pulls.get(this.user) === this) pulls.delete(this.user);
  }

  /** Its decoder opened, it joins the one pull (started again if no tile had it running). */
  async open(): Promise<void> {
    const name = await probeCodec(this.codec);
    if (this.stopped) return;
    if (!name) return this.fallBack("no WebCodecs decoder for it here");
    this.sink = new VideoSink(this, name, CAMERA_VIEW_PIXELS_MAX);
    this.sink.setCanvas(tiles.get(this.user)?.canvas ?? null);
    pulled.set(this.gen, this);
    if (!pulling) void pullCameras();
  }

  /** This tile in the pull's request: its generation, and whether its sink waits for a key. */
  ask(): string {
    return `${this.gen}.${this.sink?.waitingForKey ? 1 : 0}`;
  }

  /** Its frames from one answer, in order. */
  take(body: Uint8Array<ArrayBuffer>): void {
    for (const f of records(body)) {
      if (this.stopped || !this.sink) return;
      const key = (f.flags & KEY) !== 0;
      // A keyframe needs nothing before it (as the browser's tiles)
      if (f.flags & GAP && gapHoldsForKey(key)) this.sink.lost();
      came++;
      pictureCame(this.user);
      // The sender's stamp (not authenticated) is only the playout clock's hint; a frame the app
      // marks HIDE is decoded and not drawn: the tile gives way to a share drawn behind
      this.sink.push(f.data, key, f.seq, f.captured, (f.flags & HIDE) === 0);
    }
  }

  /** Frames went missing before the next one: the picture holds until a keyframe. */
  lost(): void {
    if (!this.stopped) this.sink?.lost();
  }

  /** The app's own decoder takes this tile over from its next keyframe. */
  fallBack(why: string): void {
    console.warn(`camera ${this.user}: back to the app's decoder, ${why}`);
    this.end();
    invoke("camera_view_fallback", { userId: this.user, gen: this.gen }).catch(() => {});
  }

  requestKeyframe(): void {
    // The next pull says so (`.1` while the sink waits for one); the app asks the sender
  }

  failed(why: "unsupported" | "too-large"): void {
    this.fallBack(why === "too-large" ? "its picture is larger than VoIPC shows" : "its decoder fails on every keyframe");
  }

  drawn(_timestamp: number, width: number, height: number): void {
    drawn++;
    this.drew++;
    this.resolution = (((width & 0xffff) << 16) | (height & 0xffff)) >>> 0;
    shown(this.user);
  }
}

/** What the page drew of each tile it decodes since the last report, for the tiles' stats. */
function pageTiles(): { user_id: number; gen: number; drew: number; resolution: number }[] {
  const out = [...pulls.values()]
    .filter((p) => p.drew > 0)
    .map((p) => ({ user_id: p.user, gen: p.gen, drew: p.drew, resolution: p.resolution }));
  for (const p of pulls.values()) p.drew = 0;
  return out;
}

function report(): void {
  const now = performance.now();
  const span = Math.round(now - since);
  since = now;
  if (came === 0 && drawn === 0) return;
  invoke("report_camera_view", { spanMs: span, came, drew: drawn, tiles: pageTiles() }).catch(() => {});
  came = 0;
  drawn = 0;
}
