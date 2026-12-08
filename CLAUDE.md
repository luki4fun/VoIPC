# VoIPC: how code is organised here

These rules apply to every change. A human or an agent should be able to answer "where does this
code go?" from this file alone.

## Design rules

1. **One responsibility per module.** A module has one reason to change. Its `//!` doc (or the
   header comment of a TS/Svelte file) names that responsibility in one sentence. If the sentence
   needs "and", the module wants splitting.
2. **Check fit before you add.** Before adding code to a file, read its `//!` line. If the new code
   does not fit that sentence, put it in the module that owns the job, or create that module. Being
   the file that is already open is not a reason.
3. **Thin dispatchers.** A `match` or `switch` over messages, commands or events only routes to
   handlers. Logic lives in the handler, in the module that owns the domain. Arms that only pass
   a message through belong in one table, not in one arm each.
4. **Thin adapters.** Tauri commands, the web `commands.ts`, the SDK socket and Svelte components
   translate and delegate. Business rules live in domain modules, and the same rule never exists
   twice. A domain module may own its Tauri commands, as `account.rs`, `files.rs` and
   `emotes.rs` do.
5. **Dependencies point one way:** protocol <- engine crates <- domain modules <- adapters and UI.
   Domain code never imports an adapter. Where a crate boundary exists, the compiler enforces this
   direction. Do not work around it with a callback that smuggles the adapter back in.
6. **One owner per piece of shared state.** Mutable state shared between tasks has one owner module
   that exposes named methods. Other modules call those methods. They do not reach into the fields.
7. **Context objects, not long parameter lists.** When a function needs many per-connection
   handles, pass a context struct. See `GkLink::of` in `client/src-tauri/src/gk_net.rs`.
8. **Same names on both clients.** The Tauri backend (`client/src-tauri/src`) and the web backend
   (`client/src/web/backend`) use the same domain names, so a feature lives in the same place on
   both sides.
9. **Tests sit beside the unit they test.** Use a sibling `tests.rs` (or `*_tests.rs`) per module.
   Do not add to a catch-all test file.
10. **Size is a smell, not a rule.** There is no line limit. A long file or function means asking
    "how many jobs does this do?" and splitting by responsibility, not cutting to a number.

## Refactor rules

- A move changes no behaviour. Move code with a script or a cut, not by retyping it. Then fix
  imports and visibility.
- Merge duplicates only when they are identical. When they differ, keep the difference explicit.
- A bug found while moving code gets its own change. Never hide a fix inside a move.

## Module map

Every crate and module states its responsibility in its own `//!` doc. This table is the overview.
Update it in the same change that adds, splits or moves a module.

| Where | Responsibility |
|---|---|
| `crates/voipc-protocol` | Wire format: message types, codec, framing constants, and a share's frames put back together in frame order (`video::FrameAssembler`, which the native and the wasm viewer both run). Depends on nothing in this repo. |
| `crates/voipc-crypto` | Cryptography: the Signal Protocol, media encryption, group keys, account crypto. |
| `l4f-audio` (own repo) | Voice engine: capture, Opus encode and decode, jitter buffer, playout, mixing, spatial audio. |
| `crates/voipc-game` | Game SDK contract: parses what a game mod or a MumbleLink block sends, and turns it into spatial placements. |
| `l4f-video` (own repo) | Video encode and decode for screen share. |
| `crates/voipc-share` | The screen share's frame path without Tauri, sockets or OS capture: `slot` (capture to encode hand-over, `FrameSource`), `pacing` (the encode loop on a `FrameSource`, `encode_at`), `keys` (the keyframe policy, `Keys`: the 30 s periodic net, the watch start's grace, a still screen's top-ups and heartbeat), `ladder` (levels per `Content`, text or video, `next_level`, the climb's wait, the bottom rung's yield to voice, the loss clock `epoch_ms`), `sender` (`FrameProcessor`: convert, encode, fragment, seal, hand to a `VideoSink`, owe a keyframe; it follows the source's size), `size` (the picture size a share sends: the source's shape within its tier's pixels, never scaled up, `send_size`), `viewer` (`Assembly`, `FrameBudget`, `Decode`: the picture to show), `stats` (`GoingOut`: the level, size and frame rate the sharer's last frame went out at, for its stats), `codec` (the codec, and `ShareEncoder`: what the frame path asks of an encoder, l4f-video's or a test's stand-in). The desktop app's `screenshare/` (capture, preview, share sound; `downmix`, how a multichannel capture becomes its stereo or mono sound; on Windows `windows_loopback`, the process loopback that leaves VoIPC's own playback out) and `network/receive.rs` run it; `examples/video_bench` is the offline picture bench on the same code. |
| `l4f-media` (own repo) | Sanitizes pictures from other people into fresh PNGs, under fixed budgets. |
| `crates/voipc-import` | Reads a Discord server for the importer. It has no Tauri, no HTTP client and no disk access. |
| `crates/voipc-relay-control` | A connection's control messages on their way to its writer task (`ControlTx`, `send_msg`). The relay's engine crates send through it. |
| `crates/voipc-relay-files` | The relay's file store engine: chunks one member puts and the other party fetches, within budgets. No sockets, no sessions; `voipc-server/src/files/` is its HTTP and session glue. |
| `crates/voipc-relay-rate` | The relay's budgets: token buckets, and the address key a budget is kept under (an IPv6 /64 counts as one address). |
| `crates/voipc-relay-accounts` | The relay's accounts database: `Relay` over l4f-accounts (store, vault, slots), opening and migrating it (its `migrations/` and the test that no shipped one changes), the privileges it keeps (`scopes`), and the tables of each area (`log`, `placeholder`, `archive` with its parts `filing`, `reading`, `search`, `wishes`, `worker`, `modlog`, `layout`, `bans`, `gates`, `provider`, …). It answers with protocol replies but never sees a session; the relay names it `db`. Features: `clap` (`AccountsMode` as a CLI value), `test-support`. |
| `crates/voipc-relay-gk` | The relay's group key engine: every live group run by one actor, its tables (`tables`), and the group key's client messages (`session`). What it needs to know of a session and its account it asks the relay through `Sessions`. Its `test-support` feature carries the hooks the relay's tests drive it with. |
| `crates/voipc-server` | The relay: sessions, state, accounts, files, edge pool. `gk.rs` is the engine under the relay's old name, plus `Sessions` for `ServerState`; the tables' tests against the relay's database are `accounts/gk_tables_tests.rs`. `video_link.rs` is one viewer's video link as the relay sees it (frames in flight, its send window, behind, its keyframe gap), shared by its connection's media pumps (`web/pumps.rs`) and its session; `video_admission.rs` is what those pumps let into one viewer's stream queue (a whole frame now, waiting whole for its window, or dropped until the next keyframe, and why); `video_drops.rs` counts the video the relay drops by why and by share, for the minute's report and a share's end; `web/page.rs` is a browser's page connection (the bundle, `/wt.json`, `/f/`, its 30 s life) and `web/linger.rs` its close, read until the browser closes too so a response's tail is not lost to a reset; `media/budget.rs` is what a sharer may fan out (share video per fragment, a refused frame dropped whole, share sound on a budget of its own). |
| `voipc-server/src/session.rs` + `session/` | One connection's life (admit, loop, clean up). `session/dispatch.rs` routes each `ClientMessage` to its domain module (`membership`, `e2e`, `relay`, `share`, `camera`, `admin`, …), whose `on_<message>` handler holds the rules. Its tests: `session/tests.rs` holds the test client and the fixtures every topic shares; each topic is a module in `session/tests/`, named for the handler module it tests where there is one (`tests/e2e.rs` for `session/e2e.rs`). The importer's are under `tests/providers/import/`, one per topic. A new test goes in its topic's module. |
| `voipc-server/src/state.rs` + `state/` | `ServerState` core. Each child owns one area of it (`voice`, `text`, `channels`, `share`, `permissions`, …) through its own `impl ServerState` block. |
| `voipc-server/src/accounts.rs` + `accounts/` | Accounts on l4f-accounts. `accounts.rs` holds only the reply helpers. `db` is the database, the `voipc-relay-accounts` crate (`use voipc_relay_accounts as db`): `relay` (store, vault, slots), `bootstrap` (open and migrate), `scopes`, the areas that are only tables (`bans`, `restrict`, `gates`, `links`, `layout`), the kept log (`log`), the accounts the move from Discord made (`placeholder`), the connect-time cache (`at_connect`), and the tables half of areas that also answer (`modlog`, `profile`, `archive`, `import`, `provider` with `provider/pairing`; `left_out` is the handler of leaving someone out of the move). Every `impl Relay` block lives in `db/`, and `db/` reaches nothing else of the relay: the `[accounts]` config (`db/config`), the ban and restriction models (`Ban`, `Key`, `Held`) live there and the relay re-exports them; a table moves there when its area splits. `examples/kept_load.rs` loads `db/log.rs` by `#[path]`, so its items reach out with `pub(crate)`, never a deeper `super`. Each other child owns one area: `sign_in`, `secrets`, `revalidate`, `moderators`, `log_membership`, `seats`, plus the older ones (`log`, `archive`, `provider`, `placeholder`, …). `admin` routes the app's admin steps (`AdminOp`) to their areas, each step's rules an `on_<op>` there: `admin/users`, `groups`, `invites`, `profile` (how people and the server are shown), `layout` (channels, categories, their order, the welcome channel, gates), `moderation`, `moving` (the move from Discord, power that waits, the archive's rows); `admin.rs` keeps who asks (`Cx`), the step checks that take it (`need!`, `step_up!`, `frame!`) and what several areas share. `log` is the kept log (entries, epoch keys, who may read and write); its parts are `log/chains` (protocol 21 chains and buckets) and `log/sweep` (the hourly sweep). `provider` is sign-in with a provider: the flow table, and its parts `page` (the web page), `back` (back from the browser), `pairing` (the vault key from another device) and `linked` (an account's providers). `placeholder` is the accounts the move from Discord made (its store, claims, power that waits); its parts `frames` (what a run's frames make), `left_out`, `dashboard`. `archive` is what came from Discord: its rules and shared vocabulary, and its parts `filing`, `reading`, `search`, `wishes` (someone's own rows), `worker` (batches and tidy). |
| `voipc-server/src/accounts/requests.rs` + `requests/` | The account request budget and router. Handlers are grouped by area (`devices`, `credentials`, `kept_log`, …). |
| `voipc-server/src/{cli,admission,tls,startup,listen,shutdown,tickers}.rs` | Command line, pre-sign-in connection limits, TLS material, the start (config, files, admin token, accounts, the state and its rows), the listeners (each TCP connection admitted and routed by ALPN, the QUIC endpoint), the stop (signal, clients told, queued work written, restart into an update), the relay's clocks (the tasks that tick while it runs). `main.rs` runs the phases in order. |
| `crates/voipc-web` | wasm build of the protocol codec and crypto for the browser client. |
| `crates/voipc-opus-wasm`, `crates/voipc-media-wasm` | wasm builds of the Opus decoder and the picture sanitizer. |
| `client/src-tauri/src` | Native app backend: connection, E2E messaging, voice and share glue, Tauri commands. |
| `src-tauri/src/network.rs` + `network/` | One connection's control stream. Its tasks and handlers share a `ConnCtx` (rule 7). `handle_server_message` runs `passthrough` first (the messages the UI takes as they are, one table), then routes the rest to `on_<message>` handlers by domain: `network/roster.rs`, `messaging.rs`, `e2e.rs`, `share.rs`, `moderation.rs`, the same parts the browser has. A new message's handler goes in its domain's module. The connection itself: `network/control.rs` (the stream in and out, `ConnCtx`), `connect.rs` (opening one, in named phases: `sign_in_any`, `tell_relay_terms`, `who_we_are`, the tasks, `tell_our_state`), `lifecycle.rs` (teardown, quit), `kept.rs` (what a connection keeps for the next, as the browser's `kept.ts`), `compat.rs` (older relays, guest sign-in, refusals), `live.rs` (the live path's task); tests in `network/tests.rs`. Voice and media: `seat.rs` (claiming and leaving voice), `capture.rs` (the microphone), `mixer.rs` (playback mix, quality figures), `send.rs` / `receive.rs` (media out and in). `network.rs` keeps the dispatch and what its handlers share (`emit_server`, `init_signal`). Screen share commands: watching in `network/share.rs`, our own share in `screenshare/control.rs`. How we hear each person: `network/mixer.rs`; positions: `network/spatial.rs`; the mic and output tests: `device_tests.rs`; transmit and mute: `network/capture.rs`; the key bindings: `global_keys.rs`. `commands.rs` keeps connecting, joining and leaving, devices, config, servers and sounds. The domain modules own their Tauri commands: `network/messaging.rs` the sends, `network/moderation.rs` the admin commands, `sdk.rs` its config. `native_confirm.rs` asks in a native dialog the page cannot answer; `chat_history.rs` is the history store on this device. |
| `client/src/web/backend` | Browser backend, which mirrors `client/src-tauri/src` by domain. |
| `web/backend/session.ts` + its parts | One connection in the browser. `dispatch.ts` routes each server message to the part that handles it, after `passthrough.ts` (the messages the UI takes as they are). The parts (`roster.ts` who is where, `gk.ts` the group key (as `gk_net.rs`), `live-path.ts` the live path (as `network/live.rs`), `e2e.ts` keying, `messaging.ts` chat, `share-watch.ts` watching a share) are classes the session holds, as `files.ts` and `emotes.ts` are: each owns its state, and the session is their context (`this.s`). A new message's handler goes in the part that owns its state. Around it, each with one job: `sessions.ts` (which connections are open), `call.ts` (which one carries the call), `kept.ts` (what a connection keeps for the next), `page.ts` (mobile data, visibility, the upload clock), `taps.ts` (a test build's taps), `connecting.ts` (opening and closing). They know `Session` as a type only; `connecting.ts` above them creates it. |
| `web/backend/audio.ts` + its parts | The browser's voice engine (`AudioEngine`): the audio graph, transmit, devices. Its parts, held the same way (`this.a`): `mixer.ts` (what we hear: every source decoded into the mixer worklet, each person's volume and effect, the call's figures, as `network/mixer.rs` and the voice half of `network/receive.rs`), `spatial.ts` (positions and their gains), `device-tests.ts` (mic and output tests), `screen-audio.ts` (our share's sound). `capture.ts` is one captured stream, which the engine, the device tests and our share's sound each hold. Callers reach a part through its interface on `AudioApi` (`audio.mixer`, `audio.spatial`, `audio.tests`, `audio.screenAudio`). |
| `web/backend/commands.ts` + `commands/` | The browser's command table: one handler map per area (`connection`, `accounts`, `chat`, `voice`, …), spread together. `commands/args.ts` holds the shared argument checks. |
| `client/src/lib` | Svelte UI: components, stores, and pure rules (`*-rules.ts`). |
| `lib/components/SettingsPanel.svelte` + `settings/` | The settings panel: its shell (title, tabs, scrolling body) and what lives as long as it is open. Each tab is a component in `settings/` (`AboutTab`, `AppearanceTab`, …), mounted under the panel's own `{#if activeTab}`. A tab owns its state; what the shell also reads stays in the panel and goes to the tab as props. Styles several tabs share stay in the panel as `.panel :global(…)`, as in `AdminDialogs`. |
| `lib/stores/chat.ts` + `chat-*.ts` | The chat in layers, imports pointing down only: `chat-state` (the stores) <- `chat-save`, `chat-purged` <- `chat-hides` <- `chat-unread` <- `chat` (messages arriving, merged, opened and closed) <- `chat-legacy`, `chat-load` (from the archive), `chat-purge` (clearing), `chat-expiry` (timers). New chat code goes in the lowest layer whose job it is; a call upward means it is in the wrong module. |
| `lib/components/ChatPanel.svelte` + `chat/` | The conversation pane. What it sends goes through `stores/chat-send.ts` (`sendTo`, `copyTo`), which tells the pane when slow mode counted a post (`onSlowPost`). Its small dialogs (`LinkPopup`, `ForwardDialog`, `ReportDialog`) sit on one frame, `chat/ChatDialog.svelte`, which owns their shared look. The pane decides when one opens and closes; the dialog owns what it asks. |
| `client/src/lib/events/` | What the UI does with each backend event: one table per area (`roster`, `messaging`, `e2e`, `share`, …), which `App.svelte` registers with `listenTable` / `listenAppTable`. A new event's handler goes in its area's table, never into `App.svelte`. A store may own its own table when its handlers only call into it (`stores/gk.ts`). |

**The `l4f-*` libraries live in their own repositories** (github.com/luki4fun/l4f-*), pinned by
tag in `Cargo.toml` (and `fuzz/Cargo.toml`, `crates/voipc-media-wasm/Cargo.toml`), like
`l4f-accounts`. A change to one is made and tested there, tagged, then the tag here bumped. Each owns
its README, CI and fuzz regressions; l4f-audio's CI runs the voice bench gate. An `l4f-*` crate never depends on a `voipc-*` crate. When
it needs to agree with VoIPC on something (the Opus format, a codec, a loss threshold), it keeps its
own copy, and the app maps between the two or asserts at compile time that they match (see
`client/src-tauri/src/lib.rs`). The wasm wrappers (`voipc-*-wasm`) stay here, because their JS
contract belongs to the app.

The refactor under way on branch `refactor/clean-code` splits the large files along these rules.
Until a file is split, new code still follows rules 2-4: put new logic in a named function in its
domain, and have the dispatcher call that function.
