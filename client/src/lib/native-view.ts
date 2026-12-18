// The apps' WebCodecs viewer (1.13 Android, decision D1; 1.17 the desktop where its host rule
// says so, view_queue.rs `host_decodes`): pulls the frames the Rust side put together
// (client/src-tauri/src/view_queue.rs) over the app's own URI scheme, one pull in flight, and
// hands them to a VideoSink that draws to the <canvas> of the window that shows the share: the
// stream view's, or the share's pop-out's, which takes the share over (`takeShareView`) and
// tells the main window when its pull ends the share as too large (`tellMainWindowTooLarge`). A
// `watching-screenshare` event that says `view: "webview"` starts it. A WebView that cannot
// decode that share after all hands it back to the native decoder (`view_fallback`), whose
// JPEG pictures the <img> shows as before.

import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { emitTo } from "@tauri-apps/api/event";
import { writable } from "svelte/store";
import { decodableCodecs, probeCodec, VideoSink, type ShareCodec, type SinkHost } from "./video-sink.js";
import { frameCame, frameDrawn, setViewResolution, viewStarts } from "./view-timing.js";
import { viewStats } from "./share-view-stats.js";
import { GAP, KEY, records } from "./frame-records.js";
import { pageSoundOffset } from "./playout-rules.js";

/** Pulls that failed in a row before the share goes back to the native decoder. */
const MOST_FAILED_PULLS = 3;

/** How often the app is asked where the share's sound stands (row 5.6). */
const SOUND_ASK_MS = 200;
/** An answer older than this is no longer where the sound stands. */
const SOUND_FRESH_MS = 1_000;

/** The stream view draws to its canvas: a watch through the WebView is on. */
export const canvasView = writable(false);

let canvas: HTMLCanvasElement | null = null;
let current: Pull | null = null;

/** The stream view's canvas, or null when it goes. */
export function setNativeCanvas(c: HTMLCanvasElement | null): void {
  canvas = c;
  current?.sink?.setCanvas(c);
}

/**
 * Tells the app which codecs this WebView decodes: its watches of those come here. Only where
 * the app says this host's WebView decodes well and safely (view_queue.rs `host_decodes`): a
 * WebKitGTK that renders without DMA-BUF loses the whole page to a decoder probe.
 */
export async function offerWebViewDecoding(): Promise<void> {
  const wanted = await invoke<boolean>("view_decoder_wanted").catch(() => false);
  if (!wanted) return;
  const codecs = await decodableCodecs();
  await invoke("set_view_decoder", { codecs }).catch((e) => console.warn("set_view_decoder:", e));
}

export interface PullEvents {
  /** The first picture is on the canvas. */
  first(): void;
  /** The share cannot be shown: its picture is larger than VoIPC shows. */
  tooLarge(): void;
}

/**
 * Whose share it is, and whether its sharer stamps sound and picture off one clock
 * (`same_clock`, protocol 28): only then is the picture held to its sound (row 5.6).
 */
export interface PullSync {
  sharer: number;
  sameClock: boolean;
}

/** A watch through the WebView: `gen` from its `watching-screenshare` event. */
export function startPull(gen: number, codec: ShareCodec, events: PullEvents, sync?: PullSync): void {
  stopPull();
  viewStarts();
  current = new Pull(gen, codec, events, sync);
  void current.run();
}

export function stopPull(): void {
  current?.stop();
  current = null;
  canvasView.set(false);
}

/** The watch the app hands a window that takes the share over (`take_share_view`). */
interface ShareView {
  sharer_user_id: number;
  codec: ShareCodec;
  gen: number;
  same_clock: boolean;
}

/**
 * The share's pop-out draws the watched share from now on: when the WebView decodes it, the
 * pop-out pulls it under a generation of its own, which ends the main window's pull; else the
 * native decoder's pictures come to the pop-out (`screenshare-frame`). Whether it pulls.
 */
export async function takeShareView(events: PullEvents): Promise<boolean> {
  const view = await invoke<ShareView | null>("take_share_view").catch(() => null);
  if (!view) {
    stopPull();
    return false;
  }
  startPull(view.gen, view.codec, events, { sharer: view.sharer_user_id, sameClock: view.same_clock });
  return true;
}

/** What the pop-out tells the main window when its pull ends the share as too large to show
 *  (`tellMainWindowTooLarge`). */
export const POPOUT_TOO_LARGE_EVENT = "share-too-large";

/**
 * The pop-out's pull found the share's picture larger than VoIPC shows: the main window, which
 * owns the watch and its toasts, says so in the words it says it in itself (events/share.ts);
 * the watch's end alone reads as one the viewer ended, which says nothing.
 */
export function tellMainWindowTooLarge(): void {
  emitTo("main", POPOUT_TOO_LARGE_EVENT).catch(() => {});
}

/**
 * Where the share's sound stands on this page's clock (`soundOffset`), from the app's answer on
 * the wall clock (`share_sound_offset`), by the two clocks as they stand when it comes:
 * `performance.timeOrigin` is the wall clock when the page loaded, and every clock adjustment
 * since moves the wall clock off it, on a page that lives for days (the Windows main window in
 * the tray).
 */
export function soundOnPage(epoch: number | null): number | null {
  return pageSoundOffset(epoch, Date.now() - performance.now());
}

class Pull implements SinkHost {
  sink: VideoSink | null = null;
  private stopped = false;
  private shown = false;
  /** Where the share's sound stands on this page's clock, and when the app said so. */
  private sound: { offset: number; at: number } | null = null;
  private soundAsk: ReturnType<typeof setInterval> | null = null;
  private readonly gen: number;
  private readonly codec: ShareCodec;
  private readonly events: PullEvents;

  constructor(gen: number, codec: ShareCodec, events: PullEvents, sync?: PullSync) {
    this.gen = gen;
    this.codec = codec;
    this.events = events;
    // The app's mixer plays the share's sound: ask it where that stands, a few times a second
    if (sync?.sameClock) this.soundAsk = setInterval(() => this.askSound(sync.sharer), SOUND_ASK_MS);
  }

  stop(): void {
    this.stopped = true;
    if (this.soundAsk !== null) clearInterval(this.soundAsk);
    this.soundAsk = null;
    this.sink?.close();
    this.sink = null;
  }

  private askSound(sharer: number): void {
    invoke<number | null>("share_sound_offset", { sharer })
      .then((epoch) => {
        const offset = soundOnPage(epoch);
        this.sound = offset === null ? null : { offset, at: performance.now() };
      })
      .catch(() => {
        this.sound = null;
      });
  }

  /**
   * Where the share's sound stands (row 5.6, `heldToSound`): the desktop viewer holds the
   * picture to it as the browser does; null without the sharer's same-clock marker, without
   * sound, or when the app's last answer is stale.
   */
  soundOffset(): number | null {
    const s = this.sound;
    return s && performance.now() - s.at < SOUND_FRESH_MS ? s.offset : null;
  }

  async run(): Promise<void> {
    const name = await probeCodec(this.codec);
    if (this.stopped) return;
    if (!name) return this.fallBack("no WebCodecs decoder for it here");
    this.sink = new VideoSink(this, name);
    this.sink.setCanvas(canvas);
    canvasView.set(true);
    const base = convertFileSrc("next", "voipcframe");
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
      if (r.status === 410) {
        // This watch is over (stopped, or another began)
        this.stop();
        if (current === this) {
          current = null;
          canvasView.set(false);
        }
        return;
      }
      if (r.status !== 200) continue; // 204: the app waited for a frame already
      const body = new Uint8Array(await r.arrayBuffer());
      for (const f of records(body)) {
        if (this.stopped || !this.sink) return;
        if (f.flags & GAP) this.sink.lost();
        frameCame(f.seq, f.at, "decoder");
        viewStats.came(f.at, (f.flags & GAP) !== 0);
        // The queue's number for the frame comes back in `drawn` (frameDrawn); the sharer's
        // timestamp is the playout clock's (a hint)
        this.sink.push(f.data, (f.flags & KEY) !== 0, f.seq * 1000, f.captured);
      }
    }
  }

  /** The native decoder takes this share over from its next keyframe. */
  private fallBack(why: string): void {
    console.warn(`share view: back to the native decoder, ${why}`);
    this.stop();
    if (current === this) canvasView.set(false);
    invoke("view_fallback").catch(() => {});
  }

  requestKeyframe(): void {
    // The next pull says so (`key=1` while the sink waits for one); the app asks the sharer
  }

  failed(why: "unsupported" | "too-large"): void {
    if (why === "too-large") {
      this.stop();
      this.events.tooLarge();
    } else {
      this.fallBack("its decoder fails on every keyframe");
    }
  }

  drawn(timestamp: number, width: number, height: number): void {
    viewStats.drawn();
    frameDrawn(Math.round(timestamp / 1000));
    setViewResolution(((width & 0xffff) << 16) | (height & 0xffff));
    if (!this.shown) {
      this.shown = true;
      this.events.first();
    }
  }
}
