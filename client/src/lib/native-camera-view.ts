// The apps' camera tiles (1.17): each camera we watch drawn on the canvas that person's tile handed
// over (stores/camera.ts `setCameraCanvas`). The app decodes a tile itself and sends a JPEG per
// picture (client/src-tauri/src/network/camera_view.rs, `camera-picture`: where the app's WebView
// does not decode, view_queue.rs `host_decodes`, and for a codec it does not decode); a tile in a
// codec the WebView offered (`set_view_decoder`) it announces instead (`camera-pull`), and its
// frames are pulled over the app's own URI scheme (view_queue.rs `/camera`) into a VideoSink of
// the tile's own, as the share's (native-view.ts). The browser draws its own
// (web/backend/camera-view.ts). Every 2 s the app is told what reached the page and what it drew,
// for its `camera view:` line, and what it drew of each tile it decodes, for that tile's stats.

import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { probeCodec, VideoSink, type ShareCodec, type SinkHost } from "./video-sink.js";
import { GAP, HIDE, KEY, records } from "./frame-records.js";
import { gapHoldsForKey } from "./share-rules.js";

/** How often the page tells the app what it drew. */
const REPORT_MS = 2_000;
/** Pulls of a tile that failed in a row before the app's decoder takes it back. */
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
}

const tiles = new Map<number, Tile>();
/** The tiles this WebView decodes, by person. */
const pulls = new Map<number, Pull>();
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
    tiles.delete(user);
    pulls.get(user)?.sink?.setCanvas(null);
    return;
  }
  const t = tiles.get(user);
  if (t?.canvas === canvas && t.server === server) return;
  tiles.set(user, { server, canvas, drew, shown: false, busy: false, next: null });
  pulls.get(user)?.sink?.setCanvas(canvas);
  listenOnce();
}

/** The app hands `user`'s tile to this WebView (`camera-pull`): its frames, pulled under `gen`. */
export function startCameraPull(user: number, gen: number, codec: ShareCodec): void {
  pulls.get(user)?.stop();
  const pull = new Pull(user, gen, codec);
  pulls.set(user, pull);
  listenOnce();
  void pull.run();
}

function listenOnce(): void {
  if (listening) return;
  listening = true;
  since = performance.now();
  void listen<{ server: string; user_id: number; url: string }>("camera-picture", (e) =>
    picture(e.payload.server, e.payload.user_id, e.payload.url),
  );
  setInterval(report, REPORT_MS);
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
 * One tile this WebView decodes: its frames pulled from the app, one pull in flight, into its own
 * VideoSink on the tile's canvas. The app ends it (410) when the tile closes: off screen, the
 * camera off, another room, the connection gone.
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

  stop(): void {
    this.stopped = true;
    this.sink?.close();
    this.sink = null;
  }

  private end(): void {
    this.stop();
    if (pulls.get(this.user) === this) pulls.delete(this.user);
  }

  async run(): Promise<void> {
    const name = await probeCodec(this.codec);
    if (this.stopped) return;
    if (!name) return this.fallBack("no WebCodecs decoder for it here");
    this.sink = new VideoSink(this, name);
    this.sink.setCanvas(tiles.get(this.user)?.canvas ?? null);
    const base = convertFileSrc("camera", "voipcframe");
    let failed = 0;
    while (!this.stopped && this.sink) {
      let r: Response;
      try {
        r = await fetch(`${base}?gen=${this.gen}&key=${this.sink.waitingForKey ? 1 : 0}`, { cache: "no-store" });
      } catch (e) {
        if (++failed >= MOST_FAILED_PULLS) return this.fallBack(`its frames do not come through: ${e}`);
        await new Promise((ok) => setTimeout(ok, 100));
        continue;
      }
      failed = 0;
      // The tile closed
      if (r.status === 410) return this.end();
      if (r.status !== 200) continue; // 204: the app waited for a frame already
      const body = new Uint8Array(await r.arrayBuffer());
      for (const f of records(body)) {
        if (this.stopped || !this.sink) return;
        const key = (f.flags & KEY) !== 0;
        // A keyframe needs nothing before it (as the browser's tiles)
        if (f.flags & GAP && gapHoldsForKey(key)) this.sink.lost();
        came++;
        // The sender's stamp (not authenticated) is only the playout clock's hint; a frame the app
        // marks HIDE is decoded and not drawn: the tile gives way to a share drawn behind
        this.sink.push(f.data, key, f.seq, f.captured, (f.flags & HIDE) === 0);
      }
    }
  }

  /** The app's own decoder takes this tile over from its next keyframe. */
  private fallBack(why: string): void {
    console.warn(`camera ${this.user}: back to the app's decoder, ${why}`);
    this.end();
    invoke("camera_view_fallback", { userId: this.user, gen: this.gen }).catch(() => {});
  }

  requestKeyframe(): void {
    // The next pull says so (`key=1` while the sink waits for one); the app asks the sender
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
