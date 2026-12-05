//! What the TLS listener offers, through a real handshake.

use super::*;

/// A page load must keep getting HTTP/2, and a native client's file
/// transfer must get http/1.1, whether or not the fallback is on: through
/// a real handshake.
#[tokio::test]
async fn http1_is_offered_next_to_h2() {
    use rustls::pki_types::{PrivatePkcs8KeyDer, ServerName};

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let operator = wtransport::Identity::self_signed(["localhost"]).unwrap();
    let cert = CertificateDer::from(operator.certificate_chain().as_slice()[0].der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        operator.private_key().secret_der().to_vec(),
    ));
    let handshake = |offer: &'static [u8]| {
        let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key.clone_key())
            .unwrap();
        server.alpn_protocols = alpn_protocols();
        // No roots: a handshake that gets past ALPN fails on the certificate
        let mut client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        client.alpn_protocols = vec![offer.to_vec()];
        async move {
            let (c, s) = tokio::io::duplex(1 << 16);
            tokio::spawn(async move { TlsAcceptor::from(Arc::new(server)).accept(s).await });
            let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
            let name = ServerName::try_from("localhost").unwrap();
            connector.connect(name, c).await.unwrap_err().to_string()
        }
    };

    let past_alpn = handshake(b"http/1.1").await;
    assert!(!past_alpn.contains("NoApplicationProtocol"), "{past_alpn}");
    let refused = handshake(b"h3").await;
    assert!(refused.contains("NoApplicationProtocol"), "{refused}");
    assert_eq!(alpn_protocols()[0], b"h2", "page loads would get HTTP/1.1");
}
