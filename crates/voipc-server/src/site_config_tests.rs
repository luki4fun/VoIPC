//! The website's setup page against the relay itself.
//!
//! `website/config/schema.json` lists every key of `server.toml` and
//! `server_settings.json` with its default and limits; the setup page writes files
//! from it, and the reference in docs/OPERATING.md is made from it. `server.toml`
//! refuses a key it does not know, so one wrong entry there stops a relay set up
//! from the page. These tests hold the schema to the structs and `validate()`, and
//! start-check every file the page writes for a set of answers
//! (`tests/fixtures/site-config/`, written by `npm run site:config`).
//!
//! Fails? Change the schema with the code, then run `npm run site:config`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value as Json;
use toml::{Table, Value as Toml};

use crate::config::{self, ServerConfig, MAX_EDGE_NAME, MIN_EDGE_SECRET};
use crate::settings::ServerSettings;
use crate::state::MIN_TOKEN_LEN;

/// The placeholder the page writes where a secret goes.
const GENERATE: &str = "<generate>";
/// A secret as setup.sh makes one: `openssl rand -hex 32`.
const SECRET: &str = "5f0c3b1e9a7d2c4b8e6f1a3d5c7b9e2f4a6c8e0b2d4f6a8c0e2b4d6f8a0c2e4b";
/// Tables of `server.toml`; every other schema key is at the top level.
const TABLES: [&str; 6] = ["accounts", "files", "emotes", "update", "media", "pool"];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn schema() -> Json {
    let path = repo().join("website/config/schema.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("schema.json parses")
}

fn keys(schema: &Json, file: &str) -> Vec<Json> {
    schema["keys"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|k| k["file"] == file)
        .cloned()
        .collect()
}

fn name(key: &Json) -> &str {
    key["key"].as_str().unwrap()
}

fn find<'a>(all: &'a [Json], key: &str) -> &'a Json {
    all.iter()
        .find(|k| name(k) == key)
        .unwrap_or_else(|| panic!("schema has no {key}"))
}

fn int(v: &Json) -> Option<i64> {
    v.as_i64()
}

fn to_toml(v: &Json) -> Toml {
    match v {
        Json::Bool(b) => Toml::Boolean(*b),
        Json::Number(n) => Toml::Integer(n.as_i64().expect("an integer")),
        Json::String(s) => Toml::String(s.clone()),
        Json::Object(map) => {
            Toml::Table(map.iter().map(|(k, v)| (k.clone(), to_toml(v))).collect())
        }
        other => panic!("no TOML for {other}"),
    }
}

fn to_json(v: &Toml) -> Json {
    match v {
        Toml::Boolean(b) => Json::Bool(*b),
        Toml::Integer(n) => Json::from(*n),
        Toml::String(s) => Json::String(s.clone()),
        Toml::Table(t) => Json::Object(t.iter().map(|(k, v)| (k.clone(), to_json(v))).collect()),
        other => panic!("no JSON for {other}"),
    }
}

/// A file with nothing but what every file needs.
fn base() -> Table {
    let mut t = Table::new();
    t.insert("cert_path".into(), Toml::String("certs/server.crt".into()));
    t.insert("key_path".into(), Toml::String("certs/server.key".into()));
    t
}

fn set(t: &mut Table, path: &str, value: Toml) {
    match path.split_once('.') {
        Some((table, leaf)) => {
            let sub = t
                .entry(table.to_string())
                .or_insert_with(|| Toml::Table(Table::new()));
            sub.as_table_mut().unwrap().insert(leaf.to_string(), value);
        }
        None => {
            t.insert(path.to_string(), value);
        }
    }
}

/// The other keys a key is read with: `when` in the schema.
fn with_context(key: &Json) -> Table {
    let mut t = base();
    match key["when"].as_str() {
        Some("accounts") => set(&mut t, "accounts.mode", Toml::String("optional".into())),
        Some("edges") => {
            let mut edges = Table::new();
            edges.insert("e1".into(), Toml::String(SECRET.into()));
            set(&mut t, "pool.edges", Toml::Table(edges));
        }
        Some("files") | Some("emotes") | None => {}
        Some(other) => panic!("{}: unknown when {other:?}", name(key)),
    }
    t
}

/// Whether the relay takes this file: it parses, and `validate()` passes.
fn takes(t: &Table) -> Result<(), String> {
    let text = toml::to_string(t).map_err(|e| e.to_string())?;
    let cfg: ServerConfig = config::parse(&text).map_err(|e| e.to_string())?;
    cfg.validate().map_err(|e| e.to_string())
}

fn takes_with(key: &Json, value: Toml) -> Result<(), String> {
    let mut t = with_context(key);
    set(&mut t, name(key), value);
    takes(&t)
}

/// Whether the relay takes this server_settings.json.
fn takes_settings(json: &str) -> Result<(), String> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path =
        std::env::temp_dir().join(format!("voipc-site-config-{}-{n}.json", std::process::id()));
    std::fs::write(&path, json).unwrap();
    let got = ServerSettings::load_from_file(&path)
        .map(|_| ())
        .map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&path);
    got
}

/// The fields a table of `server.toml` has, as serde lists them when it refuses one it does not.
fn relay_fields(table: Option<&str>) -> BTreeSet<String> {
    let text = match table {
        Some(t) => {
            format!("cert_path = \"c\"\nkey_path = \"k\"\n[{t}]\nnot_a_key_of_any_table = 1\n")
        }
        None => "cert_path = \"c\"\nkey_path = \"k\"\nnot_a_key_of_any_table = 1\n".to_string(),
    };
    let err = config::parse::<ServerConfig>(&text)
        .unwrap_err()
        .to_string();
    // "unknown field `x`, expected one of `a`, `b`" (or "expected `a` or `b`")
    let names: Vec<&str> = err.split('`').skip(1).step_by(2).collect();
    assert_eq!(names.first(), Some(&"not_a_key_of_any_table"), "{err}");
    names[1..].iter().map(|s| s.to_string()).collect()
}

#[test]
fn every_relay_key_is_in_the_schema_and_no_other() {
    let schema = schema();
    let toml_keys = keys(&schema, "toml");
    let mut want: BTreeSet<String> = relay_fields(None)
        .into_iter()
        .filter(|f| !TABLES.contains(&f.as_str()))
        .collect();
    for table in TABLES {
        for field in relay_fields(Some(table)) {
            want.insert(format!("{table}.{field}"));
        }
    }
    let have: BTreeSet<String> = toml_keys.iter().map(|k| name(k).to_string()).collect();
    assert_eq!(
        have, want,
        "server.toml keys: schema (left) against the relay (right)"
    );

    let settings = serde_json::to_value(ServerSettings::default()).unwrap();
    let want: BTreeSet<String> = settings.as_object().unwrap().keys().cloned().collect();
    let have: BTreeSet<String> = keys(&schema, "settings")
        .iter()
        .map(|k| name(k).to_string())
        .collect();
    assert_eq!(
        have, want,
        "server_settings.json keys: schema (left) against the relay (right)"
    );
}

#[test]
fn every_schema_key_parses_as_its_type() {
    let schema = schema();
    for key in keys(&schema, "toml") {
        let sample = match (key["type"].as_str().unwrap(), &key["default"]) {
            ("edges", _) => Toml::Table(Table::new()),
            (_, d) if !d.is_null() => to_toml(d),
            ("int", _) => Toml::Integer(1),
            ("secret", _) => Toml::String(SECRET.into()),
            (_, _) => Toml::String(key["example"].as_str().unwrap_or("x").into()),
        };
        let mut t = with_context(&key);
        set(&mut t, name(&key), sample);
        let text = toml::to_string(&t).unwrap();
        config::parse::<ServerConfig>(&text).unwrap_or_else(|e| panic!("{}: {e}", name(&key)));
    }
}

#[test]
fn schema_defaults_are_the_relays() {
    let schema = schema();
    let cfg: ServerConfig = config::parse(&toml::to_string(&base()).unwrap()).unwrap();
    let got = Toml::try_from(&cfg).unwrap();
    let got = got.as_table().unwrap();
    for key in keys(&schema, "toml") {
        if key["required"] == true {
            continue;
        }
        let value = match name(&key).split_once('.') {
            Some((table, leaf)) => got.get(table).and_then(|t| t.get(leaf)),
            None => got.get(name(&key)),
        };
        // An unset Option is left out of the file serde writes
        let value = value.map(to_json).unwrap_or(Json::Null);
        assert_eq!(value, key["default"], "default of {}", name(&key));
    }

    let settings = serde_json::to_value(ServerSettings::default()).unwrap();
    for key in keys(&schema, "settings") {
        assert_eq!(
            settings[name(&key)],
            key["default"],
            "default of {}",
            name(&key)
        );
    }
}

#[test]
fn schema_limits_are_the_relays() {
    let schema = schema();
    let all = keys(&schema, "toml");
    for key in &all {
        let k = name(key);
        if let Some(lower) = int(&key["relayMin"]).or_else(|| int(&key["min"])) {
            assert_eq!(
                takes_with(key, Toml::Integer(lower)),
                Ok(()),
                "{k} = {lower}"
            );
            if lower > 0 {
                assert!(
                    takes_with(key, Toml::Integer(lower - 1)).is_err(),
                    "{k} = {} is refused",
                    lower - 1
                );
            }
        }
        if let Some(upper) = int(&key["max"]) {
            assert_eq!(
                takes_with(key, Toml::Integer(upper)),
                Ok(()),
                "{k} = {upper}"
            );
            assert!(
                takes_with(key, Toml::Integer(upper + 1)).is_err(),
                "{k} = {} is refused",
                upper + 1
            );
        }
        for (rel, step) in [("atLeast", -1), ("atMost", 1)] {
            if let Some(other) = key[rel].as_str() {
                let bound = int(&find(&all, other)["default"]).unwrap();
                assert_eq!(
                    takes_with(key, Toml::Integer(bound)),
                    Ok(()),
                    "{k} = {other} ({bound})"
                );
                assert!(
                    takes_with(key, Toml::Integer(bound + step)).is_err(),
                    "{k} = {} is refused",
                    bound + step
                );
            }
        }
        if key["nonEmpty"] == true {
            assert!(
                takes_with(key, Toml::String(" ".into())).is_err(),
                "{k} blank is refused"
            );
        }
        if let Some(values) = key["values"].as_array() {
            for v in values {
                assert_eq!(takes_with(key, to_toml(v)), Ok(()), "{k} = {v}");
            }
            assert!(
                takes_with(key, Toml::String("not-one-of-them".into())).is_err(),
                "{k} takes only its values"
            );
        }
        if key["type"] == "url" {
            for good in [
                "",
                "https://voice.example.org:9987",
                "https://voice.example.org",
            ] {
                assert_eq!(
                    takes_with(key, Toml::String(good.into())),
                    Ok(()),
                    "{k} = {good:?}"
                );
            }
            for bad in [
                "https://voice.example.org/",
                "https://voice.example.org/x",
                "http://voice.example.org",
                "https://",
            ] {
                assert!(
                    takes_with(key, Toml::String(bad.into())).is_err(),
                    "{k} = {bad:?} is refused"
                );
            }
        }
    }

    // Secrets: the page's lengths are the relay's, and its placeholder can never pass for one
    assert_eq!(
        int(&find(&all, "admin_token")["minLength"]),
        Some(MIN_TOKEN_LEN as i64)
    );
    let edges = find(&all, "pool.edges");
    assert_eq!(int(&edges["secretMinLength"]), Some(MIN_EDGE_SECRET as i64));
    assert_eq!(int(&edges["nameMaxLength"]), Some(MAX_EDGE_NAME as i64));
    assert!(GENERATE.chars().count() < MIN_TOKEN_LEN && GENERATE.chars().count() < MIN_EDGE_SECRET);
    let edge = |name: &str, secret: &str| {
        let mut t = base();
        let mut e = Table::new();
        e.insert(name.into(), Toml::String(secret.into()));
        set(&mut t, "pool.edges", Toml::Table(e));
        takes(&t)
    };
    assert_eq!(
        edge(&"a".repeat(MAX_EDGE_NAME), &"s".repeat(MIN_EDGE_SECRET)),
        Ok(())
    );
    assert!(edge(&"a".repeat(MAX_EDGE_NAME + 1), SECRET).is_err());
    assert!(edge("Fra1", SECRET).is_err());
    assert!(edge("e1", &"s".repeat(MIN_EDGE_SECRET - 1)).is_err());
    assert!(edge("e1", GENERATE).is_err());

    // The cross-checks the page makes itself (generate.js `check`)
    let mut t = base();
    set(&mut t, "files.cache_mins", Toml::Integer(61));
    set(&mut t, "files.max_age_hours", Toml::Integer(1));
    assert!(
        takes(&t).is_err(),
        "max_age_hours under cache_mins is refused"
    );
    for (emotes, files) in [
        ("files", "files"),
        ("files/emotes", "files"),
        ("data", "data/files"),
        ("./emotes", "emotes/"),
    ] {
        let mut t = base();
        set(&mut t, "emotes.dir", Toml::String(emotes.into()));
        set(&mut t, "files.dir", Toml::String(files.into()));
        assert!(
            takes(&t).is_err(),
            "emotes {emotes:?} with files {files:?} is refused"
        );
    }

    // server_settings.json
    for key in keys(&schema, "settings") {
        let k = name(&key);
        let doc = |v: Json| serde_json::json!({ k: v }).to_string();
        if let Some(lower) = int(&key["min"]) {
            assert_eq!(
                takes_settings(&doc(Json::from(lower))),
                Ok(()),
                "{k} = {lower}"
            );
            if lower > 0 {
                assert!(
                    takes_settings(&doc(Json::from(lower - 1))).is_err(),
                    "{k} = {} is refused",
                    lower - 1
                );
            }
        }
        if let Some(upper) = int(&key["max"]) {
            assert_eq!(
                takes_settings(&doc(Json::from(upper))),
                Ok(()),
                "{k} = {upper}"
            );
            assert!(
                takes_settings(&doc(Json::from(upper + 1))).is_err(),
                "{k} = {} is refused",
                upper + 1
            );
        }
        if let Some(len) = int(&key["minLength"]) {
            let len = len as usize;
            assert_eq!(len, MIN_TOKEN_LEN, "{k}");
            assert_eq!(
                takes_settings(&doc(Json::from("t".repeat(len)))),
                Ok(()),
                "{k} of {len}"
            );
            assert!(
                takes_settings(&doc(Json::from("t".repeat(len - 1)))).is_err(),
                "{k} of {} is refused",
                len - 1
            );
            assert!(
                takes_settings(&doc(Json::from(GENERATE))).is_err(),
                "{k} = {GENERATE} is refused"
            );
        }
    }
}

#[test]
fn the_setup_pages_presets_are_the_relays() {
    let schema = schema();
    let page = schema["presets"].as_array().unwrap();
    let relay = crate::presets::all();
    assert_eq!(page.len(), relay.len(), "presets: the page lists every one");
    for p in relay {
        let mine = page
            .iter()
            .find(|q| q["id"] == p.id.as_str())
            .unwrap_or_else(|| panic!("the page has no {} preset", p.id));
        assert_eq!(mine["label"], p.label.as_str(), "{}", p.id);
        assert_eq!(mine["summary"], p.summary.as_str(), "{}", p.id);
        assert_eq!(
            mine["settings"],
            Json::Object(p.settings.clone()),
            "{}: settings",
            p.id
        );
    }
}

/// Each `<generate>` replaced by a secret of its own, as setup.sh does.
fn filled(text: &str) -> String {
    let mut out = String::new();
    for (i, part) in text.split(GENERATE).enumerate() {
        if i > 0 {
            out.push_str(&format!("{i:02}{}", &SECRET[2..]));
        }
        out.push_str(part);
    }
    out
}

#[test]
fn the_setup_pages_files_start_the_relay() {
    let dir = repo().join("crates/voipc-server/tests/fixtures/site-config");
    let mut tomls = 0;
    let mut jsons = 0;
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).unwrap();
        if file.ends_with(".server.toml") {
            tomls += 1;
            let cfg: ServerConfig =
                config::parse(&filled(&text)).unwrap_or_else(|e| panic!("{file}: {e}"));
            cfg.validate().unwrap_or_else(|e| panic!("{file}: {e}"));
            if let Some(token) = &cfg.admin_token {
                assert!(
                    token.chars().count() >= MIN_TOKEN_LEN,
                    "{file}: admin_token"
                );
            }
            // Left as it came from the page, a secret never passes
            let raw: ServerConfig = config::parse(&text).unwrap_or_else(|e| panic!("{file}: {e}"));
            if raw.admin_token.as_deref() == Some(GENERATE) {
                assert!(GENERATE.chars().count() < MIN_TOKEN_LEN);
            }
            if raw.pool.edges.values().any(|s| s == GENERATE) {
                assert!(
                    raw.validate().is_err(),
                    "{file}: an edge secret left as {GENERATE} is refused"
                );
            }
        } else if file.ends_with(".server_settings.json") {
            jsons += 1;
            assert_eq!(takes_settings(&filled(&text)), Ok(()), "{file}");
            if text.contains(GENERATE) {
                assert!(
                    takes_settings(&text).is_err(),
                    "{file}: a game token left as {GENERATE} is refused"
                );
            }
        } else {
            panic!("{file}: not a fixture the page writes");
        }
    }
    // npm run site:config writes 14 answer sets; fewer means the directory was emptied
    assert!(
        tomls >= 14 && jsons >= 5,
        "{tomls} server.toml and {jsons} server_settings.json fixtures"
    );
}
