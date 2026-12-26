# Compatibility

From 1.0, VoIPC keeps the contracts below for every 1.x release. A change that breaks one
waits for 2.0. The one exception, by design, is the wire protocol: a 1.x release may bump it,
and its release notes say so in their first line. A relay admits only apps of its own
protocol; since 1.6 an app also talks to relays up to three protocols older (§1).

Each contract names the test that catches a break. A contract without a test is a promise
nobody checks, so a new one comes with its test.

## 1. Wire protocol (client ↔ relay)

**1.x keeps:**
- A relay admits a client exactly when their `PROTOCOL_VERSION` is equal (12 in 1.0, 13 in
  1.3, 14 in 1.4, 15 in 1.5, 16 in 1.7, 17 in 1.8, 18 in 1.9, 19 in 1.10, 21 in 1.11, 20 in its rc.1 only,
  23 in 1.12, 22 in its rc.1 only, 24 in 1.13, 26 in 1.14, 27 in 1.15, 28 in 1.16). 1.13 was never released (its changes
  ship in 1.14), and 25 was a step on 1.14's own branch, never released either; `compat.rs` still
  has its shapes. The app version is informational only.
- **Since 1.6, an app talks to relays from its own protocol down to `OLDEST_RELAY_PROTOCOL`**
  (`crates/voipc-protocol/src/compat.rs`; 12 in 1.6 to 1.16), never fewer than three protocols back.
  It asks with its own; a relay of an older protocol refuses with its own (below), and the app
  connects again speaking that one. It shows a banner there, and holds back what that relay's
  other apps could not read:

  | Relay | What a 1.16 app does not offer there |
  |---|---|
  | 1.15 (27) | cameras: that relay carries none, its channels read as allowing none (`ChannelInfo.cameras` false), and a camera message or the channel's camera switch is refused before it is sent. The share's same-clock marker: a share there says nothing of its clocks, so a viewer holds no picture to the share's sound, as before 1.16. AV1: a share there is never AV1, and a watch says nothing of the viewer's decoders. The relay's link counts to a sharer (`ShareLinkSummary`): a sharer there steps its quality by its viewers' loss reports alone, as before 1.16 |
  | 1.14 (26) | the relay's count of your voice's loss (`VoiceLossSummary`): your voice's burst protection (DRED) stays off there, because that relay serves the 1.14 browser page, which would lose its in-band FEC on DRED packets (below), and the connection bars show no "lost on the way to the server" figure |
  | 1.13 (24, never released) | the group key: text channels there use the live path and voice rooms the 3N join, as before 1.14; edges: viewers there are served by the relay itself. That relay sends the lobby whole, as it always did, and the app reads it so. Approving a new device from another (pairing): its vault-key wrap is hybrid since 1.14 and too large for an older relay, so the app says it needs a server on 1.14 and sends nothing (`PAIR_PQ_SINCE`); the recovery key and the password still work |
  | 1.12 (23) | dropping a device's old key when the device is remembered again: there it stays until the relay's 90-day sweep |
  | 1.12.0-rc.1 (22) | a restriction's parts: a voice-only mute during the new-member wait reads as a time-out there, until the wait ends |
  | 1.11 (21) | a sign-in bound to its connection (device key, provider, reset) and a password that never leaves the device: there they go as in 1.11; an admin step's refusal ends every step waiting, not only its own |
  | 1.11.0-rc.1 (20) | the *Share history* privilege: there the switch alone decides |
  | 1.10 (19) | the move from Discord and its archive |
  | 1.9 (18) | mute and timeouts, a wait for new members, hiding messages, removing a banned member's posts, summons, the moderation log, reports |
  | 1.8 (17) | channels made in the app, categories, a welcome channel, group colours and order, display names, profile pictures, a server's name and icon, invite links, `@everyone`, `@here` and `@&badge` |
  | 1.7 (16) | sign-in with a provider, linking one, and approving a new device from another |
  | 1.5, 1.6 (15) | users, groups, privileges and channel gates in the admin panel (and below); group badges are not shown |
  | 1.4 (14) | moving emotes between packs; its emote tokens use 1.4's 20 hex digits |
  | 1.3 (13) | emotes and stickers |
  | 1.0 (12) | files, emotes and stickers, edits, reactions, pins, forwards, a new recovery key |

  The browser always loads the page of the relay it connects to, so it always matches.
- **Voice between versions (1.15).** A 1.15 desktop or Android talker on a lossy path sends DRED (deep redundancy) in
  its voice packets, in the Opus padding, and its packets are 200 bytes instead of 120 while it does. It does so only
  on a 1.15 relay (protocol 27), the only one that asks for it (`VoiceLossSummary`), so only 1.15 listeners ever get
  such packets. The browser page unpads one before it reads the in-band FEC (rusty-opus reads FEC from single-frame
  packets only; the 1.14 page, served by 1.14 relays, would conceal every single loss in such a packet instead), and
  the desktop and Android apps also rebuild runs of lost frames from the DRED (tests:
  `crates/voipc-opus-wasm/tests/dred_packets.rs`; the bench's `dred_compat` shows a 1.14 app's libopus would play them
  too). The DRED format is versioned inside libopus (1.6.1 writes version 12): a sender on another libopus with
  another version is heard as before, without the rebuilt frames.
- **Pairing across versions (1.14).** A 1.14 device and a device from before 1.14 cannot pair, either way round: the
  newer one refuses the older one's key, or the two show different codes, and nothing is handed over. The person sees
  the usual wrong-code or someone-may-be-trying-codes ending, which says nothing about versions. Update both devices,
  or use the recovery key or the password.
- A refused client is told why:
  - a client at protocol 12 or later gets `ServerMessage::Refused { code, server_protocol,
    server_version, text }`, with `code` 1 (`REFUSED_VERSION`) for a protocol mismatch. The app
    shows "update to X" or "this server is older" from it, and the desktop updater looks for a
    matching version;
  - a client at protocol 11 or older (0.12 and before) gets the free-text `AuthError`
    containing "version mismatch", which those versions already show.
  - **One case the relay cannot reach:** a 1.0 desktop or Android app whose UDP is blocked, on
    a 1.3 relay with `tcp_fallback` off. Since 1.3 the relay answers HTTP/1.1 on its TLS port
    (for files), so the old app reads "the server refused the TCP fallback (HTTP/1.1 403
    Forbidden)" where it read "this server has no TCP fallback". It could not connect either
    way, and it gets the refusal above as soon as UDP gets through or the fallback is on.
- These bytes are frozen for good, so that any version can tell any other one to update:
  - the start of `Authenticate` (`username`, `protocol_version`);
  - `AuthError`;
  - `Refused`, its variant index and its `u16` code.
- **The media edge pool (relay ↔ edge, since 1.14) has a version of its own,** `POOL_VERSION` in
  `crates/voipc-protocol/src/pool.rs` (1 in 1.14). A relay links only edges of its own pool version,
  whatever their releases; a client protocol bump leaves it alone, and any change to the pool's
  messages or its ticket bumps it. An edge of another pool version is refused and told which version
  the relay speaks, and its viewers are served by the relay until it is updated: update the relay
  first, then its edges ([OPERATING.md](OPERATING.md) §10b). Frozen for good, so either side can say
  "wrong version": `EdgeMsg::Hello` is variant 0 and `CoreMsg::Refused` variant 1, each with
  `pool_version` as its first field.

**May change:** any other layout, but only together with a protocol bump, and only in a minor or
major release, never in a patch. A bump adds the older shape of every message it changes to
`compat.rs`, so the apps keep talking to the relays it leaves behind. The release notes name the oldest relay and app that speak
it. A patch release never bumps the protocol, because auto-updates would otherwise lock users
out of servers that have not upgraded yet.

**Break detection:** `crates/voipc-protocol/tests/golden.rs`.
- It compares the traced format of every message and every type inside one against
  `golden/v<N>.json`, and the frozen messages and the media packet headers against bytes
  written out in the test.
- Any change with the same `PROTOCOL_VERSION` fails it.
- The same for the pool: `pool_format_matches_pool_version` compares it against
  `golden/pool-v<N>.json`, and `what_says_wrong_pool_version_never_changes` holds the frozen bytes.
- `compat.rs`'s tests fail when a message's layout at an older protocol differs from today's
  and `RESHAPED` does not name it, and when an old shape there differs from its golden file.
- The `old-relays` job (`test.yml`, on every pull request and before a release) runs the released
  1.0, 1.3, 1.4, 1.6, 1.7.0-rc.1, 1.11.0-rc.1 (protocol 20), 1.11.0, 1.12.0, 1.14.0 and 1.15.0-rc.1
  (protocol 27) relays and speaks to each in its own protocol (`voice_load`). A
  release joins the list once it is tagged. 1.8 to 1.10 were never tagged, so protocols 17 to 19
  have no relay there, and neither has 25.
- **Since 1.12 an app's sign-in is bound to its TLS session** (`voipc_crypto::bind`): the relay must
  end TLS itself. A proxy that passes TLS through is fine; one that ends it in front of the TCP
  fallback makes every app sign-in over that fallback fail (a guest connects as before).

## 2. Game SDK (`docs/SDK.md`)

**1.x keeps:**
- `hello.sdk = 1`, with every 1.0 message type and field, their meanings and their defaults;
- every error `code` in SDK.md's table. Mods match on `code`; `reason` is English and may change;
- `POST /game/v1/routes`: the request and response shape, the 404 while `game_token` is unset,
  and the loopback-only socket.

**May change:**
- new optional fields;
- new message types from the app to the mod: mods ignore a `type` they do not know;
- new message types from the mod to the app: an older app answers them with `unknown_type`,
  which is not counted toward closing the socket;
- tighter checks on which origins may connect, as a security fix.
- A breaking change is `sdk: 2`. The app keeps answering `sdk: 1` mods for all of 1.x.

**Break detection:** `crates/voipc-game/src/lib.rs` and its tests (the pure SDK parsing), the
`game` fuzz target, and `sdk/test-mod.mjs` against a running app.

## 3. Server configuration

`server.toml`, `channels.json`, `server_settings.json`, `bans.json`, the command line and
the environment (`VOIPC_ADMIN_TOKEN`, `VOIPC_ACCOUNTS_KEY`, `RUST_LOG`).

**1.x keeps:** every 1.0 key, flag, subcommand and environment variable, with its meaning and
its default. Relative paths resolve from the working directory, as before.

**May change:**
- new optional keys, with defaults that keep the old behaviour;
- a deprecation, with a warning at start; removing or renaming waits for 2.0;
- stricter validation only where the old value was unsafe, with a clear refusal to start.

**What changed from 0.12 to 1.0** (the last breaks before the contract):
- **Admin and game tokens:** 1.0 refuses to start with an admin or game token shorter than 16
  characters. The sample `admin_token = "change-me"` from 0.12's README is one of those.
- **Unknown keys:** the top level of `server.toml` is strict. An unknown key stops the start
  with an error naming the key, where 0.12 ignored it; `[accounts]` was strict already.
  `web_port`, gone since 0.5, is still accepted.

**What changed in 1.3:** `[files]` is a new section whose default is *on*: the relay keeps encrypted file blobs in `files/` under its working
directory, and offers TLS ALPN `http/1.1` without `tcp_fallback` too. It is the one new key so
far that does not keep the old behaviour by default: `[files] enabled = false` does. A relay
that cannot make the directory starts without files instead of refusing to start.

**What changed in 1.4:** `[emotes]` is a new section, on by default: an empty list until an
admin adds emotes, kept in `emotes/` under the working directory. `[emotes] enabled = false`
keeps the old behaviour. Its `dir` must not be `[files] dir`, nor inside or around it.
`[files]` has two new keys, `animation_side` and `animation_mb`, with defaults.

**What changed in 1.5:** no new keys. The relay's `emotes/manifest.json` keeps each emote's
shape (`w`, `h`); a 1.4 manifest reads as it was, with no shape.

**What changed in 1.6:** `[update]` is a new section, off by default: the relay updating
itself ([OPERATING.md](OPERATING.md) §14). With it on, the relay refuses to start where it
cannot replace its own binary.

**What changed in 1.7:** no new keys. The database gains channel gates (`0005_gates.sql`).

**What changed in 1.8:** `public_url` (empty: no sign-in with a provider) and `signups_per_hour` (60) in
`[accounts]`. An older relay refuses both.

**What changed in 1.9:** `server_name` and `server_description` in `server_settings.json`, which an
older relay ignores. The database gains the channels made in the app (`0006_community.sql`) and
groups that stand in no section of their own (`0007_group_sections.sql`).

**What changed in 1.10:** `modlog_days` in `[accounts]` (180), and `new_member_wait_mins` in
`server_settings.json` (0, off). A `modlog_days` of 0 stops the start: it would throw the log
away at once. An older relay refuses the first and ignores the second.

**What changed with the move from Discord (protocol 20):** `archive_days` (0, kept until someone
removes it) and `unclaimed_days` (90, 0 is never) in `[accounts]`. An older relay refuses both.
`AdminBans` and `AdminListBans` stay in the enums for relays before protocol 20: an app at 20 sends
`AdminBansPage` to a relay at 20 and `AdminListBans` below it.

**What changed in 1.14:** `live_lobby` (2000) and `group_key` (true) at the top; a new `[media]`
section (`share_viewers` 100, `video_egress_mbit` 1000, `voice_room` 250); `db_connections` (32) and
`password_sign_ins_per_15min` (1000) in `[accounts]`; a new `[pool]` section (`edges` empty, so no
edges and their path not served; `local_first` 8), and a new file `edge.toml` for the new
`voipc-server -c edge.toml edge` role (its keys are in [OPERATING.md](OPERATING.md) §10b). With
edges, `[media] share_viewers` caps the viewers the relay serves itself, and its edges carry the
rest; without, it means what it did. An older relay refuses each of them. A new command, `db
new-incarnation`, belongs to every restore of the database ([OPERATING.md](OPERATING.md) §7).
- **`group_key` is the second key whose default changes behaviour**, as `[files]` was in 1.3: on,
  every text channel and voice room uses the group epoch key ([GROUP-KEY.md](GROUP-KEY.md)), and the
  relay refuses the old key paths there. `group_key = false` keeps the paths of 1.12, and still
  serves, read-only, what was kept under the group key. It is read at start. Turning it on again
  after a run with it off starts every channel's keys anew, a full re-seat of every group, so it is
  a way back from a fault, not a setting to flip often.
- **The switch gap.** On a relay with accounts, an account is seated for a channel's kept history
  from the first time one of its devices signs in with a 1.14 app, which publishes its seat keys.
  Kept channel posts written under the group key before then are not readable to it. What was kept
  before the update stays readable as before, and reaches newcomers through members who share
  history.
- **One channel message holds at most 16 KiB** on every path, the key on or off, voice rooms too: a
  1.12 relay let a voice room's chat run to its 60 KiB frame. Direct messages keep that.

**What changed in 1.17:** `cameras_per_channel` (16) and `cameras_watched` (9) in `[media]`. The relay
carries cameras on protocol 28, which 1.16 already spoke (a 1.16 relay refuses a camera start in
words), so 1.16 and 1.17 apps and relays mix. An older relay refuses each of the new keys.

**An older relay on a newer config:** it refuses the unknown key, never ignores it, so a relay
cannot silently run without a setting it was given. The JSON files stay lenient: a rewrite of
`channels.json` keeps keys it does not know.

**Break detection:** `crates/voipc-server/src/upgrade_fixtures.rs`. Every preset's
`channels.json` and `server_settings.json` written by 0.12.0, and 0.12.0's documented
`server.toml`, must still load, and the channel passwords 0.12.0 hashed must still open.

## 4. Persisted data

Covered: the desktop chat history, vault items, TOFU pins, `settings.json`, the browser's
storage, the accounts database, the kept-message log and its crypto labels.

**1.x keeps:**
- Every 1.x opens everything any earlier 1.x, and 0.12, wrote.
- An upgrade moves data forward and never loses any. The desktop history keeps a one-time
  copy of the older file, named after its format, the first time a newer version opens it:
  `chat_history.bin.v4` when 1.0 opens a 0.12 file, `chat_history.bin.v5` when 1.3.1 opens a
  1.0 one (1.1 and 1.2 wrote the same format as 1.0, and were never released on their own),
  `chat_history.bin.v6` when 1.11 opens one from before it, `chat_history.bin.v7` when 1.12 does
  (format 8 files an account's own history under keys of its own, which an older build would
  take for keys from before 0.9).
  Clearing or deleting the history in the app removes these copies too.
- Shipped database migrations are append-only and never edited.
- The crypto labels are frozen: `voipc-vault-item/v1|`, `voipc-log/v1|`, `voipc-wrap/v1|`,
  `voipc-channel/v1|`, from protocol 21 `voipc-log/v2|`, `voipc-wrap/v2|`, `voipc-chain/v1/`,
  `voipc-seat/v1|`, `voipc-list/v1|`, `voipc-seal/v1|`, `voipc-vlink/v1|`, and from protocol 26
  every `voipc-gk/v1/` context of the group key ([GROUP-KEY.md](GROUP-KEY.md) §11, its known-answer
  vectors in `group_key/kat.rs`), the HKDF infos and the AADs. A new scheme gets a new label beside
  the old one, and the old one stays readable. The 0010 tables of kept history stay readable under
  the group key until `kept_window` or `retention_days` sweeps them.

**An older build on newer data** refuses it and never writes over it:

| Data | Newer than this build |
|---|---|
| desktop chat history | "written by a newer VoIPC"; the file is not touched, and "create" refuses to replace it |
| `settings.json` | read, never saved over (`format` above this build's) |
| TOFU pins | an unreadable file is kept, and self-signed servers are refused until it is reset. An empty fingerprint (1.18) stands for a public certificate; an older app reads it as one that changed |
| vault items | read-only for the session, with a warning (item `0x02` + `gen`) |
| browser IndexedDB | refused by its version check |
| `gk_local.bin` (1.14) | read as empty, and never written over |
| accounts database | sqlx refuses a database with migrations it does not know |

A downgrade is not supported, but it is safe: nothing is destroyed.

**`item.pins` at format 2** is an index of pages (`pins.N`, protocol 21), and the only item sealed at it: a build from before
leaves it alone with "newer", and every other item stays at format 1, so such a build still reads those. The old single item
reads at every version and folds into pages at its first connect to a relay at 21. A relay at 20 or older keeps the single item,
and an index there says pins are out of reach, since that relay has no frame for a page.

**A new vault item** needs no protocol and no new `ITEM_FORMAT`: `VaultPut` takes any name on every relay down to 12,
and an older app leaves an item it does not know alone. So what an account newly keeps goes in an item of its own
(`item.blocks` since 1.10). `item.prefs` is positional: a field added to it would make every saved copy unreadable.

**The group key's data (1.14).**
- The vault item `item.seat_kem`: the account's seat keys (a Kyber1024 and an X25519 pair, the self key, when they were
  made and their counter), about 4.9 KB, 9.7 KB while a rotation keeps the old ones. Every device of the account reads it;
  an older app leaves it alone.
- The browser's IndexedDB database `voipc-gk-mirror` (version 1, store `mirrors`): per relay id and account name, the
  seat-key counters a signed-in account's pages checked or raised (up to about 32,000 accounts), as postcard bytes with
  their own format version (1), relay id and account id, sealed with AES-GCM under the wrapping key in `voipc-accounts`
  (which stays at version 1), with the row's id as additional data. A newer database version is not opened (the
  counters then last the page), and a row in a newer format is neither read nor written over. Lost, the page has only
  the vault's pages.
- The vault item `item.kept`: the account's kept keys (32 random bytes and a Kyber1024 pair, which never change), about
  4.8 KB, made at the account's first sign-in with 1.14. Kept chain starts under the group key and sharers' rows to this
  account open with them. An older app leaves it alone.
- The vault item `item.gk_floors`, the index of the floor pages: `gkf.0` to `gkf.15` (each stored channel's rollback floor
  and names floor) and `gkc.0` to `gkc.31` (the highest seat-key counter seen per account, and when each pin was first
  seen), up to 48 KiB a page, in a namespace of their own on the relay (`voipc.gkfloors`), read one at a time after sign-in
  like the pins' pages.
- `gk_local.bin` in the data directory of the desktop and phone apps (0600): each relay's floors, a desktop keyholder's own
  pair and the seats it sealed that no header named yet, with the head each stands on, per channel it holds keys in each
  account's highest desktop counter, beside each floor up to 8 keyholder headers before it, a guest's highest
  counters, and for a signed-in account the seat-key counters that device checked or raised (up to about 32,000
  accounts), the id of the group each text channel was last followed under, and nothing else. It is not encrypted at
  rest. Version 2 (1.14) reads a version 1 file; a file in an older 1.14 development format is set aside and started
  anew.
  Lost, a device falls back to the vault floor or to the rule for no floor.
- The accounts database: migration `0013_group_keys.sql` adds the `voipc_gk_*` tables, `voipc_log_kems` (each account's
  kept Kyber1024 key) and the column `voipc_pending.gk_rows`. Migration `0014_group_keys_restart.sql` (after rc.1)
  adds `voipc_gk_eager` (each eager seat asked, kept until it is seated or dropped), `voipc_gk_exit_asks` (each exit
  of an account's seats asked ahead of its group: a log leave, a gate, a new password, a kick or leave of the channel;
  kept until the exit is written) and the columns `voipc_gk_holders.forced` (a keyholder entry whose removal is
  proposed outright), `voipc_gk_groups.eager_after` (how far a new start's eager seats were asked) and
  `voipc_gk_groups.moved_back` (the generation a channel's group id came back onto: a new one is due while the head is
  of it). The relay keeps `gk_incarnation`
  and `gk_switch` in `voipc_meta`, written at its first start with the key on and by `db new-incarnation`.
  Only stored channels are there; anonymous rooms, channels that hide their members, voice rooms and relays without
  accounts keep it all in memory.

**Going back from 1.3 to 1.0.** A 1.3 app does not connect to a 1.0 relay, and the desktop
updater only ever moves forward, so a user whose server stays on 1.0 had to go back by hand.
Since 1.6 the app talks to a 1.0 relay itself (§1); the way back, for 1.3 to 1.5:
1. Close VoIPC and install 1.0.0 from its release page
   (<https://github.com/luki4fun/voipc/releases/tag/v1.0.0>).
2. In VoIPC's folder (`~/.config/VoIPC` on Linux, `%APPDATA%\VoIPC` on Windows, or wherever
   you put the history), rename `chat_history.bin` to keep it for later (for example
   `chat_history.bin.v6`), then rename `chat_history.bin.v5` to `chat_history.bin`. 1.0 opens
   that copy with the password it had when you updated; left alone, it reads the 1.3 file as "written by a newer
   VoIPC" and does not touch it.
3. Delete the `files` folder in VoIPC's folder (it is there wherever the history is): the
   copies of files you sent or loaded, sealed under keys that only the 1.3 history holds. 1.0
   neither uses nor removes it.

What 1.0 does not have: every message since the update (it stays in the file you renamed in
step 2) and the copies of files. `settings.json` loads as it is; 1.0 drops the file
cache's size from it on its next save. Vault items, the pinned certificates and the browser's
storage are as 1.0 wrote them, so they need nothing.

On Android, the system refuses to install 1.0.0 over 1.3.1 (a lower version code). Going back
means uninstalling, which deletes the app's history on the phone. The browser needs nothing: it
loads the page its relay serves. The relay's side is in [OPERATING.md](OPERATING.md) §8.

**Break detection:**
- the fixtures each version's own code wrote, one directory per released version, never
  regenerated (each README says how):
  - `crates/voipc-crypto/tests/fixtures/0.12.0/`: vault, log key, kept entry, safety number, log
    memory;
  - `crates/voipc-crypto/tests/fixtures/1.11.0/`: a vault at the `0x02` item layout, its pins as
    an index of pages, prefs and blocks, read back by a new sign-in; log memory with `named`;
  - `crates/voipc-crypto/tests/fixtures/1.14.0/`: the group key's vault items `item.seat_kem`,
    `item.kept`, `item.gk_floors` and its pages `gkf.0` and `gkc.0`, opened at their layout, and the
    floors, counters and pin times an account reads from them;
  - `client/src-tauri/tests/fixtures/0.12.0/`: chat history, settings, pins;
  - `client/src-tauri/tests/fixtures/1.1.0/`: chat history (archive v5, the format 1.0 and 1.1
    write);
  - `client/src-tauri/tests/fixtures/1.6.0/`: chat history (archive v6, the format 1.3.1 to 1.10
    write), written by 1.6.0's archive code;
  - `client/src-tauri/tests/fixtures/1.11.0/`: chat history (archive v7, every `extra` field,
    also read by the front end's `archive-fixtures.test.ts`) and settings with every key;
  - `client/src-tauri/tests/fixtures/1.14.0/`: `gk_local.bin` at format 2 (a text channel's
    keyholder and a voice room's guest), every field read back and the file not set aside;
  - `crates/voipc-server/tests/fixtures/0.12.0/`: the accounts database, which is opened,
    migrated and signed into, and the kept DM read;
  - `crates/voipc-server/tests/fixtures/1.11.0/`: the accounts database at migration 0010, rows
    in every table 0006 to 0010 made (an import, placeholders, the archive, moderation, a kept
    channel post on a chain), opened, counted, signed into, the kept DM and post read;
  - `crates/voipc-server/tests/fixtures/1.14.0/`: the accounts database at migration 0014, rows
    in every table 0013 and 0014 made (a kept text channel under the group key with two posts on gk
    chains, a commit and an exit ask a stop left), opened, counted, signed into, and its seat keys,
    kept keys, posts, seals, self-rows and a past epoch served;
  - `client/src/lib/__fixtures__/0.12.0/`: browser settings, checked by `test-ui.mjs`
    section 18;
- `crates/voipc-relay-accounts/tests/migrations.rs`: a shipped migration's hash may not change;
- a "newer than me" test per format.

Each release adds its own fixture directories (a release-checklist step). 1.14's are
`crates/voipc-server/tests/fixtures/1.14.0/` (the accounts database at migration 0014, rows in every
table 0013 and 0014 made, a kept text channel under the group key with two posts on gk chains, a
commit and an exit ask a stop left; opened, counted, signed into, and its seat keys, kept keys,
posts, seals, self-rows and a past epoch served, in `session_tests.rs`
`upgrade_1_14::a_1_14_accounts_database_opens_signs_in_and_serves_what_the_group_key_keeps`),
`client/src-tauri/tests/fixtures/1.14.0/` (`gk_local.bin` at format 2, a text channel's keyholder
and a voice room's guest, every field read back and not set aside, in `upgrade_fixtures.rs`
`a_1_14_gk_local_file_reads_every_field_and_is_not_set_aside`, and with a newer format byte read as
empty and never written over, in `a_newer_gk_local_file_is_read_as_empty_and_never_written_over`)
and `crates/voipc-crypto/tests/fixtures/1.14.0/` (the group key's vault items `item.seat_kem`,
`item.kept`, `item.gk_floors` and its pages `gkf.0` and `gkc.0`, in `tests/upgrade.rs`
`a_1_14_group_key_vault_items_open_at_their_layout` and
`a_1_14_account_reads_its_floors_counters_and_pin_times`).

## 5. Security claims

**1.x keeps:** the claims in README → Security, `docs/ACCOUNTS.md` and `docs/THREAT-MODEL.md`.

**May change:** a claim may get stronger. Weakening one needs a published GitHub security
advisory and a "Security" entry in the CHANGELOG. It never happens silently.

**1.14 weakens several, for the group key** ([GROUP-KEY.md](GROUP-KEY.md) §6, the claims marked (W)):
a stolen device reads recorded live text back to the last seat-key rotation (30 days at most), not
the last hour; a held key lasts until the next epoch, up to 70 minutes under a hostile relay, in a
channel of any size; writers no longer name each new reader themselves, the signed headers name them
to writers in gated channels only; an account that only goes offline stays seated until it leaves,
rotates or expires after 90 days unused (at most 210 days after its last sign-in); keyholders are a
new party, and whoever holds an account's identity key can, with the relay, add one of its own that
members take unwarned; and newcomers read up to 5 minutes back under an honest relay, up to twice
that while people keep joining, 70 under a hostile one. Whoever once held an account's vault key
reads its later seat keys wherever it gets the relay's copy of the vault, after a password change
too. They are in the CHANGELOG's Security entry for
1.14, for one advisory. `group_key = false` keeps the claims as they were.

**Break detection:**
- every row of `docs/THREAT-MODEL.md` names the code and tests that hold it;
- before each release, every row whose files changed since the last tag is read again:
  `git diff --stat <last-tag> -- <files>`.

## 6. Release files

**1.x keeps:**
- **Assets:** the release asset names (`voipc-server-linux-x86_64`, `VoIPC_<v>_amd64.AppImage`,
  `VoIPC_<v>_amd64.deb`, `VoIPC_<v>_x64-setup.exe`, `VoIPC-android-<v>.apk`,
  `VoIPC-web-<v>.tar.gz`), the updater's `latest.json`, `VoIPC_<v>_amd64.AppImage.sig` and
  `VoIPC_<v>_x64-setup.exe.sig`, plus `SHA256SUMS` and a build attestation for every file.
  `latest.json` is the name every 1.x client's stable feed URL ends in.
- **Since 1.6:** `voipc-server-linux-x86_64.sig`, the relay's signature for its self-update.
  `latest.json` carries `oldest_protocol` (the oldest relay protocol that release's apps talk
  to) and the platform `linux-x86_64-server` (what a self-updating relay takes).
- **Container:** the image `ghcr.io/luki4fun/voipc-server` with `:<version>`; a final release
  also moves `:<major>.<minor>`, `:<major>` and `:latest`. A minor may change the protocol, so
  `:<major>` and `:latest` follow protocol changes; `:<major>.<minor>` is the tag that stays on
  one ([OPERATING.md](OPERATING.md) §10).
- **Updater feeds:** stable is `releases/latest/download/latest.json`; release candidates read
  `releases/download/updater-rc/latest.json`.
- **Release candidates:** `v<x.y.z>-rc.<n>` releases are pre-releases. They never become
  "latest", and they ship no `.deb`, because dpkg would sort the final release below them.
