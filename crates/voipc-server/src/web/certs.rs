//! Which certificate a TLS handshake gets: the operator's for native clients, a browser's
//! for the page.

use super::*;

/// TLS server name native clients send to receive the operator certificate
/// instead of the browser-pinned one.
pub const NATIVE_SNI: &str = "voipc-native";

/// Serves the operator certificate to native clients (by SNI) and the
/// rotating self-signed one to everyone else. An edge has no operator
/// certificate (`native` is `None`): everyone gets the rotating one, which
/// the app pins by hash there as the browser does.
pub(super) struct CertPicker {
    pub(super) native: Option<Arc<CertifiedKey>>,
    pub(super) browser: RwLock<Arc<CertifiedKey>>,
}

impl std::fmt::Debug for CertPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CertPicker")
    }
}

impl ResolvesServerCert for CertPicker {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        match &self.native {
            Some(native) if hello.server_name() == Some(NATIVE_SNI) => Some(native.clone()),
            _ => Some(
                self.browser
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ),
        }
    }
}

/// A fresh ECDSA P-256 certificate valid 14 days — what browsers require
/// for hash-pinned certificates — as a rustls key plus the hash `/wt.json`
/// publishes.
pub(crate) fn browser_key(sans: &[String]) -> Result<(Arc<CertifiedKey>, Sha256Digest)> {
    let identity = Identity::self_signed(sans).context("failed to generate browser certificate")?;
    let cert = identity
        .certificate_chain()
        .as_slice()
        .first()
        .expect("self-signed identity carries one certificate");
    let hash = cert.hash();
    let certs = vec![CertificateDer::from(cert.der().to_vec())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        identity.private_key().secret_der().to_vec(),
    ));
    Ok((certified_key(certs, key)?, hash))
}

pub(super) fn certified_key(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<Arc<CertifiedKey>> {
    let signing = rustls::crypto::ring::sign::any_supported_type(&key)
        .context("unsupported private key type")?;
    Ok(Arc::new(CertifiedKey::new(certs, signing)))
}
