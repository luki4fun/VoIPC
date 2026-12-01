// The FFmpeg every desktop build compiles against and ships: one pinned,
// SHA-256-checked BtbN build per OS, the same here, in CI and in the releases.
//
// `npm run ffmpeg` fetches the one for this OS and prints where it is (`win64`
// or `linux64` picks one); `build`, `dev` and `build:windows` fetch theirs
// themselves. FFMPEG_DIR still points a build at another tree, e.g.
// FFMPEG_DIR=/usr for a distribution package that links the system's FFmpeg.
//
// Linux builds used to compile against whatever FFmpeg the distribution
// shipped, so a distribution update could break `npm run build` here while CI
// (Ubuntu's 6.1) stayed green: Arch's FFmpeg 9.1 did exactly that on
// 2026-11-30. The AppImage then carried Ubuntu's FFmpeg and, through it,
// Ubuntu's libva, which finds no drivers on other distributions. BtbN's build
// needs nothing but glibc 2.28 and opens the host's libva at runtime.
import { createHash } from 'node:crypto';
import {
  appendFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync,
  rmSync, symlinkSync, writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';
import { IS_WINDOWS, ROOT, checkFfmpegAbi, fail, info, ok, run } from '../lib.mjs';

// A month-end autobuild, pinned by hash: BtbN rebuilds `latest` every day and
// prunes the dailies, but keeps the month-end ones. These libraries ship in the
// installer, the AppImage and the .deb, and decode peers' bitstreams, so an
// unchecked download is out. The major has to be one ffmpeg-next knows:
// checkFfmpegAbi() in lib.mjs enforces it. CI's cache keys are this file's
// hash, so a new pin is a new key; the release notes read these lines.
const FFMPEG_RELEASE = 'autobuild-2026-11-30-12-45';
const LINUX64_ASSET = 'ffmpeg-n9.1-7-gb19b76de55-linux64-gpl-shared-9.1.tar.xz';
const LINUX64_SHA256 = '85073619134aceab23f39b27e60fc7fed27a59e15b40ad12555b172bf4b595a5';
const WIN64_ASSET = 'ffmpeg-n9.1-7-gb19b76de55-win64-gpl-shared-9.1.zip';
const WIN64_SHA256 = '65b78c3dd8e2885e1ac98f8ff39ae04fde4d88e9373fe30f24b87a4644ff3df4';

const PINS = {
  linux64: { asset: LINUX64_ASSET, sha256: LINUX64_SHA256, dirEnv: 'VOIPC_FFMPEG_LINUX64' },
  win64: { asset: WIN64_ASSET, sha256: WIN64_SHA256, dirEnv: 'VOIPC_FFMPEG_WIN64' },
};

export const FFMPEG_HINT = 'Set VOIPC_FFMPEG_ASSET (a release/asset path under BtbN/FFmpeg-Builds) and '
  + 'VOIPC_FFMPEG_SHA256 to an n8.x or n9.x "-shared" build and run the task again.';

/** The private library directory the Linux binary's rpath names ($ORIGIN/../lib/voipc). */
export const LINUX_LIB_DIR = 'lib/voipc';

const home = () => process.env.HOME ?? process.env.USERPROFILE ?? '';

/** Where the pinned tree of `kind` lives (VOIPC_FFMPEG_WIN64 / _LINUX64 move it). */
export function ffmpegDir(kind) {
  return process.env[PINS[kind].dirEnv] || join(home(), '.local', 'share', 'voipc', `ffmpeg-${kind}`);
}

/** Headers plus the libraries a build links and the app loads. */
export function haveFfmpeg(kind, dir) {
  if (!existsSync(join(dir, 'include', 'libavcodec', 'avcodec.h'))) return false;
  if (kind === 'win64') {
    return existsSync(join(dir, 'lib', 'avcodec.lib')) && existsSync(join(dir, 'bin'))
      && readdirSync(join(dir, 'bin')).some((f) => /^avcodec-\d+\.dll$/i.test(f));
  }
  return existsSync(join(dir, 'lib'))
    && readdirSync(join(dir, 'lib')).some((f) => /^libavcodec\.so\.\d+$/.test(f));
}

function wanted(kind) {
  // An override names its own release and must bring its own hash.
  const override = process.env.VOIPC_FFMPEG_ASSET;
  if (override) {
    const sha256 = process.env.VOIPC_FFMPEG_SHA256;
    if (!sha256) fail(`VOIPC_FFMPEG_ASSET needs VOIPC_FFMPEG_SHA256 too.\n     ${FFMPEG_HINT}`);
    return { path: override, sha256: sha256.toLowerCase() };
  }
  return { path: `${FFMPEG_RELEASE}/${PINS[kind].asset}`, sha256: PINS[kind].sha256 };
}

/**
 * The pinned FFmpeg of `kind` ('linux64' or 'win64'), downloaded once. A tree
 * from an older pin is replaced; one a VOIPC_FFMPEG_* variable points at is
 * used as it is when it is complete, since someone put it there on purpose.
 */
export function fetchFfmpeg(kind) {
  const dir = ffmpegDir(kind);
  const want = wanted(kind);
  const stamp = `${want.path}\n${want.sha256}\n`;
  const marker = join(dir, '.voipc-pin');
  const chosen = Boolean(process.env[PINS[kind].dirEnv]);
  const current = existsSync(marker) ? readFileSync(marker, 'utf8') : null;
  if (haveFfmpeg(kind, dir) && (current === stamp || (chosen && current === null))) {
    ok(`FFmpeg (${kind}) present at ${dir}`);
    checkFfmpegAbi(dir, FFMPEG_HINT);
    return dir;
  }
  // The default directory is this script's own; a chosen one is replaced only
  // when this script filled it (it has a marker) or it is empty.
  if (chosen && current === null && existsSync(dir) && readdirSync(dir).length) {
    fail(`${dir} (${PINS[kind].dirEnv}) is not empty and holds no complete FFmpeg — not replacing it.`,
      `Empty it, or unset ${PINS[kind].dirEnv} to use the default location.`);
  }
  if (existsSync(dir)) info(`FFmpeg (${kind}) at ${dir} is not the pinned build — replacing it`);

  const url = `https://github.com/BtbN/FFmpeg-Builds/releases/download/${want.path}`;
  info(`downloading FFmpeg (${want.path}, ~55-90 MiB)...`);
  mkdirSync(dirname(dir), { recursive: true });
  // Next to the destination, so the rename stays on one filesystem (/tmp is
  // often a tmpfs, and a rename across filesystems fails).
  const tmp = mkdtempSync(join(dirname(dir), '.ffmpeg-dl-'));
  try {
    const archive = join(tmp, want.path.endsWith('.zip') ? 'ffmpeg.zip' : 'ffmpeg.tar.xz');
    if (run('curl', ['-fL', '--progress-bar', '-o', archive, url], { allowFailure: true }) !== 0) {
      fail(`download failed: ${url}\n     ${FFMPEG_HINT}`);
    }
    const got = createHash('sha256').update(readFileSync(archive)).digest('hex');
    if (got !== want.sha256) {
      fail(`${want.path} has SHA-256 ${got}, expected ${want.sha256} — not extracting it`);
    }
    ok('FFmpeg download matches its pinned SHA-256');
    info('extracting...');
    mkdirSync(join(tmp, 'x'));
    if (archive.endsWith('.zip')) {
      // Windows has no unzip, but its tar (bsdtar) reads zip files.
      if (IS_WINDOWS) run('tar', ['-xf', archive, '-C', join(tmp, 'x')]);
      else run('unzip', ['-q', archive, '-d', join(tmp, 'x')]);
    } else {
      run('tar', ['-xJf', archive, '-C', join(tmp, 'x')]);
    }
    const inner = readdirSync(join(tmp, 'x'), { withFileTypes: true })
      .filter((e) => e.isDirectory())
      .map((e) => e.name);
    if (inner.length !== 1) fail(`unexpected archive layout in ${want.path}`);
    writeFileSync(join(tmp, 'x', inner[0], '.voipc-pin'), stamp);

    rmSync(dir, { recursive: true, force: true });
    renameSync(join(tmp, 'x', inner[0]), dir);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }

  if (!haveFfmpeg(kind, dir)) {
    fail('FFmpeg extracted but headers or libraries are missing.\n'
      + '     Use an asset whose name contains "shared" — those ship include/ and the libraries.');
  }
  ok(`FFmpeg (${kind}) installed to ${dir}`);
  checkFfmpegAbi(dir, FFMPEG_HINT);
  return dir;
}

/**
 * Point <target>/lib/voipc at the tree's libraries. The Linux binary looks for
 * FFmpeg in $ORIGIN/../lib/voipc (client/src-tauri/build.rs): /usr/lib/voipc
 * in the .deb, and this link for a binary run straight from target/release or
 * target/debug.
 */
export function linkLinuxLibs(ffmpegRoot) {
  const target = process.env.CARGO_TARGET_DIR || join(ROOT, 'target');
  const link = join(target, LINUX_LIB_DIR);
  mkdirSync(dirname(link), { recursive: true });
  let stat = null;
  try {
    stat = lstatSync(link);
  } catch { /* not there yet */ }
  if (stat && !stat.isSymbolicLink()) fail(`${link} exists and is not a link — move it away and build again`);
  if (stat) rmSync(link);
  symlinkSync(join(ffmpegRoot, 'lib'), link);
  return link;
}

export default function ffmpeg(_task, args) {
  const kind = args.find((a) => !a.startsWith('-')) ?? (IS_WINDOWS ? 'win64' : 'linux64');
  if (!PINS[kind]) fail(`unknown FFmpeg build "${kind}": linux64 or win64`);
  const dir = process.env.FFMPEG_DIR || fetchFfmpeg(kind);
  if (kind === 'linux64' && !IS_WINDOWS) ok(`linked ${linkLinuxLibs(dir)}`);
  // CI: every later step builds and runs against this tree.
  if (args.includes('--github-env')) {
    if (!process.env.GITHUB_ENV) fail('--github-env outside GitHub Actions');
    const lines = [`FFMPEG_DIR=${dir}`];
    if (kind === 'linux64') {
      lines.push(`LD_LIBRARY_PATH=${[join(dir, 'lib'), process.env.LD_LIBRARY_PATH].filter(Boolean).join(':')}`);
    }
    appendFileSync(process.env.GITHUB_ENV, `${lines.join('\n')}\n`);
  }
  console.log(dir);
}
