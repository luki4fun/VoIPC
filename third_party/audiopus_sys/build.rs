//! Builds the pinned libopus from xiph's release tarball in opus/ and links it
//! statically. There is deliberately no other way in: no pkg-config, no
//! `OPUS_LIB_DIR`, no `OPUS_STATIC`. The crates.io audiopus_sys took the
//! system's libopus where pkg-config found one and its own 2019-2020 snapshot
//! elsewhere, so a developer's build measured libopus 1.6 while the releases
//! shipped the snapshot (VoIPC 1.15.0, FA-3 F1).
//!
//! Options: DRED on (it also builds deep PLC in; the decoder still has to ask
//! for it with a complexity of 5 or more), OSCE off (LACE, NoLACE and the
//! bandwidth extension: about 16 MB of weights, used only from decoder
//! complexity 6). Always a Release build of the C code, whatever the cargo
//! profile, so that a debug build of the app decodes like the release.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

include!("src/pin.rs");

/// The app's minSdk (client/src-tauri/gen/android/app/build.gradle.kts).
const ANDROID_PLATFORM: &str = "android-26";

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let tarball = manifest
        .join("opus")
        .join(format!("opus-{OPUS_VERSION}.tar.gz"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/pin.rs");
    println!("cargo:rerun-if-changed={}", tarball.display());

    let source = unpack(&tarball, &out.join("src"));
    let lib = build(&source, &out.join("build"));

    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=opus");
    // For a crate that wants the headers (none does today): DEP_OPUS_INCLUDE
    println!("cargo:include={}", source.join("include").display());
    println!("cargo:version={OPUS_VERSION}");
}

/// The tarball, checked against the pin before a single byte of it is used,
/// unpacked afresh into `dir`. Returns the source root.
fn unpack(tarball: &Path, dir: &Path) -> PathBuf {
    let bytes = fs::read(tarball).unwrap_or_else(|e| {
        panic!(
            "{}: {e}\nThe pinned libopus tarball is part of the repository (third_party/audiopus_sys/README.md).",
            tarball.display()
        )
    });
    let got: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != OPUS_SHA256 {
        panic!(
            "{} has SHA-256 {got}, but the pin (src/pin.rs) is {OPUS_SHA256}: not building it.",
            tarball.display()
        );
    }

    // Afresh every time: a half-unpacked tree from an interrupted build must
    // not mix with this one. tar refuses entries that would land outside it.
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    }
    fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]))
        .unpack(dir)
        .unwrap_or_else(|e| panic!("unpacking {}: {e}", tarball.display()));
    let source = dir.join(format!("opus-{OPUS_VERSION}"));
    assert!(
        source.join("CMakeLists.txt").is_file(),
        "{} has no opus-{OPUS_VERSION}/CMakeLists.txt",
        tarball.display()
    );
    source
}

/// Configures and builds the static library; returns the directory it is in.
fn build(source: &Path, dir: &Path) -> PathBuf {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    // A fresh configuration every time this script runs: CMake's cache keeps
    // options a toolchain file once forced, so an edited toolchain file would
    // otherwise build with its old settings. A named toolchain file is an
    // input of the build like the tarball.
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    }
    if let Some(file) = env_for_target("CMAKE_TOOLCHAIN_FILE") {
        println!("cargo:rerun-if-changed={file}");
    }

    let mut cfg = cmake::Config::new(source);
    cfg.out_dir(dir)
        .profile("Release")
        .define("OPUS_DRED", "ON")
        .define("OPUS_OSCE", "OFF")
        .define("OPUS_BUILD_SHARED_LIBRARY", "OFF")
        .define("OPUS_BUILD_PROGRAMS", "OFF")
        .define("OPUS_BUILD_TESTING", "OFF")
        .define("BUILD_TESTING", "OFF")
        .define("OPUS_INSTALL_PKG_CONFIG_MODULE", "OFF")
        .define("OPUS_INSTALL_CMAKE_CONFIG_MODULE", "OFF")
        // Not lib64, which GNUInstallDirs picks on some distributions
        .define("CMAKE_INSTALL_LIBDIR", "lib");

    if target_os == "android" {
        android_toolchain(&mut cfg);
        if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("arm") {
            // 32-bit ARM: with NEON only "maybe", libopus 1.6.1 has its DNN
            // call a dispatch table (DNN_COMPUTE_LINEAR_IMPL) that
            // dnn/arm/arm_dnn_map.c defines only for dot-product CPUs, and the
            // link fails. Presuming NEON is the configuration aarch64 builds
            // by default, and costs nothing here: the NDK compiles every
            // armeabi-v7a C file with NEON anyway (since r21).
            cfg.define("OPUS_PRESUME_NEON", "ON");
        }
    }

    // With no generator named, the cmake crate drives Visual Studio's and
    // overwrites CMAKE_C_FLAGS_RELEASE with the compiler's flags minus every
    // /O, which would leave libopus unoptimised in a native Windows build.
    // These are CMake's own Release flags; the runtime (/MD) comes from
    // libopus' CMAKE_MSVC_RUNTIME_LIBRARY and the crate's CMAKE_C_FLAGS. The
    // cross build names Ninja (tools/tasks/windows-cross.mjs) and keeps
    // CMake's defaults untouched.
    if target_env == "msvc" && env_for_target("CMAKE_GENERATOR").is_none() {
        cfg.define("CMAKE_C_FLAGS_RELEASE", "/O2 /Ob2 /DNDEBUG");
    }

    // dnn/vec_avx.h emulates AVX with two SSE halves and calls the SSSE3
    // _mm_maddubs_epi16 in files built for plain SSE2 (dnn/nnet.c,
    // nnet_default.c); the call is never made there. clang-cl 18 (Ubuntu
    // 24.04's, which CI and the release cross build use) declares an
    // instruction family on MSVC targets only in files built for it, so those
    // files stop on an undeclared function; newer clang and MSVC declare them
    // all. Including the SSSE3 header first only declares: the objects are
    // byte-identical (checked with clang 18 and 23), and a call from code built
    // without SSSE3 would still fail to compile.
    if target_env == "msvc" {
        cfg.cflag("/FItmmintrin.h");
    }

    let dst = cfg.build();
    let lib = dst.join("lib");
    let name = if target_env == "msvc" {
        "opus.lib"
    } else {
        "libopus.a"
    };
    assert!(
        lib.join(name).is_file(),
        "the libopus build left no {name} in {}",
        lib.display()
    );
    lib
}

/// Android: the NDK's own CMake toolchain for the ABI cargo builds, unless a
/// toolchain file was named for this target (tools/tasks/android.mjs names
/// ndk-arm64-toolchain.cmake for aarch64). Without either, CMake 4 stops
/// with "Neither the NDK or a standalone toolchain was found".
fn android_toolchain(cfg: &mut cmake::Config) {
    if env_for_target("CMAKE_TOOLCHAIN_FILE").is_some() {
        return; // the cmake crate reads it itself
    }
    let vars = [
        "ANDROID_NDK_HOME",
        "ANDROID_NDK_ROOT",
        "NDK_HOME",
        "ANDROID_NDK",
    ];
    for v in vars {
        println!("cargo:rerun-if-env-changed={v}");
    }
    let ndk = vars
        .iter()
        .find_map(|v| env::var_os(v).filter(|p| !p.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!("building libopus for Android needs ANDROID_NDK_HOME (or a CMAKE_TOOLCHAIN_FILE for the target)")
        });
    let toolchain = ndk
        .join("build")
        .join("cmake")
        .join("android.toolchain.cmake");
    assert!(
        toolchain.is_file(),
        "no NDK CMake toolchain at {}",
        toolchain.display()
    );
    let abi = match env::var("CARGO_CFG_TARGET_ARCH")
        .unwrap_or_default()
        .as_str()
    {
        "aarch64" => "arm64-v8a",
        "arm" => "armeabi-v7a",
        "x86_64" => "x86_64",
        "x86" => "x86",
        other => panic!("no Android ABI known for the architecture {other:?}"),
    };
    cfg.define("CMAKE_TOOLCHAIN_FILE", &toolchain)
        .define("ANDROID_ABI", abi)
        .define("ANDROID_PLATFORM", ANDROID_PLATFORM);
}

/// An environment variable as the cmake crate looks it up for the target:
/// `<NAME>_<target>`, `<NAME>_<target with underscores>`, `TARGET_<NAME>`
/// when cross-compiling, then `<NAME>`.
fn env_for_target(name: &str) -> Option<String> {
    let target = env::var("TARGET").unwrap_or_default();
    let host = env::var("HOST").unwrap_or_default();
    let mut names = vec![
        format!("{name}_{target}"),
        format!("{name}_{}", target.replace('-', "_")),
    ];
    if target != host {
        names.push(format!("TARGET_{name}"));
    }
    names.push(name.to_string());
    names.into_iter().find_map(|n| {
        println!("cargo:rerun-if-env-changed={n}");
        env::var(&n).ok().filter(|v| !v.is_empty())
    })
}
