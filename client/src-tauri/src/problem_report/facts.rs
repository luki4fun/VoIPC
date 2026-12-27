//! What a problem report says about this machine that the page cannot see: the system and its
//! edition, the processor, memory and graphics, the WebView, how this host draws video and
//! whether and how it opens a camera. Read only: nothing here opens a device.

#[cfg(test)]
mod tests;

use serde::Serialize;

/// The machine's facts as `problem_report_facts` answers (the browser's twin:
/// `web/backend/problem-report.ts`).
#[derive(Debug, Serialize)]
pub(crate) struct Facts {
    /// "desktop" or "android".
    pub host: &'static str,
    pub app_version: &'static str,
    pub protocol: u32,
    /// The system on one line: name, version, build, edition.
    pub os: String,
    pub cpu: Option<String>,
    pub cores: Option<usize>,
    pub ram_mb: Option<u64>,
    /// Each graphics adapter on one line.
    pub gpus: Vec<String>,
    pub webview: Option<String>,
    /// Each screen on one line: size and scale.
    pub monitors: Vec<String>,
    /// Whether the WebView decodes a watched share and the camera tiles (`view_queue.rs`).
    pub host_decodes: bool,
    pub camera_support: crate::network::camera::Support,
    /// Windows: "ready", or why the camera cannot open; elsewhere none.
    pub media_foundation: Option<String>,
    /// Linux: where the camera opens, PipeWire's version, the camera nodes; elsewhere none.
    pub linux_camera: Option<String>,
}

/// The facts, with the screens the window sees. Blocking (the registry, `/proc`, DXGI, and on
/// Android the WebView's version from its main thread): run it off the async runtime.
pub(crate) fn gather(monitors: Vec<String>) -> Facts {
    Facts {
        host: if cfg!(target_os = "android") {
            "android"
        } else {
            "desktop"
        },
        app_version: voipc_protocol::codec::APP_VERSION,
        protocol: voipc_protocol::codec::PROTOCOL_VERSION,
        os: os_line(),
        cpu: cpu_model(),
        cores: std::thread::available_parallelism().ok().map(|n| n.get()),
        ram_mb: ram_mb(),
        gpus: gpus(),
        webview: tauri::webview_version()
            .ok()
            .map(|v| format!("{WEBVIEW} {v}")),
        monitors,
        host_decodes: crate::view_queue::host_decodes(),
        camera_support: crate::network::camera::support(),
        media_foundation: media_foundation(),
        linux_camera: linux_camera(),
    }
}

/// What this host's WebView is called: its version alone says little.
const WEBVIEW: &str = if cfg!(target_os = "windows") {
    "WebView2"
} else if cfg!(target_os = "android") {
    "Android System WebView"
} else if cfg!(target_os = "linux") {
    "WebKitGTK"
} else {
    "WebView"
};

/// A screen as the report shows it.
pub(crate) fn monitor_line(width: u32, height: u32, scale: f64) -> String {
    format!("{width}x{height} at scale {scale:.2}")
}

#[cfg(target_os = "windows")]
fn media_foundation() -> Option<String> {
    // Asked once and kept (camera_capture/windows.rs): no camera opens for it
    Some(match crate::camera_capture::ready() {
        Ok(()) => "ready".into(),
        Err(why) => why.into(),
    })
}
#[cfg(not(target_os = "windows"))]
fn media_foundation() -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn linux_camera() -> Option<String> {
    Some(crate::camera_capture::survey())
}
#[cfg(not(target_os = "linux"))]
fn linux_camera() -> Option<String> {
    None
}

// --- Windows -----------------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn os_line() -> String {
    const KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    windows_line(&WindowsVersion {
        product: win::reg_string(KEY, "ProductName"),
        display: win::reg_string(KEY, "DisplayVersion"),
        build: win::reg_string(KEY, "CurrentBuild"),
        ubr: win::reg_dword(KEY, "UBR"),
        edition: win::reg_string(KEY, "EditionID"),
    })
}

#[cfg(target_os = "windows")]
fn cpu_model() -> Option<String> {
    win::reg_string(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .map(|s| s.trim().to_string())
}

#[cfg(target_os = "windows")]
fn ram_mb() -> Option<u64> {
    win::total_memory().map(|bytes| bytes / (1024 * 1024))
}

#[cfg(target_os = "windows")]
fn gpus() -> Vec<String> {
    win::adapters()
}

/// What the registry says of this Windows.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct WindowsVersion {
    pub product: Option<String>,
    pub display: Option<String>,
    pub build: Option<String>,
    pub ubr: Option<u32>,
    pub edition: Option<String>,
}

/// `Windows 11 Pro 24H2, build 26100.2605, edition Professional`, and an N edition said
/// plainly: it has no Media Foundation unless the Media Feature Pack is installed.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_line(v: &WindowsVersion) -> String {
    let build: Option<u32> = v.build.as_deref().and_then(|b| b.trim().parse().ok());
    let mut product = v.product.clone().unwrap_or_else(|| "Windows".into());
    // Windows 11 still calls itself Windows 10 in ProductName: build 22000 is the first 11
    if build.is_some_and(|b| b >= 22_000) {
        product = product.replacen("Windows 10", "Windows 11", 1);
    }
    let mut line = product;
    if let Some(display) = v.display.as_deref().filter(|d| !d.is_empty()) {
        line.push(' ');
        line.push_str(display);
    }
    if let Some(build) = v.build.as_deref() {
        line.push_str(", build ");
        line.push_str(build.trim());
        if let Some(ubr) = v.ubr {
            line.push_str(&format!(".{ubr}"));
        }
    }
    if let Some(edition) = v.edition.as_deref() {
        line.push_str(", edition ");
        line.push_str(edition);
        if n_edition(edition) {
            line.push_str(" (an N edition: no Media Foundation without the Media Feature Pack)");
        }
    }
    line
}

/// An N (or KN) edition: Windows without its media features (`ProfessionalN`, `CoreN`, …).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn n_edition(edition: &str) -> bool {
    edition.len() > 1 && edition.ends_with('N')
}

/// A DXGI adapter as the report shows it.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn adapter_line(
    name: &str,
    vendor: u32,
    device: u32,
    dedicated: u64,
    software: bool,
) -> String {
    let mut line = format!(
        "{name} ({}, {vendor:04x}:{device:04x}), {} MiB dedicated",
        vendor_name(vendor),
        dedicated / (1024 * 1024)
    );
    if software {
        line.push_str(", software");
    }
    line
}

#[cfg(target_os = "windows")]
mod win {
    use windows::core::HSTRING;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    use windows::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    /// A string value under `HKEY_LOCAL_MACHINE\<key>`.
    pub(super) fn reg_string(key: &str, value: &str) -> Option<String> {
        let (key, value) = (HSTRING::from(key), HSTRING::from(value));
        let mut size = 0u32;
        // SAFETY: names that outlive the call; asks only for the size
        let asked = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &value,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if asked.is_err() || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: `buf` holds `size` bytes, and `size` says so
        let read = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if read.is_err() {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    /// A number value under `HKEY_LOCAL_MACHINE\<key>`.
    pub(super) fn reg_dword(key: &str, value: &str) -> Option<u32> {
        let (key, value) = (HSTRING::from(key), HSTRING::from(value));
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: `data` is the four bytes `size` says
        let read = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &key,
                &value,
                RRF_RT_REG_DWORD,
                None,
                Some((&mut data as *mut u32).cast()),
                Some(&mut size),
            )
        };
        read.is_ok().then_some(data)
    }

    pub(super) fn total_memory() -> Option<u64> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: a MEMORYSTATUSEX with its length set, as the call wants
        unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
        Some(status.ullTotalPhys)
    }

    /// Every adapter DXGI lists, in its order (the first drives the main screen).
    pub(super) fn adapters() -> Vec<String> {
        // SAFETY: a factory of our own, released when it drops
        let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..16 {
            // SAFETY: an index; past the last adapter the call fails and the loop ends
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                break;
            };
            // SAFETY: the adapter is alive for the call
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                continue;
            };
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            out.push(super::adapter_line(
                &String::from_utf16_lossy(&desc.Description[..len]),
                desc.VendorId,
                desc.DeviceId,
                desc.DedicatedVideoMemory as u64,
                desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
            ));
        }
        out
    }
}

// --- Linux and Android --------------------------------------------------------------------------

#[cfg(any(target_os = "linux", target_os = "android"))]
fn os_line() -> String {
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|k| k.trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let name = if cfg!(target_os = "android") {
        // The page's user agent carries the Android version and the device
        Some("Android".to_string())
    } else {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| os_release_name(&t))
    };
    format!(
        "{}, kernel {kernel}",
        name.unwrap_or_else(|| "Linux".into())
    )
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn cpu_model() -> Option<String> {
    cpuinfo_model(&std::fs::read_to_string("/proc/cpuinfo").ok()?)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn ram_mb() -> Option<u64> {
    meminfo_total_mb(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// The graphics devices `/sys/class/drm` lists: ids and driver, which name the card well
/// enough beside the page's WebGL renderer.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn gpus() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| card_name(n))
        .collect();
    cards.sort();
    cards
        .iter()
        .filter_map(|card| {
            let dev = std::path::Path::new("/sys/class/drm")
                .join(card)
                .join("device");
            let id = |f: &str| {
                std::fs::read_to_string(dev.join(f))
                    .ok()
                    .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            };
            let (vendor, device) = (id("vendor")?, id("device")?);
            let driver = std::fs::read_link(dev.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            Some(drm_line(vendor, device, driver.as_deref()))
        })
        .collect()
}

/// `card0`, `card1`: a card, not one of its connectors (`card0-HDMI-A-1`).
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn card_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A DRM card as the report shows it.
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn drm_line(vendor: u32, device: u32, driver: Option<&str>) -> String {
    format!(
        "{} {vendor:04x}:{device:04x}, driver {}",
        vendor_name(vendor),
        driver.unwrap_or("unknown")
    )
}

/// `PRETTY_NAME` of `/etc/os-release`, else `NAME`.
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn os_release_name(text: &str) -> Option<String> {
    let value = |key: &str| {
        text.lines().find_map(|l| {
            let v = l.strip_prefix(key)?.strip_prefix('=')?;
            let v = v.trim().trim_matches('"').trim_matches('\'');
            (!v.is_empty()).then(|| v.to_string())
        })
    };
    value("PRETTY_NAME").or_else(|| value("NAME"))
}

/// The processor's name in `/proc/cpuinfo`: `model name` on a PC, `Hardware` on many phones.
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn cpuinfo_model(text: &str) -> Option<String> {
    ["model name", "Hardware", "Processor"]
        .iter()
        .find_map(|key| {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                (k.trim() == *key && !v.trim().is_empty()).then(|| v.trim().to_string())
            })
        })
}

/// `MemTotal` of `/proc/meminfo`, in MiB.
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn meminfo_total_mb(text: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let kb = l
            .strip_prefix("MemTotal:")?
            .trim()
            .strip_suffix("kB")?
            .trim();
        kb.parse::<u64>().ok().map(|kb| kb / 1024)
    })
}

// --- Elsewhere ---------------------------------------------------------------------------------

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
fn os_line() -> String {
    std::env::consts::OS.into()
}
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
fn cpu_model() -> Option<String> {
    None
}
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
fn ram_mb() -> Option<u64> {
    None
}
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "android")))]
fn gpus() -> Vec<String> {
    Vec::new()
}

/// The maker behind a PCI vendor id.
pub(crate) fn vendor_name(vendor: u32) -> &'static str {
    match vendor {
        0x10de => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        0x8086 => "Intel",
        0x1414 => "Microsoft",
        0x5143 => "Qualcomm",
        0x13b5 => "Arm",
        0x15ad => "VMware",
        0x1af4 => "Red Hat (virtio)",
        0x1234 => "QEMU",
        0x80ee => "VirtualBox",
        _ => "other vendor",
    }
}
