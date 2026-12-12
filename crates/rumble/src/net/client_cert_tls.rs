//! The TLS client configuration of a connection: the server-certificate verifier (STEP 9.10) and, when the user
//! connects with an identity, the TLS client certificate that real Mumble servers recognize registered users by.
//!
//! Until STEP 9.6 this module built its own `rustls::ClientConfig` with a copy of librumble's private
//! "accept any server certificate" verifier. Since STEP 9.10 that verifier is never used: [`server_trust_config`]
//! starts from librumble's `tls::client_config`/`client_config_with_client_auth` and always replaces the verifier
//! with a pinned or a "pinned or publicly valid" one (WP-R03 §1.7.3). The config goes to
//! `mumble_client::connect::connect_host` (see `bridge.rs::run_connection_with_deadline`).

use std::sync::Arc;

use mumble_client::tls::{self, CertificatePin, PinAlgorithm};
use rustls::client::VerifierBuilderError;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, RootCertStore};

use crate::identity::ClientCertificate;

/// A TLS client config that presents `identity`. Built before the TCP connect, so a key rustls cannot
/// use fails here, without spending one of the server's connection attempts. Its server verifier is
/// librumble's accept-any one: [`server_trust_config`] replaces it, and nothing else uses this config.
///
/// The key DER is copied into rustls, which drops its copy without zeroing it (a residual documented
/// on `tls::client_config_with_client_auth`); `identity` itself stays zeroized on drop.
pub fn config_for(identity: &ClientCertificate) -> Result<ClientConfig, rustls::Error> {
    let cert_chain = vec![CertificateDer::from(identity.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
    tls::client_config_with_client_auth(cert_chain, key)
}

/// Why [`server_trust_config`] could not build a config.
#[derive(Debug)]
pub enum TlsConfigError {
    /// The identity's certificate or key cannot be used.
    Identity(rustls::Error),
    /// The root store could not be turned into a verifier.
    Verifier(VerifierBuilderError),
}

impl std::fmt::Display for TlsConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TlsConfigError::Identity(e) => write!(
                f,
                "TLS handshake failed: the identity's certificate cannot be used: {e}"
            ),
            TlsConfigError::Verifier(e) => {
                write!(f, "Certificate verification could not be set up: {e}")
            }
        }
    }
}

impl std::error::Error for TlsConfigError {}

/// A digest no certificate has (32 zero bytes): the only pin of the config used when there are neither pins
/// nor roots, so that every server is refused inside the handshake with the presented certificate in the
/// refusal (WP-R03 §1.7.3 step 2, review R3-06). A verifier that refuses everything would make it unneeded
/// (a librumble follow-up).
pub fn no_roots_sentinel() -> CertificatePin {
    CertificatePin::from_digest(PinAlgorithm::Sha256, &[0; 32])
        .expect("32 bytes is the SHA-256 digest length")
}

/// The client config of one connection attempt, with exactly one server verifier, never accept-any
/// (WP-R03 §1.7.3 step 2):
/// - `pins` not empty: only a certificate with one of the pins (`tls::pin_server_certificate`);
/// - no pins, `roots`: only a chain that validates for the server name (`tls::pin_or_pkix_server_certificate`);
/// - no pins, no roots: the [`no_roots_sentinel`] pin, so every server is refused.
///
/// A refusal ends the handshake before the client certificate is presented and before any Mumble message.
pub fn server_trust_config(
    identity: Option<&ClientCertificate>,
    pins: Vec<CertificatePin>,
    roots: Option<Arc<RootCertStore>>,
) -> Result<ClientConfig, TlsConfigError> {
    let mut config = base_config(identity)?;
    match (pins.is_empty(), roots) {
        (false, _) => tls::pin_server_certificate(&mut config, pins).expect("`pins` is not empty"),
        (true, Some(roots)) => tls::pin_or_pkix_server_certificate(&mut config, Vec::new(), roots)
            .map_err(TlsConfigError::Verifier)?,
        (true, None) => tls::pin_server_certificate(&mut config, vec![no_roots_sentinel()])
            .expect("one pin is given"),
    }
    Ok(config)
}

/// The config of the attempt after the user accepted a pinned server's new certificate that appeared to be
/// publicly valid (`TrustDecision::RemovePin`): the old `pins`, **or** a chain that validates against `roots`
/// for the server name. Only that attempt uses it, in memory; the pin is removed only once its handshake has
/// completed (the key proven) and the whole chain validates (review of STEP 9.10, finding 1).
pub fn pins_or_valid_config(
    identity: Option<&ClientCertificate>,
    pins: Vec<CertificatePin>,
    roots: Arc<RootCertStore>,
) -> Result<ClientConfig, TlsConfigError> {
    let mut config = base_config(identity)?;
    tls::pin_or_pkix_server_certificate(&mut config, pins, roots)
        .map_err(TlsConfigError::Verifier)?;
    Ok(config)
}

/// librumble's config, with the identity as a TLS client certificate when there is one. Its accept-any
/// verifier is always replaced by the callers.
fn base_config(identity: Option<&ClientCertificate>) -> Result<ClientConfig, TlsConfigError> {
    match identity {
        Some(identity) => config_for(identity).map_err(TlsConfigError::Identity),
        None => Ok(tls::client_config()),
    }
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

    fn test_server_config() -> (ServerConfig, CertificateDer<'static>) {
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
        let config = ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .expect("aws-lc-rs supports rustls's default protocol versions")
            .with_client_cert_verifier(Arc::new(AcceptAnyClientCert { provider }))
            .with_single_cert(vec![cert.clone()], key)
            .expect("generated test cert/key must be valid");
        (config, cert)
    }

    /// Runs a TLS handshake of `config` against the test server and returns the client's result.
    async fn handshake_with(config: ClientConfig) -> std::io::Result<()> {
        let (client_io, server_io) = tokio::io::duplex(8192);
        let (server_config, _) = test_server_config();
        let server = tokio::spawn(async move {
            TlsAcceptor::from(Arc::new(server_config))
                .accept(server_io)
                .await
                .map(drop)
        });
        let server_name = ServerName::try_from("rumble-test.invalid").unwrap();
        let result =
            mumble_client::tls::connect_with_config(client_io, server_name, Arc::new(config))
                .await
                .map(drop);
        let _ = server.await;
        result
    }

    fn some_roots() -> Option<Arc<RootCertStore>> {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let mut roots = RootCertStore::empty();
        roots
            .add(params.self_signed(&key).unwrap().der().clone())
            .unwrap();
        Some(Arc::new(roots))
    }

    /// WP-R03 §1.7.8: each case installs its own verifier, and none accepts an unknown certificate.
    #[tokio::test]
    async fn server_trust_config_installs_one_refusing_verifier_per_case() {
        let other_pin = CertificatePin::from_digest(PinAlgorithm::Sha256, &[7; 32]).unwrap();

        let pinned = handshake_with(
            server_trust_config(None, vec![other_pin.clone()], some_roots()).unwrap(),
        )
        .await
        .unwrap_err();
        let mismatch = tls::pin_mismatch(&pinned).expect("pinned: refused with a pin mismatch");
        assert_eq!(mismatch.expected(), std::slice::from_ref(&other_pin));
        assert!(
            mismatch.pkix_error().is_none(),
            "a pinned server is checked against its pins only"
        );

        let pkix = handshake_with(server_trust_config(None, Vec::new(), some_roots()).unwrap())
            .await
            .unwrap_err();
        let mismatch = tls::pin_mismatch(&pkix).expect("no pin: refused with a pin mismatch");
        assert!(mismatch.expected().is_empty());
        assert!(
            mismatch.pkix_error().is_some(),
            "no pin: the chain was validated"
        );

        let sentinel = handshake_with(server_trust_config(None, Vec::new(), None).unwrap())
            .await
            .unwrap_err();
        let mismatch = tls::pin_mismatch(&sentinel).expect("no roots: refused with a pin mismatch");
        assert_eq!(mismatch.expected(), &[no_roots_sentinel()]);
    }

    #[test]
    fn a_verifier_builder_error_is_an_error_not_a_fallback() {
        let empty = Some(Arc::new(RootCertStore::empty()));
        let error = server_trust_config(None, Vec::new(), empty).unwrap_err();
        assert!(matches!(error, TlsConfigError::Verifier(_)));
        assert!(
            error
                .to_string()
                .starts_with("Certificate verification could not be set up: "),
            "{error}"
        );
    }

    #[tokio::test]
    async fn presents_the_identity_as_a_client_certificate() {
        let (client_io, server_io) = tokio::io::duplex(8192);

        let (server_config, server_cert) = test_server_config();
        let server = tokio::spawn(async move {
            let acceptor = TlsAcceptor::from(Arc::new(server_config));
            acceptor.accept(server_io).await.unwrap()
        });

        let client_identity = generate_identity("test-client", CertificateSubject::default()).unwrap();
        let server_name = ServerName::try_from("rumble-test.invalid").unwrap();
        // STEP 9.10: with the pinned verifier installed, the identity is still presented.
        let pin = CertificatePin::of(&server_cert, PinAlgorithm::Sha256);
        let config =
            server_trust_config(Some(&client_identity.client_certificate()), vec![pin], None)
                .unwrap();
        let client_tls =
            mumble_client::tls::connect_with_config(client_io, server_name, Arc::new(config))
                .await
                .unwrap();

        let server_tls = server.await.unwrap();
        let presented = server_tls.get_ref().1.peer_certificates().expect("client must have presented a certificate");
        assert_eq!(presented.len(), 1);
        assert_eq!(presented[0].as_ref(), client_identity.cert_der.as_slice());

        drop(client_tls);
    }
}
