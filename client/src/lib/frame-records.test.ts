import { test } from "node:test";
import assert from "node:assert/strict";
import { GAP, KEY, records, tileSections, TILE_FRAMES, TILE_GONE } from "./frame-records.ts";

/** A record as view_queue.rs writes it. */
function record(flags: number, seq: number, at: number, data: number[], captured = 0): number[] {
  const b = new Uint8Array(21);
  const v = new DataView(b.buffer);
  v.setUint32(0, data.length, true);
  v.setUint8(4, flags);
  v.setUint32(5, seq, true);
  v.setBigUint64(9, BigInt(at), true);
  v.setUint32(17, captured, true);
  return [...b, ...data];
}

test("a body reads as the frames the app queued, in order", () => {
  const body = new Uint8Array([
    ...record(KEY, 7, 1_763_000_000_123, [1, 2, 3], 4_000_033),
    ...record(GAP, 8, 1_763_000_000_160, []),
  ]);
  const got = [...records(body)].map((r) => ({ ...r, data: [...r.data] }));
  assert.deepEqual(got, [
    { flags: KEY, seq: 7, at: 1_763_000_000_123, captured: 4_000_033, data: [1, 2, 3] },
    { flags: GAP, seq: 8, at: 1_763_000_000_160, captured: 0, data: [] },
  ]);
});

test("a record cut short ends the body", () => {
  const whole = record(0, 1, 0, [9, 9]);
  const body = new Uint8Array([...whole, ...record(0, 2, 0, [5, 5, 5]).slice(0, 23)]);
  assert.equal([...records(body)].length, 1);
});

/** A camera pull's section as view_queue.rs writes it. */
function section(gen: number, state: number, recs: number[]): number[] {
  const b = new Uint8Array(13);
  const v = new DataView(b.buffer);
  v.setBigUint64(0, BigInt(gen), true);
  v.setUint8(8, state);
  v.setUint32(9, recs.length, true);
  return [...b, ...recs];
}

test("a camera pull reads as each tile's records, and the tiles the app ended", () => {
  const body = new Uint8Array([
    ...section(41, TILE_FRAMES, [...record(KEY, 1, 5, [1]), ...record(0, 2, 6, [2, 2])]),
    ...section(42, TILE_GONE, []),
    ...section(43, 9, record(0, 1, 7, [3])),
    ...section(44, TILE_FRAMES, record(GAP, 3, 8, [4])),
  ]);
  const got = [...tileSections(body)].map((s) => ({
    gen: s.gen,
    gone: s.gone,
    data: [...records(s.records)].map((r) => [...r.data]),
  }));
  assert.deepEqual(got, [
    { gen: 41, gone: false, data: [[1], [2, 2]] },
    { gen: 42, gone: true, data: [] },
    // 43: a state this page does not know, passed over
    { gen: 44, gone: false, data: [[4]] },
  ]);
  // A section cut short ends the body
  assert.equal([...tileSections(body.subarray(0, body.length - 1))].length, 2);
});
