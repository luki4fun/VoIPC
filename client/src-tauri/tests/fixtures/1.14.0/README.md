# 1.14.0 desktop data (upgrade fixture)

Written on 2026-11-30 by **1.14.0's own code**: the working tree at `8bac2ab` (tag
`v1.14.0-rc.2`) with the fixes merged after it, whose code 1.14.0 is (they change no on-disk
format). Never regenerated.

| File | Written by (1.14.0) | Checked in |
|---|---|---|
| `gk_local.bin` | `gk_local.rs` `Store::save`, format 2 (its first byte), with two scopes, each the `LocalGk` a real `GroupKeying` kept in a run against the relay's real `gk` code: an account's desktop app, the only keyholder of a text channel (`c:g1egeneral`), with a browser account beside it whose post it opened: its floor with the keyholder header and chain, the channels map (`14 → c:g1egeneral`), its mirror of the counters it checked, and its keyholder keep (its pair, one seat it sealed that no header named yet, the desktop counters of its set); and a guest's desktop in a voice room held by two guests' desktops, an account's app seated beside them: the room's floor (`r:` id) | `src/upgrade_fixtures.rs` `a_1_14_gk_local_file_reads_every_field_and_is_not_set_aside`, and `a_newer_gk_local_file_is_read_as_empty_and_never_written_over` with its first byte set to 3 |
| `expected.json` | the same writer: each scope's every field, the floors and channels as serde has them (bytes in hex), both counter books row by row, the keyholder keep by its `Debug` and its postcard bytes (its fields are private) | the same tests |

The guest's scope has no counters of its own in this run (the guest checked no account
endorsement), and the account scope keeps its counters in `mirror`, as 1.14 does for a signed-in
account; each book is checked row by row and through `SeenBook::seen`. The test also saves every
scope again and checks the file comes out byte for byte the same.

## How it was made

Two temporary tests, appended to the relay's group-key end-to-end harnesses, wrote what a real
`GroupKeying` kept (`GroupKeying::local`) as postcard `(Scope, LocalGk)` files into
`$VOIPC_LOCAL_DIR`, a scratch directory; a third, appended to `src/upgrade_fixtures.rs`, wrote them
with `gk_local.rs`. Run once each, then removed:

```
VOIPC_LOCAL_DIR=<scratch> cargo test -p voipc-server --bin voipc-server write_1_14_text_local write_1_14_voice_local -- --ignored
VOIPC_LOCAL_DIR=<scratch> cargo test -p voipc-client --lib write_1_14_gk_local -- --ignored
```

In `crates/voipc-server/src/gk_e2e_g1e.rs` (its `app_and_browser`):

```rust
/// Temporary: the text channel's scope of client/src-tauri/tests/fixtures/1.14.0/gk_local.bin
/// (see its README), then removed.
#[tokio::test]
#[ignore]
async fn write_1_14_text_local() {
    let dir = std::env::var("VOIPC_LOCAL_DIR").expect("VOIPC_LOCAL_DIR");
    // The app (a desktop, the only keyholder of #general) and a browser account beside it
    let (mut w, app, web) = app_and_browser().await;
    let now = w.now();
    w.people[web].post(1, "hello from the browser", now);
    let read = w
        .until(15_000, |w| {
            w.people[app].opened.iter().any(|t| t == "hello from the browser")
        })
        .await;
    assert!(read, "{:?}", w.load());
    w.until(2_000, |_| false).await;
    let p = &w.people[app];
    let local = p.keying.local().expect("the app's LocalGk").clone();
    eprintln!(
        "text local: floors {:?} channels {:?} holder {:?}",
        local.floors.keys().collect::<Vec<_>>(),
        local.channels,
        local.holder
    );
    let scope: (String, Option<[u8; 16]>) = (hex::encode(w.relay().relay_id), Some(p.a));
    std::fs::write(
        std::path::Path::new(&dir).join("text-local.postcard"),
        postcard::to_allocvec(&(scope, local)).unwrap(),
    )
    .unwrap();
}
```

In `crates/voipc-server/src/gk_e2e_d2_voice.rs`:

```rust
/// Temporary: the voice room's scope of client/src-tauri/tests/fixtures/1.14.0/gk_local.bin
/// (see its README), then removed.
#[tokio::test]
#[ignore]
async fn write_1_14_voice_local() {
    let dir = std::env::var("VOIPC_LOCAL_DIR").expect("VOIPC_LOCAL_DIR");
    let mut w = World::new(false);
    // Two guests' desktops hold the room's keys; an account's app is seated beside them
    let a = w.join(None, Platform::Desktop, true).await;
    let b = w.join(None, Platform::Desktop, true).await;
    let c = w.join(Some([0xc1; 16]), Platform::Desktop, false).await;
    let _ = c;
    let ready = w.until(SETTLE_MS, |w| w.settled(&[a, b, c])).await;
    assert!(ready, "{:?}", w.room());
    w.until(2_000, |_| false).await;
    let local = w.devices[a].keying.local().expect("a's LocalGk").clone();
    eprintln!("voice local: floors {:?} holder {:?}", local.floors.keys().collect::<Vec<_>>(), local.holder);
    // A guest's scope: the host and port it connected to
    let scope: (String, Option<[u8; 16]>) = ("voice.example.org:9987".into(), None);
    std::fs::write(
        std::path::Path::new(&dir).join("voice-local.postcard"),
        postcard::to_allocvec(&(scope, local)).unwrap(),
    )
    .unwrap();
}
```

In `client/src-tauri/src/upgrade_fixtures.rs` (`scope_key`, `gk_json` and `fixture_1_14` stay
there, the tests use them):

```rust
/// Temporary: writes tests/fixtures/1.14.0/ (see its README), then removed.
#[test]
#[ignore]
fn write_1_14_gk_local() {
    use crate::gk_local::{Scope, Store};
    use voipc_crypto::group_state::LocalGk;
    let src = PathBuf::from(std::env::var("VOIPC_LOCAL_DIR").expect("VOIPC_LOCAL_DIR"));
    let path = fixture_1_14("gk_local.bin");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&path);
    let store = Store::new(Some(path.clone()));
    let mut scopes = serde_json::Map::new();
    for f in ["text-local.postcard", "voice-local.postcard"] {
        let (scope, local): (Scope, LocalGk) =
            postcard::from_bytes(&std::fs::read(src.join(f)).unwrap()).unwrap();
        store.save(|| Some((scope.clone(), local.clone()))).unwrap();
        scopes.insert(scope_key(&scope), gk_json(&local));
    }
    assert_eq!(std::fs::read(&path).unwrap()[0], 2);
    let expected = serde_json::json!({
        "made_by": "voipc 1.14.0 (v1.14.0-rc.2 8bac2ab with the final fixes), client/src-tauri/src/upgrade_fixtures.rs write_1_14_gk_local",
        "version": 2,
        "scopes": scopes,
    });
    std::fs::write(
        fixture_1_14("expected.json"),
        serde_json::to_string_pretty(&expected).unwrap() + "\n",
    )
    .unwrap();
}
```
