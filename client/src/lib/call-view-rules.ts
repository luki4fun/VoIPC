// The call view's rules (1.18): the tiles a call shows (its shares and its people), which one is
// big (the focus, as Discord's), how the grid fits its tiles into the room it has, and the focused
// person's place in what a page asks to watch. Pure, so call-view-rules.test.ts drives them; the
// stores are stores/call-focus.ts and stores/call-view.ts, the view components/CallView.svelte.

/** One tile in the call view: a person (their camera, or their avatar), or the screen `user`
 *  shares (watched, ours, or one to watch). */
export interface CallTile {
  kind: "person" | "share";
  user: number;
}

/** A tile's name in the view, kept across renders: what the focus holds. */
export type TileKey = string;

export function tileKey(t: CallTile): TileKey {
  return `${t.kind}:${t.user}`;
}

/** The key of `user`'s share's tile. */
export function shareKey(user: number): TileKey {
  return `share:${user}`;
}

/** The person a focus is on, or null (no focus). */
export function focusedPerson(focus: TileKey | null): number | null {
  const m = focus === null ? null : /^person:(\d+)$/.exec(focus);
  return m ? Number(m[1]) : null;
}

export interface CallTilesInput {
  /** The people in the call, in its order. */
  members: readonly { user_id: number; is_screen_sharing?: boolean }[];
  /** Our own user id. */
  own: number;
  /** We share our screen: our own word, not the relay's, as our own marks are. */
  ownSharing: boolean;
  /** Whose share we watch, or null. */
  watching: number | null;
}

/** The call's tiles: the shares first, in the call's order (the one we watch always, its sharer
 *  in the list or not), then one per person. */
export function callTiles(i: CallTilesInput): CallTile[] {
  const sharers = i.members
    .filter((m) => (m.user_id === i.own ? i.ownSharing : m.is_screen_sharing === true))
    .map((m) => m.user_id);
  if (i.watching !== null && !sharers.includes(i.watching)) sharers.unshift(i.watching);
  return [
    ...sharers.map((user): CallTile => ({ kind: "share", user })),
    ...i.members.map((m): CallTile => ({ kind: "person", user: m.user_id })),
  ];
}

export interface Arrangement {
  /** The big tile, or null: the grid. */
  focused: CallTile | null;
  /** The rest, in the call's order: the strip under the big tile, or the whole grid. */
  others: CallTile[];
}

/** The focus `focus` on `tiles`: a focus whose tile is gone has lapsed, and the grid is back. */
export function arrange(tiles: readonly CallTile[], focus: TileKey | null): Arrangement {
  const focused = focus === null ? null : (tiles.find((t) => tileKey(t) === focus) ?? null);
  return { focused, others: focused === null ? [...tiles] : tiles.filter((t) => t !== focused) };
}

/** A focus to clear: one whose tile left a call that is on screen (with no tiles the call is
 *  not on screen, and the focus waits for it). */
export function focusLapsed(tiles: readonly CallTile[], focus: TileKey | null): boolean {
  return focus !== null && tiles.length > 0 && !tiles.some((t) => tileKey(t) === focus);
}

/** Columns for `n` tiles when the room they have is not known: as square as the count allows,
 *  never more than `max`. */
export function gridColumns(n: number, max: number): number {
  return Math.min(max, Math.max(1, Math.ceil(Math.sqrt(n))));
}

export interface GridFit {
  columns: number;
  /** Each tile's width, in px. */
  width: number;
}

/**
 * The grid that shows `n` tiles of shape `ratio` (width over height) biggest in a `width` x
 * `height` room with `gap` between them, at most `max` columns. A tile is never narrower than
 * `least`: when even one column cannot fit them all at that width, the grid keeps `least` and
 * scrolls. An unknown room (0) gives the square count at `least`.
 */
export function fitGrid(
  n: number,
  width: number,
  height: number,
  { gap = 12, ratio = 16 / 9, max = 4, least = 180 }: { gap?: number; ratio?: number; max?: number; least?: number } = {},
): GridFit {
  const count = Math.max(1, n);
  if (width <= 0 || height <= 0) return { columns: gridColumns(count, max), width: least };
  let best: GridFit = { columns: 1, width: 0 };
  for (let columns = 1; columns <= Math.min(count, max); columns++) {
    const rows = Math.ceil(count / columns);
    let w = (width - gap * (columns - 1)) / columns;
    const h = (height - gap * (rows - 1)) / rows;
    if (w / ratio > h) w = h * ratio;
    if (w > best.width) best = { columns, width: w };
  }
  if (best.width >= least) return { columns: best.columns, width: Math.floor(best.width) };
  // Too many for the room: as many columns of `least` as its width takes, and the grid scrolls
  const columns = Math.max(1, Math.min(max, count, Math.floor((width + gap) / (least + gap))));
  return { columns, width: Math.floor(Math.min(least, (width - gap * (columns - 1)) / columns)) };
}
