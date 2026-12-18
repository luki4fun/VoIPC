// The server's emotes and stickers (../emotes.ts; client/src-tauri/src/emotes.rs).
// Each entry mirrors the Tauri command of the same name.

import * as files from "../files";
import * as emotes from "../emotes";
import { bool, fail, need, num, optStr, str } from "./args";
import type { Args, Handler } from "./args";

function strs(v: unknown, name: string): string[] {
  return Array.isArray(v) && v.every((x) => typeof x === "string") ? v : fail(`invalid ${name}`);
}

export const emotesCommands: Record<string, Handler> = {
  emote_image: ({ server, hash, sticker, still, fetchOnly, len }) => {
    const e = need(server).emotes;
    if (!e) fail("this server has no emotes");
    return e.image(str(hash, "hash"), bool(sticker, "sticker"), bool(still, "still"), fetchOnly === true, Number.isInteger(len) ? Number(len) : 0);
  },
  emote_file: async ({ server, hash }) => {
    const e = need(server).emotes;
    if (!e) fail("this server has no emotes");
    return (await e.file(str(hash, "hash"))).buffer;
  },
  emote_seed: ({ body, headers }) => {
    let meta: Args;
    try {
      meta = JSON.parse(str((headers as Record<string, unknown> | undefined)?.["x-voipc-seed"], "x-voipc-seed"));
    } catch {
      fail("emote_seed needs its x-voipc-seed header");
    }
    if (!(body instanceof Uint8Array)) fail("emote_seed takes the pictures' bytes");
    const n = num(meta.preview, "preview");
    if (n <= 0 || n > body.length) fail("emote_seed: no preview");
    return emotes.seed(str(meta.hash, "hash"), bool(meta.sticker, "sticker"), body.slice(0, n), n < body.length ? body.slice(n) : null);
  },
  emote_cache_size: () => emotes.cacheSize(),
  emote_missing: ({ items }) =>
    emotes.missing(
      (Array.isArray(items) ? items : []).map((i: { hash?: unknown; sticker?: unknown }) => ({ hash: str(i?.hash, "hash"), sticker: i?.sticker === true })),
    ),
  emote_cache_clear: () => emotes.cacheClear(),
  emote_cache_retain: ({ keep }) =>
    emotes.retain(Array.isArray(keep) ? keep.filter((h): h is string => typeof h === "string") : []),
  prepare_emote: ({ body, headers }) => {
    let meta: Args;
    try {
      meta = JSON.parse(str((headers as Record<string, unknown> | undefined)?.["x-voipc-prepare"], "x-voipc-prepare"));
    } catch {
      fail("prepare_emote needs its x-voipc-prepare header");
    }
    if (!(body instanceof Uint8Array)) fail("prepare_emote takes the picture's bytes");
    return emotes.prepareEmote(files.sanitizeImage, files.stripImage, body, bool(meta.sticker, "sticker"), num(meta.max_bytes, "max_bytes"));
  },
  read_emote_pack: async ({ body }) => {
    if (!(body instanceof Uint8Array)) fail("read_emote_pack takes the archive's bytes");
    return emotes.packAnswer(await files.readPack(body));
  },
  emote_add: ({ body, headers }) => {
    let meta: Args;
    try {
      meta = JSON.parse(str((headers as Record<string, unknown> | undefined)?.["x-voipc-emote"], "x-voipc-emote"));
    } catch {
      fail("emote_add needs its x-voipc-emote header");
    }
    if (!(body instanceof Uint8Array)) fail("emote_add takes the picture's bytes");
    const e = need(meta.server).emotes;
    if (!e) fail("this server has no emotes");
    const side = (v: unknown) => (Number.isInteger(v) ? Math.min(Math.max(Number(v), 0), 65_535) : 0);
    return e.add(str(meta.name, "name"), bool(meta.sticker, "sticker"), str(meta.pack, "pack"), body, side(meta.w), side(meta.h));
  },
  emote_remove: ({ server, names }) => need(server).emotes?.remove(strs(names, "names")),
  emote_move: ({ server, names, pack, sticker }) =>
    need(server).emotes?.move(strs(names, "names"), optStr(pack, "pack"), sticker == null ? null : bool(sticker, "sticker")),
  emote_rename: ({ server, from, to }) => need(server).emotes?.rename(str(from, "from"), str(to, "to")),
  emote_stickers: ({ server, on }) => need(server).emotes?.setStickers(bool(on, "on")),
};
