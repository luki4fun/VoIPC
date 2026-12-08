// The bodies of the pulls from the app's frame queues (client/src-tauri/src/view_queue.rs): one
// record per frame, `[u32 len][u8 flags][u32 seq][u64 assembled_ms][u32 captured_ms]`
// little-endian, then `len` bytes of the frame; the camera tiles' one pull (`/cameras`) wraps
// each tile's records in a section of its own, `[u64 gen][u8 state][u32 len]` little-endian,
// then `len` bytes of records.

export const HEADER = 21;
/** A keyframe. */
export const KEY = 1;
/** A frame went missing just before this one. */
export const GAP = 2;
/** Decode it, draw nothing of it: a camera tile giving way to a share drawn behind. */
export const HIDE = 4;

export interface FrameRecord {
  flags: number;
  seq: number;
  /** Wall-clock ms when the app had it whole. */
  at: number;
  /** The sharer's timestamp, ms since its share started: a hint, not authenticated. */
  captured: number;
  data: Uint8Array<ArrayBuffer>;
}

/** The frames in a body, in order; a record cut short ends it. */
export function* records(body: Uint8Array<ArrayBuffer>): Generator<FrameRecord> {
  const v = new DataView(body.buffer, body.byteOffset, body.byteLength);
  let p = 0;
  while (p + HEADER <= body.length) {
    const len = v.getUint32(p, true);
    if (p + HEADER + len > body.length) return;
    yield {
      flags: v.getUint8(p + 4),
      seq: v.getUint32(p + 5, true),
      at: Number(v.getBigUint64(p + 9, true)),
      captured: v.getUint32(p + 17, true),
      data: body.subarray(p + HEADER, p + HEADER + len),
    };
    p += HEADER + len;
  }
}

/** A camera pull's section header. */
export const SECTION = 13;
/** A section's state: the tile's frames follow. */
export const TILE_FRAMES = 0;
/** A section's state: the app ended the tile (closed, or back to its own decoder). */
export const TILE_GONE = 1;

export interface TileSection {
  /** The generation the app gave the tile (`camera-pull`). */
  gen: number;
  /** The app ended the tile: no records. */
  gone: boolean;
  /** The tile's frames, as `records` reads them. */
  records: Uint8Array<ArrayBuffer>;
}

/** The tiles' sections in a camera pull's body, in order; a section cut short ends it, and one
 *  in a state this page does not know is passed over. */
export function* tileSections(body: Uint8Array<ArrayBuffer>): Generator<TileSection> {
  const v = new DataView(body.buffer, body.byteOffset, body.byteLength);
  let p = 0;
  while (p + SECTION <= body.length) {
    const state = v.getUint8(p + 8);
    const len = v.getUint32(p + 9, true);
    if (p + SECTION + len > body.length) return;
    if (state === TILE_FRAMES || state === TILE_GONE) {
      yield {
        gen: Number(v.getBigUint64(p, true)),
        gone: state === TILE_GONE,
        records: body.subarray(p + SECTION, p + SECTION + len),
      };
    }
    p += SECTION + len;
  }
}
