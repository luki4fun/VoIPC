//! The TLS side of the listener: the certificate and key it loads, their fingerprint, and
//! the protocols it offers.

use super::*;

/// What the TLS listener offers. `h2` comes first because rustls picks in the
/// server's order: a browser loading the page offers both and gets HTTP/2.
/// `http/1.1` is for what offers nothing else: the native clients' file
/// transfers (`/f/`, files.rs), always, and the TCP fallback's WebSocket
/// (tunnel.rs), which refuses `GET /voipc` with 403 while the fallback is off.
pub(super) fn alpn_protocols() -> Vec<Vec<u8>> {
    vec![b"h2".to_vec(), b"http/1.1".to_vec()]
}

pub(super) fn load_certs(path: &str) -> Result<Vec<CertificateDer<'static>>> {
    let cert_data = fs::read(path).with_context(|| format!("failed to read cert: {}", path))?;
    let certs = CertificateDer::pem_slice_iter(&cert_data)
        .collect::<Result<Vec<_>, _>>()
        .context("failed to parse certificates")?;

    if certs.is_empty() {
        anyhow::bail!("no certificates found in {}", path);
    }

    Ok(certs)
}

/// SHA-256 of a certificate, colon-separated hex: what the desktop app pins
/// for a self-signed server (`transport.rs` `TofuCertVerifier`).
pub(super) fn fingerprint(cert: &CertificateDer<'_>) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, cert.as_ref());
    digest
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// The first PKCS#1, PKCS#8 or SEC1 private key in the file.
pub(super) fn load_key(path: &str) -> Result<PrivateKeyDer<'static>> {
    let key_data = fs::read(path).with_context(|| format!("failed to read key: {}", path))?;
    PrivateKeyDer::from_pem_slice(&key_data)
        .with_context(|| format!("no private key found in {}", path))
}
