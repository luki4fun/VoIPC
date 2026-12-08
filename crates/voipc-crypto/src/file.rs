//! Files in chat: sealed on the sender's device, kept by the relay for a while
//! as a blob it cannot read, and opened on a reader's device only after a
//! click. Both clients use this one format; the browser reaches it through
//! voipc-web.
//!
//! The bytes:
//!
//! ```text
//! blob    = commit (32) ‖ chunk 0 ‖ chunk 1 ‖ … ‖ chunk n-1
//! commit  = HMAC-SHA256(key, "voipc-file/v2 commit" ‖ deflated ‖ size as u64 BE)
//! chunk i = AES-256-GCM(key, nonce = 0u32 ‖ i as u64 BE,
//!                       aad = "voipc-file/v2" ‖ last, 64 KiB of the body) ‖ tag
//! last    = 1 on the final chunk, 0 on every other
//! blob id = SHA-256(blob)
//! ```
//!
//! - The body is the file, or its raw deflate where that is at most 90 % of it
//!   (`FileMeta::deflated`). Ciphertext does not compress, so this happens here,
//!   before the seal. An empty body is one empty chunk; a body that fills its
//!   last chunk exactly has no empty one after it.
//! - The key is fresh for every file and travels only inside the end-to-end
//!   message, so the nonces may count from zero. A forward or a re-seed sends
//!   the same blob again; nothing is ever sealed twice under one key.
//! - The commitment binds a blob to one key, size and deflate flag. GCM alone
//!   does not: a sender can build one ciphertext that opens under two keys,
//!   and v1 opened one blob as its file or as raw deflate bytes, depending on
//!   the flag a message claimed. Either way two messages could show two
//!   different files under one blob id.
//! - A body may run past the file: `size` bytes of it when stored, the end of
//!   the deflate stream when deflated. What follows is padding, sealed and
//!   ignored. Nothing writes it yet; readers take it from the start, so a
//!   later sender can hide a file's exact size without a new format.
//! - The last flag means a blob cut at a chunk boundary does not open, the
//!   index in the nonce means chunks moved do not open, and the framing means
//!   bytes added do not open.
//! - The relay checks every upload against the blob id, and a reader checks it
//!   again (`open`), so no relay, cache or re-seeding member can hand over
//!   another blob.

use miniz_oxide::inflate::core::{decompress, inflate_flags, DecompressorOxide};
use miniz_oxide::inflate::TINFLStatus;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hmac;
use sha2::{Digest, Sha256};
use voipc_protocol::conv::{hex, unhex};

use crate::aead::random;

/// Largest file this format carries. `open` holds a sender's claimed size to
/// it, and the inflate to that size, so it is also the most a small blob can
/// make a reader write.
pub const MAX_FILE_PLAIN: u64 = 64 * 1024 * 1024;

/// Largest blob this format writes: `MAX_FILE_PLAIN` stored as it is.
pub const MAX_FILE_BLOB: u64 = sealed_len(MAX_FILE_PLAIN);

/// Bytes of body per chunk.
const CHUNK: usize = 64 * 1024;
const TAG: usize = 16;
const COMMIT: usize = 32;
const COMMIT_LABEL: &[u8] = b"voipc-file/v2 commit";
const AAD_LABEL: &[u8; 13] = b"voipc-file/v2";
/// miniz's default level.
const LEVEL: u8 = 6;
/// A file bigger than four of these has its first one deflated before the
/// whole of it, and the rest only if that shrank.
const PROBE: usize = 256 * 1024;

/// What a file message carries about its blob, all of it end to end: the
/// relay sees the blob id and nothing else.
#[derive(Clone, PartialEq, Eq)]
pub struct FileMeta {
    /// The blob id: SHA-256 of the blob.
    pub hash: [u8; 32],
    pub key: [u8; 32],
    /// The file's own length, before any deflate: what a reader is shown,
    /// and where its inflate stops.
    pub size: u64,
    /// Whether the body is the file's raw deflate.
    pub deflated: bool,
}

impl FileMeta {
    /// A file message's claims as text carries them, bounded: the blob id and
    /// the key as the 64 lowercase hex digits `hash_hex` and `key_hex` write,
    /// and a size within `MAX_FILE_PLAIN`. The envelope, the desktop and the
    /// browser all take a file's meta in through here, so none of them reads
    /// it more loosely than the others.
    pub fn from_parts(
        hash: &str,
        key: &str,
        size: u64,
        deflated: bool,
    ) -> Result<FileMeta, FileError> {
        if size > MAX_FILE_PLAIN {
            return Err(FileError::TooLarge);
        }
        Ok(FileMeta {
            hash: unhex::<32>(hash).ok_or(FileError::Malformed)?,
            key: unhex::<32>(key).ok_or(FileError::Malformed)?,
            size,
            deflated,
        })
    }

    /// The blob id as the relay's routes and the caches name it.
    pub fn hash_hex(&self) -> String {
        hex(&self.hash)
    }

    pub fn key_hex(&self) -> String {
        hex(&self.key)
    }
}

impl std::fmt::Debug for FileMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileMeta")
            .field("hash", &self.hash_hex())
            .field("size", &self.size)
            .field("deflated", &self.deflated)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FileError {
    /// Bigger than `MAX_FILE_PLAIN`.
    TooLarge,
    /// The bytes are not the blob the message names.
    NotThisFile,
    /// The blob is not sealed under this key, size and deflate flag.
    WrongKey,
    /// Does not decrypt: altered, cut short, or chunks moved.
    Sealed,
    /// Lengths or meta no sender writes, or a deflate stream that is not the
    /// file the message describes.
    Malformed,
}

impl FileError {
    /// A name for the error that a client can act on without reading the
    /// text: `NotThisFile` means the bytes in hand are the wrong ones (fetch
    /// again); every other means the sender's file itself will never open.
    pub fn name(&self) -> &'static str {
        match self {
            FileError::TooLarge => "TooLarge",
            FileError::NotThisFile => "NotThisFile",
            FileError::WrongKey => "WrongKey",
            FileError::Sealed => "Sealed",
            FileError::Malformed => "Malformed",
        }
    }
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FileError::TooLarge => "the file is larger than 64 MiB",
            FileError::NotThisFile => "the file's bytes are not the ones its message names",
            FileError::WrongKey => "the file is not sealed as its message describes",
            FileError::Sealed => "the file does not decrypt",
            FileError::Malformed => "the file is malformed",
        })
    }
}

impl std::error::Error for FileError {}

/// How long the blob of a `body`-byte body is: the commitment, the body, and
/// a tag per chunk. The relay caps blobs, not files, so this is what a cap is
/// checked against before anything is read or sealed.
pub const fn sealed_len(body: u64) -> u64 {
    let chunks = if body == 0 {
        1
    } else {
        body.div_ceil(CHUNK as u64)
    };
    COMMIT as u64 + body + chunks * TAG as u64
}

/// The blob id of `blob`.
pub fn blob_hash(blob: &[u8]) -> [u8; 32] {
    let mut h = [0u8; 32];
    h.copy_from_slice(&Sha256::digest(blob));
    h
}

/// `plain` sealed under a fresh key: what its message carries, and the blob
/// for the relay. With `compress`, the body is deflated first where that
/// saves a tenth or more.
pub fn seal(plain: &[u8], compress: bool) -> Result<(FileMeta, Vec<u8>), FileError> {
    seal_with(random::<32>(), plain, compress)
}

pub(crate) fn seal_with(
    key: [u8; 32],
    plain: &[u8],
    compress: bool,
) -> Result<(FileMeta, Vec<u8>), FileError> {
    if plain.len() as u64 > MAX_FILE_PLAIN {
        return Err(FileError::TooLarge);
    }
    let deflated = if compress { deflate(plain) } else { None };
    let (z, size) = (deflated.is_some(), plain.len() as u64);
    let blob = seal_body(&key, z, size, deflated.as_deref().unwrap_or(plain));
    let meta = FileMeta {
        hash: blob_hash(&blob),
        key,
        size,
        deflated: z,
    };
    Ok((meta, blob))
}

pub(crate) fn seal_body(key: &[u8; 32], deflated: bool, size: u64, body: &[u8]) -> Vec<u8> {
    let aead = aead_key(key);
    let pieces: Vec<&[u8]> = if body.is_empty() {
        vec![body]
    } else {
        body.chunks(CHUNK).collect()
    };
    let mut blob = Vec::with_capacity(COMMIT + body.len() + pieces.len() * TAG);
    blob.extend_from_slice(&commitment(key, deflated, size));
    for (i, piece) in pieces.iter().enumerate() {
        let start = blob.len();
        blob.extend_from_slice(piece);
        let tag = aead
            .seal_in_place_separate_tag(
                nonce(i),
                Aad::from(aad(i + 1 == pieces.len())),
                &mut blob[start..],
            )
            .expect("seal");
        blob.extend_from_slice(tag.as_ref());
    }
    blob
}

/// The file back out of `blob`.
///
/// The lengths are checked against `meta` before anything is hashed or
/// decrypted, and the inflate stops one byte past the size the sender
/// claimed, which is itself at most `MAX_FILE_PLAIN`: a small blob cannot
/// make a reader write gigabytes. Padding after the file, inside the body, is
/// dropped.
pub fn open(meta: &FileMeta, blob: &[u8]) -> Result<Vec<u8>, FileError> {
    if meta.size > MAX_FILE_PLAIN {
        return Err(FileError::TooLarge);
    }
    let size = meta.size as usize;
    let (commit, sealed) = blob.split_at_checked(COMMIT).ok_or(FileError::Malformed)?;
    let chunks = chunks_in(sealed.len()).ok_or(FileError::Malformed)?;
    let body_len = sealed.len() - chunks * TAG;
    // Stored, the body holds the file and maybe padding; deflated, the stream
    // and maybe padding. Either way it stays within what a reader would hold.
    let fits = body_len as u64 <= MAX_FILE_PLAIN && (meta.deflated || body_len >= size);
    if !fits {
        return Err(FileError::Malformed);
    }
    if blob_hash(blob) != meta.hash {
        return Err(FileError::NotThisFile);
    }
    hmac::verify(
        &hmac::Key::new(hmac::HMAC_SHA256, &meta.key),
        &commit_input(meta.deflated, meta.size),
        commit,
    )
    .map_err(|_| FileError::WrongKey)?;

    let aead = aead_key(&meta.key);
    let mut body = Vec::with_capacity(body_len);
    let mut piece = Vec::with_capacity(CHUNK + TAG);
    for (i, sealed_piece) in sealed.chunks(CHUNK + TAG).enumerate() {
        piece.clear();
        piece.extend_from_slice(sealed_piece);
        let plain = aead
            .open_in_place(nonce(i), Aad::from(aad(i + 1 == chunks)), &mut piece)
            .map_err(|_| FileError::Sealed)?;
        body.extend_from_slice(plain);
    }
    if meta.deflated {
        inflate(&body, size)
    } else {
        body.truncate(size);
        Ok(body)
    }
}

/// How many chunks the bytes after the commitment hold, or `None` for a
/// length no seal writes: every chunk but the last is full, and the last
/// carries at least one byte unless it is the only one.
fn chunks_in(sealed: usize) -> Option<usize> {
    if sealed < TAG {
        return None;
    }
    let n = sealed.div_ceil(CHUNK + TAG);
    let last = sealed - (n - 1) * (CHUNK + TAG);
    (last > TAG || n == 1).then_some(n)
}

pub(crate) fn commitment(key: &[u8; 32], deflated: bool, size: u64) -> [u8; COMMIT] {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&key, &commit_input(deflated, size));
    tag.as_ref().try_into().expect("HMAC-SHA256 is 32 bytes")
}

/// What the commitment signs: the label, the deflate flag and the size.
fn commit_input(deflated: bool, size: u64) -> [u8; COMMIT_LABEL.len() + 9] {
    let mut m = [0u8; COMMIT_LABEL.len() + 9];
    m[..COMMIT_LABEL.len()].copy_from_slice(COMMIT_LABEL);
    m[COMMIT_LABEL.len()] = deflated as u8;
    m[COMMIT_LABEL.len() + 1..].copy_from_slice(&size.to_be_bytes());
    m
}

fn aead_key(key: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32-byte key"))
}

fn nonce(index: usize) -> Nonce {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&(index as u64).to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

fn aad(last: bool) -> [u8; 14] {
    let mut a = [0u8; 14];
    a[..13].copy_from_slice(AAD_LABEL);
    a[13] = last as u8;
    a
}

// ── Deflate ───────────────────────────────────────────────────────────────

/// Whether a deflate of `deflated` bytes is worth a reader's inflate of
/// `plain` bytes: at most 90 % of them.
fn worth_it(deflated: usize, plain: usize) -> bool {
    deflated as u64 * 10 <= plain as u64 * 9
}

/// The raw deflate of `plain`, where that is worth it.
///
/// A format that is compressed already is not tried, and nor is a large file
/// whose first `PROBE` bytes do not shrink: a big archive without a signature
/// known here costs one small deflate, not a whole one, before it goes as it
/// is.
fn deflate(plain: &[u8]) -> Option<Vec<u8>> {
    use miniz_oxide::deflate::compress_to_vec;
    if compressed_already(plain) {
        return None;
    }
    if plain.len() > 4 * PROBE {
        let head = &plain[..PROBE];
        if !worth_it(compress_to_vec(head, LEVEL).len(), head.len()) {
            return None;
        }
    }
    let z = compress_to_vec(plain, LEVEL);
    worth_it(z.len(), plain.len()).then_some(z)
}

/// Whether `b` starts like a format that is compressed already, where deflate
/// would spend time to save nothing: archives and office documents (ZIP
/// inside), images, audio, video, PDF.
fn compressed_already(b: &[u8]) -> bool {
    const SIGNATURES: &[&[u8]] = &[
        b"PK\x03\x04", // zip: docx/xlsx/pptx, odt, jar, apk, epub
        b"PK\x05\x06", // an empty zip
        b"PK\x07\x08", // a spanned zip
        b"\x1f\x8b",   // gzip
        b"BZh",
        b"\xfd7zXZ\x00",
        b"\x28\xb5\x2f\xfd", // zstd
        b"7z\xbc\xaf\x27\x1c",
        b"Rar!\x1a\x07",
        b"%PDF-",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff", // jpeg
        b"GIF8",
        b"\x1a\x45\xdf\xa3", // matroska, webm
        b"OggS",             // vorbis, opus
        b"fLaC",
        b"ID3", // mp3 with a tag
        // mp3 frames without one; not every 0xFFEx, which takes in UTF-16 text's FF FE
        b"\xff\xfb",
        b"\xff\xfa",
        b"\xff\xf3",
        b"\xff\xf2",
    ];
    SIGNATURES.iter().any(|s| b.starts_with(s))
        // RIFF: WebP and AVI (WAV is plain PCM, so it is tried)
        || (b.starts_with(b"RIFF") && matches!(b.get(8..12), Some(b"WEBP" | b"AVI ")))
        // ISO media: mp4, mov, m4a, 3gp, heic, avif
        || b.get(4..8) == Some(&b"ftyp"[..])
}

/// `body` inflated, if it starts with a raw deflate stream of exactly `size`
/// bytes. What follows the stream is padding.
pub(crate) fn inflate(body: &[u8], size: usize) -> Result<Vec<u8>, FileError> {
    let mut out = Vec::new();
    inflate_into(body, size, &mut out)?;
    Ok(out)
}

/// `inflate`, into `out`, which keeps whatever it reached.
///
/// The output grows as the stream asks, up to one byte past `size`, and by
/// exactly what it asks: a stream that would write more stops there, however
/// small it is, and a reader holds no more than the file.
fn inflate_into(body: &[u8], size: usize, out: &mut Vec<u8>) -> Result<(), FileError> {
    let cap = size + 1;
    let first = cap.min(body.len().saturating_mul(4).max(CHUNK));
    out.clear();
    // Exact: `resize` alone grows the allocation by doubling, so the last
    // step could take nearly twice `size`.
    out.reserve_exact(first);
    out.resize(first, 0);
    let mut state = Box::<DecompressorOxide>::default();
    let (mut read, mut written) = (0, 0);
    loop {
        let rest = body.get(read..).ok_or(FileError::Malformed)?;
        let (status, used, wrote) = decompress(
            &mut state,
            rest,
            out,
            written,
            inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF,
        );
        read += used;
        written += wrote;
        match status {
            TINFLStatus::Done => break,
            TINFLStatus::HasMoreOutput if out.len() < cap => {
                let grown = out.len().saturating_mul(2).min(cap);
                out.reserve_exact(grown - out.len());
                out.resize(grown, 0);
            }
            _ => return Err(FileError::Malformed),
        }
    }
    out.truncate(written);
    if written != size {
        return Err(FileError::Malformed);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
