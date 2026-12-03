# CMake toolchain wrapper for the Linux -> Windows cross build.
#
# cargo-xwin generates its own toolchain file (clang-cl + lld-link + the xwin
# CRT/SDK include paths) and points the `cmake` crate at it through the
# environment variable CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc. The crate
# looks up the *dashed* spelling of that name first, and .cargo/config.toml
# sets that one to this file — so this runs instead and chains to
# cargo-xwin's. Since 1.15 it adds nothing of its own (see the end).
#
# Reading cargo-xwin's path out of its own variable rather than rebuilding it
# from XWIN_CACHE_DIR means this file is correct wherever cargo-xwin puts it,
# and that it can tell whether a cargo-xwin build is happening at all: on a
# native Windows build nothing sets that variable, so this file does nothing.

set(_xwin_toolchain "$ENV{CMAKE_TOOLCHAIN_FILE_x86_64_pc_windows_msvc}")
if(NOT _xwin_toolchain AND DEFINED ENV{XWIN_CACHE_DIR})
    # Older cargo-xwin, or a build driven by hand: fall back to the layout it
    # has always used inside the cache directory.
    set(_xwin_toolchain
        "$ENV{XWIN_CACHE_DIR}/cmake/clang-cl/x86_64-pc-windows-msvc-toolchain.cmake")
endif()

if(_xwin_toolchain AND EXISTS "${_xwin_toolchain}")
    include("${_xwin_toolchain}")

    # Until 1.15 this also switched off Opus' SSE4.1/AVX dispatch paths: the
    # old vendored libopus gave their sources the -msse4.1 / -mavx they need
    # only `if(NOT MSVC)`, and clang-cl makes CMake set MSVC. libopus 1.6.1
    # (third_party/audiopus_sys) knows clang-cl (MSVC_CLANG_CL): it passes
    # -msse4.1 and /arch:AVX2 to those files itself, and picks the path at
    # runtime from the CPU, so the cross build keeps them like every other.
endif()
