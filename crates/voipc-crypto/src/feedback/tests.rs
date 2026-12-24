use super::*;
use libsignal_protocol::KeyPair;
use rand::RngCore as _;

fn pair() -> (String, PrivateKey) {
    let pair = KeyPair::generate(&mut crate::rng());
    let key = voipc_protocol::conv::hex(pair.public_key.public_key_bytes());
    (key, pair.private_key)
}

#[test]
fn a_report_opens_with_its_key_and_no_other() {
    let (key, private) = pair();
    let sealed = seal(&key, "The share froze. Grüße").unwrap();
    assert_eq!(
        open(&private, &sealed.bytes).unwrap(),
        "The share froze. Grüße"
    );
    assert_eq!(sealed.reference, reference(&sealed.bytes));
    assert!(open(&pair().1, &sealed.bytes).is_err(), "another key");
    assert!(
        open(&private, &sealed.bytes[..sealed.bytes.len() - 1]).is_err(),
        "cut"
    );
    assert!(open(&private, b"").is_err());
    // The same report twice is not the same bytes: nobody can tell that it is
    assert_ne!(
        seal(&key, "a").unwrap().bytes,
        seal(&key, "a").unwrap().bytes
    );
}

#[test]
fn the_reference_is_the_inboxs_too() {
    // tools/inbox/test_inbox.py holds the same pair
    assert_eq!(reference(b"voipc"), "4GMB-6F0R");
}

#[test]
fn a_report_too_long_loses_its_middle() {
    let (key, private) = pair();
    // Hex of random bytes: deflate halves it, no more
    let mut noise = vec![0u8; 1024 * 1024];
    crate::rng().fill_bytes(&mut noise);
    let text = format!(
        "my words ü{}the last line",
        voipc_protocol::conv::hex(&noise)
    );
    let sealed = seal(&key, &text).unwrap();
    assert!(sealed.bytes.len() <= MAX_SEALED, "{}", sealed.bytes.len());
    let opened = open(&private, &sealed.bytes).unwrap();
    assert!(opened.starts_with("my words ü") && opened.ends_with("the last line"));
    assert!(opened.contains("cut: too long to send"));
}

#[test]
fn a_small_report_that_opens_to_a_huge_one_is_refused() {
    let (key, private) = pair();
    let key =
        PublicKey::from_djb_public_key_bytes(&voipc_protocol::conv::unhex::<32>(&key).unwrap())
            .unwrap();
    let bomb = miniz_oxide::deflate::compress_to_vec(&vec![b'a'; MAX_TEXT + 1], 6);
    assert!(bomb.len() < 64 * 1024);
    let sealed = key.seal(INFO, &[], &bomb).unwrap();
    assert!(open(&private, &sealed).is_err());
}

#[test]
fn the_built_in_key_is_one() {
    if let Some(inbox) = INBOX {
        assert!(seal(inbox.key, "x").is_ok());
        assert!(!inbox.host.is_empty() && !inbox.host.contains(['/', ':']));
    }
}
