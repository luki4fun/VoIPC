//! What earlier versions left on a desktop still reads in this version, nothing
//! lost: 0.12.0's chat history (archive v4), settings.json and tofu_pins.json;
//! 1.1.0's history (v5), 1.6.0's (v6) and 1.11.0's (v7) with its settings.json.
//! Each tests/fixtures/<version>/ was written once by that version's own code
//! (see the README there) and is never regenerated.

use serde_json::Value;
use std::path::{Path, PathBuf};

const PASSWORD: &str = "correct horse battery staple";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/0.12.0")
        .join(name)
}

/// As JSON text and back, so an f32 compares as the number it was written as.
fn json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::from_str(&serde_json::to_string(v).unwrap()).unwrap()
}

/// Every key and value of `want` is in `got`; objects may have grown keys.
fn keeps(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Object(g), Value::Object(w)) => {
            w.iter().all(|(k, v)| g.get(k).is_some_and(|g| keeps(g, v)))
        }
        (Value::Array(g), Value::Array(w)) => {
            g.len() == w.len() && g.iter().zip(w).all(|(g, w)| keeps(g, w))
        }
        _ => got == want,
    }
}

#[test]
fn a_0_12_chat_history_opens_and_keeps_everything_through_a_save() {
    use crate::crypto::{decrypt_archive, encrypt_archive, file_kind, FileKind};
    assert!(matches!(
        file_kind(&fixture("chat_history.bin")),
        FileKind::Ours(4)
    ));
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("expected.json")).unwrap()).unwrap();
    let (archive, salt, key, _) = decrypt_archive(
        &std::fs::read(fixture("chat_history.bin")).unwrap(),
        PASSWORD,
    )
    .unwrap();
    assert!(
        keeps(&json(&archive), &want),
        "the 0.12 history lost something on opening"
    );
    // Saved by this version (its own format) and opened again
    let (again, ..) =
        decrypt_archive(&encrypt_archive(&archive, &key, &salt).unwrap(), PASSWORD).unwrap();
    assert!(
        keeps(&json(&again), &want),
        "the 0.12 history lost something on saving"
    );
}

/// 1.0 and 1.1 wrote archive v5; 1.2 reads it and saves v6, nothing lost
#[test]
fn a_1_1_chat_history_opens_and_keeps_everything_through_a_save() {
    use crate::crypto::{decrypt_archive, encrypt_archive, file_kind, FileKind, ARCHIVE_VERSION};
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/1.1.0");
    assert!(matches!(
        file_kind(&path.join("chat_history.bin")),
        FileKind::Ours(5)
    ));
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(path.join("expected.json")).unwrap())
            .unwrap();
    let (archive, salt, key, version) = decrypt_archive(
        &std::fs::read(path.join("chat_history.bin")).unwrap(),
        PASSWORD,
    )
    .unwrap();
    assert_eq!(version, 5);
    assert!(
        keeps(&json(&archive), &want),
        "the 1.1 history lost something on opening"
    );
    let saved = encrypt_archive(&archive, &key, &salt).unwrap();
    assert_eq!(saved[4], ARCHIVE_VERSION);
    let (again, ..) = decrypt_archive(&saved, PASSWORD).unwrap();
    assert!(
        keeps(&json(&again), &want),
        "the 1.1 history lost something on saving"
    );
}

#[test]
fn a_0_12_settings_file_loads_and_saves_every_key_back() {
    let text = std::fs::read_to_string(fixture("settings.json")).unwrap();
    let want: Value = serde_json::from_str(&text).unwrap();
    let config: crate::config::AppConfig = serde_json::from_str(&text).unwrap();
    assert!(
        keeps(&json(&config), &want),
        "a 0.12 setting is dropped or changed"
    );
}

/// Reading keeps every key, as above. A start then turns the switch off, once.
#[test]
fn a_0_12_settings_file_goes_off_once_through_load() {
    let text = std::fs::read_to_string(fixture("settings.json")).unwrap();
    let want: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(want["share_channel_history"], true, "what 0.12 wrote");
    let dir = std::env::temp_dir().join(format!("voipc-fixture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    std::fs::write(&path, &text).unwrap();
    let config = crate::config::load_config_at(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!config.share_channel_history && config.share_off_notice);
    assert!(config.share_off_once);
}

#[test]
fn a_0_12_pin_file_keeps_every_pin() {
    let pins =
        crate::transport::tofu_parse(&std::fs::read_to_string(fixture("tofu_pins.json")).unwrap())
            .unwrap();
    assert_eq!(pins.get("voice.example.org:9987"), Some(&vec![0xab; 32]));
    assert_eq!(pins.get("192.168.1.20:9987"), Some(&vec![0x01; 32]));
}

/// A history `version` left in tests/fixtures/`dir`: it opens with everything
/// in its expected.json, and a save in this version's format keeps all of it.
fn history_keeps(dir: &str, version: u8) {
    use crate::crypto::{decrypt_archive, encrypt_archive, file_kind, FileKind, ARCHIVE_VERSION};
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir);
    assert_eq!(
        file_kind(&path.join("chat_history.bin")),
        FileKind::Ours(version)
    );
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(path.join("expected.json")).unwrap())
            .unwrap();
    let (archive, salt, key, read) = decrypt_archive(
        &std::fs::read(path.join("chat_history.bin")).unwrap(),
        PASSWORD,
    )
    .unwrap();
    assert_eq!(read, version);
    assert!(
        keeps(&json(&archive), &want),
        "the {dir} history lost something on opening"
    );
    let saved = encrypt_archive(&archive, &key, &salt).unwrap();
    assert_eq!(saved[4], ARCHIVE_VERSION);
    let (again, ..) = decrypt_archive(&saved, PASSWORD).unwrap();
    assert!(
        keeps(&json(&again), &want),
        "the {dir} history lost something on saving"
    );
}

/// 1.3.1 to 1.10 wrote archive v6 (`extra` on a message); 1.6.0 is the last
/// final release among them, so most desktops upgrade from this file.
#[test]
fn a_1_6_chat_history_opens_and_keeps_everything_through_a_save() {
    history_keeps("1.6.0", 6);
}

/// 1.11 writes v7 (the bucket lists a device has named, protocol 21), with
/// every `extra` field the 1.11 front end keeps and one it does not know.
#[test]
fn a_1_11_chat_history_opens_and_keeps_everything_through_a_save() {
    history_keeps("1.11.0", 7);
}

/// Every key 1.11 writes, none at its default: read, and loaded through a
/// start (which changes nothing here), all of them stay, and a save (the same
/// serde_json of the config) is allowed and writes them back.
#[test]
fn a_1_11_settings_file_loads_and_saves_every_key_back() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/1.11.0/settings.json");
    let text = std::fs::read_to_string(&fixture).unwrap();
    let want: Value = serde_json::from_str(&text).unwrap();
    let config: crate::config::AppConfig = serde_json::from_str(&text).unwrap();
    assert!(
        keeps(&json(&config), &want),
        "a 1.11 setting is dropped or changed on reading"
    );
    let dir = std::env::temp_dir().join(format!("voipc-fixture-1-11-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    std::fs::write(&path, &text).unwrap();
    let loaded = crate::config::load_config_at(&path).unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(after, text, "a start rewrote the 1.11 settings");
    assert!(
        loaded.format <= crate::config::SETTINGS_FORMAT,
        "saving is allowed"
    );
    assert!(
        keeps(&json(&loaded), &want),
        "a 1.11 setting is changed by a start, or dropped on saving"
    );
}

// ── 1.14.0: gk_local.bin, the group key's floors on this device ──

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `relay|account`, `|guest` for a guest's scope.
fn scope_key(scope: &crate::gk_local::Scope) -> String {
    let who = scope.1.map_or("guest".to_string(), |a| hex(&a));
    format!("{}|{who}", scope.0)
}

/// A counter book's rows, `(account, n, made, rotation)` as postcard lays `Counter` out: the
/// book keeps its map to itself.
fn book_json(book: &voipc_crypto::group_state::SeenBook) -> Value {
    let bytes = postcard::to_allocvec(book).unwrap();
    let rows: std::collections::BTreeMap<[u8; 16], (u32, u64, bool)> =
        postcard::from_bytes(&bytes).unwrap();
    for (a, (n, made, _)) in &rows {
        let seen = book.seen(a).expect("a row the book answers for");
        assert_eq!((seen.n, seen.made), (*n, *made));
    }
    rows.iter()
        .map(|(a, (n, made, rotation))| {
            serde_json::json!({ "account": hex(a), "n": n, "made": made, "rotation": rotation })
        })
        .collect()
}

/// `v` with each run of bytes serde wrote as an array of numbers (8 or more) as hex.
fn hexed(v: Value) -> Value {
    match v {
        Value::Array(a)
            if a.len() >= 8 && a.iter().all(|x| x.as_u64().is_some_and(|n| n < 256)) =>
        {
            let b: Vec<u8> = a.iter().map(|x| x.as_u64().unwrap() as u8).collect();
            Value::String(hex(&b))
        }
        Value::Array(a) => Value::Array(a.into_iter().map(hexed).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, hexed(v))).collect()),
        v => v,
    }
}

/// Every field of what a device keeps for one scope: the floors and channels as serde has
/// them (bytes in hex), the two counter books row by row, the keyholder's keep (its fields
/// are its own) by what it shows and its bytes.
fn gk_json(local: &voipc_crypto::group_state::LocalGk) -> Value {
    serde_json::json!({
        "floors": hexed(json(&local.floors)),
        "channels": json(&local.channels),
        "counters": book_json(&local.counters),
        "mirror": book_json(&local.mirror),
        "holder": {
            "shown": format!("{:?}", local.holder),
            "postcard": hex(&postcard::to_allocvec(&local.holder).unwrap()),
        },
    })
}

fn fixture_1_14(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/1.14.0")
        .join(name)
}

/// A copy of 1.14's gk_local.bin in a directory of its own, to read and write.
fn gk_local_copy(name: &str, edit: impl FnOnce(&mut Vec<u8>)) -> (PathBuf, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("voipc-gk-1.14-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = std::fs::read(fixture_1_14("gk_local.bin")).unwrap();
    edit(&mut bytes);
    let path = dir.join("gk_local.bin");
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

fn scopes_1_14(want: &Value) -> Vec<crate::gk_local::Scope> {
    want["scopes"]
        .as_object()
        .unwrap()
        .keys()
        .map(|k| {
            let (relay, who) = k.split_once('|').unwrap();
            let account = (who != "guest").then(|| {
                let b: Vec<u8> = (0..32)
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&who[i..i + 2], 16).unwrap())
                    .collect();
                <[u8; 16]>::try_from(b).unwrap()
            });
            (relay.to_string(), account)
        })
        .collect()
}

/// 1.14's gk_local.bin (format 2), written by 1.14's own `gk_local.rs`: an account's desktop
/// keyholder of a text channel (its floor, the channels map, its mirror of counters, its pair
/// and the seat it sealed that no header named yet) and a guest in a voice room (the room's
/// floor, the counters it saw). Each scope reads with every field as it was written, nothing
/// is set aside as unreadable, and saved again it is the same bytes.
#[test]
fn a_1_14_gk_local_file_reads_every_field_and_is_not_set_aside() {
    use crate::gk_local::Store;
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_1_14("expected.json")).unwrap())
            .unwrap();
    let (path, bytes) = gk_local_copy("reads", |_| {});
    assert_eq!(bytes[0], 2, "format 2");
    let store = Store::new(Some(path.clone()));
    let scopes = scopes_1_14(&want);
    assert_eq!(scopes.len(), 2);
    let mut floors = 0;
    for scope in &scopes {
        let local = store.load(scope).expect("the scope reads");
        let w = &want["scopes"][scope_key(scope)];
        let got = gk_json(&local);
        assert!(
            keeps(&got, w),
            "{}: {got:#} against {w:#}",
            scope_key(scope)
        );
        floors += local.floors.len();
    }
    assert_eq!(floors, 2, "a text channel's floor and a voice room's");
    let aside = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains("unreadable"));
    assert!(!aside, "not set aside as unreadable");
    // Saved again as it is: the same bytes, nothing dropped or added
    for scope in &scopes {
        let local = store.load(scope).unwrap();
        store.save(|| Some((scope.clone(), local))).unwrap();
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// The same file from a newer VoIPC (its format byte past 2): read as empty and never written
/// over (COMPATIBILITY.md §4), not misread as 1.14's.
#[test]
fn a_newer_gk_local_file_is_read_as_empty_and_never_written_over() {
    use crate::gk_local::Store;
    let want: Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_1_14("expected.json")).unwrap())
            .unwrap();
    let (path, bytes) = gk_local_copy("newer", |b| b[0] = 3);
    let store = Store::new(Some(path.clone()));
    let scopes = scopes_1_14(&want);
    for scope in &scopes {
        assert!(store.load(scope).is_none(), "{}", scope_key(scope));
    }
    let local = voipc_crypto::group_state::LocalGk::default();
    store.save(|| Some((scopes[0].clone(), local))).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "never written over");
    assert!(path.exists(), "nor set aside");
}
