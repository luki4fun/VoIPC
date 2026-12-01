// Desktop client: `dev` (debug + run) and `build` (release), for the OS you are on.
//
// Replaces build.sh, dev.sh, build.ps1 and dev.ps1. Those four differed only in
// one verb and, on Windows, in a block of DLL staging.
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, copyFileSync } from 'node:fs';
import { join } from 'node:path';
import {
  CLIENT, ROOT, MAX_AVCODEC_MAJOR, IS_WINDOWS, avcodecMajor, capture, checkFfmpegAbi, checkTrayLib, fail,
  head, info, npmInstall, ok, run, syncVersion, writeTempConfig,
} from '../lib.mjs';
import { writeNotices } from './notices.mjs';
import { downloadFfmpeg } from './windows-cross.mjs';

/**
 * Refuse to start a Linux build against an FFmpeg the bindings cannot use.
 *
 * Only a *newer* FFmpeg breaks: ffmpeg-next compiles its optional features out
 * against an older one (Ubuntu 24.04 ships libavcodec 60 and CI builds there
 * happily), while a newer one adds enum variants its exhaustive matches do not
 * cover. The Windows paths have always checked this against a pinned tree;
 * Linux did not, because for a long time no distribution shipped anything
 * newer. Rolling ones now do, and the failure is fourteen screens of
 * `non-exhaustive patterns` inside generated bindings, minutes in, with nothing
 * in it naming FFmpeg. One line now, before anything is compiled.
 */
function checkLinuxFfmpegAbi() {
  // Whatever the build will actually compile against: an explicit tree, or
  // whatever pkg-config resolves.
  const major = process.env.FFMPEG_DIR
    ? avcodecMajor(process.env.FFMPEG_DIR)
    : (capture('pkg-config', ['--modversion', 'libavcodec']) || '').split('.')[0];
  if (!major) return; // nothing to judge; the build's own probe will complain
  if (Number(major) <= Number(MAX_AVCODEC_MAJOR)) {
    ok(`FFmpeg libavcodec ${major} — ffmpeg-next builds against this major`);
    return;
  }
  fail(`FFmpeg is libavcodec ${major}; ffmpeg-next supports up to ${MAX_AVCODEC_MAJOR}.`,
    'The Rust bindings will not compile against it: a newer FFmpeg adds enum\n'
    + '     variants the crate does not know.\n'
    + '     Either bump ffmpeg-next (crates/voipc-video/Cargo.toml) to a release that\n'
    + '     knows this FFmpeg, or keep an older tree beside the system one and point\n'
    + '     FFMPEG_DIR at its prefix. On Arch an older package is often still cached:\n'
    + '       mkdir -p ~/.local/share/voipc/ffmpeg && tar -C ~/.local/share/voipc/ffmpeg \\\n'
    + '         --zstd -xf /var/cache/pacman/pkg/ffmpeg-*.pkg.tar.zst usr/include usr/lib\n'
    + '       FFMPEG_DIR=~/.local/share/voipc/ffmpeg/usr npm run build\n'
    + '     If a build already ran against the newer one, its generated bindings stay\n'
    + '     in the target directory and get reused even once FFMPEG_DIR is set.\n'
    + '     `cargo clean -p ffmpeg-sys-next` does not reach them; delete them:\n'
    + '       rm -rf target/release/build/ffmpeg-sys-next-* target/release/build/ffmpeg-next-*');
}

/** Newest entry of a directory, by name. */
function newestDir(dir) {
  if (!existsSync(dir)) return null;
  const entries = readdirSync(dir, { withFileTypes: true })
    .filter((e) => e.isDirectory())
    .map((e) => e.name)
    .sort();
  return entries.length ? entries[entries.length - 1] : null;
}

/**
 * Reproduce what vcvarsall.bat sets up, the way build.ps1 did: locate MSVC and
 * the Windows SDK through vswhere and hand the paths to cl.exe, the linker and
 * bindgen's clang.
 */
function windowsMsvcEnv() {
  const env = {};
  const pf86 = process.env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)';
  const pf = process.env['ProgramFiles'] ?? 'C:\\Program Files';

  // The same pinned FFmpeg the cross build and the releases use, downloaded on
  // first use: a minute, where vcpkg compiled for half an hour and followed
  // FFmpeg head past what ffmpeg-next supports. An explicit FFMPEG_DIR wins,
  // and its ABI is checked before anything is compiled against it rather than
  // ten minutes later inside the bindings.
  const ffmpegRoot = process.env.FFMPEG_DIR || downloadFfmpeg();
  checkFfmpegAbi(ffmpegRoot,
    'Point FFMPEG_DIR at an FFmpeg 8.x tree — an "n8.x-win64-gpl-shared" build from\n'
    + '     https://github.com/BtbN/FFmpeg-Builds/releases has the headers and .lib files.');
  env.FFMPEG_DIR = ffmpegRoot;
  // Only point bindgen at a libclang that is actually there. Setting this to a
  // path that does not exist is worse than leaving it unset, because bindgen
  // can otherwise find libclang through PATH.
  const llvmBin = process.env.LIBCLANG_PATH || join(pf, 'LLVM', 'bin');
  if (existsSync(llvmBin)) env.LIBCLANG_PATH = llvmBin;

  const vswhere = join(pf86, 'Microsoft Visual Studio', 'Installer', 'vswhere.exe');
  let vsPath = null;
  let msvcVer = null;
  let vsMajor = null;
  if (existsSync(vswhere)) {
    vsPath = capture(vswhere, [
      '-latest', '-products', '*',
      '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
      '-property', 'installationPath',
    ]);
    const version = capture(vswhere, [
      '-latest', '-products', '*',
      '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
      '-property', 'installationVersion',
    ]);
    vsMajor = version ? Number.parseInt(version.split('.')[0], 10) : null;
    if (vsPath) {
      const verFile = join(vsPath, 'VC', 'Auxiliary', 'Build', 'Microsoft.VCToolsVersion.default.txt');
      if (existsSync(verFile)) msvcVer = readFileSync(verFile, 'utf8').trim();
    }
  }
  if (!vsPath) {
    info('vswhere found no Visual Studio C++ toolset — relying on an already-configured shell');
  }

  const includes = [join(ffmpegRoot, 'include')];
  const libs = [join(ffmpegRoot, 'lib')];

  if (vsPath && msvcVer) {
    const msvcRoot = join(vsPath, 'VC', 'Tools', 'MSVC', msvcVer);
    // Force MSVC so the cmake-based crates don't pick up a clang from PATH —
    // but only if it is really there, since a bogus CC breaks every cc-rs crate.
    const cl = join(msvcRoot, 'bin', 'Hostx64', 'x64', 'cl.exe');
    if (existsSync(cl)) {
      env.CC = cl;
      env.CXX = cl;
    }
    includes.push(join(msvcRoot, 'include'));
    libs.push(join(msvcRoot, 'lib', 'x64'));
  }

  const sdkRoot = join(pf86, 'Windows Kits', '10');
  const sdkVer = newestDir(join(sdkRoot, 'Include'));
  if (sdkVer) {
    includes.push(
      join(sdkRoot, 'Include', sdkVer, 'ucrt'),
      join(sdkRoot, 'Include', sdkVer, 'shared'),
      join(sdkRoot, 'Include', sdkVer, 'um'),
    );
    libs.push(join(sdkRoot, 'Lib', sdkVer, 'ucrt', 'x64'), join(sdkRoot, 'Lib', sdkVer, 'um', 'x64'));
  }

  env.INCLUDE = [...includes, process.env.INCLUDE ?? ''].filter(Boolean).join(';');
  env.LIB = [...libs, process.env.LIB ?? ''].filter(Boolean).join(';');

  // bindgen's clang needs the MSVC/SDK headers spelled out; the paths contain
  // spaces, so each -I is quoted.
  const clangArgs = [join(ffmpegRoot, 'include')];
  if (vsPath && msvcVer) clangArgs.push(join(vsPath, 'VC', 'Tools', 'MSVC', msvcVer, 'include'));
  if (sdkVer) clangArgs.push(join(sdkRoot, 'Include', sdkVer, 'ucrt'));
  env.BINDGEN_EXTRA_CLANG_ARGS = clangArgs.map((p) => `"-I${p}"`).join(' ');

  // Only pin the CMake generator for VS 2022, whose name we know. On anything
  // newer, leave it unset so CMake picks the newest installed toolset itself
  // instead of failing on a hardcoded name.
  if (!process.env.CMAKE_GENERATOR && vsMajor === 17) {
    env.CMAKE_GENERATOR = 'Visual Studio 17 2022';
  }

  // ffmpeg-sys-next's build script runs bindgen over the FFmpeg headers on its
  // main thread, which overflows Windows' 1 MiB default stack there (nightly
  // windows-native, 2026-11-03). link.exe reads LINK as extra options for every
  // binary of this build, build scripts included: Linux's 8 MiB. The releases
  // are cross-built on Linux and never see it.
  env.LINK = [process.env.LINK, '/STACK:8388608'].filter(Boolean).join(' ');

  // The FFmpeg DLLs must be findable at runtime when the app is started here.
  const ffmpegBin = join(ffmpegRoot, 'bin');
  if (!(process.env.PATH ?? '').includes(ffmpegBin)) {
    env.PATH = `${ffmpegBin};${process.env.PATH ?? ''}`;
  }
  return env;
}

/** Copy the DLLs the app loads at runtime into the bundle staging dir. */
function stageWindowsDlls(ffmpegBin) {
  const staging = join(CLIENT, 'src-tauri', 'external-dlls');
  rmSync(staging, { recursive: true, force: true });
  mkdirSync(staging, { recursive: true });

  if (!existsSync(ffmpegBin)) {
    fail(`FFmpeg binaries not found at ${ffmpegBin}`,
      'Set FFMPEG_DIR to a prebuilt FFmpeg 8.x tree, or unset it to use the pinned download.');
  }

  // FFmpeg, and x264/x265 and the Intel oneVPL dispatcher where a build ships
  // them as DLLs. NVENC and AMF need none; they load from the GPU driver.
  const patterns = [/^av.*\.dll$/i, /^sw.*\.dll$/i, /^(lib)?x26[45].*\.dll$/i,
    /^postproc.*\.dll$/i, /^(lib)?vpl.*\.dll$/i];
  let staged = 0;
  for (const name of readdirSync(ffmpegBin)) {
    if (patterns.some((re) => re.test(name))) {
      copyFileSync(join(ffmpegBin, name), join(staging, name));
      staged++;
    }
  }
  ok(`staged ${staged} DLLs for bundling`);
}

export default function desktop(task, args) {
  const isDev = task === 'dev';
  const version = syncVersion();
  head(`${isDev ? 'Running' : 'Building'} VoIPC ${version} for ${process.platform}`);

  // CMake 4 removed compatibility with project files declaring < 3.5, which
  // libopus does — treat them as 3.5 instead of hard-erroring. Every task that
  // can reach a CMake-based crate needs this: the cross build and the Android
  // build set it too. It only bites where the vendored Opus is actually built,
  // so a Linux host that resolves libopus through pkg-config never sees it.
  const env = { CMAKE_POLICY_VERSION_MINIMUM: '3.5' };
  let config;
  // tauri.conf.json leaves bundle.active unset, which means "off" — so without
  // this a release build produces the bare binary and silently skips both the
  // installers and the beforeBundleCommand hook.
  const userPickedBundles = args.some((a) => a === '--bundles' || a === '-b');
  // `tauri build --debug` writes to target/debug instead of target/release.
  const profile = args.includes('--debug') ? 'debug' : 'release';

  if (IS_WINDOWS) {
    Object.assign(env, windowsMsvcEnv());
    if (!isDev) stageWindowsDlls(join(env.FFMPEG_DIR, 'bin'));
    // Ship the staged DLLs next to the exe, and disable the Linux-only
    // AppImage hook. This has to go through --config: the TAURI_CONFIG
    // environment variable of Tauri v1 is ignored by the v2 CLI.
    config = {
      build: { beforeBundleCommand: '' },
      bundle: { resources: { 'external-dlls/*': './' } },
    };
    if (!isDev) {
      config.bundle.active = true;
      if (!userPickedBundles) config.bundle.targets = ['nsis'];
    }
  } else {
    checkLinuxFfmpegAbi();
    // bindgen's bundled clang cannot find the GCC system headers on its own.
    const gccInclude = capture('gcc', ['-print-file-name=include']);
    if (gccInclude) env.BINDGEN_EXTRA_CLANG_ARGS = `-I${gccInclude}`;

    if (!isDev) {
      checkTrayLib();

      // bundle-libs stages the app's shared libraries into appimage-libs/;
      // this mapping is what copies them into the AppImage. It used to be set
      // through TAURI_CONFIG, which the v2 CLI ignores, so the staged
      // libraries were silently dropped.
      config = {
        bundle: {
          active: true,
          linux: { appimage: { files: { '/usr/lib': 'appimage-libs/' } } },
        },
      };
      // rpm is not built: it needs rpmbuild and nothing in the project ships one.
      if (!userPickedBundles) config.bundle.targets = ['deb', 'appimage'];
      // linuxdeploy and appimagetool cannot use FUSE in a container or on a
      // runner; extracting instead works everywhere.
      env.APPIMAGE_EXTRACT_AND_RUN = process.env.APPIMAGE_EXTRACT_AND_RUN ?? '1';
      // linuxdeploy ships its own binutils, which is older than the libraries
      // on rolling distributions and aborts on the .relr.dyn section that
      // RELR-relocated libraries carry. Distribution libraries arrive stripped
      // anyway, so skipping the step costs almost nothing.
      env.NO_STRIP = process.env.NO_STRIP ?? '1';

      // Copying the mapped files into an AppDir left over from a previous run
      // fails with EEXIST, so a rebuild only works from a clean one.
      for (const dir of ['appimage', 'appimage_deb']) {
        rmSync(join(ROOT, 'target', profile, 'bundle', dir), { recursive: true, force: true });
      }
    }
  }

  npmInstall();
  // Before Tauri runs Vite, which copies client/public into the bundle
  writeNotices();

  const cmd = ['tauri', isDev ? 'dev' : 'build'];
  const cfg = config ? writeTempConfig(config) : null;
  if (cfg) cmd.push('--config', cfg.file);
  try {
    run('npx', [...cmd, ...args], { cwd: CLIENT, env });
  } finally {
    cfg?.cleanup();
  }

  if (isDev) return;

  head('Build complete');
  const bundleDir = join(ROOT, 'target', profile, 'bundle');
  for (const kind of ['appimage', 'deb', 'rpm', 'nsis', 'msi']) {
    const dir = join(bundleDir, kind);
    if (!existsSync(dir)) continue;
    for (const f of readdirSync(dir)) {
      if (/\.(AppImage|deb|rpm|exe|msi)$/i.test(f)) ok(join(dir, f));
    }
  }
}
