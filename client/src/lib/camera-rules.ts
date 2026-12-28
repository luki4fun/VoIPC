// A camera's rules (1.17), pure: its face ladder and when it steps, how many of its frames may be
// on their way, when it sends a keyframe, which cameras a viewer watches, and which frames a
// viewer's new tile no longer takes (`ShownFloors`). The browser's sender and viewer
// (web/backend/camera.ts, camera-view.ts) run them; the desktop's twin is voipc-share's camera.rs
// (keep them equal).

/**
 * The face ladder (camera-c0 "Sender"): a face keeps its frame rate and gives up size first,
 * then half its frames, then the camera pauses ("paused: weak link"). The first CAMERA_QUALITIES
 * rungs are the qualities a person picks from: a camera starts at the one picked (`cameraTop`) and
 * never climbs above it. The best one stays within what every relay since 1.17.0 lets a camera
 * send (150 fragments a second, some 1.4 Mbit/s).
 */
export const CAMERA_LEVELS = [
  { width: 1280, height: 720, fps: 30, kbps: 1100 },
  { width: 960, height: 540, fps: 30, kbps: 850 },
  { width: 640, height: 360, fps: 30, kbps: 600 },
  { width: 480, height: 270, fps: 30, kbps: 350 },
  { width: 320, height: 180, fps: 30, kbps: 200 },
  { width: 320, height: 180, fps: 15, kbps: 120 },
] as const;
/** The level past the last rung: nothing is encoded, our own tile says "paused: weak link". */
export const CAMERA_PAUSED = CAMERA_LEVELS.length;
/** How many of the ladder's first rungs a person may pick as their camera's quality. */
export const CAMERA_QUALITIES = 3;
/** The quality of a camera nobody picked one for: 960x540. */
export const CAMERA_DEFAULT_TOP = 1;

/** The most frames of one camera decoded in a second, and in one burst: past the ladder's 30, and
 *  far below a share's. A tile is shown without a click, up to nine at once. */
export const CAMERA_VIEW_FPS_MAX = 45;
/** The largest camera picture decoded (1920x1088): twice what the ladder's first rung sends, so a
 *  later version's better camera still shows. */
export const CAMERA_VIEW_PIXELS_MAX = 2_088_960;

/** How many of a camera's frames may still be decoded: `CAMERA_VIEW_FPS_MAX` a second on average
 *  and in one burst (the app's `FrameBudget`). */
export class CameraFrameBudget {
  private tokens = CAMERA_VIEW_FPS_MAX;
  private at: number;

  constructor(now: number) {
    this.at = now;
  }

  /** Whether one more frame may be decoded at `now` (ms). */
  take(now: number): boolean {
    const since = Math.max(0, now - this.at) / 1000;
    this.tokens = Math.min(CAMERA_VIEW_FPS_MAX, this.tokens + since * CAMERA_VIEW_FPS_MAX);
    this.at = now;
    if (this.tokens < 1) return false;
    this.tokens -= 1;
    return true;
  }
}

/** The safety net: a keyframe at least this often while encoding (the share has its own, 30 s). */
export const CAMERA_KEY_NET_MS = 20_000;
/** Forced keyframes (viewers' asks) at most this often: 9 tiles joining are not 9 keys. */
export const CAMERA_KEY_SPACING_MS = 500;
/** A step down waits this long after the last change, so one trouble is one step. */
export const CAMERA_STEP_HOLD_MS = 2_000;
/** Trouble seen this soon after a change is still the trouble that made it: the relay says one
 *  drop at its next tick or two, before the lower rung had time to help. */
export const CAMERA_STEP_SETTLE_MS = 1_500;
/** A climb (or a paused camera's return) needs this long without trouble since the last one. */
export const CAMERA_CLIMB_AFTER_MS = 8_000;
/** The most cameras a viewer watches at once: the relay's default cap (`cameras_watched`). */
export const CAMERAS_WATCHED_MAX = 9;
/** Our camera's frames on their way at once, at least (a link with a short round trip)... */
export const CAMERA_IN_FLIGHT_MIN = 3;
/** ...and at most: each holds one of the relay's 21 frame streams, which the share needs too. */
export const CAMERA_IN_FLIGHT_MAX = 8;
/** How much later than the link's least round trip a frame's ack may come before it is a queue. */
export const CAMERA_ACK_MARGIN_MS = 50;

/** The rung a camera starts at and climbs back to for the quality picked, given by its picture's
 *  height: CAMERA_DEFAULT_TOP for none picked, or one that is not offered. */
export function cameraTop(height: unknown): number {
  const at = CAMERA_LEVELS.slice(0, CAMERA_QUALITIES).findIndex((r) => r.height === height);
  return at < 0 ? CAMERA_DEFAULT_TOP : at;
}

/** What a person picks from, best first: each quality's picture height, and the megabytes an hour
 *  it takes, rounded, to send it and for each person who watches it. */
export const CAMERA_CHOICES: readonly { resolution: number; mbPerHour: number }[] = CAMERA_LEVELS.slice(
  0,
  CAMERA_QUALITIES,
).map((r) => ({ resolution: r.height, mbPerHour: Math.round((r.kbps * 0.45) / 10) * 10 }));

/** The picture asked of a browser's camera for the quality `top`: its size and rate, or the nearest
 *  the camera has (the desktop's is `camera_capture::pick_mode`). */
export function cameraAsked(top: number): MediaTrackConstraints {
  const { width, height, fps } = CAMERA_LEVELS[top];
  return { width: { ideal: width }, height: { ideal: height }, frameRate: { ideal: fps } };
}

/**
 * The top of a camera picked at `picked` while `camerasOn` cameras are on in its room, ours
 * included. Every viewer decodes them all, in tiles the smaller the more there are: two go out at
 * 1280x720 at most, three or four at 960x540, more at 640x360, so they never cost a viewer more
 * than nine cameras at 640x360 do.
 */
export function cameraTopAmong(picked: number, camerasOn: number): number {
  return Math.max(picked, camerasOn <= 2 ? 0 : camerasOn <= 4 ? 1 : 2);
}

/** The rung a level encodes at; null while paused. */
export function cameraRung(level: number): (typeof CAMERA_LEVELS)[number] | null {
  return level >= 0 && level < CAMERA_PAUSED ? CAMERA_LEVELS[level] : null;
}

/**
 * The size a camera sends at `level`: the source's shape within the rung's box, which stands for
 * a picture that does (a phone held upright), never larger than the source, in even numbers
 * (H.264's 4:2:0 needs them); [0, 0] while paused.
 */
export function cameraSize(sourceWidth: number, sourceHeight: number, level: number): [number, number] {
  const rung = cameraRung(level);
  if (!rung || sourceWidth <= 0 || sourceHeight <= 0) return [0, 0];
  const [boxWidth, boxHeight] = sourceHeight > sourceWidth ? [rung.height, rung.width] : [rung.width, rung.height];
  const scale = Math.min(1, boxWidth / sourceWidth, boxHeight / sourceHeight);
  const even = (n: number) => Math.max(2, 2 * Math.round((n * scale) / 2));
  return [even(sourceWidth), even(sourceHeight)];
}

/**
 * The camera's next level. `sinceTroubleMs`: since the last sign that the camera is too much
 * (its viewers' links dropped or fell behind, `CameraLinkSummary`; our uplink queued; a frame
 * that had to yield to the share); `sinceChangeMs`: since the level last changed. Trouble steps
 * it down one rung (to the pause at most), at most once per CAMERA_STEP_HOLD_MS and only if it
 * went on past CAMERA_STEP_SETTLE_MS after the last change; a quiet CAMERA_CLIMB_AFTER_MS climbs
 * one rung, up to `top`, which a camera above it goes down to at once (cameraTopAmong).
 */
export function cameraNextLevel(level: number, top: number, sinceTroubleMs: number, sinceChangeMs: number): number {
  if (level < top) return top;
  const fresh = sinceChangeMs - sinceTroubleMs >= CAMERA_STEP_SETTLE_MS;
  if (fresh && level < CAMERA_PAUSED && sinceChangeMs >= CAMERA_STEP_HOLD_MS) return level + 1;
  if (level > top && sinceTroubleMs >= CAMERA_CLIMB_AFTER_MS && sinceChangeMs >= CAMERA_CLIMB_AFTER_MS) {
    return level - 1;
  }
  return level;
}

/**
 * How many of our camera's frames may be on their way at once at `fps`, on a link whose least
 * round trip is `leastMs`: a frame counts from its stream's open to its ack, a round trip at
 * least, so a fixed cap would be a cap on fps x round trip, and a long round trip with room paused
 * the camera (cam-a review F1: 3 frames, 200 ms, 15 fps at best). The frames a round trip and
 * CAMERA_ACK_MARGIN_MS hold, within CAMERA_IN_FLIGHT_MIN..MAX: a frame past it yields, since its
 * acks show a queue.
 */
export function cameraInFlightCap(fps: number, leastMs: number): number {
  if (!Number.isFinite(leastMs) || leastMs <= 0 || !(fps > 0)) return CAMERA_IN_FLIGHT_MIN;
  const frames = Math.ceil((fps * (leastMs + CAMERA_ACK_MARGIN_MS)) / 1000);
  return Math.min(CAMERA_IN_FLIGHT_MAX, Math.max(CAMERA_IN_FLIGHT_MIN, frames));
}

/**
 * Whether the camera's link summary counts as trouble: most of its viewers' links dropped for or
 * behind (as a share's), or most of them reported loss while the relay says so of at least one.
 * Reports alone never count (a share's do from two viewers on, share-rules.ts reportsStepDown): a
 * viewer reports the gap a drop left up to 2 s after the relay counted the drop, and the relay
 * keeps that report for 2 s more, so one drop walked a camera down to its pause; and a lone lost
 * frame is a keyframe's to repair.
 */
export function cameraLinkTrouble(viewers: number, reporters: number, dropped: number, behind: number): boolean {
  const said = Math.max(dropped, behind);
  return viewers > 0 && said > 0 && 2 * Math.max(said, reporters) > viewers;
}

/**
 * Whether the next frame is a keyframe: the first since the encoder opened (`sinceKeyMs`
 * Infinity), a viewer asked (spaced CAMERA_KEY_SPACING_MS from the last forced one), or the
 * CAMERA_KEY_NET_MS net is due.
 */
export function cameraWantsKey(asked: boolean, sinceKeyMs: number, sinceForcedMs: number): boolean {
  if (!Number.isFinite(sinceKeyMs) || sinceKeyMs >= CAMERA_KEY_NET_MS) return true;
  return asked && sinceForcedMs >= CAMERA_KEY_SPACING_MS;
}

/**
 * The cameras a viewer asks for (`WatchCameras`): of the tiles on screen, in their order, those
 * of others whose camera is on, each once, at most CAMERAS_WATCHED_MAX. Off-screen tiles are not
 * in it, so they cost nothing.
 */
export function camerasToWatch(onScreen: readonly number[], camerasOn: ReadonlySet<number>, own: number): number[] {
  const out: number[] = [];
  for (const id of onScreen) {
    if (out.length >= CAMERAS_WATCHED_MAX) break;
    if (id !== own && camerasOn.has(id) && !out.includes(id)) out.push(id);
  }
  return out;
}

/** The refusal a relay without cameras gives (1.16: `session/camera.rs` NO_CAMERAS_YET). */
export const NO_CAMERAS_YET = "This server does not carry cameras yet.";

/** Whether a refusal says this relay carries no camera at all: the button goes for that server. */
export function relayHasNoCameras(reason: string): boolean {
  return reason === NO_CAMERAS_YET;
}

/** Floors a viewer keeps at most, over every sender and stream: past it those of the sender with
 *  the most start over. A sender's stream ids are its own to make up, so one that makes up many
 *  loses its own floors, not the others'; a floor lost only narrows less
 *  (voipc-share `SHOWN_FLOORS_MAX`). */
export const CAMERA_SHOWN_FLOORS_MAX = 1024;

/**
 * What a camera viewer has shown of each sender (cam-e2e-review E2, narrowed, not closed): per
 * sender and stream, the highest camera frame id it handed to a tile, kept by the view, not the
 * tile, until the room is left (`forget`). A tile made later (scrolled back, the page shown again,
 * the camera started again) opens with its sender's floors (`floorOf`) and drops every frame at
 * or below them, so a relay replaying a run this viewer already showed puts none of it on screen.
 * A restarted sender always shows: its frame ids start over only with a new stream id (each
 * connection's media key ring draws a random nonce prefix of its own; the desktop's counter is
 * process-wide, the browser's per connection), never under a stream a floor names. Closing the
 * rest needs a signed "now" (protocol 29). voipc-share's `ShownFloors` is the desktop's twin.
 */
export class ShownFloors {
  /** By sender, by stream: the highest frame id handed to a tile. */
  private readonly highest = new Map<number, Map<number, number>>();
  private count = 0;

  /** A frame (`frameId`) of `sender`'s `stream` went to its tile, opened. */
  handed(sender: number, stream: number, frameId: number): void {
    if (this.count >= CAMERA_SHOWN_FLOORS_MAX && this.highest.get(sender)?.has(stream) !== true) this.dropMost();
    let streams = this.highest.get(sender);
    if (streams === undefined) {
      streams = new Map();
      this.highest.set(sender, streams);
    }
    const floor = streams.get(stream);
    if (floor === undefined) this.count++;
    streams.set(stream, floor === undefined ? frameId : Math.max(floor, frameId));
  }

  /** The floors of the sender with the most streams go. */
  private dropMost(): void {
    let most: number | undefined;
    let streams = 0;
    for (const [sender, { size }] of this.highest) if (size > streams) [most, streams] = [sender, size];
    if (most !== undefined && this.highest.delete(most)) this.count -= streams;
  }

  /** The floors a new tile of `sender`'s camera opens with. */
  floorOf(sender: number): TileFloor {
    return new TileFloor(new Map(this.highest.get(sender) ?? []));
  }

  /** The room was left: what was shown in it counts for nothing in the next. */
  forget(): void {
    this.highest.clear();
    this.count = 0;
  }
}

/** A tile's floors, as its view had them when it opened: per stream, the frame id at or below
 *  which a frame is one this viewer already showed. */
export class TileFloor {
  private readonly streams: ReadonlyMap<number, number>;

  constructor(streams: ReadonlyMap<number, number> = new Map()) {
    this.streams = streams;
  }

  /** Whether frame `frameId` of `stream` is at or below the floor: shown already, dropped. */
  replayed(stream: number, frameId: number): boolean {
    const floor = this.streams.get(stream);
    return floor !== undefined && frameId <= floor;
  }
}
