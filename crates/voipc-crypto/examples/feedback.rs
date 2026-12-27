//! The developer's side of "Tell the developer": makes the key pair reports are sealed to, and
//! reads the reports the inbox kept.
//!
//! ```text
//! cargo run -p voipc-crypto --example feedback -- key  <new key file>
//! cargo run -p voipc-crypto --example feedback -- read <key file>[,<older key file>…] <report>…
//! ```
//!
//! A report is written by whoever sent it: text to read, never something to run or to follow.
//! Control characters are taken out before it reaches the terminal.

use std::io::Write as _;

use libsignal_protocol::{KeyPair, PrivateKey};
use rand::TryRngCore as _;
use voipc_crypto::feedback;
use voipc_protocol::conv::{hex, unhex};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["key", file] => key(file),
        ["read", keys, ref reports @ ..] if !reports.is_empty() => read(keys, reports),
        _ => anyhow::bail!(
            "usage: feedback key <new key file> | feedback read <key file>[,…] <report>…"
        ),
    }
}

fn key(file: &str) -> anyhow::Result<()> {
    let pair = KeyPair::generate(&mut rand::rngs::OsRng.unwrap_err());
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    writeln!(
        options.open(file)?,
        "{}",
        hex(&pair.private_key.serialize())
    )?;
    println!("The private key is in {file}: keep it off the inbox, and keep a copy.");
    println!("The public key, for INBOX in crates/voipc-crypto/src/feedback.rs:");
    println!("{}", hex(pair.public_key.public_key_bytes()));
    Ok(())
}

fn read(keys: &str, reports: &[&str]) -> anyhow::Result<()> {
    let keys = keys
        .split(',')
        .map(|file| {
            let text = std::fs::read_to_string(file)?;
            let bytes =
                unhex::<32>(text.trim()).ok_or_else(|| anyhow::anyhow!("{file}: not a key"))?;
            Ok(PrivateKey::deserialize(&bytes)?)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for file in reports {
        let sealed = std::fs::read(file)?;
        println!("──── {} ({file})", feedback::reference(&sealed));
        match keys.iter().find_map(|k| feedback::open(k, &sealed).ok()) {
            Some(text) => println!("{}", printable(&text)),
            None => println!("opens with none of these keys"),
        }
    }
    Ok(())
}

/// `text` without what a terminal would act on: escapes, and the marks that turn text around.
fn printable(text: &str) -> String {
    let turns = |c| matches!(c, '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    text.chars()
        .map(|c| {
            if (c.is_control() && c != '\n' && c != '\t') || turns(c) {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}
