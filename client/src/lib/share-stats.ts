// A share's numbers for its stats (row 6.1): what `get_screen_share_stats` returns on every host
// (control.rs `ShareStats`, the browser's commands/share.ts), and the figures shown from two reads
// of it. What the page drew comes from share-view-stats.ts. Counted on this device; nothing of it
// is sent.

import type { ViewFigures } from "./share-view-stats.ts";

/** The share's counts as `get_screen_share_stats` returns them: since the share or the watch
 *  began (the sound's since the connection), then a few figures of now. */
export interface ShareStats {
  /** Our share: frames that went out whole, and their bytes. */
  frames_sent: number;
  bytes_sent: number;
  /** The ladder level, size and frame rate our last frame went out at; null and 0 before one. */
  level: number | null;
  width: number;
  height: number;
  fps: number;
  /** What it is encoded with: the codec (the desktop), the WebCodecs codec string (a browser). */
  codec: string | null;
  /** The share we watch: frames that came whole, frames lost before one did, their bytes, the
   *  last picture's size `(width << 16) | height` (0: none yet). */
  frames_recv: number;
  frames_dropped: number;
  bytes_recv: number;
  resolution: number;
  /** Its sound, every watched share's since the connection: frames played, of those lost on the
   *  way, of those concealed. */
  sound_frames: number;
  sound_lost: number;
  sound_concealed: number;
}

/** What the share's stats show now. */
export interface ShareFigures {
  /** Our share: frames and kbps that went out in the last poll, and what the last frame went at. */
  sentFps: number;
  sentKbps: number;
  level: number | null;
  /** "1920x1080"; "" before a frame went out. */
  sentSize: string;
  /** The level's frame rate (the ladder's), beside the measured one. */
  levelFps: number;
  codec: string | null;
  /** The share we watch: pictures drawn, freezes, frames that came, kbps, the picture's size. */
  view: ViewFigures;
  cameFps: number;
  recvKbps: number;
  /** "1920x1080"; "" before a picture. */
  resolution: string;
  /** Frames lost on the way since the watch began. */
  framesLost: number;
  /** Its sound since the watch began: frames played, lost on the way, concealed. */
  soundFrames: number;
  soundLost: number;
  soundConcealed: number;
}

/** The share's sound as the browser's mixer worklet counts it (its "stats" message, from
 *  mixer-worklet.js `countShare`), in `get_screen_share_stats`' fields; 0 for a count it lacks. */
export function shareSoundOf(m: {
  shareFrames?: number;
  shareConcealed?: number;
  shareNetLost?: number;
}): Pick<ShareStats, "sound_frames" | "sound_lost" | "sound_concealed"> {
  return { sound_frames: m.shareFrames ?? 0, sound_lost: m.shareNetLost ?? 0, sound_concealed: m.shareConcealed ?? 0 };
}

/** `(width << 16) | height` as "WxH", "" for 0. */
export function sizeOf(packed: number): string {
  return packed > 0 ? `${(packed >>> 16) & 0xffff}x${packed & 0xffff}` : "";
}

/** `now` less `base`; a count below its base belongs to a new share or connection: whole. */
function since(now: number, base: number | undefined): number {
  return base === undefined || now < base ? now : now - base;
}

/**
 * The figures from this read (`now`), the last one `dtMs` before it (null: the first), the read
 * when the watch began (`base`, for the counts since then) and what the page drew (`view`).
 * A restarted share resets its counts: never a negative rate.
 */
export function figuresOf(
  now: ShareStats,
  last: ShareStats | null,
  dtMs: number,
  base: ShareStats | null,
  view: ViewFigures,
): ShareFigures {
  const per = (a: number, b: number | undefined) => (b === undefined || dtMs <= 0 ? 0 : Math.max(0, a - b) / (dtMs / 1000));
  return {
    sentFps: Math.round(per(now.frames_sent, last?.frames_sent)),
    sentKbps: Math.round((per(now.bytes_sent, last?.bytes_sent) * 8) / 1000),
    level: now.level,
    sentSize: now.width > 0 && now.height > 0 ? `${now.width}x${now.height}` : "",
    levelFps: now.fps,
    codec: now.codec,
    view,
    cameFps: Math.round(per(now.frames_recv, last?.frames_recv)),
    recvKbps: Math.round((per(now.bytes_recv, last?.bytes_recv) * 8) / 1000),
    resolution: sizeOf(now.resolution),
    framesLost: since(now.frames_dropped, base?.frames_dropped),
    soundFrames: since(now.sound_frames, base?.sound_frames),
    soundLost: since(now.sound_lost, base?.sound_lost),
    soundConcealed: since(now.sound_concealed, base?.sound_concealed),
  };
}

/** Nothing drawn: what a window shows that draws none of the share. */
const NONE_DRAWN: ViewFigures = { fps: 0, freezes: 0, longestMs: 0, frozenMs: 0 };

/**
 * What the stats show of the pictures drawn: this window's (`own`), or while the share is popped
 * out (the desktop app), the pop-out's (`popout`, sent with each of its reads), since only the
 * pop-out draws it then (W5 review R3: the main window read "Drawn 0 of 30 fps"); none drawn
 * until the pop-out's first read comes.
 */
export function viewShown(poppedOut: boolean, popout: ViewFigures | null, own: ViewFigures): ViewFigures {
  if (!poppedOut) return own;
  return popout ?? NONE_DRAWN;
}

/** Percent of `part` in `whole`, one decimal. */
export function percent(part: number, whole: number): string {
  return whole > 0 ? ((part / whole) * 100).toFixed(1) : "0.0";
}

/** kbps as the pills show it. */
export function rateLabel(kbps: number): string {
  return kbps >= 1000 ? `${(kbps / 1000).toFixed(1)} Mbps` : `${kbps} kbps`;
}
