//! Browser build of the VoIPC protocol codec, Signal Protocol and media
//! crypto, exposed to JS through wasm-bindgen. The JS-facing contract lives in
//! client/src/web/backend/wasm.ts and must match this file name for name.
//!
//! Everything is synchronous; failures throw a JS `Error` with a message.
//! The logic lives in `signal` and `media` (plain Rust, host-testable); this
//! file only converts between JS and Rust values.

pub mod account;
#[cfg(any(test, fuzzing))]
pub mod fuzz;
pub mod gk;
pub mod gk_bench;
pub mod media;
pub mod signal;

use serde::Serialize;
use voipc_crypto::file::FileError;
use voipc_crypto::time::now_millis;
use voipc_protocol::codec::{APP_VERSION, PROTOCOL_VERSION};
use voipc_protocol::conv::unhex16;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::pool::{self, ViewerMsg};
use voipc_protocol::types::{PreKeyBundleData, UserInfo};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
fn start() {
    console_error_panic_hook::set_once();
}

/// JS Error carrying the whole anyhow context chain.
fn js_err(e: anyhow::Error) -> JsError {
    JsError::new(&format!("{e:#}"))
}

/// Plain JS object from key/value pairs.
fn js_object(fields: &[(&str, JsValue)]) -> JsValue {
    let obj = js_sys::Object::new();
    for (key, value) in fields {
        // Defining a data property on a fresh plain object cannot fail.
        let _ = js_sys::Reflect::set(&obj, &JsValue::from_str(key), value);
    }
    obj.into()
}

fn uint8array(data: &[u8]) -> JsValue {
    js_sys::Uint8Array::from(data).into()
}

// ── Protocol codec ───────────────────────────────────────────────────────

/// Whether a guest's switch counts on a relay (`Authenticated.accounts`): a browser
/// speaks only its own protocol, so never a relay too old to have the privilege.
#[wasm_bindgen(js_name = guestMayShare)]
pub fn guest_may_share(has_accounts: bool) -> bool {
    voipc_protocol::types::may_share_history(
        voipc_protocol::codec::PROTOCOL_VERSION,
        has_accounts,
        None,
    )
}

#[wasm_bindgen(js_name = protocolVersion)]
pub fn protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[wasm_bindgen(js_name = appVersion)]
pub fn app_version() -> String {
    APP_VERSION.to_string()
}

/// Postcard bytes of a `ClientMessage` given in serde's externally tagged JS
/// form (`{ JoinChannel: {...} }`, `"Disconnect"`), without the u32 length
/// prefix. `Vec<u8>` fields may be arrays or Uint8Arrays, `Option`s
/// null/undefined, `u64`s numbers or bigints.
#[wasm_bindgen(js_name = encodeClientMsg)]
pub fn encode_client_msg(msg: JsValue) -> Result<Vec<u8>, JsError> {
    let msg: ClientMessage = serde_wasm_bindgen::from_value(msg)?;
    Ok(voipc_protocol::codec::client_payload(&msg)?)
}

/// Decodes postcard bytes (no length prefix) into a `ServerMessage` object:
/// struct variants as `{ Variant: {...} }`, unit variants as strings, `u64`
/// as bigint, `Vec<u8>` as number[], `None` as null, as the desktop app's page gets it
/// (the reconnect goes back into a room by its `created_by === null`).
#[wasm_bindgen(js_name = decodeServerMsg)]
pub fn decode_server_msg(bytes: &[u8]) -> Result<JsValue, JsError> {
    let msg = voipc_protocol::codec::decode_server_msg(bytes)?;
    let serializer = serde_wasm_bindgen::Serializer::new()
        .serialize_missing_as_null(true)
        .serialize_large_number_types_as_bigints(true);
    Ok(msg.serialize(&serializer)?)
}

// ── Media edge pool ──────────────────────────────────────────────────────

/// A viewer's hello to a media edge, with its length prefix: the first frame on the
/// edge's `/voipc-view` stream. The ticket is `EdgeView.ticket`, as the relay sent it.
/// Built here so the browser's bytes are the native app's.
#[wasm_bindgen(js_name = encodeViewerHello)]
pub fn encode_viewer_hello(ticket: Vec<u8>) -> Result<Vec<u8>, JsError> {
    Ok(pool::encode_viewer_msg(&ViewerMsg::Hello { ticket })?)
}

/// A media edge's word to its viewer from its postcard bytes (no length prefix), as
/// `decodeServerMsg` reads: `"Ready"` or `{ Ended: { reason } }`.
#[wasm_bindgen(js_name = decodeEdgeViewMsg)]
pub fn decode_edge_view_msg(bytes: &[u8]) -> Result<JsValue, JsError> {
    Ok(serde_wasm_bindgen::to_value(&pool::decode_edge_view_msg(
        bytes,
    )?)?)
}

// ── Signal Protocol ──────────────────────────────────────────────────────

#[wasm_bindgen]
pub struct SignalClient {
    core: signal::SignalCore,
}

#[wasm_bindgen]
impl SignalClient {
    /// Fresh ephemeral identity, registration id, signed pre-key 1 and 100
    /// one-time pre-keys.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Result<SignalClient, JsError> {
        Ok(Self {
            core: signal::SignalCore::new().map_err(js_err)?,
        })
    }

    /// `{ identity_key: number[], prekey_bundle: PreKeyBundleData }` for Authenticate.
    pub fn bundle(&self) -> Result<JsValue, JsError> {
        Ok(serde_wasm_bindgen::to_value(
            &self.core.bundle().map_err(js_err)?,
        )?)
    }

    /// Our user id from `Authenticated`: every pairwise message is bound to it.
    #[wasm_bindgen(js_name = setOwnUserId)]
    pub fn set_own_user_id(&mut self, user_id: u32) {
        self.core.set_own_user_id(user_id);
    }

    /// PQXDH with a peer's `PreKeyBundleData` (as decoded from `ServerMessage.PreKeyBundle`).
    #[wasm_bindgen(js_name = establishSession)]
    pub fn establish_session(&mut self, user_id: u32, bundle: JsValue) -> Result<(), JsError> {
        let bundle: PreKeyBundleData = serde_wasm_bindgen::from_value(bundle)?;
        self.core
            .establish_session(user_id, &bundle)
            .map_err(js_err)
    }

    /// `{ ciphertext: Uint8Array, message_type: number }` (1 = PreKey, 2 = Whisper).
    pub fn encrypt(&mut self, user_id: u32, plaintext: &[u8]) -> Result<JsValue, JsError> {
        let (ciphertext, message_type) = self.core.encrypt(user_id, plaintext).map_err(js_err)?;
        Ok(js_object(&[
            ("ciphertext", uint8array(&ciphertext)),
            ("message_type", JsValue::from(message_type)),
        ]))
    }

    pub fn decrypt(
        &mut self,
        user_id: u32,
        ciphertext: &[u8],
        message_type: u8,
    ) -> Result<Vec<u8>, JsError> {
        self.core
            .decrypt(user_id, ciphertext, message_type)
            .map_err(js_err)
    }

    /// `[{ user_id, key: Uint8Array }]`: the identities the stores took in
    /// since the last call — a session a peer opened among them — for the
    /// account's pins (network.rs `check_seen`).
    #[wasm_bindgen(js_name = takeSeen)]
    pub fn take_seen(&mut self) -> js_sys::Array {
        self.core
            .take_seen()
            .into_iter()
            .map(|(user_id, key)| {
                js_object(&[
                    ("user_id", JsValue::from(user_id)),
                    ("key", uint8array(&key)),
                ])
            })
            .collect()
    }

    /// The identity key the session with `user_id` runs on, if there is one.
    #[wasm_bindgen(js_name = identityOf)]
    pub fn identity_of(&self, user_id: u32) -> Option<Vec<u8>> {
        self.core.identity_of(user_id)
    }

    #[wasm_bindgen(js_name = createSenderKeyDistribution)]
    pub fn create_sender_key_distribution(
        &mut self,
        own_user_id: u32,
        channel_id: u32,
    ) -> Result<Vec<u8>, JsError> {
        self.core
            .create_sender_key_distribution(own_user_id, channel_id)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = processSenderKeyDistribution)]
    pub fn process_sender_key_distribution(
        &mut self,
        from_user_id: u32,
        channel_id: u32,
        distribution: &[u8],
    ) -> Result<(), JsError> {
        self.core
            .process_sender_key_distribution(from_user_id, channel_id, distribution)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = groupEncrypt)]
    pub fn group_encrypt(
        &mut self,
        own_user_id: u32,
        channel_id: u32,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, JsError> {
        self.core
            .group_encrypt(own_user_id, channel_id, plaintext)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = groupDecrypt)]
    pub fn group_decrypt(
        &mut self,
        from_user_id: u32,
        channel_id: u32,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, JsError> {
        self.core
            .group_decrypt(from_user_id, channel_id, ciphertext)
            .map_err(js_err)
    }

    // ── Channel membership and sender-key bookkeeping ────────────────────
    //
    // The same `voipc_crypto::ChannelKeying` the native client uses, so the
    // browser answers "may I install this key / show this message / hand over
    // this history" from the same code rather than a hand-port of it.

    /// Whether `channel_id` is one we are in: the voice channel we stand in, or
    /// any text channel we subscribe to.
    #[wasm_bindgen(js_name = inChannel)]
    pub fn in_channel(&self, own_channel: u32, channel_id: u32) -> bool {
        self.core.keying.in_channel(own_channel, channel_id)
    }

    /// Whether `channel_id` is one we are in and `user_id` is in it with us.
    #[wasm_bindgen(js_name = sharesChannelWith)]
    pub fn shares_channel_with(&self, own_channel: u32, channel_id: u32, user_id: u32) -> bool {
        self.core
            .keying
            .shares_channel_with(own_channel, channel_id, user_id)
    }

    #[wasm_bindgen(js_name = isMember)]
    pub fn is_member(&self, channel_id: u32, user_id: u32) -> bool {
        self.core.keying.is_member(channel_id, user_id)
    }

    #[wasm_bindgen(js_name = isTextChannel)]
    pub fn is_text_channel(&self, channel_id: u32) -> bool {
        self.core.keying.is_text(channel_id)
    }

    #[wasm_bindgen(js_name = setMembers)]
    pub fn set_members(&mut self, channel_id: u32, user_ids: Vec<u32>) {
        self.core.keying.set_members(channel_id, user_ids);
    }

    #[wasm_bindgen(js_name = addMember)]
    pub fn add_member(&mut self, channel_id: u32, user_id: u32) {
        self.core.keying.add_member(channel_id, user_id);
    }

    #[wasm_bindgen(js_name = dropMember)]
    pub fn drop_member(&mut self, channel_id: u32, user_id: u32) {
        self.core.keying.drop_member(channel_id, user_id);
    }

    /// Everybody in the channel except us.
    #[wasm_bindgen(js_name = othersIn)]
    pub fn others_in(&self, channel_id: u32, own_user_id: u32) -> Vec<u32> {
        self.core.keying.others_in(channel_id, own_user_id)
    }

    /// Start a channel's group keying from nothing, our own chain included.
    #[wasm_bindgen(js_name = resetChannel)]
    pub fn reset_channel(&mut self, own_user_id: u32, channel_id: u32) {
        self.core.reset_channel(own_user_id, channel_id);
    }

    /// Leave a channel entirely: keys, roster and anything still wanted.
    #[wasm_bindgen(js_name = forgetChannel)]
    pub fn forget_channel(&mut self, own_user_id: u32, channel_id: u32) {
        self.core.forget_channel(own_user_id, channel_id);
    }

    /// Somebody left a channel we are still in: the next message we send there
    /// starts a fresh chain.
    #[wasm_bindgen(js_name = noteStale)]
    pub fn note_stale(&mut self, channel_id: u32) {
        self.core.keying.note_stale(channel_id);
    }

    /// If a rotation is pending, perform it and return who needs the new key.
    /// The chain is forgotten whether or not anybody is left to tell.
    #[wasm_bindgen(js_name = takeRotationTargets)]
    pub fn take_rotation_targets(&mut self, own_user_id: u32, channel_id: u32) -> Vec<u32> {
        self.core.take_rotation_targets(own_user_id, channel_id)
    }

    #[wasm_bindgen(js_name = recordDistributed)]
    pub fn record_distributed(&mut self, channel_id: u32, user_id: u32) {
        self.core.keying.record_distributed(channel_id, user_id);
    }

    #[wasm_bindgen(js_name = hasDistributed)]
    pub fn has_distributed(&self, channel_id: u32, user_id: u32) -> bool {
        self.core.keying.has_distributed(channel_id, user_id)
    }

    #[wasm_bindgen(js_name = anyoneHoldsOurKey)]
    pub fn anyone_holds_our_key(&self, channel_id: u32) -> bool {
        self.core.keying.anyone_holds_our_key(channel_id)
    }

    #[wasm_bindgen(js_name = recordReceived)]
    pub fn record_received(&mut self, channel_id: u32, user_id: u32) {
        self.core.keying.record_received(channel_id, user_id);
    }

    /// Note who to ask for a channel's recent chat.
    #[wasm_bindgen(js_name = wantHistoryFrom)]
    pub fn want_history_from(&mut self, channel_id: u32, user_ids: Vec<u32>) {
        self.core
            .keying
            .want_history_from(channel_id, user_ids.into_iter().collect());
    }

    /// Whether we were still waiting to ask this member; consumes the intent.
    #[wasm_bindgen(js_name = takeHistoryWanted)]
    pub fn take_history_wanted(&mut self, channel_id: u32, user_id: u32) -> bool {
        self.core.keying.take_history_wanted(channel_id, user_id)
    }

    /// Who mints the channel's next media key: the lowest remaining user id, so
    /// every member elects the same one without anybody being asked.
    #[wasm_bindgen(js_name = mediaKeyMinter)]
    pub fn media_key_minter(&self, channel_id: u32) -> Option<u32> {
        self.core.keying.media_key_minter(channel_id)
    }

    // ── The live path (`voipc_crypto::channel_state`) ────────────────────
    //
    // Text channels, written once for both backends: session.ts sends and emits what
    // `LiveOut` says, as network.rs does.

    /// This connection is on the live path, from now.
    #[wasm_bindgen(js_name = liveStart)]
    pub fn live_start(&mut self) {
        self.core.keying.live_start(now_millis());
    }

    #[wasm_bindgen(js_name = liveSetMetered)]
    pub fn live_set_metered(&mut self, metered: bool) {
        self.core.keying.live_set_metered(metered);
    }

    #[wasm_bindgen(js_name = liveSetQuiet)]
    pub fn live_set_quiet(&mut self, channels: Vec<u32>, quiet: bool) {
        self.core.keying.live_set_quiet(&channels, quiet);
    }

    /// Takes over what an earlier connection of this account kept: its sessions, and what it
    /// read.
    #[wasm_bindgen(js_name = liveAdoptKept)]
    pub fn live_adopt_kept(&mut self, kept: KeptSessions) {
        self.core.live_adopt_kept(kept.inner);
    }

    /// The pages of pins are out: no key job until `livePinsIn`.
    #[wasm_bindgen(js_name = liveWaitForPins)]
    pub fn live_wait_for_pins(&mut self) {
        self.core.keying.live_wait_for_pins();
    }

    /// They came in: what waited for them, as `LiveOut`.
    #[wasm_bindgen(js_name = livePinsIn)]
    pub fn live_pins_in(&mut self, own_channel: u32) -> Result<JsValue, JsError> {
        live_out(self.core.live_pins_in(own_channel, now_millis()))
    }

    /// Whether the pages of pins are still out.
    #[wasm_bindgen(js_name = livePinsOut)]
    pub fn live_pins_out(&self) -> bool {
        self.core.keying.live_pins_out()
    }

    /// Whether this frame, as its postcard bytes, is held until they are in.
    #[wasm_bindgen(js_name = liveHoldsFrame)]
    pub fn live_holds_frame(&self, payload: &[u8]) -> bool {
        self.core.keying.live_pins_out()
            && voipc_protocol::codec::decode_server_msg(payload)
                .is_ok_and(|msg| self.core.keying.live_holds_frame(&msg))
    }

    /// A bundle came: whether the live path has something to send over a session with them.
    #[wasm_bindgen(js_name = liveBundleWanted)]
    pub fn live_bundle_wanted(&self, user_id: u32, own_room: u32) -> bool {
        self.core
            .keying
            .live_bundle_wanted(user_id, own_room, now_millis())
    }

    /// The connection ends: `[{ channel_id, expired }]`, the posts that waited, per channel.
    #[wasm_bindgen(js_name = liveEnd)]
    pub fn live_end(&mut self) -> Result<JsValue, JsError> {
        let lost: Vec<_> = self
            .core
            .keying
            .live_end()
            .into_iter()
            .map(|(channel_id, expired)| {
                serde_json::json!({ "channel_id": channel_id, "expired": expired })
            })
            .collect();
        plain(&serde_json::Value::Array(lost))
    }

    /// What this connection hands to the next: before `free`, which takes the stores.
    #[wasm_bindgen(js_name = liveKeepSessions)]
    pub fn live_keep_sessions(&mut self) -> KeptSessions {
        KeptSessions {
            inner: self.core.live_keep_sessions(now_millis()),
        }
    }

    /// The rows of a list: `[{ user_id, identity }]`, those it is news of, each with the
    /// identity its session runs on, if there is a session yet.
    #[wasm_bindgen(js_name = liveNoteRows)]
    pub fn live_note_rows(&mut self, users: JsValue) -> Result<JsValue, JsError> {
        let users: Vec<UserInfo> = serde_wasm_bindgen::from_value(users)?;
        let seen: Vec<_> = self
            .core
            .live_note_rows(&users)
            .iter()
            .map(|s| serde_json::json!({ "user_id": s.user_id, "identity": s.identity }))
            .collect();
        plain(&serde_json::Value::Array(seen))
    }

    /// A frame of the live path, as its postcard bytes: `LiveOut`.
    #[wasm_bindgen(js_name = liveFrame)]
    pub fn live_frame(&mut self, own_channel: u32, payload: &[u8]) -> Result<JsValue, JsError> {
        let msg = voipc_protocol::codec::decode_server_msg(payload)?;
        live_out(self.core.live_frame(own_channel, &msg, now_millis()))
    }

    /// A post in a text channel, as `envelope` packed it: `LiveOut`.
    #[wasm_bindgen(js_name = livePost)]
    pub fn live_post(&mut self, channel_id: u32, payload: Vec<u8>) -> Result<JsValue, JsError> {
        let out = self
            .core
            .live_post(channel_id, payload, now_millis())
            .map_err(|e| JsError::new(&e))?;
        live_out(out)
    }

    /// Each second: `LiveOut`.
    #[wasm_bindgen(js_name = liveTick)]
    pub fn live_tick(&mut self) -> Result<JsValue, JsError> {
        live_out(self.core.live_tick(now_millis()))
    }

    /// The next key frame's postcard bytes, if one may go now.
    #[wasm_bindgen(js_name = liveNextFrame)]
    pub fn live_next_frame(&mut self, in_call: bool) -> Result<Option<Vec<u8>>, JsError> {
        self.core
            .live_next_frame(now_millis(), in_call)
            .map(|frame| postcard::to_allocvec(&frame).map_err(JsError::from))
            .transpose()
    }

    #[wasm_bindgen(js_name = liveHasWork)]
    pub fn live_has_work(&self) -> bool {
        self.core.keying.live_has_work()
    }

    /// A session with `user_id` that both ends hold came up.
    #[wasm_bindgen(js_name = liveSessionUp)]
    pub fn live_session_up(&mut self, user_id: u32) {
        self.core.keying.live_session_up(user_id);
    }

    /// A kept session whose peer's key disagrees with their pin goes.
    #[wasm_bindgen(js_name = liveDropKeptSession)]
    pub fn live_drop_kept_session(&mut self, user_id: u32) -> bool {
        self.core.live_drop_kept_session(user_id)
    }

    #[wasm_bindgen(js_name = liveNoBundle)]
    pub fn live_no_bundle(&mut self, user_id: u32) {
        self.core.keying.live_no_bundle(user_id);
    }

    /// Ask for a channel's recent chat, sealed. Of `targets`, who was picked.
    #[wasm_bindgen(js_name = liveAskHistory)]
    pub fn live_ask_history(&mut self, channel_id: u32, targets: Vec<u32>) -> Vec<u32> {
        self.core
            .keying
            .live_ask_history(channel_id, &targets, now_millis())
    }

    /// An answer sealed in the session the ask came through, as postcard bytes. The
    /// messages cross as JSON text, for `historyPayload`'s reason.
    #[wasm_bindgen(js_name = liveSealAnswer)]
    pub fn live_seal_answer(
        &mut self,
        channel_id: u32,
        target: u32,
        messages_json: &str,
    ) -> Result<Vec<u8>, JsError> {
        let messages: serde_json::Value = serde_json::from_str(messages_json)
            .map_err(|e| JsError::new(&format!("history messages are not JSON: {e}")))?;
        let frame = self
            .core
            .live_seal_answer(channel_id, target, &messages, now_millis())
            .map_err(js_err)?;
        Ok(postcard::to_allocvec(&frame)?)
    }

    /// Whether an answer from `from` is one we asked for, which it uses up.
    #[wasm_bindgen(js_name = liveAnswerWanted)]
    pub fn live_answer_wanted(&mut self, channel_id: u32, from: u32) -> bool {
        self.core
            .keying
            .live_answer_wanted(channel_id, from, now_millis())
    }

    /// A plain ask went for this channel (the new-member wait refuses a sealed one).
    #[wasm_bindgen(js_name = liveNoteAsked)]
    pub fn live_note_asked(&mut self, channel_id: u32, from: u32) {
        self.core
            .keying
            .live_note_asked(channel_id, from, now_millis());
    }

    /// Whether the relay's "not delivered" is about a hand-off, which nobody is to see.
    #[wasm_bindgen(js_name = liveUndeliveredWasSealed)]
    pub fn live_undelivered_was_sealed(&mut self, target: u32) -> bool {
        self.core
            .keying
            .live_undelivered_was_sealed(target, now_millis())
    }

    /// A person's answer to `key-job-ask`: `LiveOut`.
    #[wasm_bindgen(js_name = liveAnswerJob)]
    pub fn live_answer_job(&mut self, channel_id: u32, go: bool) -> Result<JsValue, JsError> {
        live_out(self.core.live_answer_job(channel_id, go, now_millis()))
    }

    // ── The group epoch key (`gk`, plan 3i) ──────────────────────────────
    //
    // `voipc_crypto::group_state`, written once for both backends: session.ts sends and
    // emits what `GkOut` says, as network.rs does. Frames cross as postcard bytes.

    /// `GroupKeys`: `GkOut`. `run` is its 16 bytes, `clock` its seconds; `kept`: what an
    /// earlier connection to this relay kept in this page; `mirror`: what this browser kept
    /// of a signed-in account's counters past its pages (`gkMirror`'s bytes, gk-mirror.ts).
    #[wasm_bindgen(js_name = gkStart)]
    #[allow(clippy::too_many_arguments)]
    pub fn gk_start(
        &mut self,
        on: bool,
        run: &[u8],
        clock: f64,
        help: bool,
        visible: bool,
        in_call: bool,
        kept: Option<KeptGk>,
        mirror: Option<Vec<u8>>,
    ) -> Result<JsValue, JsError> {
        let run: [u8; 16] = run
            .try_into()
            .map_err(|_| JsError::new("a relay run is 16 bytes"))?;
        let start = gk::Start {
            on,
            run,
            clock: clock as u64,
            help,
            visible,
            in_call,
            local: kept.map(|k| k.local),
            mirror,
        };
        gk_out(self.core.gk_start(start).map_err(js_err)?)
    }

    /// A channel we are in, followed or stood in: `GkOut`.
    #[wasm_bindgen(js_name = gkTrack)]
    pub fn gk_track(
        &mut self,
        channel_id: u32,
        text: bool,
        log: &str,
        anonymous: bool,
        hide_members: bool,
        viewer_admin: bool,
    ) -> Result<JsValue, JsError> {
        gk_out(
            self.core
                .gk
                .track(channel_id, text, log, anonymous, hide_members, viewer_admin),
        )
    }

    #[wasm_bindgen(js_name = gkUntrack)]
    pub fn gk_untrack(&mut self, channel_id: u32) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.untrack(channel_id))
    }

    /// `TextJoined` refused `channel_id`: posts that waited for it are dropped, told why.
    #[wasm_bindgen(js_name = gkJoinRefused)]
    pub fn gk_join_refused(&mut self, channel_id: u32) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.join_refused(channel_id))
    }

    /// A frame `isGkFrame` named, as its postcard bytes: `GkOut`.
    #[wasm_bindgen(js_name = gkFrame)]
    pub fn gk_frame(&mut self, payload: &[u8]) -> Result<JsValue, JsError> {
        gk_out(self.core.gk_frame(payload).map_err(js_err)?)
    }

    /// A post of ours, as `envelope` packed it, under its message id (hex): `GkOut`. With
    /// `log` (the channel's, "" for none) its kept copy is filed once it goes.
    #[wasm_bindgen(js_name = gkPost)]
    pub fn gk_post(
        &mut self,
        channel_id: u32,
        message_id: &str,
        envelope: Vec<u8>,
        log: String,
        ttl_secs: Option<u32>,
    ) -> Result<JsValue, JsError> {
        let post_id =
            unhex16(message_id).ok_or_else(|| JsError::new("a message id is 32 hex digits"))?;
        gk_out(
            self.core
                .gk_post(channel_id, post_id, envelope, log, ttl_secs),
        )
    }

    /// Each second: `GkOut`.
    #[wasm_bindgen(js_name = gkTick)]
    pub fn gk_tick(&mut self) -> Result<JsValue, JsError> {
        gk_out(self.core.gk_tick())
    }

    /// Media came in voice room `channel_id` that does not open: its keys asked again, as
    /// `GkOut`.
    #[wasm_bindgen(js_name = gkVoiceUnreadable)]
    pub fn gk_voice_unreadable(&mut self, channel_id: u32) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.voice_unreadable(channel_id))
    }

    /// After the account's own calls: what they said for the group key, as `GkOut`.
    #[wasm_bindgen(js_name = gkNews)]
    pub fn gk_news(&mut self) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.news())
    }

    /// The keyholder lines a list named a holder in for the first time since the last call,
    /// to tell again: `[{ name, payload }]` (A-1).
    #[wasm_bindgen(js_name = gkAgain)]
    pub fn gk_again(&mut self) -> Result<JsValue, JsError> {
        let again: Vec<_> = self
            .core
            .gk
            .again()
            .into_iter()
            .map(|(name, payload)| serde_json::json!({ "name": name, "payload": payload }))
            .collect();
        plain(&serde_json::Value::Array(again))
    }

    /// The keyholder's next upload's postcard bytes.
    #[wasm_bindgen(js_name = gkNextFrame)]
    pub fn gk_next_frame(&mut self, in_call: bool) -> Option<Vec<u8>> {
        self.core.gk.next_frame(in_call)
    }

    /// One step of the keyholder's build, at most `budget_ms`: `GkOut`, or undefined when
    /// no build waits.
    #[wasm_bindgen(js_name = gkBuildStep)]
    pub fn gk_build_step(&mut self, budget_ms: f64) -> Result<JsValue, JsError> {
        match self.core.gk.build_step(budget_ms) {
            Some(out) => gk_out(out),
            None => Ok(JsValue::UNDEFINED),
        }
    }

    /// "Help hold keys", switched live: `GkOut`.
    #[wasm_bindgen(js_name = gkSetVolunteer)]
    pub fn gk_set_volunteer(&mut self, on: bool) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.set_volunteer(on))
    }

    /// The page shown or hidden, a call begun or ended: `GkOut`.
    #[wasm_bindgen(js_name = gkVisibility)]
    pub fn gk_visibility(&mut self, visible: bool, in_call: bool) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.visibility(visible, in_call))
    }

    /// `GkOut.voice`: the room's keys into `keys` (its group-key mode). Whether it took any.
    #[wasm_bindgen(js_name = gkVoiceInto)]
    pub fn gk_voice_into(&mut self, keys: &mut MediaKeys, own_channel: u32) -> bool {
        self.core.gk.voice_into(&mut keys.inner, own_channel)
    }

    /// `UserLeft`, for the names the group key's events carry.
    #[wasm_bindgen(js_name = gkUserLeft)]
    pub fn gk_user_left(&mut self, user_id: u32, channel_id: u32) {
        self.core.gk.roster.left(user_id, channel_id);
    }

    /// The connection ends: `GkOut` (the posts given up).
    #[wasm_bindgen(js_name = gkEnd)]
    pub fn gk_end(&mut self) -> Result<JsValue, JsError> {
        gk_out(self.core.gk.end())
    }

    /// What the next connection to this relay takes over, in this page: before `free`.
    #[wasm_bindgen(js_name = gkKeep)]
    pub fn gk_keep(&self) -> Option<KeptGk> {
        self.core.gk.keep().map(|local| KeptGk { local })
    }

    /// A signed-in account's seat-key counters this page checked or raised, for this browser
    /// to keep past the page (dive 1 F1): bytes for `gkStart`'s `mirror`, or undefined for a
    /// guest and when nothing moved since they were last handed out. After `gkEnd` too.
    #[wasm_bindgen(js_name = gkMirror)]
    pub fn gk_mirror(&mut self) -> Option<Vec<u8>> {
        self.core.gk.mirror()
    }
}

/// What to write over a kept copy of an account's counters with ours (`gkMirror`'s bytes):
/// the two as one, the higher of each standing, so another tab's are not lost; ours alone over
/// one that does not read; undefined (write nothing) over another relay's or account's, or
/// one a newer VoIPC wrote (`gk::mirror_merge`).
#[wasm_bindgen(js_name = gkMirrorMerge)]
pub fn gk_mirror_merge(stored: &[u8], ours: &[u8]) -> Option<Vec<u8>> {
    gk::mirror_merge(stored, ours)
}

/// The group key's floors, between one connection to a relay and its next in this page
/// (plan 3d: the browser keeps floors for the page's life, signed in or not).
#[wasm_bindgen]
pub struct KeptGk {
    local: voipc_crypto::group_state::LocalGk,
}

/// Whether a server frame (its postcard bytes) is one of the group key's: `gkFrame` takes
/// it as it is, undecoded.
#[wasm_bindgen(js_name = isGkFrame)]
pub fn is_gk_frame(payload: &[u8]) -> bool {
    gk::is_gk_frame(payload)
}

/// A keyholder's build costs (tools/gk-wasm-bench.mjs): one bench step as JSON. Only a build
/// made with `VOIPC_GK_BENCH` set runs it; in any other it throws and carries no bench code.
#[wasm_bindgen(js_name = gkBench)]
pub fn gk_bench(op: &str, arg: u32, budget_ms: f64) -> Result<String, JsError> {
    gk_bench::run(op, arg, budget_ms).map_err(|e| JsError::new(&e))
}

/// `gk::Out` for the page: `{ seen: { user_id, account, name }[], send: Uint8Array[], emit:
/// { name, payload }[], voice: boolean, build: boolean, held: boolean, kept: boolean }`.
fn gk_out(out: gk::Out) -> Result<JsValue, JsError> {
    let send = js_sys::Array::new();
    for frame in &out.send {
        send.push(&uint8array(&postcard::to_allocvec(frame)?));
    }
    let emit: Vec<_> = out
        .emit
        .iter()
        .map(|(name, payload)| serde_json::json!({ "name": name, "payload": payload }))
        .collect();
    let seen: Vec<_> = out
        .seen
        .iter()
        .map(|(user_id, account, name)| {
            serde_json::json!({ "user_id": user_id, "account": account, "name": name })
        })
        .collect();
    Ok(js_object(&[
        ("seen", plain(&serde_json::Value::Array(seen))?),
        ("send", send.into()),
        ("emit", plain(&serde_json::Value::Array(emit))?),
        ("voice", JsValue::from_bool(out.voice)),
        ("build", JsValue::from_bool(out.build)),
        ("held", JsValue::from_bool(out.held)),
        ("kept", JsValue::from_bool(out.kept)),
    ]))
}

/// Sessions with accounts, between one connection of an account to a server and its next,
/// and what was read on it. They stay in this page's memory (`voipc_crypto::KeptSessions`).
#[wasm_bindgen]
pub struct KeptSessions {
    inner: voipc_crypto::KeptSessions,
}

/// A JSON value as plain JS objects: by default an object comes out as a `Map`.
fn plain(v: &serde_json::Value) -> Result<JsValue, JsError> {
    Ok(v.serialize(&serde_wasm_bindgen::Serializer::json_compatible())?)
}

/// `LiveOut` for the page: `{ send: Uint8Array[], emit: { name, payload }[], seen: { user_id,
/// account, name, identity }[], check: { user_id, key }[], made: number[], gone: number[],
/// entered: number[], gated: number[], gated_people: number[][], work: boolean }`.
fn live_out(out: voipc_crypto::LiveOut) -> Result<JsValue, JsError> {
    let send = js_sys::Array::new();
    for frame in &out.send {
        send.push(&uint8array(&postcard::to_allocvec(frame)?));
    }
    let emit: Vec<_> = out
        .emit
        .iter()
        .map(|(name, payload)| serde_json::json!({ "name": name, "payload": payload }))
        .collect();
    let seen: Vec<_> = out
        .seen
        .iter()
        .map(|s| {
            serde_json::json!({
                "user_id": s.user_id,
                "account": s.account,
                "name": s.name,
                "identity": s.identity,
            })
        })
        .collect();
    let check: Vec<_> = out
        .check
        .iter()
        .map(|(user_id, key)| serde_json::json!({ "user_id": user_id, "key": key }))
        .collect();
    Ok(js_object(&[
        ("send", send.into()),
        ("emit", plain(&serde_json::Value::Array(emit))?),
        ("seen", plain(&serde_json::Value::Array(seen))?),
        ("check", plain(&serde_json::Value::Array(check))?),
        ("made", js_sys::Uint32Array::from(&out.made[..]).into()),
        ("gone", js_sys::Uint32Array::from(&out.gone[..]).into()),
        (
            "entered",
            js_sys::Uint32Array::from(&out.entered[..]).into(),
        ),
        ("gated", js_sys::Uint32Array::from(&out.gated[..]).into()),
        ("gated_people", plain(&serde_json::json!(out.gated_people))?),
        ("work", JsValue::from_bool(out.work)),
    ]))
}

/// A direct message's plaintext, if it is a history hand-off, before anything could show it:
/// `{ ask: channelId }`, `{ answer: channelId, messages }` or `{ unreadable: true }`.
#[wasm_bindgen(js_name = openSealed)]
pub fn open_sealed(plaintext: &[u8]) -> JsValue {
    use voipc_crypto::Sealed;
    match voipc_crypto::open_sealed(plaintext) {
        None => JsValue::UNDEFINED,
        Some(Sealed::Ask { channel_id }) => js_object(&[("ask", JsValue::from(channel_id))]),
        Some(Sealed::Answer {
            channel_id,
            messages,
        }) => js_object(&[
            ("answer", JsValue::from(channel_id)),
            ("messages", as_js(Some(messages))),
        ]),
        Some(Sealed::Unreadable) => js_object(&[("unreadable", JsValue::TRUE)]),
    }
}

// ── Message envelopes and history payloads ───────────────────────────────

/// How many control messages a second one connection may send. The server
/// charges a token per frame and drops what cannot pay, so we stay under it.
#[wasm_bindgen(js_name = controlMsgsPerSec)]
pub fn control_msgs_per_sec() -> u32 {
    voipc_protocol::codec::CONTROL_MSGS_PER_SEC
}

/// Frames a host holds for the pages of pins, the oldest going past this.
#[wasm_bindgen(js_name = pinHeldMost)]
pub fn pin_held_most() -> usize {
    voipc_crypto::channel_state::PIN_HELD_MOST
}

/// Largest opaque blob the relay will re-wrap and forward.
#[wasm_bindgen(js_name = maxRelayCiphertext)]
pub fn max_relay_ciphertext() -> usize {
    voipc_protocol::codec::MAX_RELAY_CIPHERTEXT
}

/// Whether a channel post of `len` envelope bytes, sealed as it goes (`under_key`: an
/// `EpochPost`; else the old path's `SendEncryptedChannelMessage`), stays within what the relay
/// takes (`EarlyPost::fits`, the group key's own rule). The page sends none past it, and
/// marks its row as not sent.
#[wasm_bindgen(js_name = postFits)]
pub fn post_fits(len: usize, under_key: bool) -> bool {
    voipc_crypto::group_state::EarlyPost::fits(len, under_key)
}

/// The most a channel post's ciphertext may be (`EarlyPost::MAX_SEALED`).
#[wasm_bindgen(js_name = maxPostSealed)]
pub fn max_post_sealed() -> usize {
    voipc_crypto::group_state::EarlyPost::MAX_SEALED
}

/// Of the members who offer a channel's recent chat, the few actually asked —
/// picked at random, so a whole server reconnecting does not aim every request
/// at the same two or three people.
#[wasm_bindgen(js_name = pickHistorySources)]
pub fn pick_history_sources(sharers: Vec<u32>) -> Vec<u32> {
    voipc_crypto::pick_history_sources(&sharers)
        .into_iter()
        .collect()
}

/// A fresh message id: 16 random bytes, hex.
#[wasm_bindgen(js_name = newMessageId)]
pub fn new_message_id() -> String {
    voipc_crypto::new_message_id()
}

/// Pack a message so it carries what the server never sees: the id, the
/// destruction timer in seconds (0 or absent for a message with no timer),
/// the ids of the message it answers and of its thread, and the file it
/// carries, as JSON text (`FileRef`); a forwarded message's label
/// (`{name, at}`), or an event (`{kind, target, emoji?, on?}`), as JSON text
/// too. Throws for any of them that does not check, rather than send what a
/// reader would take for something else (the desktop's `checked_extras`).
// One argument per part, as the JS side names them
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen(js_name = envelope)]
pub fn envelope(
    id: &str,
    text: &str,
    ttl_secs: Option<u32>,
    reply: Option<String>,
    thread: Option<String>,
    file: Option<String>,
    fwd: Option<String>,
    event: Option<String>,
) -> Result<Vec<u8>, JsError> {
    fn parse<T>(
        json: Option<String>,
        check: impl Fn(&serde_json::Value) -> Option<T>,
        what: &str,
    ) -> Result<Option<T>, JsError> {
        json.map(|j| {
            serde_json::from_str::<serde_json::Value>(&j)
                .ok()
                .and_then(|v| check(&v))
                .ok_or_else(|| JsError::new(&format!("invalid {what}")))
        })
        .transpose()
    }
    Ok(voipc_crypto::envelope_with(
        id,
        text,
        ttl_secs,
        &voipc_crypto::Extras {
            reply,
            thread,
            file: parse(file, voipc_crypto::FileRef::checked, "file")?,
            fwd: parse(fwd, voipc_crypto::Forwarded::checked, "fwd")?,
            event: parse(
                event,
                |v| v.as_object().and_then(voipc_crypto::ChatEvent::checked),
                "event",
            )?,
        },
    ))
}

/// A value as JS has it, through JSON: a shape serde writes, read back by
/// the page as a plain object.
fn as_js<T: serde::Serialize>(v: Option<T>) -> JsValue {
    v.and_then(|v| serde_json::to_string(&v).ok())
        .and_then(|j| js_sys::JSON::parse(&j).ok())
        .unwrap_or(JsValue::NULL)
}

/// `{ id: string | null, text: string, ttl_secs: number | null,
/// reply_to: string | null, thread: string | null, file: FileRef | null,
/// fwd: {name, at, report?} | null, event: {kind, target, emoji?, on?} | null }` from a
/// received message.
#[wasm_bindgen(js_name = openEnvelope)]
pub fn open_envelope(plaintext: &[u8]) -> JsValue {
    let m = voipc_crypto::open_envelope(plaintext);
    js_object(&[
        (
            "id",
            m.id.map(|s| JsValue::from_str(&s)).unwrap_or(JsValue::NULL),
        ),
        ("text", JsValue::from_str(&m.text)),
        (
            "ttl_secs",
            m.ttl_secs
                .map(|t| JsValue::from_f64(t as f64))
                .unwrap_or(JsValue::NULL),
        ),
        (
            "reply_to",
            m.extras
                .reply
                .map(|s| JsValue::from_str(&s))
                .unwrap_or(JsValue::NULL),
        ),
        (
            "thread",
            m.extras
                .thread
                .map(|s| JsValue::from_str(&s))
                .unwrap_or(JsValue::NULL),
        ),
        ("file", as_js(m.extras.file)),
        ("fwd", as_js(m.extras.fwd)),
        ("event", as_js(m.extras.event)),
    ])
}

/// Pack a channel's recent chat for one member, with the channel bound inside
/// the ciphertext rather than left to the envelope the server writes.
///
/// The messages cross as JSON text rather than as a JS value, in both
/// directions. A chat message has no fixed shape here — it is whatever the
/// sender's client stores — and `serde_wasm_bindgen` cannot carry a shapeless
/// object either way: reading one gives an empty map, and writing one gives a
/// JS `Map` that nothing on the other side treats as a message. Both failures
/// are silent, and the second is a whole conversation quietly discarded field
/// by field.
#[wasm_bindgen(js_name = historyPayload)]
pub fn history_payload(channel_id: u32, messages_json: &str) -> Result<Vec<u8>, JsError> {
    let messages: serde_json::Value = serde_json::from_str(messages_json)
        .map_err(|e| JsError::new(&format!("history messages are not JSON: {e}")))?;
    Ok(voipc_crypto::history_payload(channel_id, &messages))
}

/// The messages in a hand-off as JSON text, refusing one that names a
/// different channel than the server said it arrived in.
#[wasm_bindgen(js_name = openHistoryPayload)]
pub fn open_history_payload(channel_id: u32, payload: &[u8]) -> Result<String, JsError> {
    let messages = voipc_crypto::open_history_payload(channel_id, payload).map_err(js_err)?;
    Ok(serde_json::Value::Array(messages).to_string())
}

// ── Files ────────────────────────────────────────────────────────────────

/// `{ hash, key, size, z, blob }`: `plain` sealed under a fresh key
/// (`voipc_crypto::file`). `hash` is the blob id that the relay keeps `blob`
/// under; `key`, `size` and `z` travel only inside the end-to-end message.
/// The hash and the key are hex, the form the message carries them in. With
/// `compress`, the file is deflated first where that saves a tenth or more.
#[wasm_bindgen(js_name = sealFile)]
pub fn seal_file(plain: &[u8], compress: bool) -> Result<JsValue, JsValue> {
    let (meta, blob) = voipc_crypto::file::seal(plain, compress).map_err(file_error)?;
    Ok(js_object(&[
        ("hash", JsValue::from_str(&meta.hash_hex())),
        ("key", JsValue::from_str(&meta.key_hex())),
        ("size", JsValue::from_f64(meta.size as f64)),
        ("z", JsValue::from_bool(meta.deflated)),
        ("blob", uint8array(&blob)),
    ]))
}

/// `{ host, key, reader, through }` of the developer's inbox, or `null` when this build sends no reports.
#[wasm_bindgen(js_name = feedbackInbox)]
pub fn feedback_inbox() -> JsValue {
    voipc_crypto::feedback::INBOX.map_or(JsValue::NULL, |inbox| {
        js_object(&[
            ("host", JsValue::from_str(inbox.host)),
            ("key", JsValue::from_str(inbox.key)),
            ("reader", JsValue::from_str(inbox.reader)),
            (
                "through",
                inbox.through.map_or(JsValue::NULL, JsValue::from_str),
            ),
        ])
    })
}

/// `{ bytes, reference }`: a problem report sealed to the inbox's `key`.
#[wasm_bindgen(js_name = sealFeedback)]
pub fn seal_feedback(key: &str, text: &str) -> Result<JsValue, JsError> {
    let sealed = voipc_crypto::feedback::seal(key, text)?;
    Ok(js_object(&[
        ("bytes", uint8array(&sealed.bytes)),
        ("reference", JsValue::from_str(&sealed.reference)),
    ]))
}

/// The file out of `blob`, checked against what its message claims. Throws
/// an Error named after the `FileError`: `NotThisFile` when the blob is not
/// the one `hash` names, and the others when the sender's file itself will
/// never open.
#[wasm_bindgen(js_name = openFile)]
pub fn open_file(
    hash: &str,
    key: &str,
    size: f64,
    z: bool,
    blob: &[u8],
) -> Result<Vec<u8>, JsValue> {
    let meta = file_meta(hash, key, size, z).map_err(file_error)?;
    voipc_crypto::file::open(&meta, blob).map_err(file_error)
}

/// What a file message claims, as JS hands it over. The size arrives as a JS
/// number and is checked to be a whole one in range here, because
/// wasm-bindgen would wrap one too large for an integer parameter rather than
/// refuse it; the rest is `FileMeta::from_parts`.
pub fn file_meta(
    hash: &str,
    key: &str,
    size: f64,
    deflated: bool,
) -> Result<voipc_crypto::file::FileMeta, FileError> {
    if size > voipc_crypto::file::MAX_FILE_PLAIN as f64 {
        return Err(FileError::TooLarge);
    }
    // NaN fails this too: its fraction is NaN.
    if size.fract() != 0.0 || size < 0.0 {
        return Err(FileError::Malformed);
    }
    voipc_crypto::file::FileMeta::from_parts(hash, key, size as u64, deflated)
}

/// A JS Error whose `name` is the `FileError`'s, so a caller can tell a fetch
/// worth repeating from a file that will never open without reading the text.
fn file_error(e: FileError) -> JsValue {
    let err = js_sys::Error::new(&e.to_string());
    err.set_name(e.name());
    err.into()
}

// ── Media keys and packets ───────────────────────────────────────────────

/// The media keys held for the channel we are in: the one we encrypt with, the
/// one before it, and our own nonce prefix (`voipc_crypto::MediaKeyRing`).
///
/// A ring rather than one key because a member leaving re-keys the channel, and
/// a packet already in flight still names the generation before.
///
/// In a room under the group epoch key (`SignalClient.gkVoiceInto`) nothing is minted or
/// handed out: ours and every sender's own come from the room's epoch key, and the packet
/// exports below look a received packet's key up by its sender (`MediaKeyRing::get_for`).
#[wasm_bindgen]
pub struct MediaKeys {
    inner: voipc_crypto::MediaKeyRing,
}

impl Default for MediaKeys {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen]
impl MediaKeys {
    #[wasm_bindgen(constructor)]
    pub fn new() -> MediaKeys {
        Self {
            inner: voipc_crypto::MediaKeyRing::default(),
        }
    }

    /// Mint a generation of our own — the first member of a channel, or the
    /// member elected to re-key after somebody left.
    pub fn generate(&mut self, channel_id: u32, key_id: u16, minter: u32) -> Result<bool, JsError> {
        let key = voipc_crypto::MediaKey::generate(channel_id, key_id, minter).map_err(js_err)?;
        Ok(self.inner.install(key, channel_id))
    }

    /// Install a key received over a Signal session. Returns whether it
    /// superseded what we held — a later generation always does, and within
    /// one generation the lower minter does.
    ///
    /// `own_channel` is the room we are standing in. The channel named inside
    /// the key is the sender's claim, and one naming anywhere else is refused:
    /// `has_channel` gates sending, receiving and passing the key on, so
    /// believing it would leave us silent and deaf at once.
    pub fn install(&mut self, data: &[u8], own_channel: u32) -> Result<bool, JsError> {
        let key = voipc_crypto::MediaKey::from_bytes(data).map_err(js_err)?;
        Ok(self.inner.install(key, own_channel))
    }

    /// The generation after the one we hold. Wraps: `key_id` is a counter, not
    /// a limit, or a member could send the last one on the way out and freeze
    /// the channel on the key they walked away with.
    #[wasm_bindgen(js_name = nextKeyId)]
    pub fn next_key_id(&self) -> Option<u16> {
        self.inner.current().map(|k| k.next_key_id())
    }

    /// The key we encrypt with, serialized to hand to another member.
    #[wasm_bindgen(js_name = toBytes)]
    pub fn to_bytes(&self) -> Option<Vec<u8>> {
        self.inner.current().map(|k| k.to_bytes())
    }

    /// Whether we hold a key for this channel at all.
    /// The generation to mint next for a channel: the one after ours, or the
    /// channel's first where we hold no key — see `MediaKeyRing::next_generation`.
    #[wasm_bindgen(js_name = nextGeneration)]
    pub fn next_generation(&self, channel_id: u32) -> u16 {
        self.inner.next_generation(channel_id)
    }

    #[wasm_bindgen(js_name = hasChannel)]
    pub fn has_channel(&self, channel_id: u32) -> bool {
        self.inner.has_channel(channel_id)
    }

    pub fn clear(&mut self) {
        self.inner.clear();
    }

    #[wasm_bindgen(getter, js_name = channelId)]
    pub fn channel_id(&self) -> Option<u32> {
        self.inner.current().map(|k| k.channel_id)
    }

    #[wasm_bindgen(getter, js_name = keyId)]
    pub fn key_id(&self) -> Option<u16> {
        self.inner.current().map(|k| k.key_id)
    }
}

/// Encrypted voice packet (0x05); the AAD channel id comes from the key.
#[wasm_bindgen(js_name = buildVoicePacket)]
pub fn build_voice_packet(
    keys: &MediaKeys,
    session_id: u32,
    sequence: u32,
    opus: &[u8],
) -> Result<Vec<u8>, JsError> {
    media::build_voice_packet(&keys.inner, session_id, sequence, opus).map_err(js_err)
}

#[wasm_bindgen(js_name = buildEotPacket)]
pub fn build_eot_packet(session_id: u32, sequence: u32) -> Vec<u8> {
    media::build_eot_packet(session_id, sequence)
}

#[wasm_bindgen(js_name = buildPingPacket)]
pub fn build_ping_packet(session_id: u32, sequence: u32) -> Vec<u8> {
    media::build_ping_packet(session_id, sequence)
}

/// `{ packet_type, session_id, sequence }` of an EOT (0x02), Ping (0x03) or
/// Pong (0x04) packet. Encrypted voice goes through `decryptVoicePacket`.
#[wasm_bindgen(js_name = parseVoiceHeader)]
pub fn parse_voice_header(data: &[u8]) -> Result<JsValue, JsError> {
    let info = media::parse_voice_packet(None, 0, data).map_err(js_err)?;
    Ok(voice_info_object(&info))
}

/// `{ packet_type, session_id, sequence, opus }` from an encrypted voice
/// packet (0x05) decrypted with its sender's key; any other type is an error.
#[wasm_bindgen(js_name = decryptVoicePacket)]
pub fn decrypt_voice_packet(
    keys: &mut MediaKeys,
    channel_id: u32,
    data: &[u8],
) -> Result<JsValue, JsError> {
    let info =
        media::parse_voice_packet(Some(&mut keys.inner), channel_id, data).map_err(js_err)?;
    if info.opus.is_none() {
        return Err(JsError::new("not an encrypted voice packet"));
    }
    Ok(voice_info_object(&info))
}

/// Encrypted position beacon (0x06) for the room's "sync my position".
#[wasm_bindgen(js_name = buildPositionPacket)]
pub fn build_position_packet(
    keys: &MediaKeys,
    session_id: u32,
    sequence: u32,
    x: f32,
    y: f32,
    z: f32,
) -> Result<Vec<u8>, JsError> {
    media::build_position_packet(&keys.inner, session_id, sequence, x, y, z).map_err(js_err)
}

/// `{ session_id, x, y, z }` from a position beacon decrypted with its sender's key.
#[wasm_bindgen(js_name = decryptPositionPacket)]
pub fn decrypt_position_packet(
    keys: &mut MediaKeys,
    channel_id: u32,
    data: &[u8],
) -> Result<JsValue, JsError> {
    let info = media::parse_position_packet(&mut keys.inner, channel_id, data).map_err(js_err)?;
    Ok(js_object(&[
        ("session_id", JsValue::from(info.session_id)),
        ("x", JsValue::from(info.x)),
        ("y", JsValue::from(info.y)),
        ("z", JsValue::from(info.z)),
    ]))
}

fn voice_info_object(info: &media::VoiceInfo) -> JsValue {
    let mut fields = vec![
        ("packet_type", JsValue::from(info.packet_type)),
        ("session_id", JsValue::from(info.session_id)),
        ("sequence", JsValue::from(info.sequence)),
    ];
    if let Some(opus) = &info.opus {
        fields.push(("opus", uint8array(opus)));
    }
    js_object(&fields)
}

/// Encrypted screen-share audio packet (0x15) for one Opus frame of the
/// desktop audio a browser sharer captured.
#[wasm_bindgen(js_name = buildScreenAudioPacket)]
pub fn build_screen_audio_packet(
    keys: &MediaKeys,
    session_id: u32,
    sequence: u32,
    timestamp: u32,
    opus: &[u8],
) -> Result<Vec<u8>, JsError> {
    media::build_screen_audio_packet(&keys.inner, session_id, sequence, timestamp, opus)
        .map_err(js_err)
}

/// One encoded video frame as the body of its per-frame stream: encrypted
/// fragments, each behind a `u16` big-endian length. Write it to one
/// unidirectional WebTransport stream and close it.
#[wasm_bindgen(js_name = buildVideoFrameStream)]
pub fn build_video_frame_stream(
    keys: &MediaKeys,
    session_id: u32,
    frame_id: u32,
    timestamp: u32,
    is_keyframe: bool,
    frame: &[u8],
) -> Result<Vec<u8>, JsError> {
    media::build_video_frame_stream(
        &keys.inner,
        session_id,
        frame_id,
        timestamp,
        is_keyframe,
        frame,
    )
    .map_err(js_err)
}

/// A camera's frame (protocol 28) as the body of its own stream, as `buildVideoFrameStream`
/// for a share's, on the camera's packet types (0x16/0x17).
#[wasm_bindgen(js_name = buildCameraFrameStream)]
pub fn build_camera_frame_stream(
    keys: &MediaKeys,
    session_id: u32,
    frame_id: u32,
    timestamp: u32,
    is_keyframe: bool,
    frame: &[u8],
) -> Result<Vec<u8>, JsError> {
    media::build_camera_frame_stream(
        &keys.inner,
        session_id,
        frame_id,
        timestamp,
        is_keyframe,
        frame,
    )
    .map_err(js_err)
}

/// Who a voice (0x05) or share sound (0x15) packet says it is from, by its header alone:
/// for one that did not open. 0: neither.
#[wasm_bindgen(js_name = mediaSender)]
pub fn media_sender(data: &[u8]) -> u32 {
    media::media_sender(data)
}

/// `{ session_id, sequence, timestamp, opus }` from an encrypted screen-share
/// audio packet (0x15).
#[wasm_bindgen(js_name = parseScreenAudioPacket)]
pub fn parse_screen_audio_packet(
    keys: &mut MediaKeys,
    channel_id: u32,
    data: &[u8],
) -> Result<JsValue, JsError> {
    let info =
        media::parse_screen_audio_packet(&mut keys.inner, channel_id, data).map_err(js_err)?;
    Ok(js_object(&[
        ("session_id", JsValue::from(info.session_id)),
        ("sequence", JsValue::from(info.sequence)),
        ("timestamp", JsValue::from(info.timestamp)),
        ("opus", uint8array(&info.opus)),
    ]))
}

/// Reassembles encrypted video fragments into whole frames, in frame id order: a share's
/// (0x13/0x14), or with `camera()` one sender's camera (0x16/0x17).
#[wasm_bindgen]
#[derive(Default)]
pub struct VideoAssembler {
    core: media::VideoAssemblerCore,
}

/// `[{ frame: Uint8Array, is_keyframe, timestamp, gap_before }]`, in frame id order.
fn assembled_frames(frames: &[voipc_protocol::video::AssembledFrame]) -> JsValue {
    let out = js_sys::Array::new();
    for f in frames {
        out.push(&js_object(&[
            ("frame", uint8array(&f.data)),
            ("is_keyframe", JsValue::from_bool(f.is_keyframe)),
            ("timestamp", JsValue::from(f.timestamp)),
            ("gap_before", JsValue::from_bool(f.gap_before)),
        ]));
    }
    out.into()
}

#[wasm_bindgen]
impl VideoAssembler {
    #[wasm_bindgen(constructor)]
    pub fn new() -> VideoAssembler {
        Self::default()
    }

    /// One sender's camera's (protocol 28): it takes only 0x16/0x17.
    pub fn camera() -> VideoAssembler {
        VideoAssembler {
            core: media::VideoAssemblerCore::camera(),
        }
    }

    /// One fragment at `now_ms` (`performance.now()`):
    /// `{ is_keyframe, frames: [{ frame, is_keyframe, timestamp, gap_before }] }`.
    pub fn push(
        &mut self,
        keys: &mut MediaKeys,
        channel_id: u32,
        data: &[u8],
        now_ms: f64,
    ) -> Result<JsValue, JsError> {
        let result = self
            .core
            .push(&mut keys.inner, channel_id, data, now_ms.max(0.0) as u64)
            .map_err(js_err)?;
        Ok(js_object(&[
            ("is_keyframe", JsValue::from_bool(result.is_keyframe)),
            ("frames", assembled_frames(&result.frames)),
        ]))
    }

    /// The frames that waited past the reorder wait by `now_ms`.
    pub fn poll(&mut self, now_ms: f64) -> JsValue {
        assembled_frames(&self.core.poll(now_ms.max(0.0) as u64))
    }

    /// When `poll` has frames to give up waiting for (ms on the `push` clock), or undefined.
    pub fn deadline(&self) -> Option<f64> {
        self.core.deadline().map(|at| at as f64)
    }

    pub fn reset(&mut self) {
        self.core.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voipc_protocol::pool::EdgeViewMsg;

    /// The browser's hello is the native app's, byte for byte, and the frozen bytes
    /// tests/golden.rs and transport.test.ts pin.
    #[test]
    fn a_viewer_hello_from_wasm_is_the_native_one() {
        for ticket in [vec![], vec![1, 2, 3], vec![0xff; pool::MAX_TICKET_BYTES]] {
            assert_eq!(
                encode_viewer_hello(ticket.clone()).unwrap(),
                pool::encode_viewer_msg(&ViewerMsg::Hello { ticket }).unwrap()
            );
        }
        assert_eq!(
            encode_viewer_hello(vec![1, 2, 3]).unwrap(),
            [0, 0, 0, 5, 0, 3, 1, 2, 3]
        );
    }

    /// What `decodeEdgeViewMsg` reads is what an edge writes, in the externally tagged form
    /// serde gives JS (serde_json stands in for serde_wasm_bindgen, which needs a browser).
    #[test]
    fn an_edge_answer_decodes_to_what_transport_ts_reads() {
        for (msg, js) in [
            (EdgeViewMsg::Ready, serde_json::json!("Ready")),
            (
                EdgeViewMsg::Ended {
                    reason: "revoked".into(),
                },
                serde_json::json!({ "Ended": { "reason": "revoked" } }),
            ),
        ] {
            let framed = pool::encode_edge_view_msg(&msg).unwrap();
            let decoded = pool::decode_edge_view_msg(&framed[4..]).unwrap();
            assert_eq!(decoded, msg);
            assert_eq!(serde_json::to_value(&decoded).unwrap(), js);
        }
        // A length prefix is not part of what it reads
        let framed = pool::encode_edge_view_msg(&EdgeViewMsg::Ready).unwrap();
        assert!(pool::decode_edge_view_msg(&framed).is_err());
    }
}
