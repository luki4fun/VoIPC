// Shared helpers for the VoIPC build tasks.
//
// Everything here used to be copy-pasted across the root shell and PowerShell
// scripts — the version sync alone existed in seven places in two languages.
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

/** Repo root, derived from this file's location — never from cwd, because
 *  Tauri invokes the bundle-libs task with cwd set to client/. */
export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
export const CLIENT = join(ROOT, 'client');
export const IS_WINDOWS = process.platform === 'win32';

const C = {
  green: '\x1b[0;32m',
  yellow: '\x1b[1;33m',
  red: '\x1b[0;31m',
  cyan: '\x1b[0;36m',
  off: '\x1b[0m',
};

export const ok = (...m) => console.log(`${C.green}[ok]${C.off}`, ...m);
export const info = (...m) => console.log(`${C.yellow}[..]${C.off}`, ...m);
export const err = (...m) => console.error(`${C.red}[!!]${C.off}`, ...m);
export const head = (m) => console.log(`\n${C.cyan}=== ${m} ===${C.off}`);

/** Abort the task with a message. */
export class TaskError extends Error {}
export const fail = (...m) => {
  throw new TaskError(m.join(' '));
};

/**
 * Merge overrides into the current environment. A key set to undefined or null
 * is *removed*, which is how the cross build clears host variables that would
 * otherwise poison it.
 */
function mergeEnv(overrides = {}) {
  const env = { ...process.env };
  for (const [k, v] of Object.entries(overrides)) {
    if (v === undefined || v === null) delete env[k];
    else env[k] = String(v);
  }
  return env;
}

/**
 * Run a command, inheriting stdio. Throws if it exits non-zero.
 * npm/npx are batch files on Windows and need a shell there.
 */
export function run(cmd, args = [], opts = {}) {
  const needsShell = IS_WINDOWS && /^(npm|npx|rustup|cargo|choco)$/.test(cmd);
  const res = spawnSync(cmd, args, {
    stdio: opts.stdio ?? 'inherit',
    cwd: opts.cwd ?? ROOT,
    env: mergeEnv(opts.env),
    shell: opts.shell ?? needsShell,
  });
  if (res.error) fail(`failed to start ${cmd}: ${res.error.message}`);
  if (res.status !== 0) {
    if (opts.allowFailure) return res.status ?? 1;
    fail(`${cmd} ${args.join(' ')} exited with ${res.status ?? 'a signal'}`);
  }
  return 0;
}

/** Run a command and capture stdout. Returns '' on failure. */
export function capture(cmd, args = [], opts = {}) {
  const needsShell = IS_WINDOWS && /^(npm|npx|rustup|cargo)$/.test(cmd);
  const res = spawnSync(cmd, args, {
    cwd: opts.cwd ?? ROOT,
    env: mergeEnv(opts.env),
    encoding: 'utf8',
    shell: opts.shell ?? needsShell,
  });
  if (res.status !== 0) return '';
  return (res.stdout ?? '').trim();
}

/** Absolute path of an executable on PATH, or null. */
export function which(tool) {
  const probe = IS_WINDOWS ? 'where' : 'which';
  const res = spawnSync(probe, [tool], { encoding: 'utf8', shell: IS_WINDOWS });
  if (res.status !== 0) return null;
  const first = (res.stdout ?? '').split(/\r?\n/).find(Boolean);
  return first ? first.trim() : null;
}

/**
 * Verify every tool is present, reporting all misses at once rather than
 * failing on the first. `hints` maps a missing set to install instructions.
 */
export function requireTools(tools, hints = []) {
  const missing = tools.filter((t) => !which(t));
  if (missing.length === 0) return;
  err(`missing required tools: ${missing.join(', ')}`);
  for (const hint of hints) console.error(`     ${hint}`);
  fail('install the tools above and retry');
}

/** The single source of truth: [workspace.package] version in the root Cargo.toml. */
export function workspaceVersion() {
  const toml = readFileSync(join(ROOT, 'Cargo.toml'), 'utf8');
  const m = toml.match(/^version\s*=\s*"([^"]+)"/m);
  if (!m) fail('could not read [workspace.package] version from Cargo.toml');
  return m[1];
}

// Files carrying a copy of the version, and how to find it in each. A relay
// admits any app that speaks its protocol, so a stale copy here does not lock
// anyone out — but the app would call itself something else than its release.
const VERSION_SITES = [
  {
    file: join(CLIENT, 'src-tauri', 'tauri.conf.json'),
    // Only the first "version" key — the file has just one, but be explicit.
    re: /"version":\s*"[^"]*"/,
    make: (v) => `"version": "${v}"`,
  },
  {
    file: join(CLIENT, 'package.json'),
    re: /"version":\s*"[^"]*"/,
    make: (v) => `"version": "${v}"`,
  },
  {
    // npm rewrites the lockfile from package.json on every `npm install`, so a
    // stale version here turns into churn on a tracked file during a CI build.
    // Both copies: the root object and the "" entry of `packages`.
    file: join(CLIENT, 'package-lock.json'),
    re: /"version":\s*"[^"]*"/g,
    make: (v) => `"version": "${v}"`,
    /** Only the first two "version" keys belong to this package. */
    limit: 2,
  },
  {
    // Separate Cargo workspace, so the root [workspace.package] version does
    // not reach it; it ends up in the generated wasm package.json.
    file: join(ROOT, 'crates', 'voipc-web', 'Cargo.toml'),
    re: /^version = "[^"]*"/m,
    make: (v) => `version = "${v}"`,
  },
  {
    // The website: every release version on it — the download links and
    // their asset names, the Join button, the status bar. A version is the
    // only three-part number the page carries; the guards keep a four-part
    // one (the example IP in the console) whole. With an optional -rc.N, or
    // after one rc sync the next sync would skip it silently — and only that
    // form: a general pre-release would take `.apk` for part of "-rc.1.apk"
    // and drop it on the next sync (it did, at 1.3.1-rc.1).
    file: join(ROOT, 'website', 'index.html'),
    re: /(?<![\d.])\d+\.\d+\.\d+(?:-rc\.\d+)?(?![\d.]*\d)/g,
    make: (v) => v,
    optional: true,
  },
  {
    // The setup page: its version (data-version, which its setup scripts download)
    // and the status bar. The same guards as the home page.
    file: join(ROOT, 'website', 'config.html'),
    re: /(?<![\d.])\d+\.\d+\.\d+(?:-rc\.\d+)?(?![\d.]*\d)/g,
    make: (v) => v,
    optional: true,
  },
  {
    // The FiveM example resource. A stale version here is cosmetic — FiveM
    // only prints it — but it was hand-maintained and had already drifted.
    file: join(ROOT, 'sdk', 'fivem-voipc', 'fxmanifest.lua'),
    re: /^version '[^']*'/m,
    make: (v) => `version '${v}'`,
    optional: true,
  },
  {
    // The `state` payload in the SDK documentation, written out twice: once in
    // docs/SDK.md and once in the module doc comment it was copied from.
    file: join(ROOT, 'docs', 'SDK.md'),
    re: /"version":"[^"]*","sdk":1/,
    make: (v) => `"version":"${v}","sdk":1`,
    optional: true,
  },
  {
    file: join(CLIENT, 'src-tauri', 'src', 'sdk.rs'),
    re: /"version":"[^"]*","sdk":1/,
    make: (v) => `"version":"${v}","sdk":1`,
    optional: true,
  },
  {
    // Commands people copy: verifying a release's files and running the
    // relay's image. Only the version after a release asset or image name.
    file: join(ROOT, 'SECURITY.md'),
    re: /(?<=VoIPC_|voipc-server:|VoIPC-android-)\d+\.\d+\.\d+(?:-rc\.\d+)?/g,
    make: (v) => v,
    optional: true,
  },
  {
    file: join(ROOT, 'docs', 'OPERATING.md'),
    re: /(?<=ghcr\.io\/luki4fun\/voipc-server:)\d+\.\d+\.\d+(?:-rc\.\d+)?/g,
    make: (v) => v,
    optional: true,
  },
];

/**
 * Propagate the workspace version into every file that repeats it.
 * With { check: true } nothing is written and a mismatch is an error — that is
 * what CI uses, so a release build never silently rewrites tracked files.
 */
export function syncVersion({ check = false, quiet = false } = {}) {
  const version = workspaceVersion();
  const stale = [];

  for (const site of VERSION_SITES) {
    if (!existsSync(site.file)) {
      if (site.optional) continue;
      fail(`version file missing: ${site.file}`);
    }
    const before = readFileSync(site.file, 'utf8');
    if (!site.re.test(before)) {
      if (site.optional) continue;
      fail(`no version field found in ${site.file}`);
    }
    // `make` may use $1/$2 backreferences, which only expand when replace()
    // gets a string — so the counting form is used only where a limit asks
    // for it (the lockfile repeats "version" for every dependency).
    let replaced = 0;
    const after = site.limit
      ? before.replace(site.re, (m) => (++replaced > site.limit ? m : site.make(version)))
      : before.replace(site.re, site.make(version));
    if (after === before) continue;

    const rel = site.file.slice(ROOT.length + 1);
    if (check) {
      stale.push(rel);
    } else {
      writeFileSync(site.file, after);
      if (!quiet) info(`version ${version} → ${rel}`);
    }
  }

  if (check && stale.length) {
    err(`these files disagree with Cargo.toml (${version}): ${stale.join(', ')}`);
    fail('run `npm run version:sync` and commit the result');
  }
  return version;
}

/**
 * Write a Tauri config override to a temp file and hand back its path.
 *
 * `tauri build --config` takes either JSON or a path. Passing JSON inline
 * breaks on Windows: npm and npx are batch files, so they have to be spawned
 * through cmd.exe, which strips the double quotes and leaves Tauri with
 * `{build:{beforeBundleCommand:}}` — "key must be a string". A file has no
 * quoting to lose.
 */
export function writeTempConfig(config) {
  const dir = mkdtempSync(join(tmpdir(), 'voipc-tauri-config-'));
  const file = join(dir, 'config.json');
  writeFileSync(file, JSON.stringify(config));
  return { file, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

// The newest FFmpeg the pinned ffmpeg-next knows: 9.1 (see Cargo.lock) tops out
// at FFmpeg 9.x / libavcodec 63. Every build compiles against the pinned BtbN
// tree of tools/tasks/ffmpeg.mjs (9.1) unless FFMPEG_DIR names another; older
// trees down to 6.1 still build — the crate compiles its newer APIs out (4.x
// does not: the encoder uses the VAAPI pixel format). A *newer* one does not
// either: its enums grow variants the crate's exhaustive matches do not cover,
// and the error arrives as a screenful of C minutes into a build, naming
// nothing that leads back to here. That is not hypothetical — vcpkg tracks
// FFmpeg head, and Arch's 9.0 (September 2026) and 9.1 (2026-11-30) each broke
// `npm run build` here while it still used the system's FFmpeg. This check
// reads the major only, and a minor can break the build too (9.1 added CUDA
// types and enum variants that ffmpeg-sys-next 9.0.1 and ffmpeg-next 9.0.0 did
// not know): a new pin is checked with a build before it lands, and an
// FFMPEG_DIR tree newer than the crates needs both crates updated.
export const MAX_AVCODEC_MAJOR = '63';

/** LIBAVCODEC_VERSION_MAJOR from an FFmpeg tree's headers, or null. */
export function avcodecMajor(dir) {
  for (const f of ['version_major.h', 'version.h']) {
    const p = join(dir, 'include', 'libavcodec', f);
    if (!existsSync(p)) continue;
    const m = readFileSync(p, 'utf8').match(/define\s+LIBAVCODEC_VERSION_MAJOR\s+(\d+)/);
    if (m) return m[1];
  }
  return null;
}

/**
 * Abort unless an FFmpeg tree is the major ffmpeg-next expects. `hint` says how
 * to get the right one, since that differs per platform and build path.
 */
export function checkFfmpegAbi(dir, hint) {
  const headerMajor = avcodecMajor(dir);
  if (!headerMajor) return; // no headers to judge; the build's own probe will complain

  // The DLLs and .so files carry the major in their name, so a tree assembled
  // from two downloads is caught here rather than at load time on a user's machine.
  const binDir = join(dir, 'bin');
  const libDir = join(dir, 'lib');
  const dll = existsSync(binDir)
    ? readdirSync(binDir).find((f) => /^avcodec-\d+\.dll$/i.test(f))
    : null;
  const so = !dll && existsSync(libDir)
    ? readdirSync(libDir).find((f) => /^libavcodec\.so\.\d+$/.test(f))
    : null;
  const libMajor = (dll ?? so)?.match(/(\d+)(\.dll)?$/i)?.[1] ?? null;
  if (libMajor && libMajor !== headerMajor) {
    fail(`FFmpeg headers (${headerMajor}) and libraries (${libMajor}) disagree in ${dir} —`,
      'mixed downloads? Delete that directory and install FFmpeg again.');
  }

  if (Number(headerMajor) > Number(MAX_AVCODEC_MAJOR)) {
    fail(`FFmpeg in ${dir} is libavcodec ${headerMajor};`,
      `ffmpeg-next supports up to ${MAX_AVCODEC_MAJOR}.\n`
      + `     The Rust bindings will not compile against it.\n`
      + (hint ? `     ${hint}` : ''));
  }
  ok(`FFmpeg libavcodec ${headerMajor} — ffmpeg-next builds against this`);
}

/**
 * Abort a bundling build on a Linux host that has no appindicator library.
 *
 * The tray (tauri's `tray-icon` feature) makes the Tauri CLI look the library
 * up through pkg-config when it bundles — since CLI 2.12, which also reads the
 * desktop-only tauri features — and panic when it is missing, after the whole
 * release build. The check is the *host's*, so a Windows installer built from
 * Linux needs the library just the same.
 */
export function checkTrayLib() {
  const found = ['ayatana-appindicator3-0.1', 'appindicator3-0.1']
    .some((lib) => capture('pkg-config', ['--variable=libdir', lib]));
  if (found) return;
  fail('No appindicator library found (pkg-config ayatana-appindicator3-0.1).',
    'The Tauri CLI needs it to bundle, even for Windows. Install it, then build again:\n'
    + '       Arch:          sudo pacman -S libayatana-appindicator\n'
    + '       Debian/Ubuntu: sudo apt install libayatana-appindicator3-dev');
}

/** Install the client's npm dependencies if they are missing — exactly the
 *  lockfile's (`npm ci`), so a release runner builds what was tested. */
export function npmInstall() {
  if (existsSync(join(CLIENT, 'node_modules'))) return;
  info('installing npm dependencies...');
  const locked = existsSync(join(CLIENT, 'package-lock.json'));
  run('npm', [locked ? 'ci' : 'install'], { cwd: CLIENT });
}

/** Add a rustup target unless it is already installed. */
export function ensureRustTarget(target) {
  const installed = capture('rustup', ['target', 'list', '--installed']);
  if (installed.split(/\r?\n/).includes(target)) return;
  info(`adding Rust target ${target}...`);
  run('rustup', ['target', 'add', target]);
}

/** Put ~/.cargo/bin on PATH for this process, as every script used to do. */
export function addCargoBinToPath() {
  const home = process.env.HOME || process.env.USERPROFILE;
  if (!home) return;
  const cargoBin = join(home, '.cargo', 'bin');
  const sep = IS_WINDOWS ? ';' : ':';
  if (!(process.env.PATH ?? '').split(sep).includes(cargoBin)) {
    process.env.PATH = `${cargoBin}${sep}${process.env.PATH ?? ''}`;
  }
}
