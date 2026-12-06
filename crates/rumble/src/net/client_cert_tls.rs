//! The TLS client configuration that presents `identity::ClientCertificate` as a TLS
//! client-authentication certificate — how real Mumble servers recognize registered users.
//!
//! Until STEP 9.6 this module built its own `rustls::ClientConfig` with a copy of librumble's private
//! "accept any server certificate" verifier, because `mumble_client::tls` only offered a config without
//! client authentication. librumble now has `tls::client_config_with_client_auth` (same verifier, same
//! aws-lc-rs provider), so this is a thin adapter from rumble's identity type to it. The config goes to
//! `mumble_client::connect::connect_host` (see `bridge.rs::run_connection`); connections with no
//! identity use `mumble_client::tls::client_config()`.

use std::sync::Arc;

use rustls::ClientConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::identity::ClientCertificate;

/// A TLS client config that presents `identity`. Built before the TCP connect, so a key rustls cannot
/// use fails here, without spending one of the server's connection attempts.
///
/// The key DER is copied into rustls, which drops its copy without zeroing it (a residual documented
/// on `tls::client_config_with_client_auth`); `identity` itself stays zeroized on drop.
pub fn config_for(identity: &ClientCertificate) -> Result<Arc<ClientConfig>, rustls::Error> {
    let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    mumble_client::tls::client_config_with_client_auth(cert_chain, key).map(Arc::new)
}

#[cfg(test)]
mod tests {
    use rustls::client::danger::HandshakeSignatureValid;
    use rustls::crypto::CryptoProvider;
    use rustls::pki_types::{CertificateDer as ServerCertDer, PrivateKeyDer as ServerKeyDer, PrivatePkcs8KeyDer as ServerPkcs8KeyDer, ServerName, UnixTime};
    use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
    use rustls::{DigitallySignedStruct, DistinguishedName, Error as TlsError, ServerConfig, SignatureScheme};
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::identity::{CertificateSubject, generate_identity};

    /// Accepts any client certificate without chain-of-trust validation — the server-side mirror of
    /// librumble's accept-any-server-certificate verifier, needed only so this test's mock server can require client auth at
    /// all without a real CA. Real Mumble servers behave the same way (they don't validate the client
    /// cert's chain either, only use its fingerprint as the identity) — this is not production code,
    /// it exists purely to prove `config_for` actually presents the certificate during the handshake.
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
        // Explicit provider on both sides (`builder_with_provider`, matching librumble's client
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
        let config = config_for(&client_identity.client_certificate()).unwrap();
        let client_tls = mumble_client::tls::connect_with_config(client_io, server_name, config).await.unwrap();

        let server_tls = server.await.unwrap();
        let presented = server_tls.get_ref().1.peer_certificates().expect("client must have presented a certificate");
        assert_eq!(presented.len(), 1);
        assert_eq!(presented[0].as_ref(), client_identity.cert_der.as_slice());

        drop(client_tls);
    }
}
