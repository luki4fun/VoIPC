<p align="center">
  <br>
  <strong style="font-size: 2em;">VoIPC</strong>
  <br>
  <em>Privacy-first voice, video, and chat.</em>
  <br><br>
  <a href="#features">Features</a> &nbsp;&bull;&nbsp;
  <a href="#security">Security</a> &nbsp;&bull;&nbsp;
  <a href="#technology">Technology</a> &nbsp;&bull;&nbsp;
  <a href="#quick-start">Quick Start</a> &nbsp;&bull;&nbsp;
  <a href="#building">Building</a> &nbsp;&bull;&nbsp;
  <a href="#data-transparency">Data Transparency</a>
  <br><br>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License"></a>
  <img src="https://img.shields.io/badge/rust-1.88%2B-orange.svg" alt="Rust">
  <img src="https://img.shields.io/badge/svelte-5-ff3e00.svg" alt="Svelte 5">
  <img src="https://img.shields.io/badge/tauri-2-24c8db.svg" alt="Tauri 2">
  <img src="https://img.shields.io/badge/encryption-Signal%20Protocol-green.svg" alt="Signal Protocol">
</p>

---

**VoIPC** is an encrypted, self-hosted voice/video/chat application. Think Discord or TeamSpeak, but with end-to-end encryption, no telemetry, and a server that keeps nothing it can read: only, for a day by default, the encrypted copies of files posted in chat, unless its operator also turns on accounts. The one exception: an operator who moves a Discord server here can import its old messages. Those were never encrypted, this server can read them, and the app labels them so.

No accounts required. No telemetry. No compromises.

> **Updating? The apps can go first.** Since 1.6 an app still talks to servers up to three
> protocol versions older, with a banner saying what is off there. A server admits only apps
> of its own protocol ([docs/COMPATIBILITY.md §1](docs/COMPATIBILITY.md#1-wire-protocol-client--relay)).
> Running a server: [docs/OPERATING.md §8](docs/OPERATING.md#8-upgrading), and §14 for one that
> updates itself.

<p align="center">
  <img src="website/screenshots/modern.png" alt="VoIPC in the Modern layout, VoIPC night palette: server rail, channels with the people in each of them, an encrypted conversation, and the member list" width="800">
</p>

<p align="center"><em>The Modern layout, which is what a new install starts in. Stage is one click away in Settings.</em></p>

<table>
  <tr>
    <td><img src="website/screenshots/stage.png" alt="The Stage layout: the people in the call as large tiles, a mint ring around whoever talks, the voice controls docked underneath"><br><sub>Stage: the call in the middle</sub></td>
    <td><img src="website/screenshots/share.png" alt="Watching a shared screen on the Stage, the people in the call in a strip under it"><br><sub>Watching a screen share</sub></td>
    <td><img src="website/screenshots/call.png" alt="The call view in the Modern layout: a shared screen, two cameras and a person without one as tiles in the centre pane, the channels and members still beside it"><br><sub>Modern's call view</sub></td>
  </tr>
  <tr>
    <td><img src="website/screenshots/day.png" alt="The Modern layout in the VoIPC day palette: a white chat, light grey sidebars and a deeper mint for whoever is talking"><br><sub>VoIPC day, for a light system</sub></td>
    <td><img src="website/screenshots/appearance.png" alt="Settings, Appearance tab: the two layout cards, the palettes and the per-colour editor"><br><sub>Appearance: layout, palette, every colour</sub></td>
    <td><img src="website/screenshots/phone.png" alt="The Modern layout on a phone: the chat, with the talk button in reach of a thumb" width="118"> <img src="website/screenshots/phone-stage.png" alt="The Stage layout on a phone: two tiles per row and the call dock at the bottom" width="118"><br><sub>On a phone: Modern and Stage</sub></td>
  </tr>
</table>

<p align="center">
  <em>Every screenshot here comes from <code>node tools/screenshots.mjs --website</code>, against a scratch relay, so they are regenerated rather than retouched.</em>
</p>

## Features

**Voice Chat**
- Opus codec at 48 kHz / 20ms frames / 48 kbps
- ML-based noise suppression (RNNoise via nnnoiseless)
- Voice Activity Detection with configurable threshold
- Push-to-Talk, VAD, and Always-On modes
- Global Push-to-Talk and mute/deafen hotkeys (work when window is unfocused)
- Opus in-band FEC — a lost packet is rebuilt from the one that follows it
- Adaptive jitter buffer (40 → 160 ms, grows only under packet loss)
- Per-user volume control, 0–400% mic input gain, mic test in settings
- Audio device hot-recovery when a device dies mid-call

**Mixer**
- A mixing desk in the centre column, with a tab of its own on a phone: one channel strip per
  person, yours pinned at the front, each with a level meter, a real vertical fader and a mute
- **A lane is a lane.** Your microphone on the way out and each voice on the way in carry the same
  four controls: an **effect**, plus **muffle**, **reverb** and **water** at 0–10 each
- Thirteen effect chains — five radio grades, five phone grades, megaphone, gramophone and robot —
  from one parametric chain with drive, hiss, crackle, bit-crush, ring modulation and a squelch
- What you put on your own microphone is encoded into your voice, so everyone hears it and no
  listener can switch it off. What you put on somebody else's changes only what you hear, and a
  game driving the channel takes those over while it runs

**Screen Sharing**
- H.264 encoding via FFmpeg by default — every viewer can watch, browsers included.
  H.265/HEVC is one setting away when everyone watching is on a desktop client
- Hardware acceleration: NVIDIA NVENC, Intel QSV, AMD AMF (libx264/libx265 software fallback) — shipped in Windows builds since 0.4.0
- **Share from a browser too**: Chromium encodes H.264, Firefox VP9 (it cannot encode H.264), and every viewer decodes both
- 480p / 720p / 1080p @ 30 or 60 fps (60 fps gets +50% bitrate)
- Desktop audio capture (64 kbps Opus)
- Pop-out viewer window and fullscreen viewing; chat stays visible while watching
- VPN-safe packet sizes (1280 bytes — fits inside WireGuard and OpenVPN tunnels)

**Cameras**
- One click turns yours on, one click turns it off. It opens only on that click, sends nothing while
  nobody watches, and its device closes when it is off
- Up to 16 on at once in a room and nine on your screen by default; the operator sets both, and a
  channel can switch cameras off
- 720p, 540p (the default) or 360p, picked in Settings, at up to 30 fps. With three or more cameras on they go
  out smaller, so a full room stays light
- Encrypted end to end like voice, in H.264. On a weak link the cameras give way first, then
  the share, then the voice
- Shares and cameras are tiles in one call view, in both layouts: a click shows one big, with the
  rest in a strip under it
- Windows, Linux, Android and browsers send and watch. A phone has its front and back camera, one tap to turn
  round, and its camera goes off while the app or page is not on screen. It stops
  loading a watched share about 20 seconds after it leaves the screen, unless the share has sound

**Interface**
- **Two layouts, switchable at any time.** **Modern**: server rail, channel sidebar showing who is
  in every channel, chat in the middle, members on the right. **Stage**: the call in the middle,
  a tile for each person with a ring around whoever talks, and the chat in a drawer.
  In Modern, a click on a channel previews it and the button under the chat joins it
  (a double click on the row still works, where there is a mouse to do it with).
  Modern is the default, inspired by the chat apps most people arrive here from; you are asked
  which you want on the first connection, a layout you picked is kept, and the other is one
  click away in Settings → Appearance
- Seeing who is in a channel you are not in respects the same rules as everything else: a channel
  that hides its members or has a password shows nobody, an anonymous one only how many are in it, and
  the server decides — the client is told, it does not work it out
- On a phone the modern layout is the phone shape you already know: channels swipe in from the left,
  members from the right, with buttons for both
- On Android a call goes on when you leave the app or lock the phone. Outside a call, Android may
  close the connection when you leave the app: messages wait until you open it again
- **Six palettes** — VoIPC night and VoIPC day (the defaults), Navy, Slate dark, Slate light and
  AMOLED black — and every colour in them can be changed individually. Until you pick one, the
  app follows your system's light or dark setting with VoIPC day or night; once you pick one it
  is yours and the system stops deciding. Compact messages, chat text size and an interface zoom
- Drag the modern layout's sidebars to any width, double-click a divider to put it back, and fold
  the member list away; each layout remembers its own widths

**Text Chat**
- Channel and direct messages, both end-to-end encrypted
- Replies that jump to what they answer, and threads (opened by hand, or gathered when a message draws a conversation)
- Markdown, with highlighted code blocks; HTML in a message is shown as text, never run
- @mentions, a "New" line at the first unread message, and search across every conversation on the device (never sent to the relay)
- Files and pictures, sealed on your device under a key of their own; pictures are made smaller (and lose their location data) unless you send the original, and nothing downloads until you press Load. The relay keeps the ciphertext for a day at most by default, and members who still have a file send it again when the relay has let it go
- Settings → Files: every file in your chats, which of them this device keeps, and the space they take
- Edit and delete your own messages, react with emoji, pin messages in a channel you manage, forward a message or a file to another conversation
- Encrypted local chat history (password-protected, AES-256-GCM)
- Encrypted poke notifications (like TeamSpeak pokes)
- Configurable chat history storage location
- Max 500 messages per channel stored locally

**Channels**
- Password-protected channels with invite system
- Per-channel media encryption keys
- Auto-cleanup of empty channels
- Configurable user limits
- Persistent rooms via `channels.json` on the server
- Invite links (`https://server:9987/#channel=name`): open the web client, or paste into the desktop connect dialog, and land in the channel — the password can ride in the fragment, which never reaches the server
- Newcomers can get recent channel messages from a member who shares, end-to-end encrypted to them (off until that member turns it on, in Settings → Privacy & data)

**Proximity Chat**
- A channel can be **2D** (a floor plan) or **3D** (height counts too), set when it is created and
  changeable afterwards by its creator, an admin or a moderator; operators can switch the whole feature off
- Voices are placed left/right and get quieter with distance, using the constant-power pan law and
  the inverse distance model every other implementation converged on. Desktop and browser render it;
  Android gets the distance but not the panning yet
- **Check your own setup**: Settings → Spatial Audio → *Test 2D* / *Test 3D* circles a synthetic
  voice around you through the real mixer, with a live readout of where it is
- A **virtual room** shows everyone on a top-down plan. Arrange people yourself — that layout stays
  on your machine — or turn on *Sync my position*, after which you move only yourself and your
  position is broadcast to the channel, encrypted like voice. Presets: round table, class room, line
- **Game SDK**: a game mod can drive the positions instead, over a local WebSocket. It is the open
  alternative to the TeamSpeak plugins RP servers use (SaltyChat, YACA, TokoVOIP) — no plugin, no
  license server, players addressed by their VoIPC user id. Ranges, per-player volume, distance
  culling, 0–10 muffling and thirteen radio/phone effect chains, with speaking and mute state
  pushed back to the game. A ready-made FiveM resource is in [sdk/fivem-voipc/](sdk/fivem-voipc/);
  the protocol is in [docs/SDK.md](docs/SDK.md), and which games it reaches — and which it
  cannot — in [docs/GAMES.md](docs/GAMES.md)
- **One speaker, heard several ways at once.** Every other proximity plugin makes a mod choose:
  somebody is *either* on your radio *or* standing next to you. A player here carries up to three
  extra **layers**, each with its own placement, chain, **ear** and **delay** — so a colleague two
  metres away who keys their radio is heard twice, and the earpiece of somebody's phone leaks at
  *their* head rather than yours
- **MumbleLink**, for games that will not talk to a mod at all: Guild Wars 2 and a few others
  write your own position into shared memory, and VoIPC can read it — the position and nothing
  else in the block, not your account name and not which server you are on
- **What a game may do to you, you decide.** It places people and that is all, until you say
  otherwise: broadcasting your position to the channel and pressing your push-to-talk are each a
  switch in Settings, both off by default. A game silencing somebody by leaving them out is shown
  — they go grey in the member list — and switching the integration off hands everything back

**Quality of Life**
- Saved servers in the connect dialog, optional auto-connect
- System tray (close-to-tray keeps the call running) and desktop notifications
- Voice quality indicator: live ping + packet-loss % in the status bar
- One QUIC connection per client — connection migration survives NAT rebinds, Wi-Fi roams and address changes
- Auto-reconnect keeps trying until the server is back (router restart, laptop sleep, server update), at once when the network or the window comes back, and puts you back on the text channel you had open. The call is rejoined only after a cut of under 5 minutes, so no microphone opens hours later
- UDP blocked on the way? With the server's TCP fallback on, the session moves to TCP by itself (the status bar says **· TCP**); without it, the connect fails with an error that says so instead of a silent mute
- Screen share adapts bitrate and frame rate to what the link carries (viewers report loss, the sharer steps down)
- Server admin session (without accounts): log in with the server's admin token (status bar shield) to kick users from any channel or from the server and to ban them for 1 h, 24 h or for good; bans outlast a restart and are listed with an Unban button. With accounts, admin and moderator are roles of accounts ([docs/ACCOUNTS.md](docs/ACCOUNTS.md))

**Platform Support**

| | Linux | Windows | Android | Browser | macOS |
|---|:---:|:---:|:---:|:---:|:---:|
| Voice | Yes | Yes | Yes (Oboe) | Yes (WebCodecs) | Untested¹ |
| Text chat (E2E) | Yes | Yes | Yes | Yes (Signal in wasm) | — |
| Screen Capture | PipeWire + XDG Portal | Windows.Graphics.Capture | — | getDisplayMedia | — |
| Desktop Audio | PipeWire | WASAPI | — | Where the browser offers a track² | — |
| Screen Share Viewing | Yes | Yes | Yes (AMediaCodec) | Yes³ | — |

¹ There is no macOS-specific code yet; nothing is built or tested for it. On a Mac, use the browser client in Chrome or Edge.
iPhone and iPad are not supported yet, neither as an app nor in a browser.
² Chromium offers tab and system audio in its share picker; Firefox on Linux offers none, and
the audio indicator shows "no signal".
³ Every client decodes H.264, VP8 and VP9, so any browser can watch any share encoded in them —
which is why H.264 is the default. H.265 is the exception: browsers decode it only where the
platform provides it (Chrome/Edge on Windows and macOS, Chrome on Android; Firefox nowhere, and
no browser on Linux). A viewer that cannot decode a share's codec is told so instead
of showing a black frame.

**Web client (browser)**

The server hosts the web client itself: open its address on port 9987 in a browser (the public
demo: <https://ivy.l4f.cc:9987>) and you get the same
UI as the desktop app, with the Signal Protocol and AES-256-GCM media crypto compiled to
WebAssembly. Needs Chrome 97+, Edge 98+ or Firefox 130+ (WebTransport + WebCodecs; Safari is not tested);
Chromium and Firefox are both covered by the end-to-end test, including sharing a screen and
watching one. Sharing from a browser uses the browser's own picker; VoIPC picks the codec by
trying to encode with it, so Chromium shares H.264 and Firefox VP9 (its WebCodecs H.264 encoder
is broken, [Bugzilla 1918769](https://bugzilla.mozilla.org/show_bug.cgi?id=1918769)).

## Security

VoIPC encrypts everything at multiple layers. The server acts as a blind relay — it forwards encrypted packets without ever being able to read them. [docs/THREAT-MODEL.md](docs/THREAT-MODEL.md) lists what a relay, a channel member, someone with your disk and a hostile page can and cannot do, and which code and tests hold each part.

### Layer 1: Transport — TLS on every connection

All control traffic is encrypted with TLS 1.3 via **rustls** (pure-Rust, no OpenSSL). For self-signed server certs, the client pins the certificate fingerprint per `host:port` on first connect via **TOFU** (`TofuCertVerifier`) and aborts the handshake if it ever changes. If a server legitimately replaced its certificate, the connect dialog offers *Forget pinned certificate*; the next connect pins the new one. The first connection to a self-signed server is trusted blindly: the app shows the fingerprint it pinned, to compare with what `voipc-server cert fingerprint` prints on the server. A server once reached with a public certificate is remembered as that, and one of its own in place of it counts as a changed certificate. Plaintext connections are never accepted.

### Layer 2: End-to-End Messages — Signal Protocol

Chat messages (channel and DM) use the **Signal Protocol** from the official [libsignal](https://github.com/signalapp/libsignal) crate by Signal Foundation:

- **PQXDH** (X25519 + ML-KEM-1024) for session establishment, so a session recorded today stays closed to a quantum computer later
- **Double Ratchet** together with **SPQR**, Signal's post-quantum ratchet — new key for every message
- **Curve25519** identity keys; pre-keys are signed with XEdDSA
- **100 one-time pre-keys** per connection plus a signed ML-KEM last-resort key; the server asks for 50 more when it is down to 10, and a replayed session start on the last-resort key is refused
- **Sender Keys** for efficient group/channel message encryption
- **A group epoch key for channels** (since 1.14, on a relay with `group_key` on, the default): each text channel and voice room has one epoch key, which reaches each member in a hybrid welcome (Kyber1024 and X25519) from the channel's keyholders, the devices that hold its keys, so a post costs its writer the same whatever the number of readers. Keyholders are a new party: the member list names them ("Keys held by"), their online times show, and like any member they read what the channel carries; desktop apps help by default (Settings → *Help hold keys for text channels*), browsers and guests only as a last resort, and in a voice room the two members with the lowest user ids. A new epoch starts every 5 minutes (every minute in the smallest channels; up to twice that while people keep joining) and soon after someone leaves. Details, and what it changes, in [docs/GROUP-KEY.md](docs/GROUP-KEY.md). No outside cryptographer has reviewed it; our own adversarial review before the release worked through it against the code, and its confirmed findings are fixed or decided by the owner, and what stays open is listed there (§7)
- **Perfect Forward Secrecy** — a compromised key cannot decrypt past messages. Copies kept on a server with accounts are the exception: they have no forward secrecy (see *Data Transparency*). For channel chat the matching guarantee runs the other way and is what key rotation is for: a key stolen today would read *future* messages, so leaving a channel starts a new key. Under the group key that is the next epoch: a held epoch key lasts until the next one, at most 5 minutes (60 s in the smallest channels) under an honest relay, up to twice that while people keep joining, and up to 70 minutes under a hostile one, and a writer's chain also ends at every new epoch and after an hour. A channel member's keys reach them through seat keys their account keeps, which rotate every 30 days and on a password change, a recovery-key use or a removed device, so a stolen device reads recorded live text back to the last rotation, no longer only the last hour; and the vault's own key does not change at a password change, so whoever once held it reads each later rotation wherever it gets the server's copy of the vault. On the live path (older relays, or `group_key = false`) every chain ends by age, and the reader opens the session, so a writer's memory ends up holding what each session started from: the writer replaces those keys after each round of handing out its key, and deletes the old ones a minute later. Copies kept on a server with accounts under the group key gain Kyber1024, their chain starts and the rows a sharer gives newcomers included, and pairing a new device hands the vault key over under Kyber1024 too; those kept before the group key, a voice room's kept chat, and those on the live path use X25519 for their keys, not a post-quantum one, and so did pairing before 1.14: a database copied today could be read by a quantum computer later, and so could the vault of an account that paired a device with an earlier app
- **Ephemeral identities by design** — for a guest, a fresh identity key pair is generated for every connection and never written to disk. A guest has no account and nothing to fingerprint or link across sessions. The trade-off is explicit: pre-key bundles come from the server, so protection against an *actively malicious* server substituting keys during session setup is not a goal for guests; protection against a passive or compromised-at-rest server is.
- **Lasting identities for accounts** (opt-in per server, see [docs/ACCOUNTS.md](docs/ACCOUNTS.md)) — an account keeps one identity key in its encrypted vault, and the people it talks to pin it the first time they see it. A changed key, a known name under another account, or a known account shown as a guest is announced instead of accepted silently. The server can still meet you first, and it can hand a device an old copy of the pins, or none: the app warns when it notices, which it does on a device that has seen them before. *Verify identity* in a member's menu shows a safety number the two of you can compare in person: if it matches, nobody stands between you, not even the server.

### Layer 3: Media — AES-256-GCM on every packet

All voice, video, and screen share audio is encrypted with **AES-256-GCM** (via the `ring` crate):

- Per-channel 256-bit symmetric key, randomly generated
- Deterministic nonce: `stream_id(4) || sequence(4) || type+fragment(4)` — prevents reuse by construction; domain-separated per stream type (voice / screen audio / video). `stream_id` is four random bytes the **sender** picks for itself on joining, carried in the packet header. Two members of a channel encrypt under the same key, so it is what keeps them off each other's nonces — and it is chosen by the client rather than the server, because a server that handed two speakers the same identifier would otherwise get the XOR of their voices
- 16-byte authentication tag on every packet — detects tampering
- AAD (Additional Authenticated Data) binds channel_id + packet_type + the sender's session id — blocks cross-channel replay, and a relay rewriting the header cannot make one member's voice play as another's
- A sender stops after 2³²−1000 packets on one connection (years of speech) rather than reuse a nonce
- Media keys are derived from the room's epoch key, which reaches each joiner in a hybrid welcome from the room's keyholders, the two members with the lowest user ids (since 1.14; on the live path the first member generates the key and hands it to each joiner over the pairwise Signal session). The server relays the encrypted blobs and never holds a media key. Each sender has its own key per stream, so two senders never share a key and nonce, whatever ids the server hands out
- **Rotated when somebody leaves**, so the key does not outlive the membership it was given for: the room's keyholders, the lowest user ids, commit a new epoch within about 2 s, with nobody elected by the server. A server that withholds that commit keeps a leaver hearing, as one that hides the leave always could, and the app says after 46 s that someone who left may still hear the room. The key before stays usable for a moment, so packets already in flight are not an audible gap — which is also the window in which a member who just left can still read what was sent under the old key. On the live path the lowest remaining user id mints the next generation and hands it to the others; generations are a counter that wraps rather than a number that runs out, so no member can send the last one on the way out and freeze the channel on the key they are walking away with
- **Taken only from a member of the channel it names**, and only for the room the client is standing in. A media key is the key the microphone encrypts under, so a key offered by somebody the roster does not put in the channel is refused before it is even opened
- Plaintext media packet types are never sent and are dropped by both server and clients

### Layer 4: Local Storage — AES-256-GCM + PBKDF2

Client-side data at rest:

- The desktop keeps chat history, remembered devices and how far it read the server's copies in one file encrypted with your history password: **PBKDF2-HMAC-SHA256** (600,000 iterations) + **AES-256-GCM**
- 32-byte random salt + 12-byte random nonce per file; the data folder is readable by your user only, and the settings, the certificate pins and the history file are written 0600 (on Linux and Android)
- The browser keeps remembered devices sealed under a key it cannot export (IndexedDB), and read positions in plain localStorage
- Signal session state is never stored. An app keeps sessions with accounts in memory across a reconnect, for at most a week, and never on disk. A guest's identity is not stored either (see *Ephemeral identities* above); an account's identity key lives in its encrypted vault on the server, and a remembered device keeps the key to that vault
- Most key material is wiped from memory when it is dropped (`Zeroizing<T>`); not every copy is (a channel's media key, values that pass through the browser's JavaScript)

### Layer 5: Zero-Knowledge Server

- Server **never** sees plaintext messages (encrypted client-side), apart from a Discord import: old messages an operator moved here, which were never encrypted and which the app labels so
- Server **never** stores readable chat history, apart from a Discord import — without accounts nothing at all, with accounts only the encrypted copies members choose (see *Data Transparency*)
- Server **never** decodes voice/video (SFU architecture — relays encrypted packets)
- Server **never** logs conversations (without accounts: memory-only state, restart = clean slate, except the bans an admin made). At its default log level it writes no addresses or names; `debug` does

### What the comparison looks like

| | VoIPC | Discord | TeamSpeak |
|---|---|---|---|
| E2E Text Chat | Signal Protocol | No | No |
| E2E Voice & Video | AES-256-GCM | Partial (DAVE — voice/DM calls) | No |
| Self-Hosted | Yes | No | Yes |
| Open Source | MIT | No | No |
| Account Required | No | Yes | No |
| Data Collection | None by itself; a problem report only when you press Send (with accounts: sign-in records, hashed IPs) | Extensive | Some |
| Server Persistence | None by default; opt-in accounts database (messages only end-to-end encrypted) | Everything | Everything |
| Screen Share Codec | H.264 or H.265, HW-accel | H.264/VP8 | Limited |

## Technology

### Architecture

```
┌──────────────┐      QUIC · TLS 1.3        ┌──────────────┐      QUIC · TLS 1.3        ┌──────────────┐
│   Client A   │◄──────────────────────────►│    Server    │◄──────────────────────────►│   Client B   │
│  Tauri 2 App │  control stream + media    │  Rust Binary │  control stream + media    │  Tauri 2 App │
│  Rust+Svelte │  datagrams, AES-256-GCM    │  Tokio SFU   │  datagrams, AES-256-GCM    │  Rust+Svelte │
└──────────────┘                             └──────┬───────┘                            └──────────────┘
                                              Relays only —  │  HTTPS page (HTTP/2) +
                                              never decodes  │  the same QUIC endpoint
                                                      ┌──────┴───────┐
                                                      │  Web Client  │
                                                      │ Svelte+wasm  │
                                                      └──────────────┘
```

- **One QUIC (WebTransport) connection** per client, TLS 1.3 only: control messages (auth,
  channels, chat, encryption key exchange) on a bidirectional stream, voice and screen-share
  audio as datagrams, each video frame on its own unidirectional stream. NAT rebinds and
  address changes are handled by QUIC connection migration
- **TCP fallback** (opt-in, `tcp_fallback`): where UDP does not get through, clients carry
  the same session through a WebSocket on the server's TLS port — control, voice and video,
  voice first — and the server relays it exactly as it relays QUIC
- **SFU** (Selective Forwarding Unit) — server relays encrypted packets without decoding
- **HTTP/2 page** for browsers: the same origin serves the web client, which then opens the
  same QUIC endpoint the desktop app uses. Browsers get no plaintext the native clients
  don't — all encryption happens in the page, in WebAssembly

### Stack

| Layer | Technology | Details |
|---|---|---|
| **Audio** | Opus via audiopus | 48 kHz, mono, 20ms frames, 48 kbps, FEC, DTX |
| **Noise Suppression** | nnnoiseless (RNNoise) | ML-based, 480-sample frames at 48 kHz |
| **Video Codec** | H.264 (default) or H.265 via FFmpeg 8 | NVENC → QSV → AMF → libx264/libx265 fallback; browsers also send VP9/VP8 |
| **Encryption** | libsignal-protocol + ring | Signal Protocol for messages, AES-256-GCM for media |
| **TLS** | rustls 0.23 + ring | Pure-Rust TLS 1.3, TOFU cert pinning |
| **Serialization** | postcard | Binary, no_std compatible, minimal overhead |
| **Server Runtime** | Tokio | Async, single-binary, DashMap lock-free concurrency |
| **Client Backend** | Tauri 2 (Rust) | Native IPC, audio/video/crypto all in Rust |
| **Client Frontend** | Svelte 5 + TypeScript | Runes ($state, $derived, $effect), Vite 8 |
| **Web Client** | WebAssembly + WebCodecs | Same Svelte UI; Signal + media crypto in wasm, Opus and video via WebCodecs, WebTransport for control and media |
| **Audio I/O** | cpal / Oboe | ALSA (Linux), WASAPI (Windows), Oboe (Android) |
| **Screen Capture** | Platform-native | PipeWire ScreenCast (Linux), Windows.Graphics.Capture (Windows) |

### Protocol Details

| Metric | Value |
|---|---|
| Voice packet header | 9 bytes (15 encrypted) |
| Video packet header | 15 bytes (21 encrypted) |
| Max voice packet | 512 bytes |
| Max video packet | 1,280 bytes |
| Max control message | 64 KiB |
| Protocol version | a relay admits its own; an app also talks to relays up to three older; which release speaks which: [docs/COMPATIBILITY.md §1](docs/COMPATIBILITY.md#1-wire-protocol-client--relay) |
| Default port | 9987 — UDP for QUIC (all clients), TCP for the browser page, file transfers and the TCP fallback |

### Project Structure

The voice engine, video codecs and picture sanitizer are our own libraries in their own repositories:
[l4f-audio](https://github.com/luki4fun/l4f-audio), [l4f-video](https://github.com/luki4fun/l4f-video) and
[l4f-media](https://github.com/luki4fun/l4f-media), with the pinned libopus in
[l4f-audiopus-sys](https://github.com/luki4fun/l4f-audiopus-sys). `Cargo.toml` pins each by tag.

```
VoIPC/
├── crates/
│   ├── voipc-protocol/     # Message types, packet formats, codec
│   ├── voipc-server/       # Server binary (QUIC/WebTransport endpoint, HTTPS page, TCP fallback)
│   ├── voipc-game/         # Game SDK contract: mod messages and MumbleLink into placements
│   ├── voipc-crypto/       # Signal Protocol, AES-256-GCM, key management
│   ├── voipc-import/       # Reads a Discord server for the desktop importer; no HTTP client, no disk
│   ├── voipc-web/          # wasm build of protocol + crypto for the browser client
│   ├── voipc-opus-wasm/    # The browser's Opus decoder, run in the mixer's AudioWorklet
│   └── voipc-media-wasm/   # l4f-media for the browser's file worker
├── client/
│   ├── src-tauri/src/      # Tauri Rust backend (network, crypto, state, commands)
│   │   ├── screenshare/    # Platform-specific capture (linux.rs, windows.rs)
│   │   ├── transport.rs    # QUIC connection or TCP fallback, certificate pinning (TOFU)
│   │   ├── network.rs      # Control/media tasks, Signal session setup
│   │   ├── crypto.rs       # Chat history encryption (PBKDF2 + AES-256-GCM)
│   │   ├── app_state.rs    # Central app state (connections, audio, crypto)
│   │   └── commands.rs     # Tauri IPC command handlers
│   └── src/
│       ├── lib/
│       │   ├── components/ # Svelte 5 components
│       │   └── stores/     # Reactive state (channels, chat, voice, etc.)
│       ├── web/            # Browser backend: WebTransport, Signal orchestration,
│       │                   #   WebCodecs audio/video, Tauri API shims
│       └── App.svelte      # Root component
├── docs/                   # Operating, accounts, SDK, compatibility, threat model
├── sdk/                    # Game SDK: FiveM resources, a test mod and page
├── fuzz/                   # cargo-fuzz targets for every trust-boundary parser (nightly)
├── website/                # Project website (single HTML file)
├── tools/                  # Build task runner — npm run <task>, one per build
├── setup.sh / setup.ps1    # One-command dependency installer (Rust, Node, system libs)
├── test-web.sh             # Headless two-browser end-to-end test of the web client
├── test-ui.mjs             # UI end-to-end test, driven by test-web.sh
├── test-move.mjs           # The move from Discord, in real browsers, driven by test-web.sh
└── Cargo.toml              # Workspace root
```

## Download

The [website](https://voipc.l4f.cc/#clients) has the current files; every release is on
[GitHub](https://github.com/luki4fun/voipc/releases/latest).

- **Linux:** Ubuntu 24.04, Debian 13, Fedora 40 or newer. Ubuntu and Debian take the `.deb`; the AppImage runs on all of
  them once it is executable (right-click, Properties, allow it to run as a program, or `chmod +x`).
- **Windows 10 and 11:** the installer has no publisher's signature Windows knows, so Windows shows a blue window first:
  *More info*, then *Run anyway*. If Smart App Control blocks it, use VoIPC in the browser.
- **Android:** the APK. **Everything else:** the browser, at any server's address.

Every file is listed in the release's `SHA256SUMS`; the [changelog](CHANGELOG.md) says how to check one.

## Quick Start

### Server

The short way: answer the [setup page](https://voipc.l4f.cc/config.html), and run the script it writes on
your server. It installs the released relay, which has the web client in it, as a systemd service, in Docker
or in a folder, with `server.toml`, `server_settings.json`, a certificate and channels.

From source:

```bash
# Build the web client, and the server that has it inside (needs ./setup.sh once)
npm run web

# Generate self-signed TLS certificate for this machine's name and address
# (browsers check them: set HOST and IP to the public ones if they differ)
HOST=$(hostname -f) IP=$(ip route get 1 | grep -o 'src [0-9.]*' | cut -d' ' -f2)
mkdir -p certs
openssl req -x509 -newkey ec \
  -pkeyopt ec_paramgen_curve:prime256v1 \
  -keyout certs/server.key -out certs/server.crt \
  -days 365 -nodes -subj "/CN=voipc" \
  -addext "subjectAltName=DNS:$HOST,IP:$IP"

# Run (with a server.toml: add --config server.toml, it is not read by itself)
./target/release/voipc-server
```

The server listens on port **9987** by default: UDP for the QUIC endpoint every client
connects to, TCP for the browser page. `server.toml`, `server_settings.json`, `channels.json`
and the channel presets are in [docs/OPERATING.md §13](docs/OPERATING.md#13-configuration-files),
and the rest of that guide covers running a relay for real.

**Text channels.** A voice channel is still one at a time: joining another moves you. A text channel is not — you subscribe to as many as you like, read them while sitting in a voice room, and leave one from the ✕ on its row. Clicking a text channel you are not in reads it rather than joining it; entering is a button in the chat pane, so a stray click never puts you back in a channel you left. Anyone can create one at runtime too (the + button, then *Text*), and like any user-created channel it disappears once the last member leaves and the empty-channel timeout passes. Messages are end-to-end encrypted the same way voice-channel chat is, one sender-key group per channel, and each message is bound to its channel inside the ciphertext — a relay cannot show it as belonging to another one. When somebody leaves a channel, is kicked or banned from it, or loses access, the channel's keyholders start a new epoch the leaver gets no key to, within the exit batch's gap plus 10 s under an honest server (20 ms per member, the gap at most 36 s), so a former member stops reading the live chat; a writer whose app hears of an exit and sees no new epoch within 46 s holds its messages and says the channel's keys are late. Someone who only goes offline stays a member: a guest's seat ends with its connection, but an account's stays until it leaves, its keys rotate at its next sign-in, or 90 days pass unused, and a server that keeps feeding it the epochs lets it read them all when back. On the live path (older servers, or `group_key = false`) the next message starts a fresh key chain instead (at worst within 36 s with 2000 people online), and someone who only goes offline is covered within a minute on a small channel and within an hour with 2000 online. On a server with accounts, leaving or being kicked also takes an account out of what is kept there, while going offline does not. A server can mark text channels so your app follows them from the first connect, with no announcement: you get their unread marks and mentions, and you can leave any of them. Quiet mode (Settings → Privacy & data, per device and server, off by default) keeps the rest away: only the channels you pick arrive, the others show a ring when someone wrote and ring for no mention until you open them, and direct messages still arrive. The server can see which ones you picked and when you open another.

**Messages can be given a destruction timer.** Off everywhere by default. A channel's creator, an admin or a moderator sets one from the channel's gear icon — five minutes to seven days — and from then on every message written there is deleted by every client once its time is up, including from the copies members have handed to people who joined later. A direct message has no channel to take that from, so there the clock icon in the chat header is your own: it travels with the messages you send, and the other side deletes them when it runs out.

The timer rides inside the encryption, next to the message, so the relay can neither read nor change that copy of it. A copy kept on a server with accounts also tells the server its timer, so the server can delete it on time; the app still goes by the one inside. A deadline is worked out once, when a message arrives, from the message's own timestamp — which is why every copy of it goes at the same moment rather than a few minutes apart. What a member re-sharing a conversation claims about a message is only ever the outer bound: the channel's own timer applies to what they hand over too, including to a message they strip it from, and a copy of something you already hold can bring its deletion forward but never push it back. What that does not do is make a member trustworthy: somebody who was there can always keep their own copy of what they read, whatever the timer says. It is a rule about the app, not about people.

**Chat history is opt-in, shared between members, and yours to delete.** Without accounts the server stores no messages, so a channel's past reaches a newcomer only because members offer it. With accounts it can also come from the copies members keep on the server ([docs/ACCOUNTS.md](docs/ACCOUNTS.md)). Members offer it by turning on *Share recent channel chat with newcomers*, which starts off. On a server with accounts it also takes the *Share history* privilege, which an admin gives to groups and nobody holds until then, so a guest there does not share. Without accounts the switch alone decides.

Because it reaches them that way, it is that member's word: a guest's identity is ephemeral and never stored, so nothing signs what a member hands over and there is nothing to check it against. Between accounts, the copies kept on the server are signed by their writers ([docs/ACCOUNTS.md](docs/ACCOUNTS.md)), but history handed over by a member is still only that member's word. Messages that arrive as history are therefore shown as second-hand, and stay second-hand when they are passed on — a member who invents a conversation and attributes it to somebody else can be believed, but never mistaken for the person they are quoting.

- **Who shares** is visible: a member who answers requests is marked in the member list. It is one flag per person, like mute, and, on a server without accounts, the only thing about chat the server is told — it sees requests go past in voice rooms; in text channels they are sealed, so it does not see which channel. Turn it on under Settings → Privacy & data, where it starts off. The mark says who is worth asking, and vouches for nothing
- **Several people are asked, and the answers are merged.** Whoever was away holds the older half of a conversation, whoever just arrived holds only the newest. A newcomer asks up to three members who share, and what comes back is folded into one history in order. Each message carries an id minted by its sender inside the encryption, so two copies of the same message are recognised as one; a divider shows which part came from whom
- **Deleting is permanent.** Clearing a channel records what was there, and nothing older is merged back in — so what you deleted stays deleted, however often a member re-offers it. The history button in the chat header asks the sharers again and takes that back, for when you cleared it by accident
- **History is kept per server**, and on desktop in an encrypted file you unlock with a password (Settings → Data, or turn it off and keep chat in memory only). Two servers' `#general` are two conversations, which also means a server cannot ask for what its users wrote somewhere else
- **Conversations are filed by server and by the name of the person**, so a DM you had yesterday is not shown as one with whoever happens to hold that user id today. Which also means a name is what a conversation follows: on a server where somebody else takes a name after its owner leaves, the two look like one person to your archive — a guest's name is only kept unique while the person holding it is online. On a server with accounts, an account's name stays its own, and a guest cannot take it
- **What the server can still do:** it decides who is in a channel, so it can place somebody there and the channel's keyholders will give them the key. End-to-end encryption means the server cannot read what is said — not that it cannot add a listener. In a channel with a gate, the signed headers name every new reader to each writer seated before them, before that writer's next message under an honest server and at the latest before its first message in a later epoch (70 minutes at most) under a hostile one; no name can be skipped, guests are refused, a writer whose check fails holds its messages, and the app says so if a gate it saw goes away. A member who only reads is not shown the names. A server can also give up to 256 accounts of its choice, each time it asks a keyholder to seat people, the keys of the epochs opened within about 10 minutes of that, without a header naming them, which the keyholder device that seated them notices and warns of, unless the server keeps that device on a branch of its own past a later epoch, or walks it back in an open channel, or shows it a new generation (which every member sees as made anew). Whoever holds an account's identity key can, with the server, add a keyholder of its own that members take with no warning: that key is the account. In an open channel, which anyone on the server may read, nothing detects an added listener and nothing needs to: it is one more person among those online. On the live path each writer's app names each new reader to them as it hands its key over, and kept copies on a server with accounts have readers no list shows, whom your app names in the channel. That holds against a server that seats somebody, not against one that swaps the keys it relays: a guest's identity is made fresh for every connection and nobody verifies it, so a server that hands out its own keys in place of a guest's can still read along unseen. Between accounts the gap narrows to the first meeting: identities are pinned, a later change is announced, and comparing safety numbers shows a key that is not the person's

**Accounts (optional):** set `[accounts] mode = "optional"` (or `"required"`) in `server.toml`, start the server with `--config server.toml`, and it keeps accounts in SQLite or Postgres: a name that is reserved, two-factor codes for admins and moderators on new devices, and — for members who choose it — encrypted copies of their messages, so what was written while they were away is there when they come back. Guests still work unless you say otherwise. With a web address and a public certificate, people can also sign in with Discord, Google or Facebook through your own applications there (Instagram offers no sign-in for personal accounts); a provider says who someone is and never unlocks their messages. Setup, the command line (`voipc-server admin invite`, `admin grant`, `admin revoke`, `admin reset-2fa`, `admin reclaim`, `db backup`) and what the server learns are in [docs/ACCOUNTS.md](docs/ACCOUNTS.md).

**Server administration:** without accounts, any connected user becomes admin for their session by entering the admin token (status bar → shield icon). With accounts, admins manage accounts, groups and what each group may do in the app (server menu → *Server admin*): kick, ban, the ban list, channels, emotes, the account list, giving groups, and the groups themselves. Groups can carry a badge next to members' names, and a channel can name the groups that may see and join it and the ones that may speak there; everyone else does not see it, or listens and reads. Holders of a privilege cannot be kicked or banned by anyone but an admin (though a channel's creator can kick one out of it, and someone holding only calling on everybody, taking reports, reading the moderation log or sharing history is not spared), and steps that hand out power ask for a fresh two-factor code. Built in: admin, and a moderator group that kicks, bans, restricts, hides messages, reads the moderation log, takes reports and changes channels' settings ([docs/ACCOUNTS.md](docs/ACCOUNTS.md)). The admin token makes the first admin, once, then is refused on that server. Set `admin_token` in `server.toml`, pass `--admin-token`, or export `VOIPC_ADMIN_TOKEN`; without one the server prints a fresh random token in its log at every start (with accounts, only while no account is admin). Admins can kick users from channels or from the server and ban them for 1 h, 24 h or for good. A ban covers the address (an IPv4 address, or the IPv6 /64), so everyone behind it is kept out too, except accounts holding a privilege that spares them there; with accounts, it can cover the account as well, from any address, and an admin can ban an account by name from the ban list. Bans outlast a restart: with accounts they are kept in the database as a keyed hash of the address, never the address; without accounts in `bans.json` (readable by the server's user only) next to `channels.json`. From the server's shell: `voipc-server ban list`, `ban add --account NAME` or `--ip ADDR` (with `--reason` and `--days`), `ban remove ID`; a running server picks changes up within five minutes. Other users see a shield next to an admin's name. Three wrong tokens disconnect the session.

### Client

```bash
# Linux
./setup.sh       # Install system dependencies, Rust and Node
npm run build    # Release build

# Windows (PowerShell as Administrator)
.\setup.ps1
npm run build
```

Every build task runs through `npm run <task>` on both platforms;
`node tools/voipc.mjs --help` lists them.

Or manually:

```bash
cd client
npm install
npx tauri dev     # Dev build + run
npx tauri build   # Release build
```

`npm run release` builds the web bundle and the server that embeds it into `release/`. The
portable release files (the static server, the AppImage, the .deb, the Windows installer and the
APK) come from the release workflow on GitHub, with `SHA256SUMS` and build attestations
([SECURITY.md](SECURITY.md#verifying-a-download)).

See [BUILDING.md](BUILDING.md) for detailed platform-specific instructions and dependency lists.

### Web client

Nothing to install: point a browser at the server's address on port 9987, as with the public
demo, <https://ivy.l4f.cc:9987>.

The server binary serves the web client over HTTP/2 and carries voice, video and control
messages over WebTransport on the same UDP port the desktop app uses (**9987**) — no extra
port to open. Where UDP is blocked and the server has its TCP fallback on, the page carries
the session through a WebSocket on its own TCP port instead. With a self-signed certificate the browser shows a warning on the first visit;
accept it once and the app works (generate the certificate with a `subjectAltName`, see the
openssl line above, or use a real certificate from a CA). Browsers pin the QUIC endpoint by
certificate hash, so for them the server presents a short-lived certificate it generates,
rotates, and publishes by hash to the page — there is nothing to configure. Desktop clients
get the operator certificate on the same endpoint and pin it on first use as before.

Requires Chrome 97+, Edge 98+ or Firefox 130+ for voice, chat and watching a
share (H.265 shares are the exception — see the platform table). Sharing your own screen
additionally needs `VideoEncoder` and `getDisplayMedia`, which rules out most mobile browsers;
it is tested on Chromium 152 and Firefox 155, and the Share button hides itself where the
browser cannot do it. In Firefox the output-device picker does nothing — routing audio to a chosen device is a
Chromium extension the other engines have not implemented.

To build it yourself:

```bash
npm run web        # wasm + Vite bundle, then a server binary that embeds it
VOIPC_SELFTEST=1 npm run web   # the same with the in-page self-test, which test:web needs
cargo build --release --locked -p voipc-server --example import_replay   # and the importer its move lane runs
npm run test:web   # headless two-browser end-to-end check (voice, chat, DMs, screen share,
                   # proximity, and a run through the real UI in the Chromium lanes)
npm --prefix client test   # browser-side unit tests (spatial maths, room presets)
```

## Data Transparency

### What the server stores (in memory only)

- Active usernames and channel memberships
- Channel names, descriptions, passwords (`Zeroizing<String>` — cleared on drop)
- Connection metadata (IP addresses while connected)
- Pre-key bundles for Signal session establishment
- Each channel's group key state (since 1.14): which devices hold its keys and when they are online, who is seated in which bucket, and the signed headers, sealed keys and rows of its epochs, never a key that opens them. On a server with accounts a channel that keeps history keeps it in the database (below)

The server never holds a media key or an epoch key: it relays the encrypted welcomes and blobs members hand each other.

**Without accounts, nothing is written to disk but `bans.json`, once an admin bans someone, and the file cache: a server restart is otherwise a clean slate.** The file cache holds the files posted in chat as their senders' apps encrypted them, each under a key only the end-to-end message carries, for a day by default (`max_age_hours`), and is wiped at every start. Accounts are something a server's operator turns on; what such a server keeps is listed below.

### What the server never sees

- Message contents — encrypted with Signal Protocol before leaving your device (apart from a Discord import, below)
- Voice/video content — encrypted with AES-256-GCM before transmission
- Chat history — stored on your device, encrypted; on a server with accounts also as end-to-end-encrypted
  copies for members who choose them, which the server cannot read (apart from a Discord import, below)
- Your private keys — only public keys are exchanged; an account's private keys reach the server only
  sealed in its encrypted vault
- Where you stand in a proximity room — positions are encrypted with the channel key like voice; the
  relay sees only that a member is sharing one. Positions a game feeds in stay on your machine
  unless you switch on *Let a game broadcast my position* — and then only your own goes out, still
  encrypted, still unreadable to the relay, though every member of the channel can read it
- Which radio channel anyone is on, or that radio channels exist. Radio entitlement is a job check
  in the game server's own resource; the relay forwards encrypted audio to a VoIPC channel and
  knows nothing else. The cost is worth stating: an honest client renders only what it should, and
  a patched one can hear the whole channel — exactly as with SaltyChat, YACA and TokoVOIP

### What the server sees in a routed channel

A channel can be marked **routed** (off by default; see the channel options in
[docs/OPERATING.md §13](docs/OPERATING.md#13-configuration-files)). There, and
only there, the relay is told one extra thing so it can forward each voice to the people who
should hear it instead of to everybody:

- **What it learns:** for each member, the set of other members they currently want to hear, as
  user ids, changing a few times a second. If the game server is connected to it, that server's
  own answer for who *may* hear whom, as opaque ids salted per run — which it resolves on receipt
  and then forgets
- **What it still never learns:** any position, range or distance; any radio channel, call or job
  name; any name it did not already have; and any audio it can read. The routing endpoint refuses
  a request carrying a field it does not recognise, so a coordinate cannot reach it by accident,
  and there is no way to read anything back out of it
- **It is not cryptographic separation.** The channel shares one media key, so this stops packets
  reaching a client, not a client from reading the packets it gets. Radio entitlement is still a
  job check in the game server's own resource
- Everyone joining such a channel is told this, in a notice they have to dismiss, and the channel
  carries an **R** in the list

### What a server with accounts keeps (opt-in)

Off unless the operator sets `[accounts] mode`. Then the server keeps a database — and every member is told what is in it. In short, with more in [docs/ACCOUNTS.md](docs/ACCOUNTS.md) under *What the server learns*:

- **For every account:** its name; an Argon2id hash of a secret the app derives from your password (the password itself never leaves your device); your identity's public key; the public key of each device you sign in on with your password, which lets that device sign in without the password (*Forget* under *Your account* ends that; the server deletes a key unused for 90 days); your two-factor secret, sealed with a key file kept outside the database; your roles; and sign-in records with hashed IP addresses (the server's log holds plain addresses only at its `debug` level). Bans: a keyed hash of a banned address, never the address, and banned accounts
- **If you set them:** your display name and picture, which it can read and hands to anyone who asks, guests too. It also sees whose picture each person fetches. **If you link Discord, Google or Facebook:** the provider's id for you and the name it gives, never your email, and no provider token is kept. **Group badges** are public: anyone connected can read every badge, and who wears one on any row that shows them
- **If its operator moved a Discord server here:** the messages it could read there, with names, Discord ids, reactions and the names of files, in a table the server can read and whoever holds its database can change. It also holds each member's Discord id, join date and roles there, and the Discord ids of those banned there. It also learns who opens that archive and what they search for, and keeps neither. Live messages, kept copies and direct messages are not touched by this. Link your Discord account to hide or delete your posts. For the operator: [docs/MOVING.md](docs/MOVING.md).
- **If you report a message:** the server sees that you asked who takes reports, and then direct messages to them, like any others. For someone away it holds a sealed copy, if you choose that in the dialog. Never the text or your reason. Nor who wrote it or where, unless you send the message's file along, which the dialog offers and lets you untick: the server holds that same file in the conversation it came from, so it can then see which one that was. The people you report to see your name.
- **If a moderator removes your posts with a ban:** everyone's app is told your account or name, who did it and the time span, while the moderation log keeps the row, and collapses its copies. What the server kept of your channel messages is gone; direct messages stay.
- **If a moderator acts on you, or you moderate:** a row in the moderation log, which holders of that privilege read: who did what to whom and why (a restriction's reason, only if they can restrict too), by name, for 180 days unless the operator chooses otherwise, also after the account is deleted. Never an address, and someone behind a pseudonym stays behind it
- **Your vault,** encrypted on your device. It opens with your password, on a device the server remembers, or with your recovery key (*Forgot your password?* when you sign in). It holds your identity key, other people's pinned identities, your choices, who you blocked, your log key and, since 1.14, your seat keys for the group key, your kept keys and how far your devices have taken each channel's keys. A new password opens it from then on, but its own key stays the same, so a device that once held that key keeps opening later copies wherever it gets them. The server keeps it and cannot open it without guessing your password: each guess costs 600,000 PBKDF2-SHA256 rounds, so a long password you use nowhere else is what protects it
- **Only if you say yes to copies on the server** (asked once, changed under *Your account*): your messages, encrypted end to end. The server learns who wrote in which channel or direct conversation, when, how long each message is, each message's destruction timer (for a direct message, the one you chose), and which channels you keep — never the text and never a key. Copies go when their timer runs out, after the server's retention (a year unless the operator chooses otherwise), or in a channel once 10,000 newer messages have stood there for three days. A server can set a smaller window, and direct messages have none
- **For each channel kept here, its group key** (since 1.14): the signed headers, the sealed keys and rows that open the epochs its kept copies were written under, each account's seat public keys and when they changed, and which devices hold the channel's keys and when they were online. Never a key that opens them, and nothing of an anonymous channel or one that hides its members, whose keys live in memory only
- **People who join a channel later** read from the moment they joined, unless you choose otherwise. Under the group key that moment is the start of the epoch they join in: up to 60 seconds or 5 minutes back under an honest server, up to twice that while people keep joining, and up to 70 minutes back under a hostile one. To share more there is the switch *Share recent channel chat with newcomers*, which starts off, and on a server with accounts the *Share history* privilege, which an admin gives to groups. With both, someone who joins gets the keys to everything the channel still keeps of yours, not only recent chat. On the live path every account your app hands a key to is named in the channel as it happens, on the device that hands it over, so nobody is added without you seeing it. Under the group key new readers are named by the signed headers in a gated channel, to its writers, and in an open channel not at all (*What the server can still do*, above)
- **Kept messages are signed** by you, so the people they are for can prove you wrote them, and a kept copy has no forward secrecy: whoever later gets into a member's account can read what that member could. The server can withhold or replay copies; it cannot forge or alter them. You can delete yours, and your account, from the server (*Your account*); copies people's devices already have may stay
- **The browser client is served by the server itself,** so a server that turns hostile can change the page. It can read what you type there, and it can use what the browser keeps for the account (the remembered device key and the key to your vault) to sign in as you and read everything kept for you. The same goes for every other server you open in that page: it handles them all. The desktop app does not have that problem; use it where you do not run the server yourself
- **A server that turns hostile still cannot read kept messages** (except through a browser it serves, above), but it holds your vault and decides who is listed as a member: it can drop or roll back what it keeps (your pinned identities too: your app warns when it notices), guess your password offline at the cost above, and meet you before the person you meant to meet. A channel's group key can be rolled back only in a browser, as far as what its vault last saved: the desktop and phone apps keep a floor of their own and refuse anything below what they saw. On the live path your app names every new reader; under the group key the headers name them to the writers of a gated channel (above). Your app warns when a known name turns up as another account, and safety numbers show who is in between ([docs/ACCOUNTS.md](docs/ACCOUNTS.md))
- **Use a password you use on no other server:** a server can pretend to be another one. The app and the browser refuse a server that claims an id they know from another address

### What your device stores

- Encrypted chat history (`VOIP` binary format, password-protected)
- Audio/video settings and device preferences
- Max 500 messages per channel, auto-rotated
- Files you sent or loaded, still sealed under their keys: up to 1 GB by default on the desktop and 256 MB on Android (Settings → Files), in memory only in the browser
- With an account: a remembered device's key and, with it, the key to your vault (desktop: inside the encrypted
  chat history, or only in memory while that is off; browser: IndexedDB, under a key the page cannot export),
  how far it has read the server's copies, and whom it has named as readers; in the browser also which chats you cleared
  or closed, and when
- Which account id each server address gave at its last sign-in (desktop: `relay_ids` in `settings.json`; browser: `voipc.relay_ids` in localStorage)
- Desktop, for the group key: `gk_local.bin`, the pair this device holds channel keys with and each channel's floor (not encrypted at rest)

### What is never stored anywhere

- No analytics or telemetry. A problem report you choose to send to the developer is kept sealed for 30 days, on a
  server that cannot read it
- No user accounts or profiles, unless the server's operator turns accounts on
- No server-side message logs — only the end-to-end-encrypted copies of members who choose them, and the old messages of a Discord import, which the server can read and the app labels so
- No tracking of any kind
- No third-party data sharing

## Reporting a problem

In the app: **Settings → About → Tell the developer**, or the button of that name on an error. Say what happened in your
own words. With them go the app's version and one line about your system. The technical details go only if you tick them:
your devices, the call's figures, and the app's recent log, with names and server addresses blanked. You can read all of
it first, and nothing leaves your device before you press **Send**.

A sent report is encrypted on your device for the developer alone and waits, at most 30 days, on a server that cannot
read it. That server, and Cloudflare in front of it, see your internet address, not the report. You get a short reference such as `K7Q4-9FMX` to ask about it or have it deleted. You can also save the report
and attach it to a GitHub issue, which is the only way in a build without the developer's inbox. The desktop app keeps
its log for this run and the one before in its data folder (`logs/`), which is what the report reads after a crash.

**Windows with a graphics card?** **Settings → About → Performance check** (about two minutes, no server) measures
a 1080p60 share with four camera tiles beside it, the share and camera encoders, and optionally your webcam. Please
attach its result to a [Performance check issue](https://github.com/luki4fun/VoIPC/issues/new?template=performance-check.yml):
cameras have not been measured on such a PC yet.

A security problem goes to [SECURITY.md](SECURITY.md), never to a public issue.

## Contributing

VoIPC is MIT licensed. Contributions are welcome.

1. Fork the repository
2. Create a feature branch
3. Make your changes
4. Run the checks CI runs:
   - `cargo fmt --all` and `cargo clippy --workspace --all-targets -- -D warnings`;
   - `cargo test --workspace --locked` and `npm --prefix client test`;
   - `./test-web.sh` after `VOIPC_SELFTEST=1 npm run web` and
     `cargo build --release --locked -p voipc-server --example import_replay`, for anything the
     browser client touches.

   [BUILDING.md](BUILDING.md#toolchain-all-platforms) lists the full gate.
5. Submit a pull request

Security issues go to [SECURITY.md](SECURITY.md), not to a public issue. Running a relay:
[docs/OPERATING.md](docs/OPERATING.md).

## License

VoIPC's own source code is [MIT](LICENSE).

The binaries are built with third-party code under other licences, and whoever passes them on
does so under those terms as well:

- **[libsignal](https://github.com/signalapp/libsignal)**, the end-to-end encryption, is
  **AGPL-3.0-only**. It is linked into the desktop and Android clients, the server and the
  browser client's WebAssembly.
- **FFmpeg** is **GPL** in the builds VoIPC bundles: the Windows installer, the AppImage and
  the `.deb` ship BtbN's `gpl-shared` build, with x264 and x265 built in. Each release's notes
  name the exact FFmpeg build and link its source.

Every build carries `THIRD-PARTY-NOTICES.txt` beside its page: each Rust crate and npm package
in it, the licence VoIPC uses it under, and the copyright and licence texts those licences ask
a binary to carry. A relay serves it at `/THIRD-PARTY-NOTICES.txt` on its port (the demo's:
<https://ivy.l4f.cc:9987/THIRD-PARTY-NOTICES.txt>).
`node tools/voipc.mjs notices` writes it into `client/public/`, and every build does so before
Vite copies it into the bundle.

---

<p align="center">
  <em>Built with Rust, Svelte, and paranoia.</em>
  <br>
  <sub>No cookies. No tracking. Not even on this README.</sub>
</p>
