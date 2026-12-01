# 1.14.0 account data (upgrade fixtures)

Written on 2026-11-30 by **1.14.0's own voipc-crypto**: the working tree at `8bac2ab` (tag
`v1.14.0-rc.2`) with the fixes merged after it, whose code 1.14.0 is (they change no on-disk
format). Never regenerated.

| File | Written by (1.14.0) | Checked in |
|---|---|---|
| `kat.json` | the test below, through the public API: an account's vault (password and recovery slots, identity, log key) signs in at protocol 26 with the group key on. `AccountSync` makes and keeps `item.kept` (the account's kept keys, Kyber1024 + X25519) and `item.seat_kem` (its seat keys, Kyber1024 + X25519, counter 1), a peer met is pinned (`item.pins` as an index, page `pins.0`) and its pin timed, its counter is raised by its vault seat's rotation, and a floor and names floor of `c:hall` are kept: pages `gkf.0` (floors) and `gkc.0` (counters and pin times) and their index `item.gk_floors` | `tests/upgrade.rs` `a_1_14_group_key_vault_items_open_at_their_layout`: every item opens at the `0x02` layout and its generation, the seat keys and kept keys read with the public keys recorded, the index reads; `a_1_14_account_reads_its_floors_counters_and_pin_times`: signed in again, the pages come in with no problem, the floor of `c:hall`, the peer's counter and its pin from its pin time on read as kept |

The password is `correct horse battery staple`, the recovery key `0x42` 32 times. The floor's
values are fixed (`floor_1_14` in `tests/upgrade.rs`); the keys are random, recorded by their public
halves.

The group key has no pins of its own: the pins stay in `item.pins` (1.11's index of pages), and the
group key keeps only when it first saw each (`pinned_since`, in the counter pages), which the second
test reads. A newer index is refused by `gk_floors.rs`'s `an_index_a_newer_build_wrote_is_left_alone`.

What this does not hold: the group key's derivations, labels and wire formats (`voipc-gk/v1/`).
Those are pinned by the known-answer vectors in `src/group_key/kat.rs`.

## How it was made

This test was appended to `tests/upgrade.rs`, run once with
`cargo test -p voipc-crypto --test upgrade -- --ignored --exact write_1_14_fixtures`, then removed:

```rust
/// Temporary: writes fixtures/1.14.0/ with 1.14's code through its public API.
#[test]
#[ignore]
fn write_1_14_fixtures() {
    use std::collections::BTreeMap;
    use voipc_crypto::account::SignedIn;
    use voipc_crypto::group_key::{SeatKeys, Seen, ITEM_SEAT_KEM};
    use voipc_crypto::group_state::GkPins;
    use voipc_crypto::log::KeptKeys;
    use voipc_crypto::sync::{AccountSync, GkIndex, LogMemory, ITEM_GK_FLOORS, ITEM_KEPT};
    use voipc_protocol::messages::{AccountReply, AccountRequest, ClientMessage};
    let dir = format!("{}/tests/fixtures/1.14.0", env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&dir).unwrap();

    let relay = [0x5a; 16];
    let me = [0x11; 16];
    let (name, password) = ("luki", "correct horse battery staple");
    let recovery = [0x42; 32];
    let vault = Vault::create(relay, name);
    let identity = voipc_crypto::generate_identity_key_pair();
    let logkey = LogKey::generate();
    let d = derive(password, &relay, name);
    let mut blobs: BTreeMap<String, VaultBlob> = [
        vault.pass_slot(&d.vault_key),
        vault.recovery_slot(&recovery),
        vault.seal_item(ITEM_IDENTITY, 1, &identity.serialize()),
        vault.seal_item(ITEM_LOGKEY, 1, &logkey.to_bytes()),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, b)| {
        (
            b.k.clone(),
            VaultBlob {
                version: i as i64 + 1,
                ..b
            },
        )
    })
    .collect();
    let signed = SignedIn {
        relay_id: relay,
        name: name.into(),
        vault: Vault::from_dek(relay, name, vault.dek()),
        identity,
        recovery: None,
        binding: None,
        keyed: false,
        login_key: None,
        blobs: blobs.values().cloned().collect(),
    };
    let (mut s, first) = AccountSync::start(&signed, me, LogMemory::default(), false);
    s.set_protocol(voipc_protocol::codec::PROTOCOL_VERSION);

    // Every write answered as a relay at this protocol would, until nothing more goes
    let mut version = 100;
    let mut pump = |s: &mut AccountSync, mut out: Vec<ClientMessage>| {
        while let Some(m) = out.pop() {
            let ClientMessage::Account(r) = m else { continue };
            let reply = match r {
                AccountRequest::VaultPut { k, v, .. } => {
                    version += 1;
                    blobs.insert(k.clone(), VaultBlob { k: k.clone(), v, version });
                    AccountReply::VaultStored { k, version }
                }
                AccountRequest::VaultPage { k } => {
                    let blob = blobs.get(&k).cloned();
                    AccountReply::VaultPageFound { k, blob }
                }
                AccountRequest::SeatKeysPublish { n, .. } => AccountReply::SeatKeysStored { n },
                AccountRequest::KeptKemPublish { .. } => AccountReply::KeptKemStored,
                AccountRequest::LogKeyPublish { .. } => AccountReply::LogKeyStored,
                _ => continue,
            };
            if let Some((more, _)) = s.on_reply(&reply) {
                out.extend(more);
            }
        }
    };
    pump(&mut s, first);
    let out = s.pins_first();
    pump(&mut s, out);
    // The group key on: the seat keys are made and kept, the pages read (none yet)
    let out = s.gk_on(true);
    pump(&mut s, out);
    // A peer met: pinned, and its pin timed in the counter pages
    let peer = [0x45; 16];
    let peer_ik = voipc_crypto::generate_identity_key_pair();
    let peer_key = peer_ik.public_key().serialize().to_vec();
    let secs = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let before = secs();
    let (_, out) = s.check_peer(&peer, "person5", &peer_key);
    let after = secs();
    pump(&mut s, out);
    let out = s.flush_pins();
    pump(&mut s, out);
    // Its counter, raised by its vault seat's rotation; a floor and names floor of `c:hall`
    GkPins::raise(&mut s, peer, Seen { n: 3, made: 1_764_000_200 }, true);
    let (floor, names) = floor_1_14();
    let out = s.gk_put_floors(vec![("c:hall".into(), floor, Some(names))]);
    pump(&mut s, out);
    let out = s.gk_flush();
    pump(&mut s, out);
    assert!(s.gk_saved(), "the pages are kept");
    assert!(s.pins_saved());

    let opened = Vault::from_dek(relay, name, vault.dek());
    let all: Vec<VaultBlob> = blobs.values().cloned().collect();
    let keys = SeatKeys::from_bytes(&opened.open_item(&all, ITEM_SEAT_KEM).unwrap().payload).unwrap();
    let kept = KeptKeys::from_bytes(&opened.open_item(&all, ITEM_KEPT).unwrap().payload).unwrap();
    let index = GkIndex::from_bytes(&opened.open_item(&all, ITEM_GK_FLOORS).unwrap().payload).unwrap();
    let raw: [u8; 32] = peer_ik.public_key().public_key_bytes().try_into().unwrap();
    let slack = voipc_crypto::group_key::CLOCK_SLACK;
    assert_eq!(
        GkPins::pin_then(&s, &peer, after + slack + 1),
        voipc_crypto::group_key::PinThen::Pin(raw)
    );
    let kat = serde_json::json!({
        "made_by": "voipc 1.14.0 (v1.14.0-rc.2 8bac2ab with the final fixes), crates/voipc-crypto/tests/upgrade.rs write_1_14_fixtures",
        "relay_id": hex(&relay),
        "me": hex(&me),
        "name": name,
        "password": password,
        "recovery": hex(&recovery),
        "blobs": blobs.values().map(|b| serde_json::json!({ "k": b.k, "v": hex(&b.v), "version": b.version })).collect::<Vec<_>>(),
        "identity_public": hex(&identity.public_key().serialize()),
        "logkey_public": hex(&logkey.public()),
        "seat": {
            "n": keys.n,
            "made": keys.made,
            "kem": hex(&keys.pair.public().kem_bytes()),
            "dh": hex(&keys.pair.public().dh_bytes()),
        },
        "kept_kem": hex(&kept.kem_public()),
        "index": serde_json::to_value(&index).unwrap(),
        "peer": { "account": hex(&peer), "name": "person5", "key": hex(&peer_key), "raw": hex(&raw), "pinned_after": before, "pinned_by": after },
        "counter": { "n": 3, "made": 1_764_000_200u64, "rotation": true },
        "vault_gens": s.memory().vault_gens,
    });
    std::fs::write(
        format!("{dir}/kat.json"),
        serde_json::to_string_pretty(&kat).unwrap() + "\n",
    )
    .unwrap();
}
```
