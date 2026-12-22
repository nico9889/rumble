//! What is known about the running connection, for the "Server information" dialog (STEP 9.21).

use std::net::SocketAddr;

use mumble_client::mumble_proto::tcp;
use tokio::time::Instant;

use crate::identity::UserCertificate;
use crate::net::user_stats::{system_text, version_text};
use crate::net::{Packets, Ping, VoiceTransportState};

/// The answer to [`crate::net::NetworkBridge::describe_connection`]. What is not known is `None`.
#[derive(Debug, Clone, Default)]
pub struct ConnectionReport {
    pub address: Option<SocketAddr>,
    /// For example "1.5.735 (Mumble 1.5.735)".
    pub version: Option<String>,
    pub system: Option<String>,
    pub max_users: Option<u32>,
    /// The most bandwidth the server lets one user take, in bits per second.
    pub max_bandwidth: Option<u32>,
    /// What the local user's voice takes while talking, in bits per second. `None` without voice.
    pub voice_bandwidth: Option<u32>,
    pub transport: Option<VoiceTransportState>,
    pub udp: Ping,
    pub tcp: Ping,
    /// Voice packets sent through UDP, each side counting what reached it.
    pub packets: Packets,
    pub encryption: Option<Encryption>,
}

/// How the control channel is protected.
#[derive(Debug, Clone, PartialEq)]
pub struct Encryption {
    /// For example "TLS 1.3".
    pub protocol: String,
    /// For example "AES-256-GCM, SHA-384".
    pub cipher: String,
    pub certificate: Option<UserCertificate>,
}

impl Encryption {
    pub(super) fn of(connection: &rustls::ClientConnection) -> Option<Self> {
        let protocol = match connection.protocol_version()? {
            rustls::ProtocolVersion::TLSv1_3 => "TLS 1.3".to_string(),
            rustls::ProtocolVersion::TLSv1_2 => "TLS 1.2".to_string(),
            other => format!("{other:?}"),
        };
        Some(Self {
            protocol,
            cipher: cipher_text(&format!("{:?}", connection.negotiated_cipher_suite()?.suite())),
            certificate: connection.peer_certificates().and_then(<[_]>::first).map(|der| UserCertificate::from_der(der)),
        })
    }
}

/// "TLS13_AES_256_GCM_SHA384" as "AES-256-GCM, SHA-384". A name of another form stays as it is.
fn cipher_text(name: &str) -> String {
    let suite = name.strip_prefix("TLS13_").or_else(|| name.split_once("_WITH_").map(|(_, suite)| suite));
    match suite.and_then(|suite| suite.rsplit_once("_SHA")) {
        Some((cipher, hash)) => format!("{}, SHA-{hash}", cipher.replace('_', "-")),
        None => name.to_string(),
    }
}

/// What the server says about itself, gathered while connected.
#[derive(Debug, Default)]
pub(super) struct ServerFacts {
    version: Option<String>,
    system: Option<String>,
    max_users: Option<u32>,
    max_bandwidth: Option<u32>,
}

impl ServerFacts {
    pub(super) fn new(version: Option<&tcp::Version>, max_bandwidth: Option<u32>) -> Self {
        Self {
            version: version.and_then(version_text),
            system: version.and_then(system_text),
            max_users: None,
            max_bandwidth: max_bandwidth.filter(|bits| *bits > 0),
        }
    }

    /// The server may send only what changed.
    pub(super) fn apply(&mut self, config: &tcp::ServerConfig) {
        self.max_users = config.max_users.filter(|users| *users > 0).or(self.max_users);
        self.max_bandwidth = config.max_bandwidth.filter(|bits| *bits > 0).or(self.max_bandwidth);
    }

    pub(super) fn max_bandwidth(&self) -> Option<u32> {
        self.max_bandwidth
    }

    pub(super) fn report(&self) -> ConnectionReport {
        ConnectionReport {
            version: self.version.clone(),
            system: self.system.clone(),
            max_users: self.max_users,
            max_bandwidth: self.max_bandwidth,
            ..Default::default()
        }
    }
}

/// Measures how long the answers to a series of pings take: mean and deviation since the connection began, as the
/// official client shows them. Only the last ping can be answered: pings are seconds apart, and an answer that
/// late says nothing about the usual delay.
#[derive(Debug, Default)]
pub(super) struct Latency {
    waiting: Option<(u64, Instant)>,
    count: u32,
    mean: f64,
    /// The sum of the squared differences from the mean (Welford).
    squares: f64,
}

impl Latency {
    pub(super) fn sent(&mut self, timestamp: u64, now: Instant) {
        self.waiting = Some((timestamp, now));
    }

    pub(super) fn answered(&mut self, timestamp: u64, now: Instant) {
        let Some((_, sent)) = self.waiting.take_if(|(expected, _)| *expected == timestamp) else { return };
        let milliseconds = now.duration_since(sent).as_secs_f64() * 1000.0;
        self.count = self.count.saturating_add(1);
        let difference = milliseconds - self.mean;
        self.mean += difference / f64::from(self.count);
        self.squares += difference * (milliseconds - self.mean);
    }

    pub(super) fn ping(&self) -> Ping {
        let time = (self.count > 0).then(|| (self.mean as f32, (self.squares / f64::from(self.count)).sqrt() as f32));
        Ping { packets: self.count, time }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn latency_is_the_mean_of_the_answers_to_our_own_pings() {
        let start = Instant::now();
        let mut latency = Latency::default();
        assert_eq!(latency.ping(), Ping::default());
        for (timestamp, delay) in [(1, 10), (2, 30)] {
            let sent = start + Duration::from_secs(5 * timestamp);
            latency.sent(timestamp, sent);
            latency.answered(timestamp + 7, sent + Duration::from_millis(1));
            latency.answered(timestamp, sent + Duration::from_millis(delay));
            latency.answered(timestamp, sent + Duration::from_secs(1));
        }
        let Ping { packets, time: Some((mean, deviation)) } = latency.ping() else { panic!("no time") };
        assert_eq!(packets, 2, "foreign and repeated answers do not count");
        assert!((mean - 20.0).abs() < 0.01 && (deviation - 10.0).abs() < 0.01, "{mean} {deviation}");
    }

    #[test]
    fn cipher_names_are_readable() {
        assert_eq!(cipher_text("TLS13_AES_256_GCM_SHA384"), "AES-256-GCM, SHA-384");
        assert_eq!(cipher_text("TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256"), "CHACHA20-POLY1305, SHA-256");
        assert_eq!(cipher_text("Unknown(0x1234)"), "Unknown(0x1234)");
    }

    #[test]
    fn a_later_configuration_changes_only_what_it_names() {
        let mut facts = ServerFacts::new(None, Some(72_000));
        facts.apply(&tcp::ServerConfig { max_users: Some(50), ..Default::default() });
        facts.apply(&tcp::ServerConfig { max_bandwidth: Some(0), ..Default::default() });
        let report = facts.report();
        assert_eq!((report.max_users, report.max_bandwidth), (Some(50), Some(72_000)));
    }
}
