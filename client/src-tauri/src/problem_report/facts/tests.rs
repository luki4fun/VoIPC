use super::*;

fn win(product: &str, display: &str, build: &str, ubr: u32, edition: &str) -> String {
    windows_line(&WindowsVersion {
        product: Some(product.into()),
        display: Some(display.into()),
        build: Some(build.into()),
        ubr: Some(ubr),
        edition: Some(edition.into()),
    })
}

#[test]
fn windows_11_says_so_though_its_registry_says_10() {
    assert_eq!(
        win("Windows 10 Pro", "24H2", "26100", 2605, "Professional"),
        "Windows 11 Pro 24H2, build 26100.2605, edition Professional"
    );
    // A real Windows 10 stays one
    assert_eq!(
        win("Windows 10 Home", "22H2", "19045", 5247, "Core"),
        "Windows 10 Home 22H2, build 19045.5247, edition Core"
    );
}

#[test]
fn an_n_edition_is_flagged() {
    let line = win("Windows 10 Pro N", "23H2", "22631", 4602, "ProfessionalN");
    assert!(
        line.contains("edition ProfessionalN (an N edition"),
        "{line}"
    );
    assert!(n_edition("CoreN") && n_edition("ProfessionalKN") && n_edition("EnterpriseN"));
    assert!(!n_edition("Professional") && !n_edition("Core") && !n_edition("N"));
}

#[test]
fn what_the_registry_lacks_is_left_out() {
    let line = windows_line(&WindowsVersion {
        product: None,
        display: None,
        build: Some("17763".into()),
        ubr: None,
        edition: None,
    });
    assert_eq!(line, "Windows, build 17763");
}

#[test]
fn an_adapter_line() {
    assert_eq!(
        adapter_line(
            "NVIDIA GeForce RTX 4070",
            0x10de,
            0x2786,
            12_282 * 1024 * 1024,
            false
        ),
        "NVIDIA GeForce RTX 4070 (NVIDIA, 10de:2786), 12282 MiB dedicated"
    );
    assert!(
        adapter_line("Microsoft Basic Render Driver", 0x1414, 0x8c, 0, true)
            .ends_with(", software")
    );
}

#[test]
fn linux_names() {
    let release = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n";
    assert_eq!(os_release_name(release).as_deref(), Some("Arch Linux"));
    assert_eq!(os_release_name("NAME=Debian\n").as_deref(), Some("Debian"));
    assert_eq!(os_release_name("ID=x\n"), None);

    let cpu = "processor\t: 0\nvendor_id\t: AuthenticAMD\nmodel name\t: AMD Ryzen 9 7950X 16-Core Processor\n";
    assert_eq!(
        cpuinfo_model(cpu).as_deref(),
        Some("AMD Ryzen 9 7950X 16-Core Processor")
    );
    assert_eq!(
        cpuinfo_model("Processor\t: AArch64\nHardware\t: Qualcomm SM8550\n").as_deref(),
        Some("Qualcomm SM8550")
    );
    assert_eq!(cpuinfo_model("flags : x\n"), None);

    assert_eq!(
        meminfo_total_mb("MemTotal:       65536000 kB\nMemFree: 1 kB\n"),
        Some(64_000)
    );
    assert_eq!(meminfo_total_mb("MemFree: 1 kB\n"), None);
}

#[test]
fn drm_cards_not_connectors() {
    assert!(card_name("card0") && card_name("card12"));
    assert!(!card_name("card0-HDMI-A-1") && !card_name("card") && !card_name("renderD128"));
    assert_eq!(
        drm_line(0x10de, 0x2786, Some("nvidia")),
        "NVIDIA 10de:2786, driver nvidia"
    );
    assert_eq!(
        drm_line(0x1af4, 0x1050, None),
        "Red Hat (virtio) 1af4:1050, driver unknown"
    );
}

#[test]
fn this_machine_answers() {
    // Reads only: /proc, /sys, the registry, DXGI; no device opens
    let facts = gather(vec![monitor_line(2560, 1440, 1.25)]);
    println!("{}", serde_json::to_string_pretty(&facts).unwrap());
    assert_eq!(facts.protocol, voipc_protocol::codec::PROTOCOL_VERSION);
    assert!(!facts.os.is_empty());
    assert!(facts.cores.is_some_and(|n| n > 0));
    assert_eq!(facts.monitors, vec!["2560x1440 at scale 1.25"]);
}
