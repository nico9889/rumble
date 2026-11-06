//! TLS connect with `identity::ClientCertificate` presented as a TLS client-authentication
//! certificate — how real Mumble servers recognize registered users.
//!
//! `mumble_client::tls::client_config()` hardcodes `.with_no_client_auth()`: its own module doc says
//! this is deliberate, the identity cert is modeled there as an application-level concept, not a
//! TLS-level one (PLAN.md STEP 3's design discussion). Since `librumble` can't be modified, this
//! module builds its own `rustls::ClientConfig` for the identity-bearing path, independently
//! reimplementing the same "accept any server certificate" verifier `mumble_client::tls` documents —
//! mirroring `libmumble`'s `TLS.cpp::verifyCallback` per PORTING.md §8 — rather than copying its
//! private `AcceptAnyServerCert` type, which isn't exported. Connections with no identity keep using
//! `mumble_client::tls::connect` unchanged (see `bridge.rs::run_connection`).

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::identity::ClientCertificate;

#[derive(Debug)]
struct AcceptAnyServerCert {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for AcceptAnyServerCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// Performs the TLS handshake over an already-TCP-connected stream, presenting `identity` as the TLS
/// client-authentication certificate. Mirrors `mumble_client::tls::connect`'s signature exactly so
/// `run_connection` can pick between the two paths uniformly.
pub async fn connect<IO: AsyncRead + AsyncWrite + Unpin>(
    stream: IO,
    server_name: ServerName<'static>,
    identity: &ClientCertificate,
) -> std::io::Result<TlsStream<IO>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));

    let config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports rustls's default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyServerCert { provider }))
        .with_client_auth_cert(cert_chain, key)
        .map_err(std::io::Error::other)?;

    TlsConnector::from(Arc::new(config)).connect(server_name, stream).await
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::{CertificateDer as ServerCertDer, PrivateKeyDer as ServerKeyDer, PrivatePkcs8KeyDer as ServerPkcs8KeyDer};
    use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
    use rustls::{DistinguishedName, ServerConfig};
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::identity::{CertificateSubject, generate_identity};

    /// Accepts any client certificate without chain-of-trust validation — the server-side mirror of
    /// `AcceptAnyServerCert` above, needed only so this test's mock server can require client auth at
    /// all without a real CA. Real Mumble servers behave the same way (they don't validate the client
    /// cert's chain either, only use its fingerprint as the identity) — this is not production code,
    /// it exists purely to prove `connect` actually presents the certificate during the handshake.
    #[derive(Debug)]
    struct AcceptAnyClientCert {
        provider: Arc<CryptoProvider>,
    }

    impl ClientCertVerifier for AcceptAnyClientCert {
        fn offer_client_auth(&self) -> bool {
            true
        }

        fn client_auth_mandatory(&self) -> bool {
            true
        }

        fn root_hint_subjects(&self) -> &[DistinguishedName] {
            &[]
        }

        fn verify_client_cert(
            &self,
            _end_entity: &ServerCertDer<'_>,
            _intermediates: &[ServerCertDer<'_>],
            _now: UnixTime,
        ) -> Result<ClientCertVerified, TlsError> {
            Ok(ClientCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &ServerCertDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &ServerCertDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, TlsError> {
            rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.provider.signature_verification_algorithms.supported_schemes()
        }
    }

    fn test_server_config() -> ServerConfig {
        let server_identity = generate_identity("test-server", CertificateSubject::default()).unwrap();
        // `.clone()`, not a move: `Identity` is `ZeroizeOnDrop` now, so its fields can't be moved out
        // piecemeal (the whole struct must stay intact for `Drop` to zeroize `key_der`).
        let cert = ServerCertDer::from(server_identity.cert_der.clone());
        let key = ServerKeyDer::Pkcs8(ServerPkcs8KeyDer::from(server_identity.key_der.clone()));
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        // Explicit provider on both sides (`builder_with_provider`, matching `connect`'s own client
        // side), not the ambiguous `ServerConfig::builder()`/process-level default — this test never
        // calls `CryptoProvider::install_default()`, and relying on exactly-one-feature auto-detection
        // is fragile across a workspace that also depends on `mumble-client`'s own `rustls` feature.
        ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports rustls's default protocol versions")
            .with_client_cert_verifier(Arc::new(AcceptAnyClientCert { provider }))
            .with_single_cert(vec![cert], key)
            .expect("generated test cert/key must be valid")
    }

    #[tokio::test]
    async fn presents_the_identity_as_a_client_certificate() {
        let (client_io, server_io) = tokio::io::duplex(8192);

        let server = tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(Arc::new(test_server_config()));
            acceptor.accept(server_io).await.unwrap()
        });

        let client_identity = generate_identity("test-client", CertificateSubject::default()).unwrap();
        let server_name = ServerName::try_from("rumble-test.invalid").unwrap();
        let client_tls = connect(client_io, server_name, &client_identity.client_certificate()).await.unwrap();

        let server_tls = server.await.unwrap();
        let presented = server_tls.get_ref().1.peer_certificates().expect("client must have presented a certificate");
        assert_eq!(presented.len(), 1);
        assert_eq!(presented[0].as_ref(), client_identity.cert_der.as_slice());

        drop(client_tls);
    }
}
