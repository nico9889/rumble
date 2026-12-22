//! Connecting to a server: TCP, TLS with the check of the server's certificate, and the Mumble handshake.

use std::sync::Arc;

use mumble_client::connect::{self, ConnectError, Timeouts};
use mumble_client::connection::{Connection, ConnectionOptions};
use mumble_client::handshake::{self, HandshakeError, RejectKind};
use mumble_client::tls;
use tokio::time::Instant as ClockInstant;

use crate::net::client_cert_tls;
use crate::net::command::ConnectionCommand;
use crate::net::connection::drive_connection;
use crate::net::connection_report::Encryption;
use crate::net::event::NetEvent;
use crate::net::reconnect::{keep_connected, Attempt, DisconnectCause};
use crate::net::root_store;
use crate::net::server_trust::{chain_validates, stale_decision_reason, untrusted_event, TrustDecision, TrustInputs};
use crate::net::start::{AudioHandles, Carried, ConnectParams};
use crate::net::trust_store::TrustStoreLocation;
use crate::net::voice::VoiceSetup;

/// The disconnect reason shown when a stage of establishing the connection runs out of time, naming
/// the stage that hung. Text unchanged since STEP 9.2; the stage names are `ConnectStage`'s `Display`
/// ("host name resolution", "TCP connect", "TLS handshake", "Mumble handshake").
fn connect_timeout_reason(host: &str, port: u16, stage: &str, timeout: std::time::Duration) -> String {
    format!("Connection to {host}:{port} timed out ({stage}, no answer within {} s).", timeout.as_secs())
}

/// Curates a failure of `connect::connect_host` or `Connection::establish` into a message for the chat
/// log. A timeout names its stage and the time that stage had: `overall` (rumble's "connected or failed
/// within 30 s" promise) when the overall deadline ended it, otherwise the stage's own bound (25 s for a
/// Mumble handshake that started early enough). The other texts are the ones rumble showed before
/// librumble owned these steps (STEP 9.2), plus the two resolution failures, which tokio used to report
/// as a "TCP connect" failure.
fn describe_connect_error(host: &str, port: u16, error: &ConnectError, overall: std::time::Duration) -> String {
    match error {
        ConnectError::TimedOut { stage, after, overall: by_deadline } => {
            connect_timeout_reason(host, port, &stage.to_string(), if *by_deadline { overall } else { *after })
        }
        ConnectError::Resolve(e) => format!("Could not resolve {host}: {e}"),
        ConnectError::NoAddress => format!("Could not resolve {host}: no address found."),
        ConnectError::InvalidServerName(_) => format!("invalid server hostname {host:?}"),
        ConnectError::Tcp(e) => format!("TCP connect to {host}:{port} failed: {e}"),
        ConnectError::Tls(e) => format!("TLS handshake failed: {e}"),
        ConnectError::Handshake(e) => describe_handshake_error(e),
        // `ConnectError` is `#[non_exhaustive]`: a future variant still gets a readable text.
        other => other.to_string(),
    }
}

/// Connects, and connects again if the connection drops ([`keep_connected`]). Ends when it gives up; a user's
/// Disconnect, or a new connection, aborts it.
pub(super) async fn run_connection(
    params: ConnectParams,
    carried: Carried,
    mut pending: Option<TrustDecision>,
    events: async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
) {
    let (params, events, commands) = (&params, &events, &connection_commands);
    keep_connected(carried, events, commands, |mut carried| {
        // A decision about the certificate belongs to the first attempt, which stores it.
        let pending = pending.take();
        let audio = audio.clone();
        async move {
            let attempt = connect_once(params, &mut carried, pending, events, commands.clone(), audio).await;
            (carried, attempt)
        }
    })
    .await;
}

/// Connects over TCP+TLS and runs the handshake — the one part of this module that talks to a real
/// socket and therefore is only partly covered by `cargo test` (the timeout path is; see
/// `drive_connection`'s tests for the rest). Mirrors `mumble-client`'s own `live_compat` example.
async fn connect_once(
    params: &ConnectParams,
    carried: &mut Carried,
    pending: Option<TrustDecision>,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
) -> Attempt {
    // 30 s, the original client's `Settings::iConnectionTimeoutDurationMsec` default, used here as one
    // overall deadline (STEP 9.2's promise), see `connect_once_with_deadline`.
    // STEP 9.10: the real per-user pin store and the operating system's roots (loaded once per process).
    let trust = TrustInputs {
        store: TrustStoreLocation::per_user(),
        roots: root_store::process_roots().await,
        pending,
    };
    connect_once_with_deadline(params, carried, trust, events, connection_commands, audio, connect::CONNECT_TIMEOUT).await
}

/// [`connect_once`] with the overall connect deadline as a parameter, so a test can use a short one.
///
/// The time rules are librumble's (WP-L03): `connect_host` gives each resolved address 30 s for TCP
/// connect plus TLS handshake (upstream's connect timer covers both) and moves on to the next address
/// after a TCP error or a timeout; `Connection::establish` bounds the Mumble handshake to 25 s (the time
/// in which upstream's ping rule gives up on a server that never completes it). On top of those,
/// `Timeouts::deadline` keeps rumble's user-visible promise: connected or failed within `overall` of the
/// start, whatever the number of addresses, with the stage that was running named in the message.
///
/// The server certificate (STEP 9.10, WP-R03 §1.7.3) is checked inside the TLS handshake by the verifier
/// [`client_cert_tls::server_trust_config`] installs from the pins of `trust.store` and `trust.roots`: a
/// refusal becomes `NetEvent::CertificateUntrusted` before any Mumble message (no password sent) and before
/// the client certificate is presented.
async fn connect_once_with_deadline(
    params: &ConnectParams,
    carried: &mut Carried,
    trust: TrustInputs,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
    overall: std::time::Duration,
) -> Attempt {
    let timeouts = Timeouts::default().with_deadline(tokio::time::Instant::now() + overall);
    let failed = |error: ConnectError| {
        let text = describe_connect_error(&params.host, params.port, &error, overall);
        tracing::warn!("{text}");
        Attempt::Failed(match error {
            ConnectError::Handshake(HandshakeError::Rejected(reject)) => {
                DisconnectCause::Refused { kind: reject.kind, text, retry: Box::new(params.clone()) }
            }
            ConnectError::InvalidServerName(_) => DisconnectCause::LocalProblem(text),
            _ => DisconnectCause::Unreachable(text),
        })
    };

    tracing::debug!(
        "connecting to {}:{} as {:?}{}",
        params.host,
        params.port,
        params.username,
        if params.identity.is_some() { " with a client certificate" } else { " anonymously" }
    );

    // Step 1 (WP-R03 §1.7.3): the pins, before any connection. Review M4: fail closed; a store that cannot
    // be read is never treated as empty, which would show a changed certificate as "first time seen".
    let failure = |reason: String| {
        tracing::warn!("{reason}");
        Attempt::Failed(DisconnectCause::LocalProblem(reason))
    };
    let pins = match trust.store.open() {
        Ok(store) => store.pins_for(&params.host, params.port),
        Err(e) => {
            return failure(e.to_string());
        }
    };
    if let Some(decision) = &trust.pending {
        if decision.previous() != pins.first() {
            return failure(stale_decision_reason(&params.host, params.port));
        }
    }

    // Step 2: exactly one verifier (pins; "publicly valid"; or refuse all when there are no roots), and the
    // identity as a TLS client certificate (STEP 3). After an Accept, the decision's verifier, in memory only.
    // Built before any connection, so an unusable key or root store fails without costing one of the server's
    // connection attempts.
    let identity = params.identity.as_ref();
    let config = match (&trust.pending, &trust.roots) {
        (Some(TrustDecision::StorePin { pin, .. }), _) => {
            client_cert_tls::server_trust_config(identity, vec![pin.clone()], None)
        }
        (Some(TrustDecision::RemovePin { previous }), Some(roots)) => {
            client_cert_tls::pins_or_valid_config(
                identity,
                vec![previous.clone()],
                Arc::clone(roots),
            )
        }
        (Some(TrustDecision::RemovePin { .. }), None) | (None, _) => {
            client_cert_tls::server_trust_config(identity, pins.clone(), trust.roots.clone())
        }
    };
    let tls_config = match config {
        Ok(config) => Arc::new(config),
        Err(e) => {
            return failure(e.to_string());
        }
    };

    // Step 3. `peer` is the exact address the TCP connection reached — the voice UDP socket must use this
    // one, not a fresh resolution of `params.host` (see `VoiceSetup`'s doc).
    let (stream, peer) =
        match connect::connect_host(&params.host, params.port, tls_config, &timeouts).await {
            Ok(connected) => connected,
            Err(e) => {
                let Some(mismatch) = e.pin_mismatch() else { return failed(e) };
                let _ = events.send(untrusted_event(mismatch, pins, trust.roots.as_ref(), params.clone())).await;
                return Attempt::AwaitingTrust;
            }
        };
    tracing::Span::current().record("peer", tracing::field::display(peer));

    // The handshake has completed: the server holds the key of the certificate it presented. Only now does
    // an accepted pin reach the store, and only if the stored pin is still the one the prompt showed.
    let mut stored = pins.first().cloned();
    if let Some(TrustDecision::StorePin { pin, previous }) = &trust.pending {
        let saved = trust.store.open().and_then(|mut store| {
            store.set_pin_if(&params.host, params.port, previous.as_ref(), Some(pin))
        });
        match saved {
            Ok(true) => stored = Some(pin.clone()),
            Ok(false) => {
                return failure(stale_decision_reason(&params.host, params.port));
            }
            // Review M4: a pin that cannot be saved would ask again on every reconnect, forever.
            Err(e) => {
                return failure(e.to_string());
            }
        }
    }

    // Step 4: a pinned server whose proven chain validates needs no pin any more (D-2 (E)); this is also how a
    // `RemovePin` decision takes effect. A failure to save the removal keeps the pin (strict is the safe side).
    if let (Some(pin), Some(roots)) = (stored.as_ref(), trust.roots.as_ref()) {
        let chain = tls::peer_certificates(&stream).unwrap_or_default();
        if chain_validates(roots, chain, &params.host) {
            let removed = trust
                .store
                .open()
                .and_then(|mut store| store.set_pin_if(&params.host, params.port, Some(pin), None));
            match removed {
                Ok(true) => tracing::info!(
                    "the certificate of {}:{} now validates; its pin was removed",
                    params.host,
                    params.port
                ),
                Ok(false) => tracing::warn!(
                    "the certificate of {}:{} now validates, but its pin changed meanwhile and was left alone",
                    params.host,
                    params.port
                ),
                Err(e) => tracing::warn!(
                    "the certificate of {}:{} now validates, but its pin could not be removed: {e}",
                    params.host,
                    params.port
                ),
            }
        }
    }
    tracing::debug!("TLS established with a trusted certificate, starting Mumble handshake");

    let client_info = handshake::ClientInfo {
        release: format!("rumble/{}", env!("CARGO_PKG_VERSION")),
        os: std::env::consts::OS.to_string(),
        os_version: std::env::consts::ARCH.to_string(),
        ..Default::default()
    };
    let mut credentials = handshake::Credentials::new(params.username.clone()).with_tokens(carried.tokens.as_slice().iter().cloned());
    if let Some(password) = params.password.clone() {
        credentials = credentials.with_password(password);
    }

    carried.encryption = Encryption::of(stream.get_ref().1);
    let established = Connection::establish(stream, &client_info, &credentials, ConnectionOptions::default(), &timeouts).await;
    let (mut connection, outcome) = match established {
        Ok(result) => result,
        Err(e) => return failed(e.into()),
    };
    tracing::debug!("handshake complete, session {}", outcome.session);

    let logged_in_with = carried.tokens.clone();
    carried.remember_waiting(&connection_commands);
    if carried.tokens != logged_in_with {
        // A failed send also ends the connection just below, which reports it.
        if let Err(e) = connection.send_access_tokens(carried.tokens.as_slice()).await {
            tracing::warn!("failed to send the changed access tokens: {e}");
        }
    }

    let voice_setup = VoiceSetup { peer };
    let connected_at = ClockInstant::now();
    let cause = drive_connection(connection, outcome, events, connection_commands, Some(voice_setup), carried, audio).await;
    Attempt::Ended { cause, uptime: connected_at.elapsed() }
}

/// Curates a handshake failure into a message fit for the chat log — mirrors `MainWindow::msgReject`'s
/// `switch` (`mumble/src/mumble/Messages.cpp`) for the reject types it special-cases (wrong password,
/// invalid/taken username, unverifiable account); every other case — a `Reject` type the original
/// doesn't special-case either, or a non-`Reject` framing/decode failure — falls back to the reject's own
/// `reason` field or the error's own `Display`, same as the original's `default:` branch falling back to
/// `msg.reason()`.
///
/// **The bug this exists to fix**: before this, a wrong password (or any other handshake rejection)
/// wasn't shown to the user *at all* — `event_loop.rs`'s `NetEvent::ServerDisconnected` handling discarded
/// `reason` entirely (`{ .. }`), and even the string this produces was a bare Rust-`Debug`-formatted
/// `Reject { type: Some(WrongServerPw), reason: Some("...") }` blob, not something a user reading it
/// would recognize as "wrong password". Diagnosed by reading `HandshakeError`'s `Display` impl and
/// `Connection::from_stream`'s error propagation directly (`librumble/crates/mumble-client/src/
/// handshake.rs`) rather than guessing from the symptom alone.
fn describe_handshake_error(error: &HandshakeError) -> String {
    let HandshakeError::Rejected(reject) = error else {
        return error.to_string();
    };
    let reason = match reject.kind {
        RejectKind::InvalidUsername => {
            "According to the server's configuration, your username is considered invalid.".to_string()
        }
        RejectKind::UsernameInUse => "Username in use.".to_string(),
        RejectKind::WrongUserPassword => "Wrong certificate or password.".to_string(),
        RejectKind::WrongServerPassword => "Wrong password.".to_string(),
        RejectKind::AuthenticatorFail => {
            "Your account information can not be verified currently. Please try again later.".to_string()
        }
        _ => reject.reason.clone().unwrap_or_else(|| "Connection rejected by the server.".to_string()),
    };
    format!("Server connection rejected: {reason}")
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Instant;

    use mumble_client::mumble_proto::tcp::reject::RejectType;

    use super::*;
    use crate::net::connection::tests::{disconnected, no_audio, test_carried, test_connection_commands};
    use crate::net::server_trust::tests::TempTrust;
    use crate::servers::AccessTokens;

    fn rejected(reject_type: Option<RejectType>, reason: Option<&str>) -> HandshakeError {
        HandshakeError::Rejected(mumble_client::handshake::Reject::from(
            mumble_client::mumble_proto::tcp::Reject {
                r#type: reject_type.map(|t| t as i32),
                reason: reason.map(String::from),
            },
        ))
    }

    #[test]
    fn wrong_server_password_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::WrongServerPw), None)),
            "Server connection rejected: Wrong password."
        );
    }

    #[test]
    fn wrong_user_password_or_certificate_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::WrongUserPw), None)),
            "Server connection rejected: Wrong certificate or password."
        );
    }

    #[test]
    fn username_in_use_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::UsernameInUse), None)),
            "Server connection rejected: Username in use."
        );
    }

    #[test]
    fn unrecognized_reject_type_falls_back_to_the_servers_own_reason() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::ServerFull), Some("come back later"))),
            "Server connection rejected: come back later"
        );
    }

    #[test]
    fn unrecognized_reject_type_with_no_reason_falls_back_to_a_generic_message() {
        assert_eq!(
            describe_handshake_error(&rejected(None, None)),
            "Server connection rejected: Connection rejected by the server."
        );
    }

    /// STEP 9.12 (WP-L07): a typed `Reject` built by the library maps the same way as one read off the
    /// wire, and the two new handshake failures (no session in `ServerSync`, too much state before it)
    /// are shown with the library's own text, like every other non-`Reject` failure.
    #[test]
    fn typed_rejects_and_the_new_handshake_failures_are_described() {
        use mumble_client::handshake::{HandshakeLimit, Reject};
        let typed = HandshakeError::Rejected(Reject::new(
            RejectKind::WrongServerPassword,
            Some("ignored".into()),
        ));
        assert_eq!(
            describe_handshake_error(&typed),
            "Server connection rejected: Wrong password."
        );
        for error in [
            HandshakeError::MissingSession,
            HandshakeError::LimitExceeded(HandshakeLimit::Users { limit: 65_536 }),
        ] {
            assert_eq!(describe_handshake_error(&error), error.to_string());
        }
    }

    /// One attempt as the user starts it, its failure as an event.
    pub(in crate::net) async fn attempt_with_deadline(
        params: ConnectParams,
        mut carried: Carried,
        trust: TrustInputs,
        events: async_channel::Sender<NetEvent>,
        commands: async_channel::Receiver<ConnectionCommand>,
        audio: AudioHandles,
        overall: std::time::Duration,
    ) {
        let attempt = connect_once_with_deadline(&params, &mut carried, trust, &events, commands, audio, overall).await;
        if let Attempt::Failed(cause) | Attempt::Ended { cause, .. } = attempt {
            events.send(disconnected(cause)).await.unwrap();
        }
    }

    /// X3: a server that accepts TCP but never speaks TLS used to leave the client "connecting"
    /// forever. The connect deadline must turn that into an ordinary disconnect with a reason.
    #[tokio::test]
    async fn run_connection_times_out_when_the_server_never_answers_the_tls_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let silent_server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(30)).await; // hold it open, say nothing
            drop(socket);
        });

        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let temp_trust = TempTrust::new();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let started = Instant::now();
        attempt_with_deadline(
            params,
            test_carried(),
            temp_trust.inputs(None),
            events_tx,
            commands_rx,
            no_audio(),
            std::time::Duration::from_millis(300),
        )
        .await;

        assert!(started.elapsed() < std::time::Duration::from_secs(10), "must give up at the deadline, not hang");
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(reason), .. } => {
                assert!(reason.contains("timed out"), "{reason}");
                assert!(reason.contains("TLS handshake"), "{reason}");
            }
            other => panic!("expected a ServerDisconnected with a reason, got {other:?}"),
        }
        silent_server.abort();
    }

    /// WP-L03: a refused TCP connect (nothing listens on the port) keeps STEP 9.2's text, now reported
    /// by librumble's `connect_host`.
    #[tokio::test]
    async fn run_connection_reports_a_refused_tcp_connect() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        }; // dropped: the port is closed again
        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let temp_trust = TempTrust::new();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        attempt_with_deadline(
            params,
            test_carried(),
            temp_trust.inputs(None),
            events_tx,
            commands_rx,
            no_audio(),
            std::time::Duration::from_secs(10),
        )
        .await;
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(reason), .. } => {
                assert!(reason.starts_with(&format!("TCP connect to 127.0.0.1:{port} failed: ")), "{reason}");
            }
            other => panic!("expected a ServerDisconnected with a reason, got {other:?}"),
        }
    }

    /// WP-L03: a timeout names its stage; the time shown is rumble's overall promise when the overall
    /// deadline ended the stage, and the stage's own bound otherwise (the 25 s handshake bound).
    #[test]
    fn a_connect_timeout_names_the_stage_and_the_time_it_had() {
        let overall = std::time::Duration::from_secs(30);
        let by_deadline = ConnectError::TimedOut {
            stage: connect::ConnectStage::TlsHandshake,
            after: std::time::Duration::from_millis(29_990),
            overall: true,
        };
        assert_eq!(
            describe_connect_error("example.org", 64738, &by_deadline, overall),
            "Connection to example.org:64738 timed out (TLS handshake, no answer within 30 s)."
        );
        let handshake_bound = ConnectError::from(mumble_client::connection::EstablishError::TimedOut {
            after: Timeouts::default().handshake_bound(),
            overall: false,
        });
        assert_eq!(
            describe_connect_error("example.org", 64738, &handshake_bound, overall),
            "Connection to example.org:64738 timed out (Mumble handshake, no answer within 25 s)."
        );
        let resolve = ConnectError::TimedOut { stage: connect::ConnectStage::Resolve, after: overall, overall: false };
        assert_eq!(
            describe_connect_error("example.org", 64738, &resolve, overall),
            "Connection to example.org:64738 timed out (host name resolution, no answer within 30 s)."
        );
    }

    /// The non-timeout failures keep their STEP 5.4/9.2 texts; a handshake rejection still goes through
    /// `describe_handshake_error`.
    #[test]
    fn connect_failures_keep_their_texts() {
        let overall = std::time::Duration::from_secs(30);
        let refused = ConnectError::Tcp(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"));
        assert_eq!(describe_connect_error("h", 1, &refused, overall), "TCP connect to h:1 failed: refused");
        let tls = ConnectError::Tls(std::io::Error::other("bad record"));
        assert_eq!(describe_connect_error("h", 1, &tls, overall), "TLS handshake failed: bad record");
        let rejected = ConnectError::Handshake(rejected(Some(RejectType::WrongServerPw), None));
        assert_eq!(describe_connect_error("h", 1, &rejected, overall), "Server connection rejected: Wrong password.");
        assert_eq!(describe_connect_error("h", 1, &ConnectError::NoAddress, overall), "Could not resolve h: no address found.");
    }
}
