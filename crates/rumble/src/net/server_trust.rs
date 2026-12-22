//! Whether a server's certificate is trusted: why it was refused, what the user decided, and the check against the
//! system's authorities. The pins themselves are in [`trust_store`](crate::net::trust_store).

use std::sync::Arc;

use mumble_client::tls::{CertificatePin, CertificatePinMismatch, PinAlgorithm};
use rustls::client::danger::ServerCertVerifier;
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::RootCertStore;

use crate::net::event::NetEvent;
use crate::net::start::ConnectParams;
use crate::net::trust_store::TrustStoreLocation;

/// Why a certificate failed verification (WP-R03 §1.7.3, review R3-05), mapped from rustls's
/// `CertificateError` with the variants rustls 0.23 produces; `ui::cert_trust` turns it into a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UntrustedReason {
    /// Not signed by a trusted authority (`UnknownIssuer`), e.g. self-signed.
    UnknownIssuer,
    /// `Expired`, `ExpiredContext`.
    Expired,
    /// `NotValidYet`, `NotValidYetContext`.
    NotValidYet,
    /// `NotValidForName`, `NotValidForNameContext`: `name` is the name checked (the host as typed).
    NotValidForName { name: String },
    /// `InvalidPurpose`, `InvalidPurposeContext`: not a server certificate.
    NotForServers,
    /// `Revoked`.
    Revoked,
    /// No root certificates at all (`net::root_store`), so nothing could be verified.
    NoTrustedAuthorities,
    /// Any other error; `detail` is rustls's technical text, shown only in the details.
    Unverifiable { detail: String },
}

/// The reason of a refusal: from the PKIX error when there was one (a server without a pin); the
/// no-roots case when the refuse-all config ran; `None` for a pinned server (only the pin was checked).
fn untrusted_reason(
    pkix: Option<&rustls::Error>,
    pinned: bool,
    have_roots: bool,
    host: &str,
) -> Option<UntrustedReason> {
    use rustls::CertificateError as E;
    let Some(error) = pkix else {
        return (!pinned && !have_roots).then_some(UntrustedReason::NoTrustedAuthorities);
    };
    let rustls::Error::InvalidCertificate(certificate_error) = error else {
        return Some(UntrustedReason::Unverifiable {
            detail: error.to_string(),
        });
    };
    Some(match certificate_error {
        E::UnknownIssuer => UntrustedReason::UnknownIssuer,
        E::Expired | E::ExpiredContext { .. } => UntrustedReason::Expired,
        E::NotValidYet | E::NotValidYetContext { .. } => UntrustedReason::NotValidYet,
        E::NotValidForNameContext { expected, .. } => UntrustedReason::NotValidForName {
            name: expected.to_str().into_owned(),
        },
        E::NotValidForName => UntrustedReason::NotValidForName {
            name: host.to_string(),
        },
        E::InvalidPurpose | E::InvalidPurposeContext { .. } => UntrustedReason::NotForServers,
        E::Revoked => UntrustedReason::Revoked,
        other => UntrustedReason::Unverifiable {
            detail: rustls::Error::InvalidCertificate(other.clone()).to_string(),
        },
    })
}

/// Whether `chain` (leaf first) validates against `roots` for `host`, now, with rustls's own verifier: the
/// classification of a pinned server after a successful connection, and `presented_is_valid` on a refusal
/// (WP-R03 §1.7.3 step 4). `false` for an empty chain, a host that is no server name, or a builder error.
pub(super) fn chain_validates(
    roots: &Arc<RootCertStore>,
    chain: &[CertificateDer<'static>],
    host: &str,
) -> bool {
    let Some((leaf, intermediates)) = chain.split_first() else {
        return false;
    };
    let Ok(server_name) = ServerName::try_from(host.to_string()) else {
        return false;
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let Ok(verifier) =
        WebPkiServerVerifier::builder_with_provider(Arc::clone(roots), provider).build()
    else {
        return false;
    };
    verifier
        .verify_server_cert(leaf, intermediates, &server_name, &[], UnixTime::now())
        .is_ok()
}

/// What Accept in the certificate prompt does (WP-R03 §1.7.3). Nothing is written when the user accepts: the
/// decision travels with the next attempt, which uses it in memory, and the store changes only once that
/// attempt's TLS handshake has completed, so the server has proven the key of the certificate (review of
/// STEP 9.10, finding 1: the refused certificate is only bytes the peer sent, since rustls verifies the
/// certificate before the handshake signature). Each decision carries the pin the prompt showed as stored, and
/// the store changes only if that is still the stored one (compare-and-set, finding 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// Trust exactly `pin` for the server from now on: the next attempt accepts only that certificate and stores
    /// its pin after the handshake. `previous` is the pin the prompt showed as stored (`None` at first use).
    StorePin {
        pin: CertificatePin,
        previous: Option<CertificatePin>,
    },
    /// A pinned server's new certificate appeared to be publicly valid: the next attempt accepts the old pin or a
    /// chain that validates, and the pin `previous` is removed only if the chain the server proved validates.
    RemovePin { previous: CertificatePin },
}

impl TrustDecision {
    /// The pin the prompt showed as stored.
    pub(super) fn previous(&self) -> Option<&CertificatePin> {
        match self {
            TrustDecision::StorePin { previous, .. } => previous.as_ref(),
            TrustDecision::RemovePin { previous } => Some(previous),
        }
    }
}

/// Where a connection attempt reads its pins and its roots (WP-R03 §1.7.3, review R3-03): `run_connection`
/// passes the per-user store and the process's roots; tests pass a temporary store and a test CA. `pending` is
/// the user's decision when this attempt follows an Accept.
pub(super) struct TrustInputs {
    pub(super) store: TrustStoreLocation,
    pub(super) roots: Option<Arc<RootCertStore>>,
    pub(super) pending: Option<TrustDecision>,
}

/// The message when the stored pin changed between the prompt and the attempt that applies its decision.
pub(super) fn stale_decision_reason(host: &str, port: u16) -> String {
    format!(
        "The trusted certificate of {host}:{port} changed while the certificate prompt was open, so nothing was saved. Connect again to review the certificate."
    )
}

/// The prompt event of a refusal inside the TLS handshake (WP-R03 §1.7.3 step 3). `pins` are the ones read
/// before connecting (never `mismatch.expected()`, which is empty when there are no roots).
pub(super) fn untrusted_event(
    mismatch: &CertificatePinMismatch,
    pins: Vec<CertificatePin>,
    roots: Option<&Arc<RootCertStore>>,
    retry: ConnectParams,
) -> NetEvent {
    let pinned = !pins.is_empty();
    let reason = untrusted_reason(mismatch.pkix_error(), pinned, roots.is_some(), &retry.host);
    let presented = mismatch.presented_certificate();
    // The refusal carries only the leaf: true only for a leaf issued directly under a root. A public leaf
    // with intermediates gets `false`; its pin is then stored and removed by step 4 at the next connection.
    let presented_is_valid = pinned
        && roots.is_some_and(|roots| {
            chain_validates(roots, std::slice::from_ref(presented), &retry.host)
        });
    tracing::warn!(
        host = %retry.host, port = retry.port,
        "server certificate refused ({}{})",
        if pinned { "different from the pinned one" } else { "does not validate" },
        if presented_is_valid { ", the new one is publicly valid" } else { "" }
    );
    NetEvent::CertificateUntrusted {
        presented_cert_der: presented.to_vec(),
        presented_pin: mismatch.presented_pin(PinAlgorithm::Sha256),
        previous_pin: pins.into_iter().next(),
        reason,
        presented_is_valid,
        retry,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use mumble_client::tcp::MessageType;
    use zeroize::Zeroizing;

    use super::*;
    use crate::net::connect::tests::attempt_with_deadline;
    use crate::net::connection::tests::{no_audio, test_carried, test_connection_commands};
    use crate::net::reconnect::DisconnectCause;
    use crate::servers::AccessTokens;

    /// A temporary pin store (review R3-03): no test reads or moves the developer's own trust file.
    pub(in crate::net) struct TempTrust(crate::net::trust_store::tests::TestPath);

    impl TempTrust {
        pub(in crate::net) fn new() -> Self {
            Self(crate::net::trust_store::tests::TestPath::new())
        }

        fn location(&self) -> TrustStoreLocation {
            self.0.location()
        }

        pub(in crate::net) fn inputs(&self, roots: Option<Arc<RootCertStore>>) -> TrustInputs {
            TrustInputs {
                store: self.location(),
                roots,
                pending: None,
            }
        }

        /// The inputs of the attempt that follows an Accept with `decision`.
        fn after_accept(
            &self,
            roots: Option<Arc<RootCertStore>>,
            decision: TrustDecision,
        ) -> TrustInputs {
            TrustInputs {
                pending: Some(decision),
                ..self.inputs(roots)
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // STEP 9.10: server certificate verification (WP-R03 §1.7.8), through `run_connection_with_deadline`
    // against a real TLS listener on 127.0.0.1, with certificates made by `rcgen` at test time.
    // ---------------------------------------------------------------------------------------------

    mod certificates {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        use tokio_rustls::TlsAcceptor;

        use super::*;

        /// A certificate and its key, as a test server presents them.
        struct ServerCert {
            der: CertificateDer<'static>,
            key: rcgen::KeyPair,
        }

        impl ServerCert {
            fn pin(&self) -> CertificatePin {
                CertificatePin::of(&self.der, PinAlgorithm::Sha256)
            }
        }

        /// A test certificate authority: its certificate is the only root of `roots()`.
        struct TestCa {
            issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
            der: CertificateDer<'static>,
        }

        impl TestCa {
            fn new() -> Self {
                let key = rcgen::KeyPair::generate().unwrap();
                let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
                params
                    .distinguished_name
                    .push(rcgen::DnType::CommonName, "rumble test CA");
                params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
                params.key_usages = vec![
                    rcgen::KeyUsagePurpose::KeyCertSign,
                    rcgen::KeyUsagePurpose::CrlSign,
                ];
                let der = params.self_signed(&key).unwrap().der().clone();
                Self {
                    issuer: rcgen::Issuer::new(params, key),
                    der,
                }
            }

            fn roots(&self) -> Option<Arc<RootCertStore>> {
                let mut roots = RootCertStore::empty();
                roots.add(self.der.clone()).unwrap();
                Some(Arc::new(roots))
            }

            /// A server leaf for the IP SAN `127.0.0.1`, signed by this CA; `expired` puts `not_after` in 2021.
            fn leaf(&self, expired: bool) -> ServerCert {
                let key = rcgen::KeyPair::generate().unwrap();
                let mut params = server_params();
                if expired {
                    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
                    params.not_after = rcgen::date_time_ymd(2021, 1, 1);
                }
                ServerCert {
                    der: params.signed_by(&key, &self.issuer).unwrap().der().clone(),
                    key,
                }
            }
        }

        /// `CA:FALSE`, `serverAuth`, IP SAN `127.0.0.1`: what Murmur generates.
        fn server_params() -> rcgen::CertificateParams {
            let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, "rumble test server");
            params.is_ca = rcgen::IsCa::ExplicitNoCa;
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            params
        }

        /// A self-signed server certificate: `CA:FALSE` as Murmur's, or `CA:TRUE` as `openssl req -x509`'s.
        fn self_signed(is_ca: bool) -> ServerCert {
            let key = rcgen::KeyPair::generate().unwrap();
            let mut params = server_params();
            if is_ca {
                params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            }
            ServerCert {
                der: params.self_signed(&key).unwrap().der().clone(),
                key,
            }
        }

        /// What the test server saw on one accepted TCP connection.
        #[derive(Debug, PartialEq, Eq)]
        enum Seen {
            /// The TLS handshake failed (the client refused the certificate with an alert) before any client
            /// certificate reached the server.
            TlsRefused,
            /// The TLS handshake failed after the client presented a certificate.
            TlsRefusedAfterClientCertificate,
            /// The handshake completed; the types of the first two Mumble messages and whether the client
            /// presented a certificate.
            Mumble {
                first: u16,
                second: u16,
                client_certificate: bool,
            },
        }

        /// Offers client authentication (optional, as Murmur does), accepts any client certificate, and records
        /// that one was presented; the handshake signatures are verified with the provider.
        #[derive(Debug)]
        struct RecordingClientVerifier {
            provider: Arc<rustls::crypto::CryptoProvider>,
            presented: Arc<std::sync::atomic::AtomicBool>,
        }

        impl rustls::server::danger::ClientCertVerifier for RecordingClientVerifier {
            fn offer_client_auth(&self) -> bool {
                true
            }

            fn client_auth_mandatory(&self) -> bool {
                false
            }

            fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
                &[]
            }

            fn verify_client_cert(
                &self,
                _end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _now: UnixTime,
            ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
                self.presented
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(rustls::server::danger::ClientCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                rustls::crypto::verify_tls12_signature(
                    message,
                    cert,
                    dss,
                    &self.provider.signature_verification_algorithms,
                )
            }

            fn verify_tls13_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                rustls::crypto::verify_tls13_signature(
                    message,
                    cert,
                    dss,
                    &self.provider.signature_verification_algorithms,
                )
            }

            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                self.provider
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        /// Always presents the same certificate and signing key, which need not belong together (rustls's
        /// `CertifiedKey::new` does not check that they match): an impostor that copied someone else's
        /// certificate.
        #[derive(Debug)]
        struct FixedCert(Arc<rustls::sign::CertifiedKey>);

        impl rustls::server::ResolvesServerCert for FixedCert {
            fn resolve(
                &self,
                _hello: rustls::server::ClientHello<'_>,
            ) -> Option<Arc<rustls::sign::CertifiedKey>> {
                Some(Arc::clone(&self.0))
            }
        }

        /// A TLS listener on 127.0.0.1 presenting `cert`; it reports every accepted connection, reads the first
        /// two Mumble messages of a completed handshake and then closes the connection.
        async fn spawn_server(
            cert: &ServerCert,
        ) -> (
            u16,
            async_channel::Receiver<Seen>,
            tokio::task::JoinHandle<()>,
        ) {
            spawn_server_signing_with(cert, &cert.key).await
        }

        /// Like [`spawn_server`], but signs the handshake with `signing_key`.
        async fn spawn_server_signing_with(
            cert: &ServerCert,
            signing_key: &rcgen::KeyPair,
        ) -> (
            u16,
            async_channel::Receiver<Seen>,
            tokio::task::JoinHandle<()>,
        ) {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let key_der =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
            let signer = provider.key_provider.load_private_key(key_der).unwrap();
            let certified = rustls::sign::CertifiedKey::new(vec![cert.der.clone()], signer);
            let presented = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let client_verifier = Arc::new(RecordingClientVerifier {
                provider: Arc::clone(&provider),
                presented: Arc::clone(&presented),
            });
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(client_verifier)
                .with_cert_resolver(Arc::new(FixedCert(Arc::new(certified))));
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (seen_tx, seen_rx) = async_channel::unbounded();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    presented.store(false, std::sync::atomic::Ordering::SeqCst);
                    let accepted = acceptor.accept(socket).await;
                    let client_certificate = presented.load(std::sync::atomic::Ordering::SeqCst);
                    let seen = match accepted {
                        Err(_) if client_certificate => Seen::TlsRefusedAfterClientCertificate,
                        Err(_) => Seen::TlsRefused,
                        Ok(mut tls) => {
                            let first = mumble_client::tcp::read_frame(&mut tls)
                                .await
                                .map(|f| f.type_id)
                                .unwrap_or(0);
                            let second = mumble_client::tcp::read_frame(&mut tls)
                                .await
                                .map(|f| f.type_id)
                                .unwrap_or(0);
                            Seen::Mumble {
                                first,
                                second,
                                client_certificate,
                            }
                        }
                    };
                    let _ = seen_tx.send(seen).await;
                }
            });
            (port, seen_rx, server)
        }

        /// The Mumble messages a client sends first: `Version`, then `Authenticate`.
        fn reached_the_mumble_handshake() -> Seen {
            Seen::Mumble {
                first: MessageType::Version as u16,
                second: MessageType::Authenticate as u16,
                client_certificate: false,
            }
        }

        fn store_pin(trust: &TempTrust, port: u16, pin: &CertificatePin) {
            trust
                .location()
                .open()
                .unwrap()
                .accept("127.0.0.1", port, pin)
                .unwrap();
        }

        fn stored_pins(trust: &TempTrust, port: u16) -> Vec<CertificatePin> {
            trust.location().open().unwrap().pins_for("127.0.0.1", port)
        }

        fn with_identity(params: ConnectParams) -> ConnectParams {
            let identity = crate::identity::generate_identity(
                "u",
                crate::identity::CertificateSubject::default(),
            )
            .unwrap();
            ConnectParams {
                identity: Some(identity.client_certificate()),
                ..params
            }
        }

        fn disconnect_reason(events: &[NetEvent]) -> &str {
            match events {
                [NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(reason) | DisconnectCause::Unreachable(reason), .. }] => reason,
                other => panic!("expected one ServerDisconnected with a reason, got {other:?}"),
            }
        }

        fn params(host: &str, port: u16) -> ConnectParams {
            ConnectParams {
                host: host.into(),
                port,
                username: "u".into(),
                password: Some(Zeroizing::new("secret".into())),
                identity: None,
                udp_known_broken: false,
                tokens: AccessTokens::default(),
            }
        }

        /// Runs one connection attempt and returns its events.
        async fn attempt(params: ConnectParams, trust: TrustInputs) -> Vec<NetEvent> {
            let (events_tx, events_rx) = async_channel::unbounded();
            let (_commands_tx, commands_rx) = test_connection_commands();
            attempt_with_deadline(
                params,
                test_carried(),
                trust,
                events_tx,
                commands_rx,
                no_audio(),
                std::time::Duration::from_secs(10),
            )
            .await;
            std::iter::from_fn(|| events_rx.try_recv().ok()).collect()
        }

        /// The fields of the single `CertificateUntrusted` among `events`.
        fn untrusted(
            events: &[NetEvent],
        ) -> (
            CertificatePin,
            Option<CertificatePin>,
            Option<UntrustedReason>,
            bool,
        ) {
            match events {
                [NetEvent::CertificateUntrusted {
                    presented_pin,
                    previous_pin,
                    reason,
                    presented_is_valid,
                    ..
                }] => (
                    presented_pin.clone(),
                    previous_pin.clone(),
                    reason.clone(),
                    *presented_is_valid,
                ),
                other => panic!("expected exactly one CertificateUntrusted, got {other:?}"),
            }
        }

        fn no_prompt(events: &[NetEvent]) {
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, NetEvent::CertificateUntrusted { .. })),
                "{events:?}"
            );
        }

        async fn next_seen(seen: &async_channel::Receiver<Seen>) -> Seen {
            tokio::time::timeout(std::time::Duration::from_secs(5), seen.recv())
                .await
                .expect("the server saw a connection")
                .unwrap()
        }

        /// Tests 1 and 2: a self-signed certificate, no pin: refused inside the handshake (the server reads
        /// no Mumble message, so no password left); Accept stores the pin and the next attempt reaches
        /// `Version`/`Authenticate`, still with the roots installed.
        #[tokio::test]
        async fn a_self_signed_server_asks_first_and_connects_once_accepted() {
            let ca = TestCa::new();
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(presented_pin, cert.pin());
            assert_eq!(
                (previous_pin, reason, presented_is_valid),
                (None, Some(UntrustedReason::UnknownIssuer), false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);

            let accept = TrustDecision::StorePin {
                pin: presented_pin,
                previous: None,
            };
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "Accept itself writes nothing"
            );
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(ca.roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(
                trust.location().open().unwrap().pins_for("127.0.0.1", port),
                vec![cert.pin()],
                "the pin stays"
            );
            server.abort();
        }

        /// Test 1, with an identity: the refusal comes before the client certificate is presented.
        #[tokio::test]
        async fn a_refused_server_never_gets_the_client_certificate_or_a_message() {
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            let params = with_identity(params("127.0.0.1", port));

            let events = attempt(params, trust.inputs(TestCa::new().roots())).await;
            untrusted(&events);
            assert_eq!(
                next_seen(&seen).await,
                Seen::TlsRefused,
                "no client certificate reached the server"
            );
            server.abort();
        }

        /// The counterpart of the refusal test (review of STEP 9.10, finding 3): the recording server does see
        /// the client certificate when the server is trusted, so the refusal test can fail.
        #[tokio::test]
        async fn a_trusted_server_gets_the_client_certificate() {
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events =
                attempt(with_identity(params("127.0.0.1", port)), trust.inputs(None)).await;
            no_prompt(&events);
            assert_eq!(
                next_seen(&seen).await,
                Seen::Mumble {
                    first: MessageType::Version as u16,
                    second: MessageType::Authenticate as u16,
                    client_certificate: true,
                }
            );
            server.abort();
        }

        /// Review of STEP 9.10, finding 1: the refused certificate is only bytes the peer sent. An impostor
        /// presents a copy of a publicly valid certificate but cannot sign with its key: whatever the user
        /// accepts, the next handshake fails and the original pin stays stored.
        #[tokio::test]
        async fn accepting_a_copied_certificate_whose_key_the_server_lacks_changes_nothing() {
            let ca = TestCa::new();
            let old = self_signed(false);
            let copied = ca.leaf(false);
            let impostor_key = rcgen::KeyPair::generate().unwrap();
            let (port, seen, server) = spawn_server_signing_with(&copied, &impostor_key).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, _, presented_is_valid) = untrusted(&events);
            assert_eq!(
                (presented_pin.clone(), previous_pin, presented_is_valid),
                (copied.pin(), Some(old.pin()), true)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);

            let decisions = [
                TrustDecision::RemovePin {
                    previous: old.pin(),
                },
                TrustDecision::StorePin {
                    pin: presented_pin,
                    previous: Some(old.pin()),
                },
            ];
            for decision in decisions {
                let events = attempt(
                    params("127.0.0.1", port),
                    trust.after_accept(ca.roots(), decision.clone()),
                )
                .await;
                let reason = disconnect_reason(&events);
                assert!(
                    reason.starts_with("TLS handshake failed"),
                    "{decision:?}: {reason}"
                );
                assert_eq!(next_seen(&seen).await, Seen::TlsRefused, "{decision:?}");
                assert_eq!(
                    stored_pins(&trust, port),
                    vec![old.pin()],
                    "{decision:?}: the original pin stays"
                );
            }
            server.abort();
        }

        /// Review of STEP 9.10, finding 2: a decision applies only if the pin the prompt showed is still the
        /// stored one; otherwise nothing is saved and no connection is opened.
        #[tokio::test]
        async fn a_decision_from_a_stale_prompt_changes_nothing() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ca = TestCa::new();
            let (shown, newer) = (self_signed(false).pin(), self_signed(false).pin());
            let trust = TempTrust::new();
            store_pin(&trust, port, &newer);

            let decisions = [
                TrustDecision::RemovePin {
                    previous: shown.clone(),
                },
                TrustDecision::StorePin {
                    pin: shown.clone(),
                    previous: None,
                },
                TrustDecision::StorePin {
                    pin: shown.clone(),
                    previous: Some(shown.clone()),
                },
            ];
            for decision in decisions {
                let events = attempt(
                    params("127.0.0.1", port),
                    trust.after_accept(ca.roots(), decision.clone()),
                )
                .await;
                assert!(
                    disconnect_reason(&events)
                        .contains("changed while the certificate prompt was open"),
                    "{decision:?}"
                );
                assert_eq!(
                    stored_pins(&trust, port),
                    vec![newer.clone()],
                    "{decision:?}"
                );
            }
            let accepted =
                tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                    .await;
            assert!(accepted.is_err(), "a stale decision opens no connection");
        }

        /// Accept on a pinned server that changed to another self-signed certificate (`StorePin` with the old
        /// pin as `previous`) replaces the pin once the handshake succeeds.
        #[tokio::test]
        async fn accepting_a_changed_certificate_replaces_the_pin_after_the_handshake() {
            let old = self_signed(false);
            let new = self_signed(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let accept = TrustDecision::StorePin {
                pin: new.pin(),
                previous: Some(old.pin()),
            };
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(TestCa::new().roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(stored_pins(&trust, port), vec![new.pin()]);
            server.abort();
        }

        /// Test 3: a damaged store is reported before any connection: the listener sees no `accept()`.
        #[tokio::test]
        async fn a_damaged_store_fails_before_connecting() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let trust = TempTrust::new();
            std::fs::write(&trust.0 .0, "\"127.0.0.1:1\" = \"not hex\"\n").unwrap();

            let events = attempt(params("127.0.0.1", port), trust.inputs(None)).await;
            match events.as_slice() {
                [NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(reason) | DisconnectCause::Unreachable(reason), .. }] => assert!(reason.contains("was damaged"), "{reason}"),
                other => panic!("expected the store message, got {other:?}"),
            }
            let accepted =
                tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                    .await;
            assert!(
                accepted.is_err(),
                "no TCP connection may be opened with a damaged store"
            );
        }

        /// Test 4: a certificate that validates for the name connects without asking and stores nothing.
        #[tokio::test]
        async fn a_publicly_valid_certificate_connects_without_asking() {
            let ca = TestCa::new();
            let (port, seen, server) = spawn_server(&ca.leaf(false)).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(trust
                .location()
                .open()
                .unwrap()
                .pins_for("127.0.0.1", port)
                .is_empty());
            server.abort();
        }

        /// Test 5 (D-2 (E)): a pinned self-signed server that now presents a publicly valid certificate asks
        /// "changed", says the new one is valid, and Accept (`RemovePin`) lets the next attempt connect.
        #[tokio::test]
        async fn a_pinned_server_presenting_a_publicly_valid_certificate_asks_and_accept_removes_the_pin(
        ) {
            let ca = TestCa::new();
            let old = self_signed(false);
            let new = ca.leaf(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!((presented_pin, previous_pin), (new.pin(), Some(old.pin())));
            assert_eq!((reason, presented_is_valid), (None, true));
            assert_eq!(
                next_seen(&seen).await,
                Seen::TlsRefused,
                "strict: no silent acceptance of a valid certificate"
            );

            let accept = TrustDecision::RemovePin {
                previous: old.pin(),
            };
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(ca.roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "removed once the handshake proved the key and the chain validated"
            );
            server.abort();
        }

        /// The "changed" prompt toward another certificate that does not validate: not `presented_is_valid`.
        #[tokio::test]
        async fn a_pinned_server_presenting_another_self_signed_certificate_asks_changed() {
            let ca = TestCa::new();
            let old = self_signed(false);
            let new = self_signed(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(
                (presented_pin, previous_pin, reason, presented_is_valid),
                (new.pin(), Some(old.pin()), None, false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);
            server.abort();
        }

        /// Test 6: a pin from before STEP 9.10 whose certificate validates: connects, and the pin is removed.
        #[tokio::test]
        async fn a_legacy_pin_of_a_publicly_valid_certificate_is_removed_after_connecting() {
            let ca = TestCa::new();
            let cert = ca.leaf(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "the pin is no longer needed"
            );
            server.abort();
        }

        /// Test 7: a pinned self-signed server presenting its pinned certificate connects; the pin stays.
        #[tokio::test]
        async fn a_pinned_server_with_the_same_certificate_connects_and_keeps_its_pin() {
            let ca = TestCa::new();
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(
                trust.location().open().unwrap().pins_for("127.0.0.1", port),
                vec![cert.pin()]
            );
            server.abort();
        }

        /// Test 8: no roots and no pin: every server is refused (`tls::refuse_server_certificate`), with the
        /// no-authorities reason and no previous pin.
        #[tokio::test]
        async fn without_roots_every_unpinned_server_asks_with_the_no_authorities_reason() {
            let ca = TestCa::new();
            let cert = ca.leaf(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(None)).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(presented_pin, cert.pin());
            assert_eq!(
                (previous_pin, reason, presented_is_valid),
                (None, Some(UntrustedReason::NoTrustedAuthorities), false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);
            server.abort();
        }

        /// Test 9: an expired CA-signed leaf says "expired"; a `CA:TRUE` self-signed leaf gets a reason of the
        /// table (rustls reports `CaUsedAsEndEntity` as `Other`), not a `Debug` string.
        #[tokio::test]
        async fn an_expired_or_ca_certificate_gets_a_reason_of_the_table() {
            let ca = TestCa::new();
            let (port, _seen, server) = spawn_server(&ca.leaf(true)).await;
            let events = attempt(
                params("127.0.0.1", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            assert_eq!(untrusted(&events).2, Some(UntrustedReason::Expired));
            server.abort();

            let (port, _seen, server) = spawn_server(&self_signed(true)).await;
            let events = attempt(
                params("127.0.0.1", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            match untrusted(&events).2 {
                Some(UntrustedReason::Unverifiable { detail }) => {
                    assert!(detail.contains("CaUsedAsEndEntity"), "{detail}")
                }
                other => panic!("unexpected reason {other:?}"),
            }
            server.abort();
        }

        /// Test 10: a CA-signed leaf reached by a name it does not carry (`localhost`, IP-only SAN).
        #[tokio::test]
        async fn a_certificate_for_another_name_says_so() {
            let ca = TestCa::new();
            let (port, _seen, server) = spawn_server(&ca.leaf(false)).await;
            let events = attempt(
                params("localhost", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            assert_eq!(
                untrusted(&events).2,
                Some(UntrustedReason::NotValidForName {
                    name: "localhost".into()
                })
            );
            server.abort();
        }
    }

    /// R3-05: every row of the reason table, including the `…Context` variants rustls 0.23 produces.
    #[test]
    fn certificate_errors_map_to_the_reasons_of_the_table() {
        use rustls::CertificateError as E;
        let map = |e: E| {
            untrusted_reason(
                Some(&rustls::Error::InvalidCertificate(e)),
                false,
                true,
                "example.org",
            )
        };
        let t = UnixTime::since_unix_epoch(std::time::Duration::from_secs(1));
        assert_eq!(map(E::UnknownIssuer), Some(UntrustedReason::UnknownIssuer));
        assert_eq!(map(E::Expired), Some(UntrustedReason::Expired));
        assert_eq!(
            map(E::ExpiredContext {
                time: t,
                not_after: t
            }),
            Some(UntrustedReason::Expired)
        );
        assert_eq!(map(E::NotValidYet), Some(UntrustedReason::NotValidYet));
        assert_eq!(
            map(E::NotValidYetContext {
                time: t,
                not_before: t
            }),
            Some(UntrustedReason::NotValidYet)
        );
        assert_eq!(
            map(E::NotValidForName),
            Some(UntrustedReason::NotValidForName {
                name: "example.org".into()
            })
        );
        let expected = ServerName::try_from("mumble.example.org").unwrap();
        assert_eq!(
            map(E::NotValidForNameContext {
                expected,
                presented: vec![]
            }),
            Some(UntrustedReason::NotValidForName {
                name: "mumble.example.org".into()
            })
        );
        assert_eq!(map(E::InvalidPurpose), Some(UntrustedReason::NotForServers));
        assert_eq!(map(E::Revoked), Some(UntrustedReason::Revoked));
        assert!(matches!(
            map(E::BadSignature),
            Some(UntrustedReason::Unverifiable { .. })
        ));
        assert!(matches!(
            untrusted_reason(Some(&rustls::Error::General("x".into())), false, true, "h"),
            Some(UntrustedReason::Unverifiable { .. })
        ));
        // No PKIX error: a pinned server (the headline says it), or the no-roots refuse-all config.
        assert_eq!(untrusted_reason(None, true, true, "h"), None);
        assert_eq!(untrusted_reason(None, true, false, "h"), None);
        assert_eq!(
            untrusted_reason(None, false, false, "h"),
            Some(UntrustedReason::NoTrustedAuthorities)
        );
    }
}
