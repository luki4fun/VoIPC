//! VoIPC cryptographic layer — Signal Protocol integration and media encryption.
//!
//! This crate provides:
//! - Identity key management (Curve25519 via libsignal)
//! - Pre-key bundle generation and processing
//! - Pairwise session establishment (X3DH + Double Ratchet)
//! - Group encryption via Sender Keys
//! - Symmetric AES-256-GCM encryption for voice/video media
//! - Chat files: sealed, chunked and key-committed (`file`)
//!
//! Signal state is deliberately not persisted: a guest's identity is new on
//! every connect (nothing to fingerprint or link across sessions). An
//! account's identity lives in its vault (`account`), and peers pin it.

pub mod account;
pub mod account_session;
mod aead;
pub mod bind;
pub mod channel_state;
pub mod envelope;
pub mod feedback;
pub mod file;
#[cfg(any(test, fuzzing))]
pub mod fuzz;
pub mod group;
pub mod group_key;
pub mod group_state;
pub mod identity;
pub mod log;
pub mod media_keys;
pub mod pair;
pub mod prekey;
pub mod session;
pub mod stores;
pub mod sync;
pub mod time;

// Re-export key types for convenience
pub use channel_state::{
    history_sources, pick_history_sources, ChannelKeying, KeptSessions, LiveOut, Seen,
    HISTORY_SOURCES,
};
pub use envelope::{
    envelope, envelope_with, history_payload, new_message_id, open_envelope, open_history_payload,
    open_sealed, sealed_answer, sealed_ask, ChatEvent, Extras, FileRef, Forwarded, Message,
    ReportMark, Sealed, MAX_MESSAGE_TTL_SECS,
};
pub use identity::{generate_identity_key_pair, SerializableIdentityKeyPair};
/// The identity's key pair, for hosts that sign with it (`account::login_key_proof`).
pub use libsignal_protocol::IdentityKeyPair;
pub use media_keys::{
    build_aad, media_decrypt, media_encrypt, MediaKey, MediaKeyRing, MAX_SEQUENCE_BEFORE_ROTATION,
};
pub use stores::SignalStores;

/// The OS's randomness, in the form libsignal's APIs take.
pub fn rng() -> impl rand::CryptoRng {
    use rand::TryRngCore;
    rand::rngs::OsRng.unwrap_err()
}
