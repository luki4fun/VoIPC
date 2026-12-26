//! A problem report on its way to the developer: sealed to their key, so that the inbox it waits
//! in reads none of it, and named by a short reference both ends work out from the sealed bytes.
//!
//! The seal is HPKE (RFC 9180: X25519, HKDF-SHA-256, AES-256-GCM) as libsignal has it, under
//! [`INFO`], with one byte for the suite in front. What is sealed is the text, deflated.

use libsignal_protocol::{PrivateKey, PublicKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use signal_crypto::{SimpleHpkeReceiver, SimpleHpkeSender};

/// Where reports go.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Inbox {
    /// Its host name, on port 443 with a public certificate (`tools/inbox/`).
    pub host: &'static str,
    /// The public key reports are sealed to, in hex (`examples/feedback.rs` makes the pair).
    pub key: &'static str,
    /// Who reads them, a name and a way to reach them: the notice in the dialog says it.
    pub reader: &'static str,
    /// Whose network stands in front of the host and sees what it sees, for the notice.
    pub through: Option<&'static str>,
}

/// This app's inbox. `None`: nothing is sent, and the report is saved or attached to an issue
/// instead. A fork puts its own here, or leaves it out: its users' reports are its to read.
pub const INBOX: Option<Inbox> = Some(Inbox {
    host: "voipc.l4f.cc",
    key: "f79aa60afc104120534d912aa6078baf6ca19c57af8e2a0aa8703eebd393c463",
    reader: "luki4fun (voipc-feedback@luki4fun.net)",
    through: Some("Cloudflare"),
});

/// The path a report is posted to.
pub const PATH: &str = "/voipc-feedback";
/// The most the inbox takes (`inbox.py` `MAX_REPORT`).
pub const MAX_SEALED: usize = 256 * 1024;
/// The most a report opens to: past any log, far under what a crafted one would like to take.
const MAX_TEXT: usize = 8 * 1024 * 1024;

const INFO: &[u8] = b"voipc-feedback/v1";
/// What HPKE adds: the suite's byte, the encapsulated key, the tag.
const OVERHEAD: usize = 1 + 32 + 16;
/// Crockford's: no letter to take for a digit when it is read out.
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

#[derive(Debug, thiserror::Error)]
pub enum FeedbackError {
    #[error("not a key")]
    Key,
    #[error("the report could not be sealed")]
    Seal,
    #[error("not sealed to this key, or not whole")]
    Open,
}

/// A sealed report and its reference.
#[derive(Debug)]
pub struct Sealed {
    pub bytes: Vec<u8>,
    pub reference: String,
}

/// `text` sealed to `key` (hex), at most [`MAX_SEALED`] bytes: what would be longer loses its
/// middle, since the words stand first and the newest log lines last.
pub fn seal(key: &str, text: &str) -> Result<Sealed, FeedbackError> {
    let key = voipc_protocol::conv::unhex::<32>(key)
        .and_then(|k| PublicKey::from_djb_public_key_bytes(&k).ok())
        .ok_or(FeedbackError::Key)?;
    let mut z = deflate(text);
    let mut keep = text.len();
    while z.len() + OVERHEAD > MAX_SEALED {
        keep /= 2;
        z = deflate(&without_middle(text, keep));
    }
    let bytes = key.seal(INFO, &[], &z).map_err(|_| FeedbackError::Seal)?;
    let reference = reference(&bytes);
    Ok(Sealed { bytes, reference })
}

/// The text of a report sealed to `key`'s public half.
pub fn open(key: &PrivateKey, sealed: &[u8]) -> Result<String, FeedbackError> {
    let z = key
        .open(INFO, &[], sealed)
        .map_err(|_| FeedbackError::Open)?;
    let text = miniz_oxide::inflate::decompress_to_vec_with_limit(&z, MAX_TEXT)
        .map_err(|_| FeedbackError::Open)?;
    String::from_utf8(text).map_err(|_| FeedbackError::Open)
}

/// The name of a sealed report, `K7Q4-9FMX`: the start of its hash. The inbox answers with the
/// one it worked out, which says that all of it arrived.
pub fn reference(sealed: &[u8]) -> String {
    let hash = Sha256::digest(sealed);
    let bits = hash[..5].iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
    let mut out: String = (0..8)
        .map(|i| char::from(LETTERS[(bits >> (35 - 5 * i)) as usize & 31]))
        .collect();
    out.insert(4, '-');
    out
}

fn deflate(text: &str) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6)
}

/// The first and the last `keep / 2` bytes of `text`, cut between characters.
fn without_middle(text: &str, keep: usize) -> String {
    let head = text.floor_char_boundary(keep / 2);
    let tail = text.ceil_char_boundary(text.len() - keep / 2);
    format!(
        "{}\n[… cut: too long to send …]\n{}",
        &text[..head],
        &text[tail..]
    )
}

#[cfg(test)]
mod tests;
