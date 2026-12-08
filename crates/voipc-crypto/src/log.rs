//! The conversation log: messages kept on the relay so they reach a member who
//! was offline, and every device of an account, while the relay reads none of
//! them (docs/ACCOUNTS.md has the bytes).
//!
//! - Each sender has, per conversation, epoch keys `K` (32 random bytes). An
//!   entry is the message envelope, the moment it was sent, and the sender's
//!   signature over both, sealed under `K` (AES-256-GCM) and bound to the
//!   conversation, the sender and the epoch.
//! - `K` reaches each member as a wrap: ECIES to the member's log key (X25519,
//!   HKDF-SHA256, AES-256-GCM), bound to conversation, owner, epoch and the
//!   recipient. The sender's wrap to itself, for its other devices, is not
//!   ECIES but sealed under a key only the account's devices hold
//!   (`self_wrap`): anyone with our public log key could make an ECIES wrap,
//!   and a key we write under must be one of our own devices made.
//! - The log key is a Curve25519 pair of its own (not the Signal identity),
//!   kept in the vault, published with a signature by the identity key, which
//!   peers check against the identity they pinned.
//!
//! What it does not do: hide who wrote to whom and when (the relay files the
//! entries), stop the relay from dropping or reordering entries, or give the
//! log forward secrecy — the vault's keys and the database together read it.
//!
//! On a relay at protocol 21 a channel writer's keys are chains and buckets
//! instead (direct conversations and older relays stay on epoch keys):
//!
//! - A chain starts from 32 random bytes and goes forward: each step mixes in
//!   32 fresh random bytes, sealed under the state before it (`Chain`). A
//!   holder reads from where it was given a state on, never below it, and a
//!   writer rolled back to an old state forks rather than hands out what
//!   followed. A new chain has no path from the old one, except a sharer's
//!   sealed back-link, which opens the older chain's start.
//! - A bucket is a random key for about 62 seats, whose members never grow: a
//!   leave makes a new version with a fresh key and a link down, anyone added
//!   gets a new bucket. A chain's state is sealed once per bucket (`Bucket`).
//! - The key reaches a member as a static wrap (`StaticKey`), and the writer's
//!   devices through the writer's own row, which also holds the digest of the
//!   sealed list of who is in the bucket.
//!
//! Every derivation takes one key in and gives one key out, so what two people
//! can open together is the union of what each can open. Every context names
//! the conversation, or a relay could carry a bucket into another channel and
//! a list's people would read there unnamed:
//!
//! ```text
//! voipc-chain/v1/<next|entry|step|link>|conv|owner|chain|index
//! voipc-seat/v1|conv|owner|bucket|version|recipient   static KEK, or self_key on the writer's own row
//! voipc-wrap/v2|conv|owner|epoch|recipient            static KEK, or self_key on the writer's own row
//! voipc-list/v1|conv|owner|bucket|version             self_key
//! voipc-seal/v1|conv|owner|bucket|version|chain|index HKDF(bucket key, "seal")
//! voipc-vlink/v1|conv|owner|bucket|new|old            HKDF(new bucket key, "vlink")
//! ```
//!
//! Each is the AAD of its row and, on a static KEK, the HKDF info too.
//!
//! A state reaches forward to the next leave. A bucket key reaches further, to
//! the next leave in its bucket, across other buckets' leaves: whoever is handed
//! one opens every chain sealed to that bucket until then.

use hkdf::Hkdf;
use libsignal_protocol::kem;
use libsignal_protocol::{IdentityKey, IdentityKeyPair, KeyPair, PrivateKey, PublicKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use voipc_protocol::conv::hex;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::aead::random;

/// Longest a log entry may be (sealed), well under a control frame.
pub const MAX_ENTRY_BYTES: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum LogError {
    /// Does not decrypt: another key, or moved/altered by the relay.
    Sealed,
    /// Decrypts, but its signature is not the sender's.
    Forged,
    Malformed,
}

impl std::fmt::Display for LogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LogError::Sealed => "a log entry or key does not decrypt",
            LogError::Forged => "a log entry is not signed by its sender",
            LogError::Malformed => "a log entry is malformed",
        })
    }
}

/// `iv (12) | ciphertext + tag`.
fn seal(key: &[u8; 32], aad: &str, plaintext: &[u8]) -> Vec<u8> {
    let (iv, ct) = crate::aead::seal(key, aad, plaintext);
    [&iv[..], &ct].concat()
}

fn open(key: &[u8; 32], aad: &str, sealed: &[u8]) -> Result<Vec<u8>, LogError> {
    if sealed.len() < 12 + 16 {
        return Err(LogError::Malformed);
    }
    crate::aead::open(key, aad, &sealed[..12], &sealed[12..]).ok_or(LogError::Sealed)
}

// ── Conversations ─────────────────────────────────────────────────────────

pub use voipc_protocol::conv::{dm_conv, dm_parties};

// ── The log key ───────────────────────────────────────────────────────────

/// An account's log key: what epoch keys are wrapped to and what entries are
/// signed with.
pub struct LogKey {
    pair: KeyPair,
}

impl LogKey {
    pub fn generate() -> LogKey {
        LogKey {
            pair: KeyPair::generate(&mut crate::rng()),
        }
    }

    /// The vault item's plaintext: the private key (32 bytes).
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.pair.private_key.serialize())
    }

    pub fn from_bytes(b: &[u8]) -> Option<LogKey> {
        let private_key = PrivateKey::deserialize(b).ok()?;
        let public_key = private_key.public_key().ok()?;
        Some(LogKey {
            pair: KeyPair::new(public_key, private_key),
        })
    }

    pub fn public(&self) -> Vec<u8> {
        self.pair.public_key.serialize().to_vec()
    }

    /// The identity's signature over this key, which peers check against the
    /// identity they pinned before trusting a wrap to it.
    pub fn endorse(&self, identity: &IdentityKeyPair) -> Vec<u8> {
        let msg = endorsement(&self.public());
        identity
            .private_key()
            .calculate_signature(&msg, &mut crate::rng())
            .expect("sign")
            .to_vec()
    }
}

fn endorsement(logkey: &[u8]) -> Vec<u8> {
    let mut m = b"voipc-logkey/v1|".to_vec();
    m.extend_from_slice(logkey);
    m
}

/// Whether `identity` endorsed `logkey` (`LogKey::endorse`).
pub fn endorsed(identity: &[u8], logkey: &[u8], signature: &[u8]) -> bool {
    match IdentityKey::decode(identity) {
        Ok(ik) => {
            log_public(logkey).is_some()
                && ik
                    .public_key()
                    .verify_signature(&endorsement(logkey), signature)
        }
        Err(_) => false,
    }
}

/// The Curve25519 points of low order, as X25519 reads them: it drops the top
/// bit. Every private key gets the same all-zero secret from these, so a wrap
/// to one would be open to anyone, and libsignal refuses to make it. Anyone
/// who published one would stop every writer in their channels from keeping
/// copies, at no cost to themselves.
const LOW_ORDER: [[u8; 32]; 7] = [
    [0; 32],
    {
        let mut u = [0; 32];
        u[0] = 1;
        u
    },
    [
        0xe0, 0xeb, 0x7a, 0x7c, 0x3b, 0x41, 0xb8, 0xae, 0x16, 0x56, 0xe3, 0xfa, 0xf1, 0x9f, 0xc4,
        0x6a, 0xda, 0x09, 0x8d, 0xeb, 0x9c, 0x32, 0xb1, 0xfd, 0x86, 0x62, 0x05, 0x16, 0x5f, 0x49,
        0xb8, 0x00,
    ],
    [
        0x5f, 0x9c, 0x95, 0xbc, 0xa3, 0x50, 0x8c, 0x24, 0xb1, 0xd0, 0xb1, 0x55, 0x9c, 0x83, 0xef,
        0x5b, 0x04, 0x44, 0x5c, 0xc4, 0x58, 0x1c, 0x8e, 0x86, 0xd8, 0x22, 0x4e, 0xdd, 0xd0, 0x9f,
        0x11, 0x57,
    ],
    high_field_element(0xec),
    high_field_element(0xed),
    high_field_element(0xee),
];

/// `p - 1`, `p` and `p + 1`, little-endian.
const fn high_field_element(low_byte: u8) -> [u8; 32] {
    let mut u = [0xff; 32];
    u[0] = low_byte;
    u[31] = 0x7f;
    u
}

/// A log key as a key: exactly its 33 bytes, since libsignal also takes
/// trailing bytes and a signature covers them, and not of low order. The
/// group key (`group_key`) reads every X25519 public key through it too.
pub(crate) fn log_public(logkey: &[u8]) -> Option<PublicKey> {
    if logkey.len() != 33 {
        return None;
    }
    let key = PublicKey::deserialize(logkey).ok()?;
    let mut u = [0u8; 32];
    u.copy_from_slice(key.public_key_bytes());
    u[31] &= 0x7f;
    (!LOW_ORDER.contains(&u)).then_some(key)
}

// ── Wraps ─────────────────────────────────────────────────────────────────

fn wrap_ctx(conv: &str, owner: &[u8; 16], epoch: u32, recipient: &[u8; 16]) -> String {
    format!(
        "voipc-wrap/v1|{conv}|{}|{epoch}|{}",
        hex(owner),
        hex(recipient)
    )
}

/// `key` for `recipient`: `ephemeral public (33) | iv (12) | sealed key + tag (48)`.
pub fn wrap(
    recipient_logkey: &[u8],
    key: &[u8; 32],
    conv: &str,
    owner: &[u8; 16],
    epoch: u32,
    recipient: &[u8; 16],
) -> Option<Vec<u8>> {
    let them = PublicKey::deserialize(recipient_logkey).ok()?;
    let eph = KeyPair::generate(&mut crate::rng());
    let shared = Zeroizing::new(eph.private_key.calculate_agreement(&them).ok()?.to_vec());
    let eph_pub = eph.public_key.serialize();
    let ctx = wrap_ctx(conv, owner, epoch, recipient);
    let mut salt = eph_pub.to_vec();
    salt.extend_from_slice(recipient_logkey);
    let mut kek = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(&salt), &shared)
        .expand(ctx.as_bytes(), &mut *kek)
        .ok()?;
    let mut out = eph_pub.to_vec();
    out.extend_from_slice(&seal(&kek, &ctx, key));
    Some(out)
}

pub fn unwrap(
    own: &LogKey,
    wrapped: &[u8],
    conv: &str,
    owner: &[u8; 16],
    epoch: u32,
    recipient: &[u8; 16],
) -> Result<[u8; 32], LogError> {
    if wrapped.len() != 33 + 12 + 48 {
        return Err(LogError::Malformed);
    }
    let eph = PublicKey::deserialize(&wrapped[..33]).map_err(|_| LogError::Malformed)?;
    let shared = Zeroizing::new(
        own.pair
            .private_key
            .calculate_agreement(&eph)
            .map_err(|_| LogError::Malformed)?
            .to_vec(),
    );
    let ctx = wrap_ctx(conv, owner, epoch, recipient);
    let mut salt = wrapped[..33].to_vec();
    salt.extend_from_slice(&own.public());
    let mut kek = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(Some(&salt), &shared)
        .expand(ctx.as_bytes(), &mut *kek)
        .map_err(|_| LogError::Malformed)?;
    open(&kek, &ctx, &wrapped[33..])?
        .try_into()
        .map_err(|_| LogError::Malformed)
}

/// The key our own devices seal what is only ours for each other under: from
/// the log key's private half, which only the account's vault holds.
fn self_key(own: &LogKey) -> Zeroizing<[u8; 32]> {
    let mut k = Zeroizing::new([0u8; 32]);
    let private = Zeroizing::new(own.pair.private_key.serialize());
    Hkdf::<Sha256>::new(None, &private)
        .expand(b"voipc-selfwrap/v1", &mut *k)
        .expect("32 bytes is a valid HKDF length");
    k
}

/// Our epoch `key` for our other devices: `iv (12) | sealed key + tag (48)`.
pub fn self_wrap(own: &LogKey, key: &[u8; 32], conv: &str, me: &[u8; 16], epoch: u32) -> Vec<u8> {
    seal(&self_key(own), &wrap_ctx(conv, me, epoch, me), key)
}

/// One of our own epoch keys back. An ECIES wrap made from our public key —
/// which the relay can make — does not open here.
pub fn self_unwrap(
    own: &LogKey,
    wrapped: &[u8],
    conv: &str,
    me: &[u8; 16],
    epoch: u32,
) -> Result<[u8; 32], LogError> {
    if wrapped.len() != 12 + 48 {
        return Err(LogError::Malformed);
    }
    open(&self_key(own), &wrap_ctx(conv, me, epoch, me), wrapped)?
        .try_into()
        .map_err(|_| LogError::Malformed)
}

/// A fresh epoch key, chain start or bucket key.
pub fn epoch_key() -> Zeroizing<[u8; 32]> {
    Zeroizing::new(random())
}

// ── Static wraps ──────────────────────────────────────────────────────────

/// A row sealing one key: `iv (12) | sealed key + tag (48)`.
pub const ROW_BYTES: usize = 12 + 48;
/// The writer's own row of a bucket: `iv (12) | sealed key and digest + tag (80)`.
pub const OWN_ROW_BYTES: usize = 12 + 80;

/// A row that opens for nobody: all a writer can give a member it cannot reach, which
/// counts as a row at the relay, so that member stops nobody's posts. Random, so a relay
/// cannot tell it from a real one.
pub fn blank_row() -> Vec<u8> {
    let row: [u8; ROW_BYTES] = random();
    row.to_vec()
}

fn hkdf32(salt: Option<&[u8]>, ikm: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let mut k = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(salt, ikm)
        .expand(info, &mut *k)
        .expect("32 bytes is a valid HKDF length");
    k
}

fn open_row(key: &[u8; 32], ctx: &str, row: &[u8]) -> Result<Zeroizing<[u8; 32]>, LogError> {
    if row.len() != ROW_BYTES {
        return Err(LogError::Malformed);
    }
    let plain = Zeroizing::new(open(key, ctx, row)?);
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&plain);
    Ok(out)
}

fn state_ctx(conv: &str, owner: &[u8; 16], epoch: u32, recipient: &[u8; 16]) -> String {
    format!(
        "voipc-wrap/v2|{conv}|{}|{epoch}|{}",
        hex(owner),
        hex(recipient)
    )
}

/// What one X25519 with a peer's log key gives, kept per peer for the
/// connection. Rows are `iv | sealed key + tag` under
/// `HKDF-SHA256(salt = owner_pub | recipient_pub, ikm = X25519, info = ctx)`.
///
/// Both ends hold the same secret, so the salt and the context are all that
/// keep a row to them from reading as a row from them. The IV stays random: a
/// writer rolled back seals two states at one context, and under a fixed nonce
/// a reader given one recovers the other. Only the two of them can make a row,
/// where anyone with the public key can make an ECIES wrap.
pub struct StaticKey {
    shared: Zeroizing<Vec<u8>>,
    own: Box<[u8]>,
    them: Box<[u8]>,
}

impl StaticKey {
    /// `None` for what is no log key, and one of low order.
    pub fn new(own: &LogKey, their_logkey: &[u8]) -> Option<StaticKey> {
        let them = log_public(their_logkey)?;
        let shared = own.pair.private_key.calculate_agreement(&them).ok()?;
        Some(StaticKey {
            shared: Zeroizing::new(shared.into_vec()),
            own: own.pair.public_key.serialize(),
            them: them.serialize(),
        })
    }

    fn kek(&self, owner: &[u8], recipient: &[u8], ctx: &str) -> Zeroizing<[u8; 32]> {
        hkdf32(
            Some(&[owner, recipient].concat()),
            &self.shared,
            ctx.as_bytes(),
        )
    }

    fn seal_to_them(&self, ctx: &str, key: &[u8; 32]) -> Vec<u8> {
        seal(&self.kek(&self.own, &self.them, ctx), ctx, key)
    }

    fn open_from_them(&self, ctx: &str, row: &[u8]) -> Result<Zeroizing<[u8; 32]>, LogError> {
        open_row(&self.kek(&self.them, &self.own, ctx), ctx, row)
    }

    /// A bucket key for them: their seat row. `at.owner` is us.
    pub fn wrap_seat(&self, key: &[u8; 32], at: Bucket, recipient: &[u8; 16]) -> Vec<u8> {
        self.seal_to_them(&at.seat_ctx(recipient), key)
    }

    /// Their bucket key out of a seat row to us. `at.owner` is them.
    pub fn open_seat(
        &self,
        row: &[u8],
        at: Bucket,
        me: &[u8; 16],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        self.open_from_them(&at.seat_ctx(me), row)
    }

    /// A chain state for them: their direct row.
    pub fn wrap_state(
        &self,
        state: &[u8; 32],
        conv: &str,
        me: &[u8; 16],
        epoch: u32,
        recipient: &[u8; 16],
    ) -> Vec<u8> {
        self.seal_to_them(&state_ctx(conv, me, epoch, recipient), state)
    }

    /// Their chain state out of a direct row to us. Only the static shape
    /// opens: the relay can make an ECIES wrap to our key, and it must not get
    /// to choose a state we adopt.
    pub fn open_state(
        &self,
        row: &[u8],
        conv: &str,
        owner: &[u8; 16],
        epoch: u32,
        me: &[u8; 16],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        self.open_from_them(&state_ctx(conv, owner, epoch, me), row)
    }

    /// The KEK of a row from `owner` to `recipient` on a gk chain: the static X25519 of the
    /// two log keys, which only the two of them can make, and a Kyber1024 secret encapsulated
    /// to the recipient's kept key, which only its account opens. The salt binds every public
    /// value. Opening it takes both broken, as a hybrid welcome does (GROUP-KEY §3.2).
    fn pq_kek(
        &self,
        (owner, recipient): (&[u8], &[u8]),
        ct_q: &[u8],
        kem: &[u8],
        ss_q: &[u8],
        ctx: &str,
    ) -> Zeroizing<[u8; 32]> {
        let salt = Sha256::new()
            .chain_update(ct_q)
            .chain_update(kem)
            .chain_update(owner)
            .chain_update(recipient)
            .finalize();
        let ikm = Zeroizing::new([ss_q, &self.shared[..]].concat());
        hkdf32(Some(&salt), &ikm, ctx.as_bytes())
    }

    /// A gk chain's start for a newcomer: their row, `PQ_ROW_BYTES`, to their kept key `to`.
    pub fn wrap_state_pq(
        &self,
        to: &KemKey,
        state: &[u8; 32],
        conv: &str,
        me: &[u8; 16],
        epoch: u32,
        recipient: &[u8; 16],
    ) -> Vec<u8> {
        let ctx = pq_ctx(conv, me, epoch, recipient);
        let Ok((ss_q, ct_q)) = to.0.encapsulate(&mut crate::rng()) else {
            return blank_pq_row();
        };
        let ss_q = Zeroizing::new(ss_q.into_vec());
        let kek = self.pq_kek((&self.own, &self.them), &ct_q, &to.bytes(), &ss_q, &ctx);
        [&ct_q[..], &seal(&kek, &ctx, state)].concat()
    }

    /// Their gk chain's start out of a row to us, with our kept keys. Only this shape opens:
    /// a row of the static shape alone, which a quantum computer opens from the database, is
    /// never taken on a gk chain.
    pub fn open_state_pq(
        &self,
        own: &KeptKeys,
        row: &[u8],
        conv: &str,
        owner: &[u8; 16],
        epoch: u32,
        me: &[u8; 16],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        if row.len() != PQ_ROW_BYTES {
            return Err(LogError::Malformed);
        }
        let (ct_q, sealed) = row.split_at(KEM_CT_BYTES);
        let ss_q = own
            .kem
            .secret_key
            .decapsulate(&Box::from(ct_q))
            .map_err(|_| LogError::Malformed)?;
        let ss_q = Zeroizing::new(ss_q.into_vec());
        let ctx = pq_ctx(conv, owner, epoch, me);
        let kek = self.pq_kek(
            (&self.them, &self.own),
            ct_q,
            &own.kem_public(),
            &ss_q,
            &ctx,
        );
        open_row(&kek, &ctx, sealed)
    }

    /// Whether our direct row to them proves they hold index 0 of `chain`: it
    /// opens at that index, to the start we hold. Never the relay's word for
    /// who holds what.
    pub fn row_holds_start(
        &self,
        row: &[u8],
        conv: &str,
        me: &[u8; 16],
        chain: u32,
        recipient: &[u8; 16],
        start: &[u8; 32],
    ) -> bool {
        let Some(epoch) = chain_epoch(chain, 0) else {
            return false;
        };
        let ctx = state_ctx(conv, me, epoch, recipient);
        open_row(&self.kek(&self.own, &self.them, &ctx), &ctx, row).is_ok_and(|s| *s == *start)
    }
}

/// A chain's start for our other devices: the chain's self-wrap, under the same
/// key as `self_wrap` and another label, so a random epoch key is never taken
/// for a chain state.
pub fn self_wrap_state(
    own: &LogKey,
    state: &[u8; 32],
    conv: &str,
    me: &[u8; 16],
    epoch: u32,
) -> Vec<u8> {
    seal(&self_key(own), &state_ctx(conv, me, epoch, me), state)
}

pub fn self_open_state(
    own: &LogKey,
    row: &[u8],
    conv: &str,
    me: &[u8; 16],
    epoch: u32,
) -> Result<Zeroizing<[u8; 32]>, LogError> {
    open_row(&self_key(own), &state_ctx(conv, me, epoch, me), row)
}

// ── The kept keys ────────────────────────────────────────────────────────

/// `ser(Kyber1024 public)` and `ser(ct)`: the type byte and 1568 (GROUP-KEY §11.2).
pub const KEM_PUBLIC_BYTES: usize = 1569;
const KEM_CT_BYTES: usize = 1569;
/// A sharer's row of a gk chain's start to a newcomer (`StaticKey::wrap_state_pq`):
/// `ser(ct_q) (1569) | iv (12) | sealed state + tag (48)`. Every row on a gk chain is one.
pub const PQ_ROW_BYTES: usize = KEM_CT_BYTES + ROW_BYTES;

/// The account's kept keys: the vault item `item.kept`, which every device of the account
/// holds and nothing else does (GROUP-KEY §5.10). They keep what is kept under the group key
/// post-quantum where the log key alone would not:
///
/// - `kept`, 32 random bytes: the start of each of our gk chains is self-wrapped under it
///   for our other devices, never under `self_key`. That one is a function of the log key's
///   X25519 private half, whose public half the relay stores, so whoever breaks X25519 would
///   open every such chain from the database alone.
/// - a Kyber1024 pair: a sharer's row of a gk chain's start to us is sealed under the static
///   X25519 of the two log keys and a Kyber1024 encapsulation to its public half, which the
///   relay hands out with our identity's endorsement (`KeptKemPublish`).
///
/// Neither changes, as the log key never does: rows under them stay on the relay for as long
/// as their chains do, and a seat-key rotation (§5.11) would close them to us.
pub struct KeptKeys {
    kept: Zeroizing<[u8; 32]>,
    kem: kem::KeyPair,
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct KeptWire {
    kept: [u8; 32],
    kem_public: Vec<u8>,
    kem_secret: Vec<u8>,
}

/// A peer's Kyber1024 kept key, checked: of that type and length.
#[derive(Clone)]
pub struct KemKey(kem::PublicKey);

impl KemKey {
    pub fn new(ser: &[u8]) -> Option<KemKey> {
        if ser.len() != KEM_PUBLIC_BYTES {
            return None;
        }
        let key = kem::PublicKey::deserialize(ser).ok()?;
        (key.key_type() == kem::KeyType::Kyber1024).then_some(KemKey(key))
    }

    fn bytes(&self) -> Box<[u8]> {
        self.0.serialize()
    }
}

fn kem_endorsement(account: &[u8; 16], kem: &[u8]) -> Vec<u8> {
    let mut m = format!("voipc-keptkem/v1|{}|", hex(account)).into_bytes();
    m.extend_from_slice(kem);
    m
}

/// Whether `identity` endorsed `kem` as `account`'s kept key (`KeptKeys::endorse`), and it is
/// one.
pub fn kem_endorsed(identity: &[u8], account: &[u8; 16], kem: &[u8], signature: &[u8]) -> bool {
    match IdentityKey::decode(identity) {
        Ok(ik) => {
            KemKey::new(kem).is_some()
                && ik
                    .public_key()
                    .verify_signature(&kem_endorsement(account, kem), signature)
        }
        Err(_) => false,
    }
}

impl KeptKeys {
    pub fn generate() -> KeptKeys {
        let mut rng = crate::rng();
        KeptKeys {
            kept: Zeroizing::new(random()),
            kem: kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng),
        }
    }

    /// The vault item's plaintext: postcard of the 32 bytes and the pair as libsignal
    /// serializes it, in a buffer of its exact size (about 4.8 KB).
    pub fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let wire = KeptWire {
            kept: *self.kept,
            kem_public: self.kem.public_key.serialize().into_vec(),
            kem_secret: self.kem.secret_key.serialize().into_vec(),
        };
        let n = postcard::experimental::serialized_size(&wire).expect("kept keys encode");
        let mut out = Zeroizing::new(vec![0u8; n]);
        postcard::to_slice(&wire, &mut out).expect("sized to fit");
        out
    }

    /// `None` for what is not one, and for 32 zero bytes: a key nobody draws.
    pub fn from_bytes(b: &[u8]) -> Option<KeptKeys> {
        let wire: KeptWire = postcard::from_bytes(b).ok()?;
        if wire.kept == [0; 32] {
            return None;
        }
        let kem = kem::KeyPair::from_public_and_private(&wire.kem_public, &wire.kem_secret).ok()?;
        KemKey::new(&wire.kem_public)?;
        Some(KeptKeys {
            kept: Zeroizing::new(wire.kept),
            kem,
        })
    }

    /// The Kyber1024 public half, for the relay to hand to sharers.
    pub fn kem_public(&self) -> Vec<u8> {
        self.kem.public_key.serialize().into_vec()
    }

    /// The identity's signature over `kem_public` as `me`'s, which a sharer checks against
    /// the identity it pinned before sealing a row to it.
    pub fn endorse(&self, identity: &IdentityKeyPair, me: &[u8; 16]) -> Vec<u8> {
        identity
            .private_key()
            .calculate_signature(&kem_endorsement(me, &self.kem_public()), &mut crate::rng())
            .expect("sign")
            .to_vec()
    }

    fn ctx(conv: &str, me: &[u8; 16], epoch: u32) -> String {
        format!("voipc-keptwrap/v1|{conv}|{}|{epoch}", hex(me))
    }

    fn key(&self, ctx: &str) -> Zeroizing<[u8; 32]> {
        hkdf32(None, &*self.kept, ctx.as_bytes())
    }

    /// A gk chain's start for our other devices: `iv (12) | sealed state + tag (48)`, as
    /// `self_wrap_state` is for a 0010 chain, under the kept key and a label of its own.
    pub fn wrap_state(&self, state: &[u8; 32], conv: &str, me: &[u8; 16], epoch: u32) -> Vec<u8> {
        let ctx = Self::ctx(conv, me, epoch);
        seal(&self.key(&ctx), &ctx, state)
    }

    pub fn open_state(
        &self,
        row: &[u8],
        conv: &str,
        me: &[u8; 16],
        epoch: u32,
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        let ctx = Self::ctx(conv, me, epoch);
        open_row(&self.key(&ctx), &ctx, row)
    }
}

fn pq_ctx(conv: &str, owner: &[u8; 16], epoch: u32, recipient: &[u8; 16]) -> String {
    format!(
        "voipc-wrap-pq/v1|{conv}|{}|{epoch}|{}",
        hex(owner),
        hex(recipient)
    )
}

/// A row nobody opens on a gk chain: an encapsulation to a key nobody keeps and random
/// bytes, so a relay cannot tell it from a real one.
pub fn blank_pq_row() -> Vec<u8> {
    let mut rng = crate::rng();
    let throwaway = kem::KeyPair::generate(kem::KeyType::Kyber1024, &mut rng);
    match throwaway.public_key.encapsulate(&mut rng) {
        Ok((_, ct)) => [&ct[..], &blank_row()].concat(),
        Err(_) => random::<PQ_ROW_BYTES>().to_vec(),
    }
}

// ── Chains ────────────────────────────────────────────────────────────────

pub const MAX_CHAIN: u32 = (1 << 20) - 1;
pub const MAX_CHAIN_INDEX: u32 = (1 << 12) - 1;

/// The wire's `epoch` for a chain state: chain (20 bits), index (12 bits).
/// `None` past either, where the writer starts a new chain.
pub fn chain_epoch(chain: u32, index: u32) -> Option<u32> {
    (chain <= MAX_CHAIN && index <= MAX_CHAIN_INDEX).then_some(chain << 12 | index)
}

/// `(chain, index)` of an `epoch`.
pub fn epoch_parts(epoch: u32) -> (u32, u32) {
    (epoch >> 12, epoch & MAX_CHAIN_INDEX)
}

/// One writer's chain in one conversation.
#[derive(Clone, Copy)]
pub struct Chain<'a> {
    pub conv: &'a str,
    pub owner: &'a [u8; 16],
    pub chain: u32,
}

impl Chain<'_> {
    fn ctx(&self, label: &str, index: u32) -> String {
        format!(
            "voipc-chain/v1/{label}|{}|{}|{}|{index}",
            self.conv,
            hex(self.owner),
            self.chain
        )
    }

    fn key(&self, label: &str, index: u32, state: &[u8; 32]) -> Zeroizing<[u8; 32]> {
        hkdf32(None, state, self.ctx(label, index).as_bytes())
    }

    fn next(&self, index: u32, state: &[u8; 32], r: &[u8; 32]) -> Zeroizing<[u8; 32]> {
        hkdf32(Some(r), state, self.ctx("next", index + 1).as_bytes())
    }

    /// From `state` at `index`: the state at `index + 1`, and the row a holder
    /// of `state` follows it by. Fresh randomness each time: under a plain
    /// hash, a writer the relay rolled back would hand a listener it names
    /// every state since.
    pub fn step(&self, index: u32, state: &[u8; 32]) -> (Zeroizing<[u8; 32]>, Vec<u8>) {
        let r = Zeroizing::new(random::<32>());
        let row = seal(
            &self.key("step", index, state),
            &self.ctx("step", index),
            &*r,
        );
        (self.next(index, state, &r), row)
    }

    /// The state at `index + 1`, from the one at `index` and that step's row.
    pub fn follow(
        &self,
        index: u32,
        state: &[u8; 32],
        row: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        let r = open_row(
            &self.key("step", index, state),
            &self.ctx("step", index),
            row,
        )?;
        Ok(self.next(index, state, &r))
    }

    fn link_aad(&self, older: u32) -> String {
        format!("{}|{older}", self.ctx("link", 0))
    }

    /// The back-link of a sharer's chain: whoever holds this chain's start also
    /// opens `older`'s. So it must not reach anyone who joined under the switch
    /// off, who is given index 1 of this chain instead.
    pub fn link(&self, start: &[u8; 32], older: u32, older_start: &[u8; 32]) -> Vec<u8> {
        seal(
            &self.key("link", 0, start),
            &self.link_aad(older),
            older_start,
        )
    }

    pub fn open_link(
        &self,
        start: &[u8; 32],
        older: u32,
        row: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        open_row(&self.key("link", 0, start), &self.link_aad(older), row)
    }
}

// ── Buckets ───────────────────────────────────────────────────────────────

/// A new bucket's id: 64 random bits.
pub fn bucket_id() -> u64 {
    u64::from_be_bytes(random())
}

/// One version of one of a writer's buckets in one conversation.
#[derive(Clone, Copy)]
pub struct Bucket<'a> {
    pub conv: &'a str,
    pub owner: &'a [u8; 16],
    pub id: u64,
    pub version: u32,
}

/// A seat on a bucket's list. The tag is of the log key they held: someone new
/// on that account (`admin reclaim`) shows as someone new, and is named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ListedSeat {
    pub account: [u8; 16],
    pub key_tag: [u8; 8],
}

impl ListedSeat {
    pub fn new(account: &[u8; 16], logkey: &[u8]) -> ListedSeat {
        let d = Sha256::new()
            .chain_update(b"voipc-list/v1/key|")
            .chain_update(logkey)
            .finalize();
        ListedSeat {
            account: *account,
            key_tag: d[..8].try_into().expect("8 bytes"),
        }
    }
}

impl Bucket<'_> {
    fn seat_ctx(&self, recipient: &[u8; 16]) -> String {
        format!(
            "voipc-seat/v1|{}|{}|{}|{}|{}",
            self.conv,
            hex(self.owner),
            self.id,
            self.version,
            hex(recipient)
        )
    }

    fn list_ctx(&self) -> String {
        format!(
            "voipc-list/v1|{}|{}|{}|{}",
            self.conv,
            hex(self.owner),
            self.id,
            self.version
        )
    }

    fn seal_ctx(&self, chain: u32, index: u32) -> String {
        format!(
            "voipc-seal/v1|{}|{}|{}|{}|{chain}|{index}",
            self.conv,
            hex(self.owner),
            self.id,
            self.version
        )
    }

    fn version_link_ctx(&self, old: u32) -> String {
        format!(
            "voipc-vlink/v1|{}|{}|{}|{}|{old}",
            self.conv,
            hex(self.owner),
            self.id,
            self.version
        )
    }

    /// The writer's own row: how its other devices get the key back, and the
    /// digest of the list, which tells a device whether it has named this list
    /// yet without fetching it.
    pub fn own_row(&self, own: &LogKey, key: &[u8; 32], digest: &[u8; 32]) -> Vec<u8> {
        let plain = Zeroizing::new([&key[..], &digest[..]].concat());
        seal(&self_key(own), &self.seat_ctx(self.owner), &plain)
    }

    /// The bucket key and the digest of its list.
    pub fn open_own_row(
        &self,
        own: &LogKey,
        row: &[u8],
    ) -> Result<(Zeroizing<[u8; 32]>, [u8; 32]), LogError> {
        if row.len() != OWN_ROW_BYTES {
            return Err(LogError::Malformed);
        }
        let plain = Zeroizing::new(open(&self_key(own), &self.seat_ctx(self.owner), row)?);
        let (key, digest) = plain.split_at(32);
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(key);
        Ok((k, digest.try_into().map_err(|_| LogError::Malformed)?))
    }

    /// The digest binds the context too, so one set of people in two channels
    /// has two digests, and naming them in one is not naming them in the other.
    fn list_digest(&self, records: &[u8]) -> [u8; 32] {
        let ctx = self.list_ctx();
        Sha256::new()
            .chain_update((ctx.len() as u32).to_be_bytes())
            .chain_update(&ctx)
            .chain_update(records)
            .finalize()
            .into()
    }

    /// Who is in this version, in the writer's own word, and its digest for the
    /// writer's own row.
    pub fn seal_list(&self, own: &LogKey, seats: &[ListedSeat]) -> (Vec<u8>, [u8; 32]) {
        let mut seats = seats.to_vec();
        seats.sort_unstable();
        seats.dedup();
        let records: Vec<u8> = seats
            .iter()
            .flat_map(|s| s.account.into_iter().chain(s.key_tag))
            .collect();
        (
            seal(&self_key(own), &self.list_ctx(), &records),
            self.list_digest(&records),
        )
    }

    /// The list the writer's own row names: no other list opens as it, whatever
    /// a rolled-back relay has kept at this version.
    pub fn open_list(
        &self,
        own: &LogKey,
        sealed: &[u8],
        digest: &[u8; 32],
    ) -> Result<Vec<ListedSeat>, LogError> {
        let records = open(&self_key(own), &self.list_ctx(), sealed)?;
        if self.list_digest(&records) != *digest {
            return Err(LogError::Sealed);
        }
        let (seats, rest) = records.as_chunks::<24>();
        if !rest.is_empty() {
            return Err(LogError::Malformed);
        }
        Ok(seats
            .iter()
            .map(|s| {
                let (account, key_tag) = s.split_at(16);
                ListedSeat {
                    account: account.try_into().expect("16 bytes"),
                    key_tag: key_tag.try_into().expect("8 bytes"),
                }
            })
            .collect())
    }

    /// A chain's state for everyone in this version: `chain`'s row at `index`.
    pub fn seal_state(&self, key: &[u8; 32], chain: u32, index: u32, state: &[u8; 32]) -> Vec<u8> {
        seal(
            &hkdf32(None, key, b"seal"),
            &self.seal_ctx(chain, index),
            state,
        )
    }

    pub fn open_seal(
        &self,
        key: &[u8; 32],
        chain: u32,
        index: u32,
        row: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        open_row(
            &hkdf32(None, key, b"seal"),
            &self.seal_ctx(chain, index),
            row,
        )
    }

    /// Whether this version's members held index 0 of `chain`: its seal there
    /// opens at that index, to the start we hold. Never the relay's word, and
    /// not a flag on the bucket, which a relay hiding all history once could
    /// earn falsely.
    pub fn seal_holds_start(
        &self,
        key: &[u8; 32],
        chain: u32,
        row: &[u8],
        start: &[u8; 32],
    ) -> bool {
        self.open_seal(key, chain, 0, row)
            .is_ok_and(|s| *s == *start)
    }

    /// This version's way down to `old`: everyone in this version held that
    /// one, since a bucket never grows. `key` is this version's.
    pub fn link_down(&self, key: &[u8; 32], old: u32, old_key: &[u8; 32]) -> Vec<u8> {
        seal(
            &hkdf32(None, key, b"vlink"),
            &self.version_link_ctx(old),
            old_key,
        )
    }

    pub fn open_link_down(
        &self,
        key: &[u8; 32],
        old: u32,
        row: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, LogError> {
        open_row(
            &hkdf32(None, key, b"vlink"),
            &self.version_link_ctx(old),
            row,
        )
    }
}

// ── Entries ───────────────────────────────────────────────────────────────

/// What a log entry carries, signed by the sender's log key.
#[derive(Serialize, Deserialize)]
struct Payload {
    /// The message envelope (`envelope::envelope`): id, text, timer.
    envelope: Vec<u8>,
    /// When the sender sent it (Unix ms). The receiver counts a timer from
    /// the earlier of this and the relay's own stamp: neither side can make a
    /// message outlive its timer.
    sent_at: u64,
    sig: Vec<u8>,
}

fn entry_aad(conv: &str, sender: &[u8; 16], epoch: u32) -> String {
    format!("voipc-log/v1|{conv}|{}|{epoch}", hex(sender))
}

fn chain_entry_aad(conv: &str, sender: &[u8; 16], epoch: u32) -> String {
    format!("voipc-log/v2|{conv}|{}|{epoch}", hex(sender))
}

fn signed_part(aad: &str, sent_at: u64, envelope: &[u8]) -> Vec<u8> {
    let mut m = aad.as_bytes().to_vec();
    m.push(b'|');
    m.extend_from_slice(&sent_at.to_be_bytes());
    m.extend_from_slice(envelope);
    m
}

fn seal_entry_under(
    key: &[u8; 32],
    aad: &str,
    signer: &LogKey,
    envelope: &[u8],
    sent_at: u64,
) -> Vec<u8> {
    let sig = signer
        .pair
        .calculate_signature(&signed_part(aad, sent_at, envelope), &mut crate::rng())
        .expect("sign")
        .to_vec();
    let payload = postcard::to_allocvec(&Payload {
        envelope: envelope.to_vec(),
        sent_at,
        sig,
    })
    .expect("encodes");
    seal(key, aad, &payload)
}

fn open_entry_under(
    key: &[u8; 32],
    aad: &str,
    sender_logkey: &[u8],
    sealed: &[u8],
) -> Result<(Vec<u8>, u64), LogError> {
    let plain = open(key, aad, sealed)?;
    let p: Payload = postcard::from_bytes(&plain).map_err(|_| LogError::Malformed)?;
    let pk = PublicKey::deserialize(sender_logkey).map_err(|_| LogError::Malformed)?;
    if !pk.verify_signature(&signed_part(aad, p.sent_at, &p.envelope), &p.sig) {
        return Err(LogError::Forged);
    }
    Ok((p.envelope, p.sent_at))
}

/// A log entry's sealed bytes.
pub fn seal_entry(
    key: &[u8; 32],
    conv: &str,
    sender: &[u8; 16],
    epoch: u32,
    signer: &LogKey,
    envelope: &[u8],
    sent_at: u64,
) -> Vec<u8> {
    let aad = entry_aad(conv, sender, epoch);
    seal_entry_under(key, &aad, signer, envelope, sent_at)
}

/// An entry opened and its signature checked against the sender's log key:
/// the envelope and when it was sent.
pub fn open_entry(
    key: &[u8; 32],
    conv: &str,
    sender: &[u8; 16],
    epoch: u32,
    sender_logkey: &[u8],
    sealed: &[u8],
) -> Result<(Vec<u8>, u64), LogError> {
    open_entry_under(key, &entry_aad(conv, sender, epoch), sender_logkey, sealed)
}

fn chain_entry_key(
    state: &[u8; 32],
    conv: &str,
    sender: &[u8; 16],
    epoch: u32,
) -> Zeroizing<[u8; 32]> {
    let (chain, index) = epoch_parts(epoch);
    let at = Chain {
        conv,
        owner: sender,
        chain,
    };
    at.key("entry", index, state)
}

/// `seal_entry` on a chain, under the entry key of the `state` at `epoch`.
pub fn seal_chain_entry(
    state: &[u8; 32],
    conv: &str,
    sender: &[u8; 16],
    epoch: u32,
    signer: &LogKey,
    envelope: &[u8],
    sent_at: u64,
) -> Vec<u8> {
    let key = chain_entry_key(state, conv, sender, epoch);
    let aad = chain_entry_aad(conv, sender, epoch);
    seal_entry_under(&key, &aad, signer, envelope, sent_at)
}

/// `open_entry` on a chain.
pub fn open_chain_entry(
    state: &[u8; 32],
    conv: &str,
    sender: &[u8; 16],
    epoch: u32,
    sender_logkey: &[u8],
    sealed: &[u8],
) -> Result<(Vec<u8>, u64), LogError> {
    let key = chain_entry_key(state, conv, sender, epoch);
    let aad = chain_entry_aad(conv, sender, epoch);
    open_entry_under(&key, &aad, sender_logkey, sealed)
}

#[cfg(test)]
mod tests;
