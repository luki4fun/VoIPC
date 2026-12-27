# Building VoIPC

## Quick Setup

Setup scripts install all required tools and dependencies automatically:

```bash
# Linux (Ubuntu/Debian via apt, Arch via pacman)
./setup.sh

# Windows (PowerShell, run as Administrator)
.\setup.ps1
```

Then use the commands below.

---

## Command reference

Everything runs from the repo root as `npm run <task>`, on Linux and Windows
alike. `node tools/voipc.mjs --help` lists the tasks. Arguments after `--` pass
straight through to the underlying tool.

### Release builds

| Command | Builds | Output |
|---|---|---|
| `npm run build` | desktop client for the current OS | Linux: `target/release/bundle/{deb,appimage}/` · Windows: `target/release/bundle/nsis/` |
| `npm run build:windows` | Windows client, cross-compiled from Linux | `target/x86_64-pc-windows-msvc/release/` + `bundle/nsis/` |
| `npm run web` | wasm + Vite bundle, then the server that embeds it | `target/release/voipc-server`, `release/VoIPC-web-<v>.tar.gz` |
| `npm run android -- release` | signed APK (needs `keystore.properties`) | `release/VoIPC-android-release.apk` |
| `npm run release` | the web bundle and the server, copied into `release/` | `release/voipc-server` (host glibc), `release/VoIPC-web-<v>.tar.gz` |
| `npm run check:windows` | `cargo check` of the Windows client, cross from Linux (what CI runs on a pull request) | — |
| `npm run android -- check` | `cargo check` of the Android client | — |

Everything at once, in the same versions a release ships: push a `v*` tag and
let `.github/workflows/release.yml` build all four platforms.

**Do not run the desktop client straight out of `cargo build`.** The UI is
embedded into the binary by a Cargo feature that `npm run build` passes and a
bare `cargo build -p voipc-client` does not, so that binary opens its window on
the Vite dev server instead of on itself. With no dev server running, the whole
window is the browser's own error page — *"Could not connect to localhost:
Connection refused"* — which looks exactly like a broken app. Everything behind
the window still runs, which is why the game SDK port is open and answering
while the screen says that. The binary now says so in its log on the first line.
Use `npm run dev` (dev server plus app) or `npm run build`; to run a release
binary by hand, build it with `cargo build -p voipc-client --release --features
tauri/custom-protocol`.

### Demo builds (a default server in the connect dialog)

`VITE_DEFAULT_SERVER=host[:port]` bakes a server into the connect dialog, so a
build handed to someone starts pointing at your relay. The port defaults to
9987; an IPv6 literal goes in brackets (`[2001:db8::1]:9987`).

```bash
VITE_DEFAULT_SERVER=demo.example.org npm run build            # desktop
VITE_DEFAULT_SERVER=demo.example.org npm run web              # web bundle + server
VITE_DEFAULT_SERVER=demo.example.org npm run android -- release
```

Leave it unset for a normal release: the dialog then starts at `localhost:9987`
in the desktop app and at the page's own origin in the browser. The release
workflow takes the same value as the optional `default_server` input when you
run it by hand from the Actions tab; tag builds never set it.

### Where problem reports go

"Tell the developer" sends to the address in `INBOX` (`crates/voipc-crypto/src/feedback.rs`), sealed to the key beside
it. If you build VoIPC for others under your own name, put your own inbox there (`tools/inbox/README.md`) or set it to
`None`. With `None` the dialog offers to save the report instead, and nothing is sent.

### Debug builds

| Command | Notes |
|---|---|
| `npm run dev` | debug build **and run** the desktop client |
| `npm run build -- --debug` | debug build without running — lands in `target/debug/` |
| `npm run web -- --debug` | debug server binary at `target/debug/voipc-server` |
| `npm run android -- debug` | unsigned debug APK — no keystore needed |

`npm run build:windows` is release-only. A debug Windows
cross build would need the real debug CRT, which cannot be shipped and is
deliberately stubbed out (see the cross-compiling section).

### Other

| Command | Purpose |
|---|---|
| `npm run test:web` | headless two-browser end-to-end check |
| `npm run version:sync` | propagate the `Cargo.toml` version everywhere |
| `npm run version:check` | fail if any copy has drifted (used by CI) |
| `npm run setup:windows` | one-time cross-build toolchain |
| `npm run setup:android` | one-time Android SDK/NDK/JDK |

Useful flags: `--bundles deb`, `--bundles nsis,msi` to pick installer formats;
`VOIPC_NO_BUNDLE=1` to skip the Windows installer.

---

## Linux

### System Dependencies (Ubuntu/Debian)

```bash
sudo apt-get install -y \
  libclang-dev \
  libturbojpeg0-dev \
  nasm \
  libpipewire-0.3-dev \
  libgbm-dev \
  libasound2-dev \
  libssl-dev \
  libgtk-3-dev \
  libwebkit2gtk-4.1-dev \
  libjavascriptcoregtk-4.1-dev \
  libsoup-3.0-dev \
  libayatana-appindicator3-dev
```

| Package | Required by |
|---------|-------------|
| `libclang-dev` | libclang for bindgen (generates FFmpeg Rust bindings) |
| `libturbojpeg0-dev` | Fast JPEG encoding (screen share frame delivery) |
| `nasm` | SIMD assembly for libjpeg-turbo |
| `libpipewire-0.3-dev` | Screen capture via PipeWire ScreenCast |
| `libgbm-dev` | Screen capture (GBM buffer management) |
| `libasound2-dev` | Audio capture/playback (ALSA via cpal) |
| `libssl-dev` | TLS (rustls/ring) |
| `libgtk-3-dev` | Tauri window management |
| `libwebkit2gtk-4.1-dev` | Tauri webview |
| `libjavascriptcoregtk-4.1-dev` | Tauri webview JS engine |
| `libsoup-3.0-dev` | Tauri HTTP client |
| `libayatana-appindicator3-dev` | System tray icon (optional at runtime: without the library there is no tray and closing the window quits) |

FFmpeg is not in the list: the first build downloads the pinned one (see [FFmpeg](#ffmpeg)).

### System Dependencies (Arch / Manjaro / CachyOS)

```bash
sudo pacman -S --needed \
  clang libjpeg-turbo nasm libpipewire mesa alsa-lib \
  openssl gtk3 webkit2gtk-4.1 libsoup3 libayatana-appindicator \
  curl base-devel
```

### Runtime Dependencies (for running the .deb on another machine)

The `.deb` package produced by `npm run build` declares its dependencies, so `apt` will
install them automatically, and carries FFmpeg itself in `/usr/lib/voipc`. If you
distribute the raw binary instead, put the pinned FFmpeg's libraries in `../lib/voipc`
beside it (where its rpath looks), and the target system needs these **runtime**
libraries (not the `-dev` packages):

```bash
sudo apt-get install -y \
  libturbojpeg \
  libpipewire-0.3-0t64 \
  libgbm1 \
  libasound2t64 \
  libgtk-3-0 \
  libwebkit2gtk-4.1-0 \
  libjavascriptcoregtk-4.1-0 \
  libsoup-3.0-0 \
  libayatana-appindicator3-1
```

> **Note:** Package names with version suffixes (e.g. `libasound2t64`) vary between Ubuntu/Debian
> releases. The names above match **Ubuntu 24.04 (Noble)**; older releases drop the `t64`
> (e.g. `libasound2` on Ubuntu 22.04).

### Build Scripts

Every build task runs through one command, identically on Linux and Windows:

```bash
npm run dev            # Debug build + run
npm run build          # Release build (deb + AppImage)
```

These set the required environment variables automatically, use the tauri CLI
from the client's npm devDependencies (`npx tauri`) — no global
`cargo install tauri-cli` — and run `npm install` on first use.
`node tools/voipc.mjs --help` lists every task. Arguments after `--` are passed
straight through, e.g. `npm run build -- --bundles deb`.

### Environment Variables (if building manually)

```bash
export PATH="$HOME/.cargo/bin:$PATH"
export BINDGEN_EXTRA_CLANG_ARGS="-I$(gcc -print-file-name=include)"
```

`BINDGEN_EXTRA_CLANG_ARGS` is needed because bindgen's bundled clang can't find GCC system headers (`stdbool.h`, etc.) without the explicit include path. `gcc -print-file-name=include` resolves the right directory on any distro; the build scripts set this automatically.

## Windows

### Prerequisites

1. **Rust** via [rustup](https://rustup.rs/) (select the MSVC toolchain)
2. **Visual Studio Build Tools** (or full Visual Studio) with the "Desktop development with C++" workload — provides MSVC compiler and Windows SDK
3. **Node.js** (for the Svelte frontend)
4. **CMake** — builds the pinned libopus (`l4f-audiopus-sys`) and libjpeg-turbo (`turbojpeg-sys`) ([cmake.org](https://cmake.org/download/))
5. **NASM** — required for SIMD optimizations in libjpeg-turbo and x265 ([nasm.us](https://www.nasm.us/))
6. **LLVM** — required by bindgen to generate FFmpeg Rust bindings (`winget install LLVM.LLVM`)
7. **protoc** — required by the `libsignal-protocol` build (`winget install Google.Protobuf`)
8. **FFmpeg** — nothing to install: the first build downloads the same pinned, SHA-256-checked FFmpeg 9.1 build the releases ship (from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases), into `%USERPROFILE%\.local\share\voipc\ffmpeg-win64`). It has the software encoders and the hardware ones (NVIDIA NVENC, AMD AMF, Intel QuickSync) for H.264 and H.265; NVENC and AMF load from the GPU driver at runtime.

Make sure `cmake`, `nasm`, `protoc`, and LLVM are on your `PATH`. Or just run `.\setup.ps1` which handles all of the above.

The CMake generator is detected through vswhere rather than hardcoded, so a
machine on a newer Visual Studio than 2022 still builds.

### FFmpeg

Every desktop build compiles against and ships one FFmpeg: BtbN's `gpl-shared`
FFmpeg 9.1, the same build on Linux and Windows, here and in CI, pinned by release
and SHA-256 in [tools/tasks/ffmpeg.mjs](tools/tasks/ffmpeg.mjs). The first
`npm run build`, `npm run dev` or `npm run build:windows` downloads it into
`~/.local/share/voipc/ffmpeg-linux64` (or `ffmpeg-win64`); `npm run ffmpeg` does only
that and prints where. A new pin replaces the old tree on the next build. Nothing in
the build depends on the FFmpeg a distribution has installed: until 1.14.1 a Linux
build compiled against the system's, and Arch's FFmpeg 9.1 broke `npm run build` the
day it arrived while CI, on Ubuntu's 6.1, stayed green.

On Linux the binary finds the libraries through a relative rpath,
`$ORIGIN/../lib/voipc`: `/usr/lib/voipc` in the .deb, and `target/lib/voipc` (a link
the build task makes) when `target/release/voipc-client` runs straight from the tree.
The AppImage carries them in its own `usr/lib`. It leaves ALSA's `libasound` and
`libpipewire` to the host: both open plugins from their own distribution's folder, so
Ubuntu's gave no sound, share or camera on Arch or Fedora. BtbN's build needs nothing but glibc
2.28 and opens the host's libva at runtime, so VAAPI finds the distribution's
drivers. A plain `cargo build` or `cargo test`, outside the build tasks, still uses
the system FFmpeg through pkg-config unless `FFMPEG_DIR` is set; this gives it the
pinned one, as CI does:

```bash
export FFMPEG_DIR=$(npm run -s ffmpeg | tail -1) LD_LIBRARY_PATH=$FFMPEG_DIR/lib
```

To build against another tree, point `FFMPEG_DIR` at it — an `n8.x` or `n9.x`
`-shared` build, or `/usr` for a distribution's own: it wins over the pinned download
for headers, libraries and what the packages carry. `ffmpeg-next` 9.1 builds
against FFmpeg 6.1 up to 9.1 (libavcodec 63); only the pin is tested. FFmpeg 4.x
does not build: it lacks the VAAPI pixel format the encoder uses. An FFmpeg newer
than the crates know breaks the build until both are updated, and not only a new
major: 9.1 (a minor) added CUDA types and enum variants that `ffmpeg-sys-next` 9.0.1
and `ffmpeg-next` 9.0.0 did not know. Every build path checks the major before
compiling anything and stops with a message instead of a screenful of C errors ten
minutes in; a minor release passes that check. An FFmpeg from vcpkg, which older
versions of `setup.ps1` installed, is no longer used.

### Screen sharing

Screen capture on Windows uses Windows.Graphics.Capture (displays and windows). Desktop audio is captured via WASAPI loopback.

### Build Scripts

```powershell
npm run dev            # Debug build + run
npm run build          # Release build (NSIS installer)
npm run build -- --bundles nsis,msi   # both installer formats
```

### Building manually

```powershell
cd client
npm install
npx tauri dev      # Debug build + run
npx tauri build    # Release build
```

## Windows: cross-compiling from Linux

You can build the Windows client on a Linux machine with no Windows install, VM,
Wine or Proton involved. `clang-cl` and `lld-link` are native Linux binaries that
speak the MSVC ABI; [cargo-xwin](https://github.com/rust-cross/cargo-xwin)
downloads the Microsoft CRT and Windows SDK, and FFmpeg comes from a prebuilt
Windows build instead of vcpkg (vcpkg cannot build `x64-windows` ports off Windows).

```bash
npm run setup:windows   # one-time: toolchain, NSIS, prebuilt Windows FFmpeg
npm run build:windows   # release build + NSIS installer
```

Output:

- `target/x86_64-pc-windows-msvc/release/voipc-client.exe`
- `target/x86_64-pc-windows-msvc/release/bundle/nsis/VoIPC_<version>_x64-setup.exe`

### Prerequisites

```bash
# Arch
sudo pacman -S --needed clang lld llvm ninja cmake nasm protobuf unzip curl
paru -S nsis          # AUR — the NSIS installer bundler

# Debian/Ubuntu
sudo apt install clang lld llvm ninja-build cmake nasm protobuf-compiler unzip curl nsis
```

`npm run setup:windows` checks all of these, adds the `x86_64-pc-windows-msvc`
Rust target, installs `cargo-xwin`, and downloads FFmpeg. On first build
cargo-xwin fetches ~600 MB of Microsoft CRT/SDK into `~/.cache/cargo-xwin`. By
using it you accept the [Microsoft license](https://go.microsoft.com/fwlink/?LinkId=2086102);
that cache is **not redistributable**, so never commit or ship it.

### Environment knobs

| Variable | Default | Purpose |
|---|---|---|
| `VOIPC_FFMPEG_WIN64` | `~/.local/share/voipc/ffmpeg-win64` | Where the Windows FFmpeg lives (`VOIPC_FFMPEG_LINUX64` for Linux's) |
| `VOIPC_FFMPEG_ASSET` | the pin in `tools/tasks/ffmpeg.mjs` | Which [BtbN build](https://github.com/BtbN/FFmpeg-Builds/releases) to fetch, as `release/asset`; needs `VOIPC_FFMPEG_SHA256` |
| `VOIPC_NO_BUNDLE` | unset | Set to `1` to build just the `.exe` (skips needing NSIS) |
| `VOIPC_TURBOJPEG_WIN64` | unset | Point at a prebuilt libjpeg-turbo if the vendored CMake build fails |
| `XWIN_CACHE_DIR` | `~/.cache/cargo-xwin` | Where the MSVC CRT/SDK is cached |

The FFmpeg build must be a **`-shared`** one (those ship `include/` and the MSVC
`lib/*.lib` import libraries) and must not be newer than the FFmpeg major
`ffmpeg-next` knows — currently FFmpeg 9.x / libavcodec 63. The GPL variant is required for
`libx264` and `libx265`; it also has NVENC, AMF and QSV compiled in.

### Differences from a native Windows build

- **NSIS installers only.** MSI needs WiX, which only runs on Windows. Releases
  ship the NSIS installer; no MSI is built anywhere.
- **Opus keeps its SIMD paths (since 1.15).** libopus 1.6.1
  (`l4f-audiopus-sys`) knows clang-cl and gives its SSE4.1 and AVX2
  sources the flags they need per file, choosing the path at runtime from the
  CPU, as on Linux. Before, the old vendored copy needed
  `xwin-msvc-toolchain.cmake` to switch those paths off.
- **The installer is unsigned**, same as the native build.
- **Untestable on Linux:** WASAPI audio, Windows.Graphics.Capture, and the
  NVENC/AMF/QSV encoders. WebView2 also does not work under Wine, so `wine
  voipc-client.exe` only proves the binary loads and finds its DLLs.

### Verifying the build

```bash
# Every non-system DLL listed here must be in client/src-tauri/external-dlls/
llvm-readobj --coff-imports target/x86_64-pc-windows-msvc/release/voipc-client.exe |
    grep -oiE '[A-Za-z0-9_.-]+\.dll' | sort -fu

# Run the Windows unit tests under Wine
WINEDEBUG=-all WINEPATH="$HOME/.local/share/voipc/ffmpeg-win64/bin" \
    cargo xwin test --release --target x86_64-pc-windows-msvc \
    -p voipc-protocol -p voipc-crypto -p l4f-audio
```

## Releases (GitHub Actions)

`.github/workflows/release.yml` builds every artifact and opens a **draft**
release for review. Push a tag to run it, or dispatch it manually from the
Actions tab to rehearse without tagging:

```bash
git tag v1.0.0 && git push origin v1.0.0
```

It refuses to build if the tag and `[workspace.package] version` disagree, or if
any copy of the version has drifted. The version is `X.Y.Z` or `X.Y.Z-rc.N`. A
release candidate becomes a pre-release, never "latest", and ships no `.deb`.
Release notes come from the matching `## [x.y.z]` section of `CHANGELOG.md`; a
release candidate falls back to its final version's section. The workflow adds a
"Third-party code and its source" section, read from the pins.

Publishing the draft starts `release-published.yml`. That workflow pushes the relay's
container image and updates the release-candidate updater feed.

**Cutting a release**, in this order:
1. Set `version` in `[workspace.package]` of the root `Cargo.toml`.
2. `npm run version:sync` copies it to every other version site (`npm run version:check`
   confirms).
3. `cargo update --workspace` in `.`, `crates/voipc-web`, `crates/voipc-media-wasm` and `fuzz`:
   only our own crates' lock lines change. The tag run fetches `crates/voipc-media-wasm` with
   `--locked` too. A stale root or voipc-web lock fails the tag run in its first minute; a
   stale `fuzz/Cargo.lock` fails only the nightly fuzz job, after the merge.
4. The `## [x.y.z]` section of `CHANGELOG.md`. One section serves every release candidate of
   that version, because their notes fall back to it.
5. The migrations the release ships, with their SHA-256, in `SHIPPED` in
   `crates/voipc-relay-accounts/tests/migrations.rs`, from the first release candidate on: a relay that
   ran a release candidate has applied them.
6. One green PR run, with no advisory annotation in its cargo-deny job: advisories block only a
   tag.
7. Tag and push. The builds run beside the tests, and nothing is signed until the tests pass.
8. For a release candidate, look at the `Nightly` run its tag started (reproducible build,
   native Windows build). It holds nothing up, and the schedule sees `main` only.

**Pins and checks.** Every action is pinned by commit, and Dependabot moves the pins.
Every job first checks the lockfiles against the manifests (`cargo fetch --locked`).
FFmpeg, on Linux and Windows, is a pinned month-end build, checked against its SHA-256. The Gradle
distribution is checked against its checksum, and the wrapper jar is validated.

**Reproducible builds.** The static server, the web tarball and the wasm build to the
same bytes from the same commit, given the same paths: `SOURCE_DATE_EPOCH` is the
commit time, and `nightly.yml` builds them twice and compares. To rebuild a release's
bytes, build from a git checkout of its tag (the bundle carries
`git rev-parse --short HEAD`; outside a checkout, set `VOIPC_BUILD_HASH` to it), and
leave `VITE_DEFAULT_SERVER` unset, not empty. The AppImage, the
`.deb` and the installer can be rebuilt but are not bit-identical: they bundle the
runner's system libraries of that day.

| Job | Runner | Produces |
|---|---|---|
| `linux` | ubuntu-24.04 | AppImage, `.deb`, static musl server, web bundle |
| `linux-smoke` | ubuntu-24.04 | starts that AppImage, installs and starts that `.deb`, and fails when one does not stay up |
| `windows` | ubuntu-24.04 | NSIS `.exe`, cross-built with cargo-xwin |
| `windows-smoke` | windows-2025 | installs that `.exe` and fails when the app does not stay up |
| `android` | ubuntu-24.04 | the APK, unsigned |
| `sign` | ubuntu-24.04, `environment: release` | the signed APK, the updater signatures, `latest.json` |
| `publish` | ubuntu-24.04 | `SHA256SUMS`, build attestations, the draft release |

The repository is public, so all of this runs on free standard runners.

Windows is cross-built rather than built on a Windows runner, and it is the same
`build:windows` task described above — so a red CI build reproduces at home in
minutes. The native path was tried first and never produced a release: it took
FFmpeg from the runner's vcpkg, which follows FFmpeg head, so it spent forty
minutes building an FFmpeg newer than the crate and eight more compiling before
dying in its bindings. No MSI is built; WiX is Windows-only, and nothing here has ever
produced one.

Every build and test step runs through `tools/ci-run.sh`, which repeats the tail of
a failure as a workflow annotation. Reading Actions logs through the API needs
admin rights on the repository even when it is public, and artifact downloads need
a token, but annotations need neither:

```sh
curl -s https://api.github.com/repos/luki4fun/VoIPC/actions/runs/<run-id>/jobs
curl -s https://api.github.com/repos/luki4fun/VoIPC/check-runs/<job-id>/annotations
```

### Signing secrets

No build job has a signing key. The `sign` job runs after every build is done, on tags
only, and in the `release` environment. That environment asks a reviewer before each run
and deploys only from `v*` tags and `main` (Settings → Environments). Its secrets:

| Secret | Value |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | `base64 -w0 voipc-release.jks` |
| `ANDROID_KEYSTORE_PASSWORD` | the keystore password |
| `ANDROID_KEY_ALIAS` | the key alias, e.g. `voipc` |
| `ANDROID_KEY_PASSWORD` | the key password |
| `TAURI_SIGNING_PRIVATE_KEY` | the updater's private key (`npx tauri signer generate`) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | its password |

A missing secret fails the tag's run instead of shipping without it.

**What the `sign` job does:**
- **The APK:** it signs it with `apksigner`, then fails unless the certificate is the one every
  earlier VoIPC APK carried (pinned in the workflow).
- **The updater:** it signs the AppImage and the NSIS installer for their version, and writes
  `latest.json`.

## Toolchain (all platforms)

- Rust via [rustup](https://rustup.rs/). `rust-toolchain.toml` pins the version (1.99.1,
  with clippy and rustfmt); rustup installs it on the first build. Each build adds the
  targets it needs.
- Node.js (for the Svelte frontend)
- Tauri CLI: `npm ci` in `client/`

`Cargo.lock` (the workspace's, `crates/voipc-web`'s and `crates/voipc-opus-wasm`'s) and
`client/package-lock.json` are committed: a tag has to build the same
dependency versions a year from now. CI checks them before anything builds.

CI's lint job is the bar for a change:
- `cargo fmt --all -- --check`;
- `cargo clippy --workspace --all-targets --locked -- -D warnings`, plus the wasm crates for
  `wasm32-unknown-unknown`;
- `npx tsc --noEmit` and `npx svelte-check --fail-on-warnings` in `client/`;
- `cargo deny check` against `deny.toml` (licences, crate sources, advisories). `npm run version:sync` keeps the npm
lockfile's own version field in step with `Cargo.toml`.

## Android

```bash
npm run setup:android   # one-time: SDK + NDK + JDK 21 + Rust targets in ~/android-sdk
npm run android -- [debug|release] [--target aarch64|armv7|x86_64|all]
```

`setup:android` bootstraps a fresh machine with no Android tooling: it
downloads the commandline-tools, accepts licenses, installs platform-tools,
the platform matching `compileSdk`, build-tools, the NDK, a bundled Temurin
JDK 21 (the Android Gradle plugin needs 17–21 — a too-new system Java won't
work), and the Rust cross-compile targets. Everything lands in `~/android-sdk`
(override with `ANDROID_HOME`); it is re-runnable and skips what's already
installed.

The build honors `ANDROID_HOME`, `ANDROID_NDK_HOME`, and `JAVA_HOME` if set,
otherwise auto-detects them (including the setup task's bundled JDK; newest
installed NDK wins) and tells you exactly what's missing.

### Release signing

Release builds need a keystore and a `keystore.properties` at the repo root.
Both are gitignored and must never be committed. To create them:

```bash
# keytool ships with the JDK; setup:android puts one in ~/android-sdk/jdk/bin
keytool -genkeypair -v \
  -keystore voipc-release.jks \
  -alias voipc \
  -keyalg RSA -keysize 4096 \
  -validity 10000 \
  -storetype PKCS12

cp keystore.properties.example keystore.properties
# then set storePassword and keyPassword to what you just chose
# (PKCS12 uses one password for both)
```

> **Escape backslashes in the passwords.** Gradle reads this file with
> `java.util.Properties`, where `\` is an escape character — a password
> containing `a\b` must be written `a\\b`. An unescaped one silently yields a
> different string and the build fails with *"keystore password was
> incorrect"*, even though the password is right.

> **Losing a keystore is permanent.** Android identifies an app by its signing
> key, so an APK signed with a new key cannot be installed as an update over one
> signed with the old key — users have to uninstall the old app first, which
> wipes its local data. Back this file up somewhere durable.

For CI, the same material goes in as repository secrets — see the release
workflow section below.

## Web client (browser)

```bash
npm run web         # wasm crate + Vite bundle + server binary that embeds it
VOIPC_SELFTEST=1 npm run web && npm run test:web   # headless two-browser end-to-end check
# test:web's move lane also needs: cargo build --release --locked -p voipc-server --example import_replay
```

The end-to-end check drives the page's built-in self-test, which only a bundle built with
`VOIPC_SELFTEST=1` contains: in a release it would let a crafted `?selftest` link connect,
write and open the microphone with nothing on screen. `test-web.sh` says so if it is missing.

`npm run web` installs the `wasm32-unknown-unknown` Rust target if missing. It then builds
`crates/voipc-web` with cargo, and writes the JS glue with `wasm-bindgen`. The first run installs
the exact `wasm-bindgen-cli` version the crate's `Cargo.lock` names, with
`cargo install --locked`. Next it builds the browser's Opus decoder (`crates/voipc-opus-wasm`),
bundles the Svelte app in web mode to `client/dist-web`, and finally builds the server, which
embeds that directory with `rust-embed`. Outputs:

- `target/release/voipc-server` — serves the web client at `https://<host>:<tcp_port>/`
- `release/VoIPC-web-<version>.tar.gz` — the static bundle, if you want to host it elsewhere

The wasm crates are separate Cargo workspaces (`crates/voipc-web`, `crates/voipc-opus-wasm`)
because they enable wasm-only features of `getrandom` and `ring`. Nothing of that leaks into the
native build.

Manual steps, if you prefer:

```bash
cd client
npm install
npm run build:wasm   # cargo + wasm-bindgen → client/src/lib/wasm (plus the Opus decoder)
npm run build:web    # wasm + vite build --mode web → client/dist-web
npm run dev:web      # dev server on http://localhost:1420 (point it at a running server)
cd .. && cargo build -p voipc-server --release
```

The web end-to-end test starts a server on test ports with a throwaway certificate, runs two headless
browsers with a fake microphone through the in-page self-test, and checks that they see each
other, get the voice room's media key (from the room's epoch key under the group key, over Signal with
`GK=0`), hear each other's voice, read each other's channel
messages and DMs, and that one watches the other's screen share (an animated canvas stands in
for the display, so no real capture is needed). Set `CHROME=/path/to/chrome` if Chromium is not
on `PATH`.

```bash
npm run test:web                                  # Chromium on both sides
BROWSER=firefox ./test-web.sh                     # Firefox on both sides
BROWSER_ALICE=chromium BROWSER_BOB=firefox ./test-web.sh   # Chromium shares H.264, Firefox watches
BROWSER_ALICE=firefox BROWSER_BOB=chromium ./test-web.sh   # Firefox shares VP9, Chromium watches
GK=0 ./test-web.sh                                # the same with the group key off (the live path)
```

The Firefox lane needs `certutil` (Arch: `nss`, Debian/Ubuntu: `libnss3-tools`) to trust the
test certificate. The move lane (`test-move.mjs`) imports with an example, which `npm run web` does
not build: `cargo build --release --locked -p voipc-server --example import_replay`.

## Server

```bash
cargo build -p voipc-server --release
# Binary: target/release/voipc-server
```
