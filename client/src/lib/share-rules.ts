// Pure rules of the browser screen sharer (web/backend/share.ts) and viewer
// (web/backend/video.ts), here so Node can test them. Each mirrors the native
// side: crates/voipc-share (the desktop sharer's frame path), or l4f-video.

/**
 * voipc-share keys.rs PERIODIC_KEY, in ms: the periodic IDR, a safety net only. A viewer asks
 * when it starts watching and when it loses a frame (and again each second while it waits), the
 * relay asks when it drops video; nothing else needs a key, and each one is the share's largest
 * burst: a freeze on a small link, and voice late behind it (every 4 s until 1.16). Fresh frames
 * only: a still screen gets none (`tickEncode`).
 */
export const KEYFRAME_INTERVAL_MS = 30_000;
/** Least time between two keyframes forced into an uplink that is backed up. */
const FORCED_KEY_SPACING_MS = 1000;

/**
 * voipc-share keys.rs START_GRACE: a share's first viewer starts the encoder, whose first frame
 * is a key. That start causes one request of its own: the viewer's, once it watches (the relay
 * asks for every later viewer, not for the first). It comes before the key went out, or after it
 * from a viewer further from the relay than the encoder takes to start; within this after the
 * key, the first request is taken as that one and the key answers it (it was a second 60-70 KB
 * key at every start: FA-1 F10, FA-3 F2). Every other request is a later viewer's or a loss.
 */
export const START_KEY_GRACE_MS = 1000;

/**
 * Which keyframe requests a watch's start key answers (voipc-share keys.rs Keys, its start
 * half): every one while that key is still to go out (whoever asked watched before it went
 * out), and after it went out only the start's own, the first request within
 * START_KEY_GRACE_MS. Any other gets its key.
 */
export class StartKey {
  private owed = false;
  /** The request the start causes (its viewer's own) has not come yet. */
  private askPending = false;
  private sentAt = -Infinity;

  /** A watch starts the encoder: its first frame is a key. */
  watchStarted(): void {
    this.owed = true;
    this.askPending = true;
    this.sentAt = -Infinity;
  }

  /** A key went out at `nowMs`. */
  sent(nowMs: number): void {
    if (!this.owed) return;
    this.owed = false;
    this.sentAt = nowMs;
  }

  /** Whether a request at `nowMs` is answered by the start's key (and counts no more). */
  answers(nowMs: number): boolean {
    if (this.owed) {
      this.askPending = false;
      return true;
    }
    if (!this.askPending) return false;
    this.askPending = false;
    return nowMs - this.sentAt < START_KEY_GRACE_MS;
  }
}

/** voipc-share pacing.rs IDLE_TICK: how long the source is quiet before the screen counts as still. */
export const IDLE_MS = 200;
/** voipc-share keys.rs TOP_UPS: idle re-encodes after the last fresh frame (or key), IDLE_MS apart. */
export const TOP_UPS = 10;
/** voipc-share keys.rs HEARTBEAT: then one this often while the screen stays still. */
export const HEARTBEAT_MS = 1000;

/** What the sharer's tick does with the newest frame when nothing newer came. */
export type TickEncode = "none" | "held" | "key" | "refine";

/**
 * The tick's rule (voipc-share keys.rs Keys::idle, the native idle tick's):
 * - "held": the newest frame was held back by pacing and never encoded: after one interval.
 * - "key": a keyframe is wanted (asked or owed, `shouldForceKey`): once the source has been quiet
 *   for two intervals. A source a few ms late against the tick's clock is not still; a key on the
 *   tick then sent its last frame again, and the fresh one followed as a delta (M8).
 * - "refine": a still screen: the held frame again as a delta on TOP_UPS ticks IDLE_MS apart
 *   (the encoder sees cheap frames and sharpens the picture), then one every HEARTBEAT_MS (its
 *   new frame id shows a viewer that lost the frame before it; the edge's silence timer and the
 *   relay's last-packet clock see the share alive). Never a periodic key while still.
 * `idleEncodes`: refines since the last fresh frame or key; `sinceEncodeMs`: since the last
 * encode of any kind.
 */
export function tickEncode(s: {
  encoded: boolean;
  keyWanted: boolean;
  quietMs: number;
  intervalMs: number;
  idleEncodes: number;
  sinceEncodeMs: number;
}): TickEncode {
  if (!s.encoded) return s.quietMs >= s.intervalMs ? "held" : "none";
  if (s.keyWanted) return s.quietMs >= 2 * s.intervalMs ? "key" : "none";
  if (s.quietMs < IDLE_MS) return "none";
  const spacing = s.idleEncodes < TOP_UPS ? IDLE_MS : HEARTBEAT_MS;
  return s.sinceEncodeMs >= spacing ? "refine" : "none";
}

/** Why the sharer did not send an encoded frame. */
export type Refusal = "no-media-key" | "too-large" | "seal-failed" | "not-sent";

/**
 * What a frame that does not go out costs (voipc-share sender.rs owes the same). Every delta
 * after it references a frame no viewer got, so deltas are dropped until the next keyframe,
 * which is owed: always. A full uplink and a frame over the wire's limit also count as loss for
 * the ladder, and the oversized one steps down at once (WebCodecs has no VBV). A missing media
 * key or a failed seal is no link loss.
 */
export function refusedFrame(why: Refusal): { oweKey: boolean; loss: boolean; stepDown: boolean } {
  return {
    oweKey: true,
    loss: why === "too-large" || why === "not-sent",
    stepDown: why === "too-large",
  };
}

/**
 * The encoder a share falls to when its own keeps failing (3.3): the next of the probe list after
 * `current` that puts the same codec on the wire, or null, and the share ends. Not another codec:
 * a viewer learnt the share's codec once, when it started watching (`WatchingScreenShare`), and
 * would read VP9 as H.264.
 */
export function nextEncoder<T extends { codec: string; webCodec: string }>(
  candidates: readonly T[],
  current: string,
): T | null {
  const at = candidates.findIndex((c) => c.webCodec === current);
  if (at < 0) return null;
  return candidates.slice(at + 1).find((c) => c.codec === candidates[at].codec) ?? null;
}

/**
 * Pacing on the capture clock (voipc-share pacing.rs encode_at): the deadline a frame stamped
 * `tsUs` sets for the next one, or null when it is held back (the sharer's tick
 * encodes it if nothing newer comes). A quarter interval early still counts as
 * on time, and the deadline steps by one interval rather than from the frame,
 * so the average rate holds while single frames wobble. A clock that went back
 * by over a second is a new clock.
 */
export function paceFrame(dueUs: number, tsUs: number, intervalUs: number): number | null {
  if (dueUs - tsUs > 1_000_000) return tsUs;
  if (tsUs + intervalUs / 4 < dueUs) return null;
  return Math.max(dueUs + intervalUs, tsUs);
}

/**
 * Whether the next frame is encoded as a keyframe: asked for, or the periodic
 * one is due (pass 0 for `sinceKeyMs` on a frame encoded again: no periodic key while still).
 * An IDR is the largest thing we send, and one per frame into a
 * full uplink is a keyframe storm, so while frames are backed up keys are
 * spaced out (native: must_block makes a key wait).
 */
export function shouldForceKey(
  asked: boolean,
  sinceKeyMs: number,
  sinceForcedMs: number,
  backlog: number,
): boolean {
  if (!asked && sinceKeyMs < KEYFRAME_INTERVAL_MS) return false;
  return backlog === 0 || sinceForcedMs >= FORCED_KEY_SPACING_MS;
}

// ── The wire's frame limit (voipc_protocol::video, held to it by share-rules.test.ts) ──
/** MAX_VIDEO_PACKET_SIZE: one fragment on the wire, its header and tag included. */
const MAX_VIDEO_PACKET_BYTES = 1280;
/** ENCRYPTED_VIDEO_HEADER_SIZE: a sealed fragment's header. */
const ENCRYPTED_VIDEO_HEADER_BYTES = 21;
/** The AES-256-GCM tag after each sealed fragment's payload. */
const GCM_TAG_BYTES = 16;
/** MAX_FRAGMENTS_PER_FRAME: the fragment count is one byte. */
const MAX_FRAGMENTS_PER_FRAME = 255;
/**
 * Largest frame the wire carries: MAX_FRAGMENTS_PER_FRAME fragments of
 * MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE. wasm's buildVideoFrameStream refuses
 * anything larger, so the sharer drops such a frame before sealing it.
 */
export const MAX_FRAME_BYTES =
  MAX_FRAGMENTS_PER_FRAME * (MAX_VIDEO_PACKET_BYTES - ENCRYPTED_VIDEO_HEADER_BYTES - GCM_TAG_BYTES);
/** The wire numbers MAX_FRAME_BYTES is made of, for the test that holds them to video.rs. */
export const VIDEO_WIRE = {
  MAX_VIDEO_PACKET_SIZE: MAX_VIDEO_PACKET_BYTES,
  ENCRYPTED_VIDEO_HEADER_SIZE: ENCRYPTED_VIDEO_HEADER_BYTES,
  MAX_FRAGMENTS_PER_FRAME,
} as const;

/**
 * What the share shows, as its sharer chose in the share dialog (voipc-share ladder.rs Content,
 * row 4.3, owner 2026-12-05): "text" (Text & slides, the default) keeps the picture's size and
 * drops frames, "video" (Video & games) keeps the frames and shrinks the picture. Decided on the
 * sharer's device only, never on the wire.
 */
export type ShareContent = "text" | "video";

/** The dialog's name for it; anything else is text. */
export function shareContentOf(name: unknown): ShareContent {
  return name === "video" ? "video" : "text";
}

/**
 * Quality ladder (voipc-share ladder.rs LEVELS): bitrate scale, fps divisor and the share of the
 * picture's sides per level. Level 0 is the configured quality. Text & slides: the four of 1.15,
 * then 10 and 5 fps at 30 (FA-3 F10: under 25 % the share turned into keyframes only), the size
 * kept.
 */
export const LEVELS: readonly (readonly [number, number, number])[] = [
  [1.0, 1, 1],
  [0.6, 1, 1],
  [0.4, 2, 1],
  [0.25, 2, 1],
  [0.15, 3, 1],
  [0.08, 6, 1],
];
/** Video & games (ladder.rs VIDEO_LEVELS): the frames kept while the picture shrinks to 2/3 and 1/2, then half the frames at 1/2 and 1/3. */
export const VIDEO_LEVELS: readonly (readonly [number, number, number])[] = [
  [1.0, 1, 1],
  [0.6, 1, 1],
  [0.4, 1, 2 / 3],
  [0.25, 1, 0.5],
  [0.15, 2, 0.5],
  [0.08, 2, 1 / 3],
];
/** The bottom rung, the same for both: under it video yields to voice (share.ts). */
export const BOTTOM_LEVEL = LEVELS.length - 1;

/** `level`'s rung for `content`: [bitrate scale, fps divisor, share of the picture's sides]. */
export function rungOf(content: ShareContent, level: number): readonly [number, number, number] {
  const table = content === "video" ? VIDEO_LEVELS : LEVELS;
  return table[Math.max(0, Math.min(table.length - 1, level))];
}

/** The size a picture of `width` x `height` is encoded at on a rung of `share` (ladder.rs level_tier): even, at least 2. */
export function rungSize(width: number, height: number, share: number): [number, number] {
  const side = (s: number) => Math.max(2, Math.round(s * share) & ~1);
  return share >= 1 ? [width, height] : [side(width), side(height)];
}
/** Where a share's video starts: one level below its quality (voipc-share ladder.rs START_LEVEL). */
export const START_LEVEL = 1;

/**
 * Where a share's video starts on its carrier (voipc-share ladder.rs start_level): one level lower
 * over the TCP fallback (row 4.4, FA-3 P8c), where the uplink's queue shows late (one queue for
 * voice and video, found from pings over seconds) and the start's frames meanwhile hold voice back.
 */
export function startLevel(tunnel: boolean): number {
  return tunnel ? START_LEVEL + 1 : START_LEVEL;
}

/**
 * Frames the sharer's gate held back (it skipped encoding them: more waited for the uplink than it
 * lets out) are no quiet for the ladder (row 4.4, FA-3 F8/P8a): within this long of one, no climb.
 * Until 1.16 a share on a full TCP uplink climbed while its gate skipped 675 frames.
 */
export const HELD_BLOCKS_CLIMB_MS = 2_000;
/**
 * Not taken from P8: a few frames held back within a second over the TCP fallback counted as the
 * uplink found queued (P8b, "plausible" in sk3). The gate also holds frames back while a longer
 * path is not learnt yet (a round trip that rose from 40 to 240 ms with the link's room unchanged:
 * the oldest ping out waits past the old least), and counting those stepped such a share down to
 * 15 fps (d5-rtt-rise.test.ts). Held-back frames block the climb only.
 */

/** Whether the ladder's move from `level` to `next` waits: a climb within HELD_BLOCKS_CLIMB_MS of a frame held back. */
export function climbHeld(level: number, next: number, sinceHeldMs: number): boolean {
  return next < level && sinceHeldMs < HELD_BLOCKS_CLIMB_MS;
}
const LOSS_RECENT_MS = 2_000;
const STEP_DOWN_HOLD_MS = 3_000;
/**
 * Climbs probe (voipc-share ladder.rs CLIMB_AFTER_MS, row 4.1): after a step down the first climb
 * is tried after this much quiet; a climb that meets congestion within its wait doubles the next
 * wait, up to CLIMB_MAX_MS; one that held that long starts it over (climbWaitAfter). Until 1.16
 * every climb waited 30 s, so one report cost a minute below the share's quality (FA-3 F4). Not
 * 10 s: a share 1 % over a 150 ms uplink is found 15 s after a climb, and probing that link every
 * 10 s kept voice 150 ms late for 5.1 % of its packets (uplink-slow-fill.test.ts; 15 s: 3.0 %, as
 * 30 s); past the second failed climb probes come rarer than the old 30 s.
 */
export const CLIMB_AFTER_MS = 15_000;
export const CLIMB_MAX_MS = 60_000;
/** Loss-free time from the start of a share's video before its first climb. */
export const FIRST_CLIMB_MS = 5_000;
/**
 * How long a start above START_LEVEL (the TCP fallback's, startLevel) carries its frames with no
 * loss before it climbs to START_LEVEL: the path showed room (voipc-share ladder.rs ROOM_SHOWN_MS).
 * A frame held back blocks that climb as long again (climbHeld).
 */
export const ROOM_SHOWN_MS = HELD_BLOCKS_CLIMB_MS;

/** The ladder's last change: the share's video starting, a climb, or a step down. */
export type LadderChange = "start" | "up" | "down";

/**
 * voipc-share ladder.rs next_level, verbatim. A share's video starts at START_LEVEL: started
 * at full quality, it overloaded a small uplink for the seconds before the
 * first loss report came back, and voice lost frames meanwhile (capped-link
 * lane, 2026-11-23). The first climb comes once the link has carried the start
 * FIRST_CLIMB_MS with no loss at all (the sharers count that from the first
 * frame out). A start above it (the TCP fallback's extra level, startLevel) is no step down: it
 * climbs to START_LEVEL as soon as the path shows room, ROOM_SHOWN_MS without loss (and none held
 * back, climbHeld), and the climb after that one waits FIRST_CLIMB_MS, as the plain start's first
 * does (climbWaitAfter). Once a loss came after the start, climbs wait `climbWaitMs` of quiet
 * (climbWaitAfter), as every later climb does. A climb that meets loss goes back at once, without
 * the hold, so a link too small for the level above pays one loss report for trying it.
 */
export function nextLevel(
  level: number,
  lossAgeMs: number,
  sinceChangeMs: number,
  last: LadderChange,
  climbWaitMs: number,
): number {
  const max = LEVELS.length - 1;
  if (lossAgeMs < LOSS_RECENT_MS) {
    if (level >= max) return level;
    return last === "up" || sinceChangeMs >= STEP_DOWN_HOLD_MS ? level + 1 : level;
  }
  if (level === 0) return level;
  if (last === "start" && level > START_LEVEL) {
    // The carrier's extra start level: down to the plain start once the path showed room
    return lossAgeMs >= ROOM_SHOWN_MS && sinceChangeMs >= ROOM_SHOWN_MS ? level - 1 : level;
  }
  if (last === "start" && lossAgeMs >= sinceChangeMs) {
    // No loss since the video started (any loss is older than the start)
    return sinceChangeMs >= FIRST_CLIMB_MS ? level - 1 : level;
  }
  return lossAgeMs >= climbWaitMs && sinceChangeMs >= climbWaitMs ? level - 1 : level;
}

/**
 * How long climbs wait after the ladder changes from `last` to `next`, leaving `from`,
 * `sinceChangeMs` after `last` (voipc-share ladder.rs climb_wait_after). The climb that ends a
 * start above START_LEVEL (the TCP fallback's, startLevel) leaves the next climb the plain start's
 * wait, FIRST_CLIMB_MS: that start was no step down. It is a climb all the same: a loss right after
 * it steps back at once (nextLevel), not after the start's hold, which is there for the start key's
 * own loss reports (review R2). A step down right after a climb, within the wait, is a climb that
 * failed: the wait doubles, from CLIMB_AFTER_MS at least, to CLIMB_MAX_MS at most. A climb, or a
 * step down, after a climb that held for the wait starts it over at CLIMB_AFTER_MS. Anything else
 * keeps it.
 */
export function climbWaitAfter(
  waitMs: number,
  from: number,
  last: LadderChange,
  next: LadderChange,
  sinceChangeMs: number,
): number {
  if (last === "start" && next === "up" && from > START_LEVEL) return FIRST_CLIMB_MS;
  if (last !== "up") return waitMs;
  if (sinceChangeMs >= waitMs) return CLIMB_AFTER_MS;
  return next === "down" ? Math.min(2 * Math.max(waitMs, CLIMB_AFTER_MS), CLIMB_MAX_MS) : waitMs;
}

/**
 * l4f_video::MAX_DECODE_PIXELS: the largest picture the desktop viewer
 * decodes. Every share resolution (1080p at most) fits, either way up.
 */
export const MAX_DECODE_PIXELS = 2048 * 2048;

/**
 * Whether a decoded frame is larger than any VoIPC viewer shows, in the
 * pixels it holds or in the size it asks to be drawn at (the canvas is sized
 * to that). Only a modified sharer sends one (S-044). `most`: a camera's cap is lower.
 */
export function frameTooLarge(f: {
  codedWidth: number;
  codedHeight: number;
  displayWidth: number;
  displayHeight: number;
}, most = MAX_DECODE_PIXELS): boolean {
  return f.codedWidth * f.codedHeight > most || f.displayWidth * f.displayHeight > most;
}

/**
 * A whole frame came after one that was lost (`gap_before`): the loss counts (the loss report the
 * sharer's ladder reads) either way, and unless the frame is a keyframe, which needs nothing before
 * it, the picture holds and a keyframe is asked for (native network/receive.rs Watched::frame).
 * Asking after a key too made each key that came after a loss ask for the next one, on a link where
 * a key takes longer than the second between two asks (2.3: every key after the start answers a
 * request; review R10).
 */
export function gapHoldsForKey(isKeyframe: boolean): boolean {
  return !isKeyframe;
}

/** Chunks a viewer's decoder may hold before it counts as behind: 2 s at 30 fps, 1 s at 60. */
export const MAX_DECODE_QUEUE = 60;
/** How long a chunk may wait in the decoder before the decoder counts as behind. */
export const MAX_DECODE_WAIT_MS = 500;

/**
 * Whether a viewer's decoder is behind, judged on this device's clock only (the sender's
 * timestamps are unauthenticated hints): the oldest chunk it still holds was submitted over
 * MAX_DECODE_WAIT_MS ago, or MAX_DECODE_QUEUE chunks wait. A burst (the frames queued behind a
 * slow keyframe, given back at once) is fed whole: the queue reads 0, 1, 2, ... within one task
 * on any decoder, and a real one clears thirteen 1080p chunks in 17 ms.
 */
export class DecodeBacklog {
  /** Submit times (ms) of the chunks the decoder still holds, oldest first. */
  private waiting: number[] = [];

  /** `queued`: the decoder's decodeQueueSize now (chunks it has not taken yet). */
  behind(queued: number, nowMs: number): boolean {
    // The oldest ones were taken: the decoder takes chunks in order
    if (this.waiting.length > queued) this.waiting.splice(0, this.waiting.length - queued);
    return queued >= MAX_DECODE_QUEUE || (this.waiting.length > 0 && nowMs - this.waiting[0] > MAX_DECODE_WAIT_MS);
  }

  /** A chunk went into the decoder at `nowMs`. */
  submitted(nowMs: number): void {
    this.waiting.push(nowMs);
  }

  /** The decoder was reset or replaced: it holds nothing. */
  clear(): void {
    this.waiting = [];
  }
}

// ── Watching through a media edge (protocol 26, 1.15) ──────────────────────
// The relay may send a viewer to an edge for a big share (ServerMessage::WatchAt).
// Native mirror: client/src-tauri/src/edge_view.rs.

/**
 * How long a viewer on an edge waits for its first complete, decrypted frame of the share
 * before it tells the relay the edge failed (`EdgeFailed`), and how long until it says so
 * again while the relay does not answer. The edge asks for a keyframe as it says Ready, so
 * a first frame is a matter of a round trip and its own transfer.
 */
export const EDGE_SILENT_MS = 10_000;
/**
 * The same once the edge delivered a frame. It works then, and a viewer whose link cannot
 * carry the share still gets a keyframe and nothing more until the sharer's next one, up to
 * KEYFRAME_INTERVAL_MS later, which itself takes a while over such a link. An edge that dies
 * ends the link before that (its QUIC connection times out).
 */
export const EDGE_STALLED_MS = 45_000;
/** voipc_protocol::pool::MAX_CERT_HASHES: an edge's certificate and those it rotates to. */
export const MAX_EDGE_CERT_HASHES = 4;
/** voipc_protocol::pool::MAX_TICKET_BYTES: the longest ticket an app passes on. */
export const MAX_EDGE_TICKET_BYTES = 256;

/** Bytes as wasm decodes them (`number[]`), or already copied. */
type Bytes = ArrayLike<number>;

/** `WatchAt.edge` as wasm decodes it (voipc_protocol::types::EdgeView). */
export interface EdgeTarget {
  /** A DNS name or a bare IP literal: an IPv6 one has no brackets. */
  host: string;
  port: number;
  /** SHA-256 of the edge's certificates, newest first. */
  cert_hashes: Bytes[];
  /** Opaque: shown to the edge as it came. */
  ticket: Bytes;
}

/** How long an edge may stay silent; `delivered`: the silence began with a frame of its own. */
export function edgeSilenceMs(delivered: boolean): number {
  return delivered ? EDGE_STALLED_MS : EDGE_SILENT_MS;
}

/**
 * Whether the viewer tells the relay its edge failed, from silence alone: no
 * complete, decrypted frame of the share for `edgeSilenceMs(delivered)` since
 * `sinceMediaMs`, the latest of that frame (`delivered`), the edge's Ready and the
 * last `EdgeFailed`. So a relay that does not answer (it ignores a share that itself
 * sends nothing) is told again after another 10 s, and no more often. Records, screen
 * audio and frames that fail to decrypt never move `sinceMediaMs`, which is how an edge
 * that forwards only those still trips this.
 *
 * `settled`: the link is past its setup, which has bounds of its own and fails
 * at once; false while it connects, or waits its turn to.
 */
export function edgeFailedDue(nowMs: number, sinceMediaMs: number, delivered: boolean, settled: boolean): boolean {
  return settled && nowMs - sinceMediaMs >= edgeSilenceMs(delivered);
}

/**
 * Whether what the relay named is an edge the app connects to at all. Anything
 * else counts as a failed edge: the app says so at once and connects nowhere.
 * The relay chooses the host, so this is not trust in it, only the shape a
 * connect needs: a host name or IP, a port, 1 to 4 hashes of 32 bytes and a
 * ticket no longer than any relay seals.
 */
export function validEdgeView(v: unknown): v is EdgeTarget {
  if (typeof v !== "object" || v === null) return false;
  const { host, port, cert_hashes, ticket } = v as Record<string, unknown>;
  return (
    typeof host === "string" &&
    validHost(host) &&
    typeof port === "number" &&
    Number.isInteger(port) &&
    port >= 1 &&
    port <= 65535 &&
    Array.isArray(cert_hashes) &&
    cert_hashes.length >= 1 &&
    cert_hashes.length <= MAX_EDGE_CERT_HASHES &&
    cert_hashes.every((h) => isBytes(h, 32, 32)) &&
    isBytes(ticket, 0, MAX_EDGE_TICKET_BYTES)
  );
}

/**
 * Whether viewers' loss reports are a majority (`VideoLossSummary` above 8 viewers, and the
 * sharer's own tally below that): more than half of the viewers reported loss lately, as one
 * viewer on a bad link is that viewer's problem, not the share's; one of two is not a majority
 * (row 4.1; until 1.16 half was). With no count, a single report is enough. network/send.rs
 * majority_reached, the same numbers.
 */
export function lossMajority(reporters: number, viewers: number): boolean {
  return viewers <= 0 ? reporters >= 1 : 2 * reporters > viewers;
}

/** A viewer's loss report counts for this long; older ones are dropped before the tally (network/send.rs LOSS_REPORT_TTL_MS). */
export const LOSS_REPORT_TTL_MS = 2_000;

/**
 * The viewers who reported loss lately (network/share.rs on_video_loss_reported's tally): each
 * viewer once, for LOSS_REPORT_TTL_MS.
 */
export class LossTally {
  private reports = new Map<number, number>();

  /** `viewer` reported lost frames at `nowMs`; how many viewers did lately. */
  report(viewer: number, nowMs: number): number {
    this.reports.set(viewer, nowMs);
    for (const [v, at] of this.reports) if (nowMs - at >= LOSS_REPORT_TTL_MS) this.reports.delete(v);
    return this.reports.size;
  }

  clear(): void {
    this.reports.clear();
  }
}

/**
 * Whether viewers' loss reports step the share down (row 4.1; network/send.rs
 * reports_step_down): a strict majority of them, and, when one viewer is its own majority,
 * only once the relay said lately that a viewer's link is dropped for or behind
 * (`ShareLinkSummary`, protocol 28; `linkSaidLately`). One viewer's report alone is loss on its
 * own link (Wi-Fi, a far relay), which a keyframe repairs and a lower quality does not; a
 * downlink the share overloads is what the relay's counts show. A relay before 28 counts
 * nothing (`countsLinks` false): there one viewer still steps it, as before 1.16.
 */
export function reportsStepDown(reporters: number, viewers: number, countsLinks: boolean, linkSaidLately: boolean): boolean {
  if (!lossMajority(reporters, viewers)) return false;
  return viewers > 1 || !countsLinks || linkSaidLately;
}

/**
 * Whether the relay's link counts step the share down (`ShareLinkSummary`, protocol 28;
 * network/send.rs link_counts_step_down): more than half of the viewers dropped for or behind.
 * One slow viewer of two pays alone (the relay keeps that viewer's cost with it, 4.2); the one
 * viewer of a share, or most of them, is the share's rate on their downlinks.
 */
export function linkCountsStepDown(viewers: number, dropped: number, behind: number): boolean {
  return viewers > 0 && 2 * Math.max(dropped, behind) > viewers;
}

/** Between `least` and `most` bytes, each a whole number 0-255. */
function isBytes(v: unknown, least: number, most: number): boolean {
  if (!(v instanceof Uint8Array) && !Array.isArray(v)) return false;
  if (v.length < least || v.length > most) return false;
  return v instanceof Uint8Array || v.every((b) => Number.isInteger(b) && b >= 0 && b <= 255);
}

/** A DNS name, an IPv4 literal or an IPv6 one without brackets; ASCII only. */
function validHost(host: string): boolean {
  if (host.length === 0 || host.length > 253) return false;
  if (host.includes(":")) return validIpv6(host);
  const labels = host.split(".");
  // All numbers is an IPv4 literal or nothing: a name's last label is never a number
  if (labels.every((l) => /^\d+$/.test(l))) return validIpv4(labels);
  if (/^\d+$/.test(labels[labels.length - 1])) return false;
  return labels.every((l) => /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/i.test(l));
}

function validIpv4(parts: string[]): boolean {
  // No leading zeros: some readers take them for octal
  return parts.length === 4 && parts.every((p) => /^(0|[1-9]\d{0,2})$/.test(p) && Number(p) <= 255);
}

function validIpv6(host: string): boolean {
  // Only address characters, so nothing can close the brackets early; the URL
  // parser then knows the rest of the grammar
  if (!/^[0-9a-f:.]+$/i.test(host)) return false;
  try {
    new URL(`https://[${host}]/`);
    return true;
  } catch {
    return false;
  }
}
