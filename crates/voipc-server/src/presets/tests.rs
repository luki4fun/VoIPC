use super::*;
use std::collections::HashSet;

/// Every key a `ChannelEntry` knows. Not `deny_unknown_fields` on the type
/// itself — a server must keep loading a file with a key it has since
/// dropped — so the presets are held to it here instead: a typo there
/// would quietly leave a staff room open.
fn channel_keys() -> HashSet<String> {
    let entry = ChannelEntry {
        password: Some(String::new()),
        password_hash: Some(String::new()),
        ..Default::default()
    };
    let Value::Object(map) = serde_json::to_value(entry).unwrap() else {
        unreachable!()
    };
    map.keys().cloned().collect()
}

#[test]
fn every_preset_parses_and_its_keys_are_real() {
    let known = channel_keys();
    let mut ids = HashSet::new();
    for src in SOURCES {
        let raw: Value = serde_json::from_str(src).unwrap();
        let preset: Preset = serde_json::from_str(src).unwrap();
        assert!(
            ids.insert(preset.id.clone()),
            "two presets are called {}",
            preset.id
        );
        for channel in raw["channels"].as_array().unwrap() {
            for key in channel.as_object().unwrap().keys() {
                assert!(
                    known.contains(key),
                    "{}: unknown channel key {key:?}",
                    preset.id
                );
            }
        }
    }
    assert_eq!(all().len(), SOURCES.len());
}

#[test]
fn every_preset_instantiates_into_a_valid_channels_file() {
    for preset in all() {
        let id = &preset.id;
        let instance = instantiate(&preset);
        channels::validate_entries(&instance.channels).unwrap_or_else(|e| panic!("{id}: {e}"));
        settings_with(&instance.settings).unwrap_or_else(|e| panic!("{id}: {e}"));

        for entry in &instance.channels {
            // What a user may type for a channel of their own, so a preset
            // never shows names the server would refuse at runtime.
            assert!(
                entry.name.chars().count() <= 32,
                "{id}: {:?} is too long",
                entry.name
            );
            assert!(
                entry.password.is_none(),
                "{id}: plaintext left in {}",
                entry.name
            );
        }
        let json = serde_json::to_string(&instance.channels).unwrap();
        assert!(
            !json.contains(PRESET_PLACEHOLDER),
            "{id}: a placeholder survived"
        );
        let settings = serde_json::to_string(&instance.settings).unwrap();
        assert!(
            !settings.contains(PRESET_PLACEHOLDER),
            "{id}: a placeholder survived"
        );

        // The lobby has no chat, so somebody arriving needs somewhere to land
        assert!(
            instance.channels.iter().any(|c| c.text && c.auto_join),
            "{id}: no auto-join text channel"
        );
        // Every locked channel got its own password, and none is shared
        let distinct: HashSet<&String> = instance.passwords.iter().map(|(_, p)| p).collect();
        assert_eq!(
            distinct.len(),
            instance.passwords.len(),
            "{id}: a password repeats"
        );
    }
}

#[test]
fn instantiating_twice_gives_different_secrets() {
    let preset = by_id("roleplay").expect("the roleplay preset");
    let (a, b) = (instantiate(&preset), instantiate(&preset));
    assert!(!a.passwords.is_empty() && !a.secrets.is_empty());
    assert_ne!(a.passwords, b.passwords);
    assert_ne!(a.settings.get("game_token"), b.settings.get("game_token"));
}

#[test]
fn generated_passwords_are_readable() {
    for _ in 0..100 {
        let pw = generate_password();
        assert_eq!(pw.len(), 14, "{pw}");
        let groups: Vec<&str> = pw.split('-').collect();
        assert_eq!(groups.len(), 3, "{pw}");
        assert!(groups
            .iter()
            .all(|g| g.len() == 4 && g.bytes().all(|b| PASSWORD_ALPHABET.contains(&b))));
    }
}

#[test]
fn init_writes_hashes_and_keeps_an_existing_settings_file() {
    let dir = std::env::temp_dir().join(format!(
        "voipc-presets-{}",
        hex::encode(rand::random::<[u8; 6]>())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("channels.json");
    let settings = dir.join("server_settings.json");
    let preset = by_id("roleplay").unwrap();

    init(&preset, &out, &settings, false).unwrap();
    let loaded = channels::load_and_prepare_channels(&out).unwrap();
    assert_eq!(loaded.len(), preset.channels.len());
    let written = std::fs::read_to_string(&out).unwrap();
    assert!(
        !written.contains("\"password\""),
        "plaintext reached the file"
    );
    let token = ServerSettings::load_from_file(&settings)
        .unwrap()
        .game_token;
    assert!(token.is_some_and(|t| t.len() == 64));

    // Not over an existing file without --force, and with it, a backup
    assert!(init(&preset, &out, &settings, false).is_err());
    let before = std::fs::read_to_string(&settings).unwrap();
    init(&preset, &out, &settings, true).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("channels.json.bak")).unwrap(),
        written
    );
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        before,
        "settings were rewritten"
    );
    // A second --force keeps the first copy of the original.
    init(&preset, &out, &settings, true).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("channels.json.bak")).unwrap(),
        written
    );
    assert!(dir.join("channels.json.bak.2").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in [&out, &settings] {
            assert_eq!(
                std::fs::metadata(f).unwrap().permissions().mode() & 0o777,
                0o600,
                "{}",
                f.display()
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_settings_file_that_cannot_be_written_leaves_channels_json_alone() {
    let dir = std::env::temp_dir().join(format!(
        "voipc-presets-{}",
        hex::encode(rand::random::<[u8; 6]>())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("channels.json");
    std::fs::write(&out, "[]").unwrap();
    // The game token's file cannot be made: its folder is not there.
    let settings = dir.join("missing").join("server_settings.json");
    assert!(init(&by_id("roleplay").unwrap(), &out, &settings, true).is_err());
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        "[]",
        "no channel passwords that were never shown"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unknown_setting_in_a_preset_is_refused() {
    let mut overrides = Map::new();
    overrides.insert("max_chanels".into(), Value::from(10));
    assert!(settings_with(&overrides).is_err());
    overrides.clear();
    overrides.insert("max_channels".into(), Value::from(10));
    assert_eq!(settings_with(&overrides).unwrap().max_channels, 10);
}
