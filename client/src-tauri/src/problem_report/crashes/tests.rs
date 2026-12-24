//! The fixtures follow the events' XML as `wevtutil qe … /f:xml` writes it: Windows 11 names
//! each `<Data>`, Windows 10 lists them by position. Built from the events' schema, not
//! recorded on a machine (the owner has no Windows with a GPU to record them on).

use super::*;

const SYSTEM_1000: &str = "<System><Provider Name='Application Error' \
    Guid='{a0e9b465-b939-57d7-b27d-95d8e925ff57}'/><EventID Qualifiers='0'>1000</EventID>\
    <Version>0</Version><Level>2</Level><Task>100</Task><Opcode>0</Opcode>\
    <Keywords>0x8000000000000000</Keywords><TimeCreated SystemTime='2026-12-10T19:31:05.1234567Z'/>\
    <EventRecordID>4242</EventRecordID><Correlation/><Execution ProcessID='9876' ThreadID='1234'/>\
    <Channel>Application</Channel><Computer>BOBS-GAMING-PC</Computer><Security/></System>";

fn win11_crash(app: &str) -> String {
    format!(
        "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>{SYSTEM_1000}\
         <EventData><Data Name='AppName'>{app}</Data><Data Name='AppVersion'>1.17.0.0</Data>\
         <Data Name='AppTimeStamp'>00000000</Data><Data Name='ModuleName'>nvEncodeAPI64.dll</Data>\
         <Data Name='ModuleVersion'>32.0.15.6094</Data><Data Name='ModuleTimeStamp'>66f2c3a1</Data>\
         <Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>00000000000a1b2c</Data>\
         <Data Name='ProcessId'>0x2694</Data><Data Name='ProcessCreationTime'>0x1db4b2c3d4e5f60</Data>\
         <Data Name='AppPath'>C:\\Users\\bob\\AppData\\Local\\VoIPC\\{app}</Data>\
         <Data Name='ModulePath'>C:\\WINDOWS\\System32\\DriverStore\\nvEncodeAPI64.dll</Data>\
         <Data Name='IntegratorReportId'>0f3c1e2d-1111-2222-3333-444455556666</Data>\
         <Data Name='PackageFullName'></Data><Data Name='PackageRelativeAppId'></Data></EventData></Event>"
    )
}

const WIN10_CRASH: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>\
    <System><Provider Name='Application Error'/><EventID Qualifiers='0'>1000</EventID><Level>2</Level>\
    <TimeCreated SystemTime='2026-12-09T08:00:01.000000000Z'/><Computer>DESKTOP-1</Computer>\
    <Security/></System><EventData><Data>msedgewebview2.exe</Data><Data>131.0.2903.112</Data>\
    <Data>6745a1b2</Data><Data>ntdll.dll</Data><Data>10.0.19041.5247</Data><Data>a1b2c3d4</Data>\
    <Data>c0000374</Data><Data>00000000000ff0e9</Data><Data>0x3a10</Data><Data>0x1db4</Data>\
    <Data>C:\\Program Files (x86)\\Microsoft\\EdgeWebView\\msedgewebview2.exe</Data>\
    <Data>C:\\Windows\\SYSTEM32\\ntdll.dll</Data><Data>11112222-3333</Data><Data/><Data/>\
    </EventData></Event>";

const WER_APPCRASH: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>\
    <System><Provider Name='Windows Error Reporting'/><EventID Qualifiers='0'>1001</EventID>\
    <TimeCreated SystemTime='2026-12-10T19:31:09.5Z'/><Computer>BOBS-GAMING-PC</Computer>\
    <Security/></System><EventData><Data>1863517129548235003</Data><Data>4</Data>\
    <Data>APPCRASH</Data><Data>Nicht verfügbar</Data><Data>0</Data><Data>voipc-client.exe</Data>\
    <Data>1.17.0.0</Data><Data>00000000</Data><Data>nvEncodeAPI64.dll</Data>\
    <Data>32.0.15.6094</Data><Data>66f2c3a1</Data><Data>c0000005</Data><Data>00000000000a1b2c</Data>\
    <Data></Data><Data></Data></EventData></Event>";

const WER_HANG: &str = "<Event><System><Provider Name='Windows Error Reporting'/>\
    <EventID>1001</EventID><TimeCreated SystemTime='2026-12-08T10:00:00.0Z'/></System>\
    <EventData><Data>0</Data><Data>5</Data><Data>AppHangB1</Data><Data>x</Data><Data>0</Data>\
    <Data>voipc-client.exe</Data><Data>1.17.0.0</Data><Data>00000000</Data><Data>3f5a</Data>\
    <Data>134217728</Data><Data>3f5a9b</Data><Data></Data><Data></Data></EventData></Event>";

#[test]
fn a_windows_11_crash_by_name() {
    assert_eq!(
        parse(&win11_crash("voipc-client.exe")),
        vec![
            "2026-12-10T19:31:05Z voipc-client.exe version 1.17.0.0 crashed in nvEncodeAPI64.dll \
             32.0.15.6094, exception 0xc0000005, offset 0x00000000000a1b2c"
        ]
    );
}

#[test]
fn a_windows_10_crash_by_position() {
    assert_eq!(
        parse(WIN10_CRASH),
        vec![
            "2026-12-09T08:00:01Z msedgewebview2.exe version 131.0.2903.112 crashed in ntdll.dll \
             10.0.19041.5247, exception 0xc0000374, offset 0x00000000000ff0e9"
        ]
    );
}

#[test]
fn error_reportings_crash_and_hang() {
    assert_eq!(
        parse(&format!("{WER_APPCRASH}\r\n{WER_HANG}\r\n")),
        vec![
            "2026-12-10T19:31:09Z Windows Error Reporting APPCRASH: voipc-client.exe version \
             1.17.0.0 crashed in nvEncodeAPI64.dll 32.0.15.6094, exception 0xc0000005, offset \
             0x00000000000a1b2c",
            "2026-12-08T10:00:00Z Windows Error Reporting AppHangB1: voipc-client.exe version \
             1.17.0.0, signature 3f5a 134217728 3f5a9b ? ?",
        ]
    );
}

#[test]
fn other_programs_are_left_out() {
    let mixed = format!(
        "{}\n{}\n{}",
        win11_crash("Teams.exe"),
        win11_crash("voipc-client.exe"),
        win11_crash("game.exe")
    );
    let got = parse(&mixed);
    assert_eq!(got.len(), 1);
    assert!(got[0].contains("voipc-client.exe"));
    // The control: the same list with ours renamed keeps nothing
    assert!(parse(&mixed.replace("voipc-client.exe", "other.exe")).is_empty());
}

#[test]
fn nothing_of_the_machine_is_in_a_line() {
    let line = &parse(&win11_crash("voipc-client.exe"))[0];
    assert!(
        !line.contains("BOBS-GAMING-PC") && !line.contains("bob"),
        "{line}"
    );
}

#[test]
fn an_event_that_does_not_parse_stays_raw_without_the_computer() {
    let odd = "<Event><System><Provider Name='Application Error'/><EventID>1000</EventID>\
               <Computer>BOBS-GAMING-PC</Computer><Security UserID='S-1-5-21-1'/></System>\
               <EventData><Data>voipc-client.exe</Data></EventData></Event>";
    let got = parse(odd);
    assert_eq!(got.len(), 1);
    assert!(got[0].starts_with("unread event: <Event>"), "{}", got[0]);
    assert!(got[0].contains("voipc-client.exe"));
    assert!(
        !got[0].contains("BOBS-GAMING-PC") && !got[0].contains("S-1-5-21"),
        "{}",
        got[0]
    );

    let long = format!(
        "<Event><Data>voipc-client.exe {}</Data></Event>",
        "x".repeat(5000)
    );
    let got = parse(&long);
    assert!(got[0].ends_with(" [cut]"));
    assert!(got[0].chars().count() <= "unread event: ".len() + RAW_CAP + " [cut]".len());
}

#[test]
fn at_most_twenty_newest_first() {
    let many: String = (0..30).map(|_| win11_crash("voipc-client.exe")).collect();
    assert_eq!(parse(&many).len(), KEEP);
}

#[test]
fn utf16_output_is_read() {
    let text = win11_crash("voipc-client.exe");
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
    assert_eq!(decode(&bytes), text);
    // Without its mark too
    assert_eq!(decode(&bytes[2..]), text);
    assert_eq!(decode(text.as_bytes()), text);
}

#[test]
fn the_query_asks_for_both_kinds_of_the_last_week() {
    assert!(QUERY.contains("@Name='Application Error'") && QUERY.contains("EventID=1000"));
    assert!(QUERY.contains("@Name='Windows Error Reporting'") && QUERY.contains("EventID=1001"));
    // 7 days in milliseconds
    assert!(QUERY.contains("<= 604800000"));
    assert!(
        !QUERY.contains("  "),
        "a line break in the constant left spaces: {QUERY}"
    );
}

#[test]
fn it_asks_for_more_than_it_keeps() {
    // Every program's crashes come back, ours are picked out: twenty of anyone's would hide ours
    assert!(ASK as usize >= 10 * KEEP);
}

#[test]
fn a_crash_is_the_run_befores_only_within_it() {
    let from = "2026-12-17T10:00:00.000Z  INFO voipc_client_lib: VoIPC starts";
    let to = "2026-12-17T12:00:00.500Z  INFO voipc_client_lib: VoIPC starts";
    let crash =
        |time: &str, app: &str| format!("{time}Z {app} version 1.18.0 crashed in ntdll.dll 10");
    let found = |line: String| between(&[line], from, to).is_some();
    assert!(found(crash("2026-12-17T11:59:59", "voipc-client.exe")));
    assert!(
        !found(crash("2026-12-17T09:59:59", "voipc-client.exe")),
        "an older run's"
    );
    assert!(
        !found(crash("2026-12-17T12:00:01", "voipc-client.exe")),
        "not that run's"
    );
    assert!(
        !found(crash("2026-12-17T11:00:00", "msedgewebview2.exe")),
        "any app's WebView"
    );
    assert!(between(
        &["The event log did not answer within 10 s.".into()],
        from,
        to
    )
    .is_none());
}
