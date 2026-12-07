fn main() {
    // Android: the C++ parts (oboe-sys) leave libc++ symbols undefined —
    // operator new/delete, the guard functions, __cxa_pure_virtual. The NDK's
    // libc++_shared.so is packaged with the APK (tools/tasks/android.mjs stages
    // it into jniLibs), but Android's loader only resolves what a library's
    // DT_NEEDED lists. Without this link the app dies the moment it starts:
    // "dlopen failed: cannot locate symbol __cxa_pure_virtual".
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-lib=dylib=c++_shared");
    }
    // Linux: FFmpeg is the pinned build of tools/tasks/ffmpeg.mjs, which no
    // distribution has in its library path. The binary looks for it next to
    // itself: /usr/lib/voipc in the .deb, target/lib/voipc (a link the build
    // task makes) when it runs from target/. linuxdeploy rewrites this for the
    // AppImage. DT_RPATH rather than DT_RUNPATH: BtbN's libraries carry no
    // search path of their own, and only DT_RPATH also reaches the libraries
    // they load (libavdevice needs libavfilter, which the binary does not).
    // Relative on purpose: an absolute build path would follow the binary to
    // every machine it is installed on.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,$ORIGIN/../lib/voipc");
    }
    // Windows: the camera's Media Foundation is loaded on its first call, not when the exe
    // starts. Windows N editions lack it without the Media Feature Pack, and an ordinary import
    // would stop the whole app from starting there; the camera asks for these three first
    // (camera_capture.rs MEDIA_FOUNDATION, the same list) and offers no camera without them.
    // delayimp.lib is MSVC's loader for delay imports (lld-link and link.exe both take these).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        for dll in ["mfplat.dll", "mfreadwrite.dll", "mf.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    tauri_build::build();
}
