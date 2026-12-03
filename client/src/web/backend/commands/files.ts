// Files posted in chat (../files.ts; client/src-tauri/src/files.rs).
// Each entry mirrors the Tauri command of the same name.

import * as session from "../session";
import * as files from "../files";
import { bool, fail, need, num, optStr, str } from "./args";
import type { Args, Handler } from "./args";

export const filesCommands: Record<string, Handler> = {
  send_file: ({ body, headers }) => {
    const raw = (headers as Record<string, unknown> | undefined)?.["x-voipc-file"];
    let meta: Args;
    try {
      meta = JSON.parse(str(raw, "x-voipc-file"));
    } catch {
      fail("send_file needs its x-voipc-file header");
    }
    if (!(body instanceof Uint8Array)) fail("send_file takes the file's bytes");
    const s = need(meta.server);
    if (!s.files) fail(`Not connected to ${meta.server}`);
    return files.sendFile(s.files, files.parseConv(meta.conv), body, bool(meta.compress, "compress"), optStr(meta.op, "op") ?? undefined);
  },
  fetch_file: ({ server, conv, file, op }) =>
    files.fetchFile(
      session.sessionFor(str(server, "server"))?.files ?? null,
      str(server, "server"),
      files.parseConv(conv),
      files.parseFileArg(file),
      optStr(op, "op") ?? undefined,
    ),
  file_image: ({ server, conv, file, profile, op, still }) =>
    files.fileImage(
      session.sessionFor(str(server, "server"))?.files ?? null,
      str(server, "server"),
      files.parseConv(conv),
      files.parseFileArg(file),
      num(profile, "profile"),
      optStr(op, "op") ?? undefined,
      still === true,
    ),
  cancel_file: ({ op }) => files.cancel(str(op, "op")),
  forward_file: ({ server, conv, hash, op }) => {
    const s = need(server);
    if (!s.files) fail("This server keeps no files");
    return files.forwardFile(s.files, files.parseConv(conv), str(hash, "hash"), op == null ? undefined : str(op, "op"));
  },
  reseed_file: ({ server, conv, hash }) => {
    const s = need(server);
    const h = str(hash, "hash");
    if (s.files && /^[0-9a-f]{64}$/.test(h)) files.reseedFile(s.files, files.parseConv(conv), h);
  },
  file_cache_list: () => files.cacheList(),
  file_cache_retain: ({ hashes }) => {
    if (!Array.isArray(hashes)) fail("invalid hashes");
    files.cacheRetain(new Set(hashes.filter((h): h is string => typeof h === "string")));
  },
  file_cache_remove: ({ hashes }) => {
    if (!Array.isArray(hashes)) fail("invalid hashes");
    files.cacheRemove(hashes.filter((h): h is string => typeof h === "string"));
  },
  // The tab keeps files in its memory, at a size of its own (files.ts CACHE_CAP)
  set_file_cache_mb: () => fail("The browser's file cache has a fixed size"),
};
