use super::*;

// Known answers from Node's crypto (OpenSSL) and zlib, not from this code:
// createHmac("sha256", KEY) over the label, the flag byte and the size as
// a u64 BE, createCipheriv("aes-256-gcm", KEY, nonce) with setAAD per
// chunk, zlib.deflateRawSync(…, { level: 9 }), and createHash("sha256")
// over the blob. The key is 00 01 … 1f.
const KEY: [u8; 32] = {
    let mut k = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        k[i] = i as u8;
        i += 1;
    }
    k
};
/// The commitment of an empty file, as it is.
const KNOWN_COMMIT: &str = "755af933bd3cc3260cf646d56d77afdbd9652c16444241a9679006728eff1282";
/// 70 000 bytes of `(i * 31 + 7) % 251`, as they are: two chunks.
const KNOWN_TWO_CHUNKS: &str = "0d30a47e0925cb03dd53aec5f436c7dcf175a1c2601a20703265d249784af61a";
/// The first 65 536 of those: one full chunk and no empty one after it.
const KNOWN_ONE_FULL: &str = "543ee21f93857d1d3341e387ea9197939111fa1287ea723cf1395a7e5ea8d2ba";
const KNOWN_EMPTY: &str = "755af933bd3cc3260cf646d56d77afdbd9652c16444241a9679006728eff1282\
                               a29cbc62c81290fa5fd3994ed0f4b492";
/// "voipc " 1000 times, deflated by zlib (level 9, raw).
const ZLIB_BLOB: &str = "c8526e5373e4b6d852ecec171fc12b9ebb4f96111087be7c628dfd0f588f6ea9\
                             e37814dfb52c87bdb8ff5513510866a2909e94e543b3b699ed4505ee1e493069\
                             70387b2659dc986b164c13f5837769c3ab";
const ZLIB_HASH: &str = "09e4cc6c89bf8762356f8ae6270d1be70d77cab6db5949702d288f7b62c5ec8e";
/// `pattern(1000)` stored, with 100 zero bytes of padding after it.
const KNOWN_PADDED: &str = "b0b71c9708ae158382a91b022fdc56d8f35a8ea0c9a9ad6ecf75a26a77278906";

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + 7) % 251) as u8).collect()
}

fn unhex_vec(h: &str) -> Vec<u8> {
    (0..h.len() / 2)
        .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap())
        .collect()
}

/// Bytes that do not compress (SHA-256 in counter mode), the same every run.
fn noise(len: usize) -> Vec<u8> {
    (0u64..)
        .flat_map(|i| blob_hash(&i.to_be_bytes()))
        .take(len)
        .collect()
}

fn text(len: usize) -> Vec<u8> {
    b"2026-10-27 12:00:00 INFO relay: a user joined channel 3\n"
        .iter()
        .copied()
        .cycle()
        .take(len)
        .collect()
}

/// `blob` changed by `edit`, with a meta whose hash matches the change,
/// so the check under test is the one past the hash.
fn rehashed(meta: &FileMeta, blob: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> (FileMeta, Vec<u8>) {
    let mut blob = blob.to_vec();
    edit(&mut blob);
    let meta = FileMeta {
        hash: blob_hash(&blob),
        ..meta.clone()
    };
    (meta, blob)
}

#[test]
fn known_answers() {
    assert_eq!(hex(&commitment(&KEY, false, 0)), KNOWN_COMMIT);

    let plain = pattern(70_000);
    let (meta, blob) = seal_with(KEY, &plain, false).unwrap();
    assert_eq!(blob.len(), 32 + 70_000 + 2 * 16);
    assert_eq!(hex(&meta.hash), KNOWN_TWO_CHUNKS);
    assert_eq!(open(&meta, &blob).unwrap(), plain);

    let (meta, blob) = seal_with(KEY, &plain[..CHUNK], false).unwrap();
    assert_eq!(blob.len(), 32 + CHUNK + 16);
    assert_eq!(hex(&meta.hash), KNOWN_ONE_FULL);

    let (meta, blob) = seal_with(KEY, b"", true).unwrap();
    assert_eq!(hex(&blob), KNOWN_EMPTY);
    assert!(!meta.deflated);
    assert_eq!(open(&meta, &blob).unwrap(), b"");
}

/// The reader's half against another deflate: what zlib wrote opens here.
#[test]
fn a_blob_deflated_by_zlib_opens() {
    let blob = unhex_vec(ZLIB_BLOB);
    let meta = FileMeta {
        hash: unhex::<32>(ZLIB_HASH).unwrap(),
        key: KEY,
        size: 6000,
        deflated: true,
    };
    assert_eq!(blob_hash(&blob), meta.hash);
    assert_eq!(open(&meta, &blob).unwrap(), b"voipc ".repeat(1000));
}

#[test]
fn every_length_round_trips_and_has_the_length_it_should() {
    for len in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 3 * CHUNK, 3 * CHUNK + 17] {
        for plain in [noise(len), text(len)] {
            let (meta, blob) = seal(&plain, true).unwrap();
            assert_eq!(meta.size, len as u64);
            assert_eq!(meta.hash, blob_hash(&blob));
            if !meta.deflated {
                let chunks = len.div_ceil(CHUNK).max(1);
                assert_eq!(blob.len(), 32 + len + chunks * 16, "{len}");
                assert_eq!(sealed_len(len as u64), blob.len() as u64, "{len}");
            }
            assert_eq!(open(&meta, &blob).unwrap(), plain, "{len}");
        }
    }
}

#[test]
fn a_fresh_key_every_time() {
    let (a, blob_a) = seal(b"same file", false).unwrap();
    let (b, blob_b) = seal(b"same file", false).unwrap();
    assert_ne!(a.key, b.key);
    assert_ne!(blob_a, blob_b);
}

#[test]
fn another_blob_is_not_this_file() {
    let (meta, blob) = seal(&text(5000), true).unwrap();
    let (_, other) = seal(&text(5000), true).unwrap();
    assert_eq!(open(&meta, &other), Err(FileError::NotThisFile));
    let mut flipped = blob.clone();
    flipped[40] ^= 1;
    assert_eq!(open(&meta, &flipped), Err(FileError::NotThisFile));
}

#[test]
fn another_key_is_refused_by_the_commitment() {
    let (meta, blob) = seal(&pattern(1000), false).unwrap();
    let wrong = FileMeta {
        key: [9; 32],
        ..meta.clone()
    };
    assert_eq!(open(&wrong, &blob), Err(FileError::WrongKey));
    // The commitment altered.
    let (m, b) = rehashed(&meta, &blob, |b| b[0] ^= 1);
    assert_eq!(open(&m, &b), Err(FileError::WrongKey));
    // A commitment to the other key does not make the chunks open under it.
    let (m, b) = rehashed(&wrong, &blob, |b| {
        b[..32].copy_from_slice(&commitment(&[9; 32], false, 1000))
    });
    assert_eq!(open(&m, &b), Err(FileError::Sealed));
}

#[test]
fn any_altered_byte_is_refused() {
    let plain = pattern(2 * CHUNK + 100);
    let (meta, blob) = seal(&plain, false).unwrap();
    // The first chunk's body and tag, the second's, and the short last one.
    for at in [
        32,
        32 + CHUNK,
        32 + CHUNK + 15,
        32 + CHUNK + 16,
        blob.len() - 1,
    ] {
        let (m, b) = rehashed(&meta, &blob, |b| b[at] ^= 0x80);
        assert_eq!(open(&m, &b), Err(FileError::Sealed), "byte {at}");
    }
}

#[test]
fn a_blob_cut_short_or_added_to_is_refused() {
    let plain = pattern(3 * CHUNK);
    let (meta, blob) = seal(&plain, false).unwrap();
    let piece = CHUNK + TAG;

    // Cut at a chunk boundary, with a size and a commitment that match
    // what is left (only a sender with the key can make that): the chunk
    // now last was not sealed as the last.
    let cut = FileMeta {
        size: 2 * CHUNK as u64,
        ..meta.clone()
    };
    let (m, b) = rehashed(&cut, &blob, |b| {
        b.truncate(32 + 2 * piece);
        b[..32].copy_from_slice(&commitment(&meta.key, false, 2 * CHUNK as u64));
    });
    assert_eq!(open(&m, &b), Err(FileError::Sealed));
    // Without the new commitment it does not get that far.
    let (m, b) = rehashed(&cut, &blob, |b| b.truncate(32 + 2 * piece));
    assert_eq!(open(&m, &b), Err(FileError::WrongKey));

    // Cut inside a chunk.
    let (m, b) = rehashed(&meta, &blob, |b| b.truncate(b.len() - 1));
    assert_eq!(open(&m, &b), Err(FileError::Malformed));

    // Added to: a fourth chunk, and the size to match it.
    let longer = FileMeta {
        size: 3 * CHUNK as u64 + 1,
        ..meta.clone()
    };
    let (m, b) = rehashed(&longer, &blob, |b| {
        b.extend_from_slice(&[0; TAG + 1]);
        b[..32].copy_from_slice(&commitment(&meta.key, false, 3 * CHUNK as u64 + 1));
    });
    assert_eq!(open(&m, &b), Err(FileError::Sealed));

    // An empty chunk after full ones: no seal writes it.
    let (m, b) = rehashed(&meta, &blob, |b| b.extend_from_slice(&[0; TAG]));
    assert_eq!(open(&m, &b), Err(FileError::Malformed));

    // Nothing past the commitment, or not even a whole commitment.
    for len in [0, 31, 32, 32 + TAG - 1] {
        let (m, b) = rehashed(&meta, &blob, |b| b.truncate(len));
        assert_eq!(open(&m, &b), Err(FileError::Malformed), "{len}");
    }
}

#[test]
fn chunks_moved_are_refused() {
    let (meta, blob) = seal(&pattern(3 * CHUNK), false).unwrap();
    let piece = CHUNK + TAG;
    let (m, b) = rehashed(&meta, &blob, |b| {
        let (first, rest) = b[32..].split_at_mut(piece);
        first.swap_with_slice(&mut rest[..piece]);
    });
    assert_eq!(open(&m, &b), Err(FileError::Sealed));
}

#[test]
fn the_size_a_message_claims_must_be_the_files() {
    let (meta, blob) = seal(&pattern(1000), false).unwrap();
    // Longer than the body: refused before the hash. Shorter: the body
    // could hold padding, so it is the commitment to the size that refuses.
    let m = FileMeta {
        size: 1001,
        ..meta.clone()
    };
    assert_eq!(open(&m, &blob), Err(FileError::Malformed));
    for size in [999, 0] {
        let m = FileMeta {
            size,
            ..meta.clone()
        };
        assert_eq!(open(&m, &blob), Err(FileError::WrongKey), "{size}");
    }
    let huge = FileMeta {
        size: MAX_FILE_PLAIN + 1,
        ..meta.clone()
    };
    assert_eq!(open(&huge, &blob), Err(FileError::TooLarge));

    let (meta, blob) = seal(&text(10_000), true).unwrap();
    assert!(meta.deflated);
    for size in [9_999, 10_001] {
        let m = FileMeta {
            size,
            ..meta.clone()
        };
        assert_eq!(open(&m, &blob), Err(FileError::WrongKey), "{size}");
    }
}

#[test]
fn a_file_over_the_limit_is_not_sealed() {
    let plain = vec![0u8; MAX_FILE_PLAIN as usize + 1];
    assert_eq!(seal(&plain, false).err(), Some(FileError::TooLarge));
}

#[test]
/// v1 opened a deflated blob as its raw deflate bytes when a message
/// claimed it stored, with the body's length as the size: one blob id, two
/// files (S-007). The commitment binds both now.
fn the_deflate_flag_must_be_the_truth() {
    let (meta, blob) = seal(&pattern(1000), false).unwrap();
    let m = FileMeta {
        deflated: true,
        ..meta
    };
    assert_eq!(open(&m, &blob), Err(FileError::WrongKey));

    let (meta, blob) = seal(&text(10_000), true).unwrap();
    // Claimed stored at the file's size: longer than the body.
    let body_len = blob.len() - 32 - TAG;
    let m = FileMeta {
        deflated: false,
        ..meta.clone()
    };
    assert_eq!(open(&m, &blob), Err(FileError::Malformed));
    // Claimed stored at the body's size: v1 handed out the deflate bytes.
    let m = FileMeta {
        deflated: false,
        size: body_len as u64,
        ..meta
    };
    assert_eq!(open(&m, &blob), Err(FileError::WrongKey));
}

/// Padding after the file, inside the sealed body, is dropped: a later
/// sender may hide a file's exact size, and this reader still opens it.
#[test]
fn padding_after_the_file_is_dropped() {
    let file = pattern(1000);
    let body = [&file[..], &[0u8; 100]].concat();
    let blob = seal_body(&KEY, false, 1000, &body);
    assert_eq!(hex(&blob_hash(&blob)), KNOWN_PADDED);
    let meta = FileMeta {
        hash: blob_hash(&blob),
        key: KEY,
        size: 1000,
        deflated: false,
    };
    assert_eq!(open(&meta, &blob).unwrap(), file);

    let text = text(10_000);
    let z = miniz_oxide::deflate::compress_to_vec(&text, 6);
    let body = [&z[..], &[0u8; 3 * CHUNK][..]].concat();
    let blob = seal_body(&KEY, true, text.len() as u64, &body);
    let meta = FileMeta {
        hash: blob_hash(&blob),
        key: KEY,
        size: text.len() as u64,
        deflated: true,
    };
    assert_eq!(open(&meta, &blob).unwrap(), text);
}

/// A few kilobytes that inflate to megabytes stop one byte past the size
/// their message claims, and hold no more than that while they run.
#[test]
fn a_deflate_bomb_stops_at_the_claimed_size() {
    // Not a power of two, so the last step of the growth is a clamped one.
    let zeros = vec![0u8; 3 * 1024 * 1024 + 12_345];
    let bomb = miniz_oxide::deflate::compress_to_vec(&zeros, 9);
    assert!(bomb.len() < 4096, "{}", bomb.len());

    let mut out = Vec::new();
    assert_eq!(inflate_into(&bomb, zeros.len(), &mut out), Ok(()));
    assert_eq!(out, zeros);
    assert!(out.capacity() <= zeros.len() + 1, "{}", out.capacity());

    for claimed in [4096, 1024 * 1024 + 7, zeros.len() - 1] {
        let mut out = Vec::new();
        assert_eq!(
            inflate_into(&bomb, claimed, &mut out),
            Err(FileError::Malformed)
        );
        assert!(out.len() <= claimed + 1, "{claimed}: wrote {}", out.len());
        assert!(
            out.capacity() <= claimed + 1,
            "{claimed}: held {}",
            out.capacity()
        );
    }

    // Through `open`, sealed by a sender who claims 4096 bytes, so it is
    // the inflate that refuses.
    let sealed = |size: u64| {
        let blob = seal_body(&KEY, true, size, &bomb);
        let meta = FileMeta {
            hash: blob_hash(&blob),
            key: KEY,
            size,
            deflated: true,
        };
        (meta, blob)
    };
    let (meta, blob) = sealed(4096);
    assert_eq!(open(&meta, &blob), Err(FileError::Malformed));
    let (whole, blob) = sealed(zeros.len() as u64);
    assert_eq!(open(&whole, &blob).unwrap(), zeros);
}

#[test]
fn a_deflate_stream_must_be_whole() {
    let file = text(10_000);
    let mut body = miniz_oxide::deflate::compress_to_vec(&file, 6);
    assert_eq!(inflate(&body, file.len()).unwrap(), file);
    // Cut short.
    assert_eq!(
        inflate(&body[..body.len() - 1], file.len()),
        Err(FileError::Malformed)
    );
    // Something after it, sealed by the sender along with it: padding.
    body.push(0);
    assert_eq!(inflate(&body, file.len()).unwrap(), file);
    // Not deflate at all.
    assert_eq!(inflate(&[0xff; 64], 64), Err(FileError::Malformed));
    assert_eq!(inflate(&[], 0), Err(FileError::Malformed));
}

#[test]
fn what_gets_deflated() {
    assert!(worth_it(90, 100));
    assert!(!worth_it(91, 100));
    assert!(!worth_it(2, 0));

    // Text shrinks; noise does not; nothing does without `compress`.
    assert!(seal(&text(4096), true).unwrap().0.deflated);
    assert!(!seal(&noise(4096), true).unwrap().0.deflated);
    assert!(!seal(&text(4096), false).unwrap().0.deflated);
    assert!(!seal(b"", true).unwrap().0.deflated);
    assert!(!seal(b"hi", true).unwrap().0.deflated, "too small to gain");

    // A compressed format is not tried, however well the rest would shrink.
    let known: [&[u8]; 19] = [
        b"PK\x03\x04",
        b"\x1f\x8b\x08",
        b"BZh9",
        b"\xfd7zXZ\x00",
        b"\x28\xb5\x2f\xfd",
        b"7z\xbc\xaf\x27\x1c",
        b"Rar!\x1a\x07\x01",
        b"%PDF-1.7",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff\xe0",
        b"GIF89a",
        b"\x1a\x45\xdf\xa3",
        b"OggS",
        b"fLaC",
        b"ID3\x04",
        b"\xff\xfb\x90",
        b"RIFF\0\0\0\0WEBP",
        b"RIFF\0\0\0\0AVI ",
        b"\0\0\0\x18ftypisom",
    ];
    for signature in known {
        let label = hex(signature);
        let head = [signature, &text(4096)].concat();
        let (meta, blob) = seal(&head, true).unwrap();
        assert!(!meta.deflated, "{label}");
        assert_eq!(open(&meta, &blob).unwrap(), head);
    }
    // UTF-16 text starts FF FE, near an mp3 frame; it is text, and shrinks.
    let utf16: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(text(4096).into_iter().flat_map(|c| [c, 0]))
        .collect();
    assert!(seal(&utf16, true).unwrap().0.deflated);
    // WAV is plain PCM: tried.
    let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
    wav.extend_from_slice(&text(4096));
    assert!(seal(&wav, true).unwrap().0.deflated);
}

/// A large file goes as it is when its start does not shrink, and is
/// deflated whole when it does.
#[test]
fn a_large_file_is_probed_first() {
    let len = 4 * PROBE + 1;
    let mut noisy_start = noise(PROBE);
    noisy_start.resize(len, 0);
    let (meta, blob) = seal(&noisy_start, true).unwrap();
    assert!(!meta.deflated, "the probe saw noise");
    assert_eq!(open(&meta, &blob).unwrap(), noisy_start);

    let mut quiet_start = vec![0u8; 2 * PROBE];
    quiet_start.extend_from_slice(&noise(len - 2 * PROBE));
    let (meta, blob) = seal(&quiet_start, true).unwrap();
    assert!(meta.deflated);
    assert_eq!(open(&meta, &blob).unwrap(), quiet_start);
}

#[test]
fn chunk_counts() {
    let full = CHUNK + TAG;
    assert_eq!(chunks_in(TAG - 1), None);
    assert_eq!(chunks_in(TAG), Some(1), "the empty file");
    assert_eq!(chunks_in(TAG + 1), Some(1));
    assert_eq!(chunks_in(full), Some(1));
    assert_eq!(
        chunks_in(full + 1),
        None,
        "a last chunk too short for its tag"
    );
    assert_eq!(
        chunks_in(full + TAG),
        None,
        "an empty chunk after a full one"
    );
    assert_eq!(chunks_in(full + TAG + 1), Some(2));
    assert_eq!(chunks_in(2 * full), Some(2));
}

#[test]
fn a_messages_meta_is_read_strictly() {
    let (meta, blob) = seal(&text(5000), true).unwrap();
    let (hash, key) = (meta.hash_hex(), meta.key_hex());
    let back = FileMeta::from_parts(&hash, &key, meta.size, meta.deflated).unwrap();
    assert_eq!(back, meta);
    assert_eq!(open(&back, &blob).unwrap(), text(5000));

    let parse = |h: &str, k: &str, size| FileMeta::from_parts(h, k, size, true).err();
    assert_eq!(
        parse(&hash, &key, MAX_FILE_PLAIN + 1),
        Some(FileError::TooLarge)
    );
    assert_eq!(parse(&hash, &key, MAX_FILE_PLAIN), None);
    for (h, k) in [
        (hash.to_uppercase(), key.clone()),
        (hash[2..].to_string(), key.clone()),
        (format!("{hash}00"), key.clone()),
        (hash.clone(), key[2..].to_string()),
        (hash.clone(), format!("+{}", &key[1..])),
    ] {
        assert_eq!(parse(&h, &k, 5000), Some(FileError::Malformed), "{h} {k}");
    }
}

#[test]
fn sealed_lengths() {
    assert_eq!(sealed_len(0), 48);
    assert_eq!(sealed_len(1), 49);
    assert_eq!(sealed_len(CHUNK as u64), 32 + CHUNK as u64 + 16);
    assert_eq!(sealed_len(CHUNK as u64 + 1), 32 + CHUNK as u64 + 1 + 32);
    // An incompressible 10 MiB file is a little over a 10 MiB cap.
    assert_eq!(sealed_len(10 << 20), (10 << 20) + 32 + 160 * 16);
    assert_eq!(MAX_FILE_BLOB, MAX_FILE_PLAIN + 32 + 1024 * 16);
}

#[test]
fn errors_have_names_a_client_can_match() {
    for (e, name) in [
        (FileError::TooLarge, "TooLarge"),
        (FileError::NotThisFile, "NotThisFile"),
        (FileError::WrongKey, "WrongKey"),
        (FileError::Sealed, "Sealed"),
        (FileError::Malformed, "Malformed"),
    ] {
        assert_eq!(e.name(), name);
    }
}

#[test]
fn the_key_never_shows_in_debug() {
    let (meta, _) = seal(b"x", false).unwrap();
    let shown = format!("{meta:?}");
    assert!(shown.contains(&hex(&meta.hash)));
    assert!(!shown.contains(&hex(&meta.key)));
}
