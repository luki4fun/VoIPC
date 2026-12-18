use super::*;

#[test]
fn moving_pictures_are_kept_within_the_ranges_the_apps_hold_them_to() {
    let mut c = ServerConfig::default();
    assert!(c.validate().is_ok());
    c.files.animation_side = 100;
    assert!(c.validate().is_err());
    c.files.animation_side = 2560;
    c.files.animation_mb = 513;
    assert!(c.validate().is_err());
    // What an app does with a relay's numbers, whatever they are
    let sent = voipc_protocol::types::FileLimits {
        max_bytes: 0,
        animation_side: u32::MAX,
        animation_mb: 0,
    };
    assert_eq!(sent.animation(), (2560, 16));
}

#[test]
fn the_emotes_dir_is_never_the_files_dir_nor_inside_or_around_it() {
    let with = |files: &str, emotes: &str| {
        let mut c = ServerConfig::default();
        c.files.dir = files.into();
        c.emotes.dir = emotes.into();
        c.validate()
    };
    assert!(with("files", "emotes").is_ok());
    assert!(with("files", "files2").is_ok());
    for (files, emotes) in [
        ("files", "files"),
        ("files", "files/emotes"),
        ("./files", "files"),
        ("data/files", "data"),
    ] {
        assert!(with(files, emotes).is_err(), "{files} / {emotes}");
    }
}

#[test]
fn default_config_values() {
    let config = ServerConfig::default();
    assert_eq!(config.tcp_port, 9987);
    assert_eq!(config.udp_port, 9987);
    assert_eq!(config.max_users, 64);
    assert_eq!(config.max_connections_per_ip, 32);
    assert!(!config.tcp_fallback, "the TCP fallback is opt-in");
    assert!(config.group_key, "the group key is on by default");
}

#[test]
fn config_toml_deserialization() {
    // web_port is gone since 0.5.0; a 0.4 config file must still load
    let toml = r#"
            tcp_port = 1234
            udp_port = 5678
            web_port = 0
            max_users = 128
            cert_path = "test.crt"
            key_path = "test.key"
        "#;
    let config: ServerConfig = toml::from_str(toml).unwrap();
    assert_eq!(config.tcp_port, 1234);
    assert_eq!(config.udp_port, 5678);
    assert_eq!(config.max_users, 128);
    assert_eq!(config.cert_path, "test.crt");
    assert!(!config.tcp_fallback);

    let config: ServerConfig =
        toml::from_str("tcp_fallback = true\ncert_path = \"c\"\nkey_path = \"k\"").unwrap();
    assert!(config.tcp_fallback);
    assert!(
        config.group_key,
        "a file that does not name it gets the default"
    );

    let config: ServerConfig =
        toml::from_str("group_key = false\ncert_path = \"c\"\nkey_path = \"k\"").unwrap();
    assert!(!config.group_key, "the switch still turns it off");
}

#[test]
fn accounts_are_off_by_default_and_refuse_typos() {
    let config = ServerConfig::default();
    assert_eq!(
        config.accounts.mode,
        AccountsMode::Off,
        "no database unless asked for"
    );
    let config: ServerConfig = toml::from_str(
        "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmode = \"optional\"\nregistration = \"open\"\ndatabase = \"postgres://x/y\"",
    )
    .unwrap();
    assert_eq!(config.accounts.mode, AccountsMode::Optional);
    assert_eq!(config.accounts.registration, RegistrationMode::Open);
    assert_eq!(config.accounts.database, "postgres://x/y");
    assert!(config.accounts.cloud, "the rest keep their defaults");
    let typo = toml::from_str::<ServerConfig>(
        "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmod = \"optional\"",
    );
    assert!(typo.is_err(), "an unknown key fails the start");
    let top =
        toml::from_str::<ServerConfig>("cert_path = \"c\"\nkey_path = \"k\"\ntcp_fallbak = true");
    assert!(
        top.unwrap_err().to_string().contains("tcp_fallbak"),
        "a top-level typo fails the start, by name"
    );
}

/// H1-06: numbers that would leave a server up but broken stop the start.
#[test]
fn numbers_that_would_break_the_server_are_refused() {
    assert!(ServerConfig::default().validate().is_ok());
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
            .unwrap()
    };
    let quota = parse("[accounts]\nmode = \"optional\"\nquota_mb = 0");
    assert!(quota
        .validate()
        .unwrap_err()
        .to_string()
        .contains("quota_mb"));
    let retention = parse("[accounts]\nmode = \"optional\"\nretention_days = 0");
    assert!(retention
        .validate()
        .unwrap_err()
        .to_string()
        .contains("retention_days"));
    let window = parse("[accounts]\nmode = \"optional\"\nkept_window = 0");
    assert!(window
        .validate()
        .unwrap_err()
        .to_string()
        .contains("kept_window"));
    let defaults = parse("[accounts]\nmode = \"optional\"");
    assert_eq!(defaults.accounts.kept_window, 10_000);
    assert_eq!(defaults.accounts.kept_seats, 5000);
    assert!(parse("[accounts]\nmode = \"optional\"\nkept_seats = 0")
        .validate()
        .is_ok());
    let off = parse("[accounts]\nquota_mb = 0");
    assert!(off.validate().is_ok(), "no accounts, no quota to mind");
    assert!(parse("max_users = 0").validate().is_err());
    assert!(parse("max_connections_per_ip = 1").validate().is_err());
}

#[test]
fn unclaimed_days_defaults_to_90_and_an_old_config_parses() {
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
            .unwrap()
    };
    let old = parse("[accounts]\nmode = \"optional\"\ndatabase = \"sqlite://voipc.db\"");
    assert_eq!(old.accounts.unclaimed_days, 90);
    old.validate().unwrap();
    let never = parse("[accounts]\nmode = \"optional\"\nunclaimed_days = 0");
    assert_eq!(never.accounts.unclaimed_days, 0);
    never.validate().unwrap();
}

#[test]
fn archive_days_defaults_to_keeping_and_a_mistyped_key_is_refused() {
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
    };
    let old = parse("[accounts]\nmode = \"optional\"").unwrap();
    assert_eq!(old.accounts.archive_days, 0);
    old.validate().unwrap();
    let days = parse("[accounts]\nmode = \"optional\"\narchive_days = 400").unwrap();
    assert_eq!(days.accounts.archive_days, 400);
    days.validate().unwrap();
    assert!(parse("[accounts]\nmode = \"optional\"\narchive_day = 400").is_err());
}

#[test]
fn modlog_days_zero_is_refused() {
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
            .unwrap()
    };
    let zero = parse("[accounts]\nmode = \"optional\"\nmodlog_days = 0");
    assert!(zero
        .validate()
        .unwrap_err()
        .to_string()
        .contains("modlog_days"));
    // The rest of the same config is fine: it is the zero that stops the start
    let one = parse("[accounts]\nmode = \"optional\"\nmodlog_days = 1");
    assert!(one.validate().is_ok());
    assert_eq!(ServerConfig::default().accounts.modlog_days, 180);
}

#[test]
fn password_sign_ins_are_a_setting_and_never_zero() {
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!(
            "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmode = \"optional\"\n{extra}"
        ))
        .unwrap()
    };
    assert_eq!(
        ServerConfig::default().accounts.password_sign_ins_per_15min,
        1000
    );
    let raised = parse("password_sign_ins_per_15min = 20000");
    raised.validate().unwrap();
    assert_eq!(
        crate::accounts::l4f_config(&raised.accounts, [0; 16]).login_per_15min_global,
        20000
    );
    let zero = parse("password_sign_ins_per_15min = 0");
    assert!(zero
        .validate()
        .unwrap_err()
        .to_string()
        .contains("password_sign_ins_per_15min"));
}

#[test]
fn files_are_on_by_default_with_caps_and_refuse_typos() {
    let config = ServerConfig::default();
    assert!(config.files.enabled);
    assert_eq!(config.files.max_size_mb, 10);
    assert_eq!(config.files.cache_mins, 30);
    assert_eq!(config.files.max_age_hours, 24);
    assert_eq!(config.files.max_total_mb, 1024);
    assert_eq!(config.files.dir, "files");
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
    };
    let off = parse("[files]\nenabled = false").unwrap();
    assert!(!off.files.enabled);
    assert_eq!(off.files.max_size_mb, 10, "the rest keep their defaults");
    assert!(
        parse("[files]\nmax_size = 5").is_err(),
        "a typo fails the start"
    );

    let refused = |extra: &str| parse(extra).unwrap().validate().unwrap_err().to_string();
    assert!(refused("[files]\nmax_size_mb = 0").contains("max_size_mb"));
    assert!(refused("[files]\nmax_size_mb = 66").contains("max_size_mb"));
    assert!(parse("[files]\nmax_size_mb = 65\nmax_total_mb = 65")
        .unwrap()
        .validate()
        .is_ok());
    assert!(refused("[files]\ncache_mins = 0").contains("cache_mins"));
    assert!(refused("[files]\ncache_mins = 120\nmax_age_hours = 1").contains("max_age_hours"));
    assert!(refused("[files]\nmax_total_mb = 5").contains("max_total_mb"));
    assert!(refused("[files]\nupload_mb_per_hour = 5").contains("upload_mb_per_hour"));
    assert!(refused("[files]\ndownload_mb_per_hour = 5").contains("download_mb_per_hour"));
    assert!(refused("[files]\ndir = \" \"").contains("dir"));
    let off = parse("[files]\nenabled = false\nmax_size_mb = 0").unwrap();
    assert!(off.validate().is_ok(), "no cache, no caps to mind");
}

#[test]
fn self_update_is_off_by_default_and_refuses_typos() {
    let config = ServerConfig::default();
    assert!(!config.update.enabled);
    assert_eq!(config.update.delay_minutes, 5);
    assert!(!config.update.release_candidates);
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
    };
    let on =
        parse("[update]\nenabled = true\ndelay_minutes = 30\nrelease_candidates = true").unwrap();
    assert!(on.update.enabled && on.update.release_candidates);
    assert_eq!(on.update.delay_minutes, 30);
    assert!(
        parse("[update]\ndelay = 5").is_err(),
        "a typo fails the start"
    );
    assert_eq!(
        on.validate().is_ok(),
        crate::update::SUPPORTED,
        "only the linux-x86_64 build has an official build to update to"
    );
}

#[test]
fn the_pool_is_off_by_default_and_refuses_typos() {
    let config = ServerConfig::default();
    assert!(config.pool.edges.is_empty(), "no edges unless named");
    assert_eq!(config.pool.local_first, 8);
    let parse = |extra: &str| {
        toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
    };
    let on = parse(&format!(
        "[pool]\nlocal_first = 4\n[pool.edges]\ne1 = \"{}\"\nedge-2 = \"{}\"",
        "a".repeat(32),
        "b".repeat(44)
    ))
    .unwrap();
    on.validate().unwrap();
    assert_eq!(on.pool.local_first, 4);
    assert_eq!(on.pool.edges.keys().collect::<Vec<_>>(), ["e1", "edge-2"]);
    let inline = parse(&format!(
        "[pool]\nedges = {{ e1 = \"{}\" }}",
        "a".repeat(32)
    ))
    .unwrap();
    assert_eq!(inline.pool.edges.len(), 1);
    assert_eq!(inline.pool.local_first, 8, "the rest keep their defaults");
    assert!(
        parse("[pool]\nlocal_frist = 4").is_err(),
        "a typo fails the start"
    );
}

#[test]
fn an_edge_needs_a_plain_name_and_a_long_secret_of_its_own() {
    let with = |edges: &[(&str, String)], local_first: u32| {
        let mut c = ServerConfig::default();
        c.pool.edges = edges
            .iter()
            .map(|(n, s)| (n.to_string(), s.clone()))
            .collect();
        c.pool.local_first = local_first;
        c.validate()
    };
    let long = |c: char| c.to_string().repeat(32);
    assert!(with(&[("e1", long('a')), ("e-2", long('b'))], 8).is_ok());
    assert!(with(&[(&"e".repeat(32), long('a'))], 8).is_ok());
    for name in ["", "E1", "e_1", "e.1", "é1", &"e".repeat(33)] {
        let err = with(&[(name, long('a'))], 8).unwrap_err().to_string();
        assert!(err.contains("name"), "{name:?}: {err}");
    }
    let short = with(&[("e1", "a".repeat(31))], 8).unwrap_err().to_string();
    assert!(short.contains("at least 32"), "{short}");
    let shared = with(&[("e1", long('a')), ("e2", long('a'))], 8)
        .unwrap_err()
        .to_string();
    assert!(shared.contains("its own"), "{shared}");
    let beyond = with(&[("e1", long('a'))], 101).unwrap_err().to_string();
    assert!(beyond.contains("share_viewers"), "{beyond}");
    assert!(
        with(&[], 101).is_ok(),
        "without edges local_first means nothing"
    );
}

#[test]
fn a_printed_config_shows_no_edge_secret() {
    let mut c = ServerConfig::default();
    c.pool
        .edges
        .insert("e1".into(), "the-secret-of-edge-one-0123456789".into());
    let printed = format!("{c:?}");
    assert!(printed.contains("e1"), "{printed}");
    assert!(printed.contains("<secret>"), "{printed}");
    assert!(!printed.contains("the-secret"), "{printed}");
}

/// toml's own message quotes the line it stopped on: a server.toml mistyped in a secret's
/// line would print the secret, and under systemd into the journal.
#[test]
fn a_mistyped_server_toml_says_where_and_never_shows_a_secret() {
    let secret = "TOPSECRET-of-edge-one-0123456789";
    for text in [
        format!("cert_path = \"c\"\n[pool]\nedges = {{ e1 = \"{secret} }}\n"),
        format!("cert_path = \"c\"\n[pool]\nedges = {{ e1 = {secret} }}\n"),
        format!("cert_path = \"c\"\nadmin_token = \"{secret}\n"),
    ] {
        let error = format!("{:#}", parse::<ServerConfig>(&text).unwrap_err());
        assert!(!error.contains("TOPSECRET"), "{error}");
        assert!(error.contains("line "), "{error}");
    }
    // What is fine still reads
    let good =
        format!("cert_path = \"c\"\nkey_path = \"k\"\n[pool]\nedges = {{ e1 = \"{secret}\" }}\n");
    assert_eq!(
        parse::<ServerConfig>(&good).unwrap().pool.edges["e1"],
        secret
    );
}

#[test]
fn bind_addr_handles_bare_ipv6_literals() {
    let mut config = ServerConfig::default();
    assert_eq!(config.host, "::");
    // "::9987" does not parse as a SocketAddr — the bracketless host must
    // still bind, or the dual-stack default refuses to start.
    assert_eq!(config.bind_addr(9987).unwrap().to_string(), "[::]:9987");

    config.host = "0.0.0.0".into();
    assert_eq!(config.bind_addr(9987).unwrap().to_string(), "0.0.0.0:9987");
}
