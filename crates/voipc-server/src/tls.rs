//! The TLS side of the listener: the certificate and key it loads, their fingerprint, and
//! the protocols it offers.

use super::*;

use x509_parser::time::ASN1Time;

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

const DAY: i64 = 24 * 60 * 60;

/// When the server's certificate ends, and from when on (Unix seconds) whoever runs it should
/// hear of that.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CertEnd {
    ends: ASN1Time,
    warn_from: i64,
}

impl CertEnd {
    /// `None` for a certificate this does not read; TLS may still take it.
    pub(super) fn of(cert: &CertificateDer<'_>) -> Option<Self> {
        let (_, cert) = x509_parser::parse_x509_certificate(cert).ok()?;
        let life = cert.validity();
        let ends = life.not_after;
        // The last third of its life at most: one of a few days is renewed days before its end
        let last_third = (ends.timestamp() - life.not_before.timestamp()) / 3;
        Some(Self {
            ends,
            warn_from: ends.timestamp() - last_third.min(14 * DAY),
        })
    }

    /// What is wrong with the certificate `now`, in words for the log and the Load tab.
    pub(crate) fn warning(&self, now: i64) -> Option<String> {
        let left = self.ends.timestamp() - now;
        let when = match left / DAY {
            _ if now < self.warn_from => return None,
            _ if left <= 0 => "has ended".to_string(),
            0 => "ends today".to_string(),
            1 => "ends in 1 day".to_string(),
            days => format!("ends in {days} days"),
        };
        Some(format!(
            "The server's certificate {when}: renew it, then restart the server, which reads it only when it starts (OPERATING.md 4)."
        ))
    }
}

/// The first PKCS#1, PKCS#8 or SEC1 private key in the file.
pub(super) fn load_key(path: &str) -> Result<PrivateKeyDer<'static>> {
    let key_data = fs::read(path).with_context(|| format!("failed to read key: {}", path))?;
    PrivateKeyDer::from_pem_slice(&key_data)
        .with_context(|| format!("no private key found in {}", path))
}

/// The certificate and key, and the acceptor the TCP listener hands its connections to.
pub(super) struct Tls {
    pub(super) certs: Vec<CertificateDer<'static>>,
    pub(super) key: PrivateKeyDer<'static>,
    pub(super) acceptor: TlsAcceptor,
    pub(super) end: Option<CertEnd>,
}

impl Tls {
    pub(super) fn load(config: &ServerConfig) -> Result<Self> {
        // Load TLS certificate and key: the QUIC endpoint serves them to native
        // clients (by SNI), the TCP listener to browsers loading the page.
        let certs = load_certs(&config.cert_path)?;
        let key = load_key(&config.key_path)?;
        // What an app pins when it first meets a self-signed server: users can
        // compare it (`voipc-server cert fingerprint` prints it too)
        info!(
            "certificate fingerprint (SHA-256): {}",
            fingerprint(&certs[0])
        );
        let end = CertEnd::of(&certs[0]);
        if let Some(CertEnd { ends, .. }) = &end {
            info!("the certificate ends on {ends}");
        }

        let mut tls_config =
            rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
                .with_no_client_auth()
                .with_single_cert(certs.clone(), key.clone_key())
                .context("invalid TLS configuration")?;
        // Browsers get the web client over HTTP/2 only. A connection without
        // ALPN (a pre-0.5 native client) is closed.
        tls_config.alpn_protocols = alpn_protocols();

        let tls_acceptor = TlsAcceptor::from(Arc::new(tls_config));
        Ok(Tls {
            certs,
            key,
            acceptor: tls_acceptor,
            end,
        })
    }
}

#[cfg(test)]
mod tests;
