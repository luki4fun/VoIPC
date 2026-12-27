use super::*;

/// 1.0 audit H1-16: Argon2id and salted; a `sha256:` hash from before
/// 1.0 still lets its password in, whatever case its hex is in.
#[test]
fn channel_passwords_are_argon2id_and_old_hashes_still_work() {
    let hash = hash_password("secretpass").unwrap();
    assert!(hash.starts_with("$argon2id$"), "{hash}");
    assert_ne!(hash, hash_password("secretpass").unwrap(), "salted");
    assert!(verify_password("secretpass", &hash));
    assert!(!verify_password("secretpas", &hash));
    let old = "sha256:2BB80D537B1DA3E38BD30361AA855686BDE0EACD7162FEF6A25FE97BF527A25B"; // "secret"
    assert!(verify_password("secret", old) && verify_password("secret", &old.to_ascii_lowercase()));
    assert!(!verify_password("secret2", old));
    assert!(!verify_password(
        "secret",
        "md5:5ebe2294ecd0e0f08eab7690d2a6ee69"
    ));
    assert!(hash_password("").is_err());
}

/// W3-22: the limits are characters, as their errors say.
#[test]
fn a_name_and_a_description_are_counted_in_characters() {
    let entry = |name: String, description: String| ChannelEntry {
        name,
        description,
        ..Default::default()
    };
    let ok = |n: usize, d: usize| validate_entries(&[entry("日".repeat(n), "д".repeat(d))]);
    assert!(ok(25, 150).is_ok(), "75 and 300 bytes");
    assert!(ok(64, 256).is_ok());
    assert!(ok(65, 0).unwrap_err().to_string().contains("64 characters"));
    assert!(ok(1, 257)
        .unwrap_err()
        .to_string()
        .contains("256 characters"));
}

#[test]
fn validate_empty_name_fails() {
    let entries = vec![ChannelEntry {
        name: "".into(),
        description: String::new(),
        password: None,
        password_hash: None,
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    assert!(validate_entries(&entries).is_err());
}

#[test]
fn validate_general_name_fails() {
    let entries = vec![ChannelEntry {
        name: "General".into(),
        description: String::new(),
        password: None,
        password_hash: None,
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    assert!(validate_entries(&entries).is_err());
}

#[test]
fn validate_duplicate_names_fails() {
    let entries = vec![
        ChannelEntry {
            name: "Music".into(),
            description: String::new(),
            password: None,
            password_hash: None,
            max_users: 0,
            proximity: ProximityMode::Off,
            ..Default::default()
        },
        ChannelEntry {
            name: "music".into(),
            description: String::new(),
            password: None,
            password_hash: None,
            max_users: 0,
            proximity: ProximityMode::Off,
            ..Default::default()
        },
    ];
    assert!(validate_entries(&entries).is_err());
}

#[test]
fn validate_both_password_fields_fails() {
    let entries = vec![ChannelEntry {
        name: "Test".into(),
        description: String::new(),
        password: Some("plain".into()),
        password_hash: Some("sha256:abc".into()),
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    assert!(validate_entries(&entries).is_err());
}

#[test]
fn validate_valid_entries_succeeds() {
    let entries = vec![
        ChannelEntry {
            name: "Music".into(),
            description: "tunes".into(),
            password: None,
            password_hash: None,
            max_users: 10,
            proximity: ProximityMode::TwoD,
            ..Default::default()
        },
        ChannelEntry {
            name: "AFK".into(),
            description: String::new(),
            password: None,
            password_hash: Some(hash_password("test").unwrap()),
            max_users: 0,
            proximity: ProximityMode::Off,
            ..Default::default()
        },
    ];
    assert!(validate_entries(&entries).is_ok());
}

#[test]
fn hash_plaintext_passwords_converts() {
    let mut entries = vec![ChannelEntry {
        name: "Test".into(),
        description: String::new(),
        password: Some("secret".into()),
        password_hash: None,
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    let changed = hash_plaintext_passwords(&mut entries).unwrap();
    assert!(changed);
    assert!(entries[0].password.is_none());
    assert!(entries[0]
        .password_hash
        .as_ref()
        .unwrap()
        .starts_with("$argon2id$"));
}

#[test]
fn hash_plaintext_passwords_no_change_when_already_hashed() {
    let hash = hash_password("test").unwrap();
    let mut entries = vec![ChannelEntry {
        name: "Test".into(),
        description: String::new(),
        password: None,
        password_hash: Some(hash.clone()),
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    let changed = hash_plaintext_passwords(&mut entries).unwrap();
    assert!(!changed);
    assert_eq!(entries[0].password_hash.as_ref().unwrap(), &hash);
}

#[test]
fn validate_invalid_hash_format_fails() {
    let entries = vec![ChannelEntry {
        name: "Test".into(),
        description: String::new(),
        password: None,
        password_hash: Some("md5:abcdef".into()),
        max_users: 0,
        proximity: ProximityMode::Off,
        ..Default::default()
    }];
    assert!(validate_entries(&entries).is_err());
}

#[test]
fn validate_empty_array_succeeds() {
    assert!(validate_entries(&[]).is_ok());
}

#[test]
fn proximity_parses_and_defaults_to_off() {
    let entries: Vec<ChannelEntry> =
        serde_json::from_str(r#"[{"name":"Ingame","proximity":"3d"},{"name":"AFK"}]"#).unwrap();
    assert_eq!(entries[0].proximity, ProximityMode::ThreeD);
    assert_eq!(entries[1].proximity, ProximityMode::Off);
    // An unknown mode is a load error, not a silent Off
    assert!(
        serde_json::from_str::<Vec<ChannelEntry>>(r#"[{"name":"X","proximity":"4d"}]"#).is_err()
    );
}

#[test]
fn channel_options_load_and_default() {
    let entries: Vec<ChannelEntry> = serde_json::from_str(
        r#"[{"name":"Ingame","proximity":"3d","hidden":true,"anonymous":true,
                 "screen_share":false,"cameras":false,"hide_members":true},
                {"name":"Music"}]"#,
    )
    .unwrap();
    assert!(entries[0].hidden && entries[0].anonymous && entries[0].hide_members);
    assert!(!entries[0].screen_share && !entries[0].cameras);
    // A file written before these options existed must give a plain room
    // that still allows sharing and cameras
    assert!(!entries[1].hidden && !entries[1].anonymous && !entries[1].hide_members);
    assert!(entries[1].screen_share && entries[1].cameras);
}

#[test]
fn options_survive_the_password_rewrite() {
    // hash_plaintext_passwords + atomic_rewrite serialize through ChannelEntry,
    // so everything set in the file must still be there afterwards.
    let mut entries = vec![ChannelEntry {
        name: "Ingame".into(),
        description: String::new(),
        password: Some("secret".into()),
        password_hash: None,
        max_users: 0,
        proximity: ProximityMode::TwoD,
        hidden: true,
        anonymous: true,
        screen_share: false,
        cameras: false,
        hide_members: true,
        routed: true,
        text: false,
        auto_join: false,
        message_ttl_secs: 0,
        announce: false,
        slow_mode_secs: 45,
        nsfw: true,
        uid: Some("ingame-1".into()),
        // What a newer version wrote, which this one must not delete
        extra: serde_json::from_str(r#"{"later_option": {"x": 7}}"#).unwrap(),
    }];
    assert!(hash_plaintext_passwords(&mut entries).unwrap());
    let json = serde_json::to_string(&entries).unwrap();
    let back: Vec<ChannelEntry> = serde_json::from_str(&json).unwrap();
    assert_eq!(back[0].proximity, ProximityMode::TwoD);
    assert!(back[0].hidden && back[0].anonymous && back[0].hide_members && back[0].routed);
    assert!(!back[0].screen_share, "sharing must stay switched off");
    assert!(!back[0].cameras, "cameras must stay switched off");
    assert!(back[0].nsfw && back[0].slow_mode_secs == 45);
    assert_eq!(
        back[0].extra["later_option"]["x"], 7,
        "an unknown key was dropped"
    );
    assert_eq!(back[0].uid.as_deref(), Some("ingame-1"));
}

/// A typo is named with its channel, and never with its value: that may be the password.
#[test]
fn a_key_no_channel_setting_goes_by_is_named() {
    let file = r#"[
        {"name": "Staff", "pasword": "hunter2"},
        {"name": "News", "text": true, "anounce": true, "nsfw": false}
    ]"#;
    let entries: Vec<ChannelEntry> = serde_json::from_str(file).unwrap();
    assert_eq!(
        unknown_keys(&entries),
        [("Staff", "pasword"), ("News", "anounce")]
    );
    // The control: every key of the example file and of the presets is one
    let example = include_str!("../../../../channels.example.json");
    let entries: Vec<ChannelEntry> = serde_json::from_str(example).unwrap();
    assert!(!entries.is_empty() && unknown_keys(&entries).is_empty());
}

#[test]
fn a_log_is_named_by_uid_or_else_by_the_channel_name() {
    let named = |json: &str| serde_json::from_str::<Vec<ChannelEntry>>(json).unwrap();
    let a = named(r#"[{"name":"Lounge"}]"#);
    let b = named(r#"[{"name":"lounge "}]"#);
    assert_eq!(
        a[0].log_conv(),
        b[0].log_conv(),
        "case and spaces do not make a new log"
    );
    assert!(a[0].log_conv().starts_with("c:") && a[0].log_conv().len() == 34);
    let kept = named(r#"[{"name":"Renamed","uid":"lounge-1"}]"#);
    assert_eq!(kept[0].log_conv(), "c:lounge-1");
    assert!(
        validate_entries(&named(r#"[{"name":"a","uid":"x y"}]"#)).is_err(),
        "uid characters"
    );
    assert!(
        validate_entries(&named(
            r#"[{"name":"a","uid":"same"},{"name":"b","uid":"same"}]"#
        ))
        .is_err(),
        "uid twice"
    );
}

#[test]
fn text_and_auto_join_load_and_validate() {
    let entries: Vec<ChannelEntry> = serde_json::from_str(
        r#"[{"name":"general","text":true,"auto_join":true},
                {"name":"offtopic","text":true},
                {"name":"Music"}]"#,
    )
    .unwrap();
    assert!(entries[0].text && entries[0].auto_join);
    assert!(entries[1].text && !entries[1].auto_join);
    // A file written before text channels existed gives a voice room
    assert!(!entries[2].text && !entries[2].auto_join);
    assert!(validate_entries(&entries).is_ok());

    // auto_join is meaningless without text, and silently ignoring it
    // would leave an admin wondering why nobody lands there
    let bad: Vec<ChannelEntry> =
        serde_json::from_str(r#"[{"name":"Music","auto_join":true}]"#).unwrap();
    let err = validate_entries(&bad).unwrap_err().to_string();
    assert!(err.contains("auto_join"), "{err}");
}

#[test]
fn a_text_channel_cannot_be_anonymous() {
    // Pseudonyms cannot hide anybody there: the same user id appears in
    // the voice channel the member stands in, under their real name.
    let bad: Vec<ChannelEntry> =
        serde_json::from_str(r#"[{"name":"secrets","text":true,"anonymous":true}]"#).unwrap();
    let err = validate_entries(&bad).unwrap_err().to_string();
    assert!(err.contains("anonymous"), "{err}");
}

#[test]
fn announce_slow_mode_and_nsfw_load_and_validate() {
    let entries: Vec<ChannelEntry> = serde_json::from_str(
        r#"[{"name":"news","text":true,"announce":true,"auto_join":true},
                {"name":"general","text":true,"slow_mode_secs":10},
                {"name":"After Dark","nsfw":true},
                {"name":"Music"}]"#,
    )
    .unwrap();
    assert!(entries[0].announce && entries[1].slow_mode_secs == 10 && entries[2].nsfw);
    assert!(!entries[3].announce && entries[3].slow_mode_secs == 0 && !entries[3].nsfw);
    assert!(validate_entries(&entries).is_ok());

    // A voice room has no posts of its own to keep for its managers
    let bad: Vec<ChannelEntry> =
        serde_json::from_str(r#"[{"name":"Stage","announce":true}]"#).unwrap();
    let err = validate_entries(&bad).unwrap_err().to_string();
    assert!(err.contains("announce"), "{err}");

    let slow = ChannelEntry {
        name: "x".into(),
        text: true,
        slow_mode_secs: MAX_SLOW_MODE_SECS + 1,
        ..Default::default()
    };
    assert!(validate_entries(&[slow]).is_err());
}

#[test]
fn a_preset_placeholder_password_is_refused() {
    // Somebody copied a preset by hand: starting would give every such
    // server the same, published password.
    let entries = vec![ChannelEntry {
        name: "Staff".into(),
        password: Some(PRESET_PLACEHOLDER.into()),
        ..Default::default()
    }];
    let err = validate_entries(&entries).unwrap_err().to_string();
    assert!(err.contains("channels init"), "{err}");
}

#[test]
fn the_example_file_loads() {
    // The server once refused to start on its own example; keep it honest.
    let entries: Vec<ChannelEntry> =
        serde_json::from_str(include_str!("../../../../channels.example.json")).unwrap();
    validate_entries(&entries).unwrap();
    assert!(entries.iter().any(|e| e.announce) && entries.iter().any(|e| e.slow_mode_secs > 0));
}
