//! What the server says about one user's connection (`UserStats`), in rumble's own types.
//!
//! The server decides how much it says: everything about oneself and to who may ban, less to who shares the user's
//! channel, and only the online time and the ping to everyone else. What it left out is `None`.

use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use mumble_client::mumble_proto::tcp;

use crate::identity::{bounded, UserCertificate};

/// The answer to [`crate::net::NetworkBridge::request_user_stats`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserStats {
    /// `None` in an answer about the counters only.
    pub client: Option<ClientDetails>,
    pub online: Option<Duration>,
    pub idle: Option<Duration>,
    /// Bits per second.
    pub bandwidth: Option<u32>,
    pub udp: Ping,
    pub tcp: Ping,
    pub total: Option<Packets>,
    pub recent: Option<RecentPackets>,
}

/// What does not change during a connection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientDetails {
    /// For example "1.5.735 (Mumble 1.5.735)".
    pub version: Option<String>,
    pub system: Option<String>,
    pub address: Option<IpAddr>,
    pub certificate: Option<UserCertificate>,
    /// Whether the server could verify who issued the certificate.
    pub certificate_verified: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Ping {
    pub packets: u32,
    /// Average and deviation in milliseconds, `None` before the first packet.
    pub time: Option<(f32, f32)>,
}

/// Voice packets in both directions, as the server and the client count them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Packets {
    pub from_client: PacketCount,
    pub to_client: PacketCount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentPackets {
    pub window: Duration,
    pub packets: Packets,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PacketCount {
    pub good: u32,
    pub late: u32,
    pub lost: u32,
}

impl PacketCount {
    /// Late and lost packets in percent of all, `None` when there are none.
    pub fn late_and_lost_percent(self) -> Option<(f32, f32)> {
        let all = u64::from(self.good) + u64::from(self.late) + u64::from(self.lost);
        (all > 0).then(|| (self.late as f32 * 100.0 / all as f32, self.lost as f32 * 100.0 / all as f32))
    }
}

impl From<&tcp::UserStats> for UserStats {
    fn from(message: &tcp::UserStats) -> Self {
        let seconds = |value: Option<u32>| value.map(|seconds| Duration::from_secs(seconds.into()));
        Self {
            client: message.version.as_ref().map(|version| ClientDetails::new(message, version)),
            online: seconds(message.onlinesecs),
            idle: seconds(message.idlesecs),
            bandwidth: message.bandwidth,
            udp: Ping::new(message.udp_packets, message.udp_ping_avg, message.udp_ping_var),
            tcp: Ping::new(message.tcp_packets, message.tcp_ping_avg, message.tcp_ping_var),
            total: Packets::new(message.from_client.as_ref(), message.from_server.as_ref()),
            recent: message.rolling_stats.as_ref().and_then(|rolling| {
                let packets = Packets::new(rolling.from_client.as_ref(), rolling.from_server.as_ref())?;
                Some(RecentPackets { window: Duration::from_secs(rolling.time_window().into()), packets })
            }),
        }
    }
}

impl UserStats {
    /// Replaces this with a newer answer, keeping the client's details when the newer one has only counters.
    pub fn update(&mut self, newer: Self) {
        let client = newer.client.or_else(|| self.client.take());
        *self = Self { client, ..newer };
    }
}

impl ClientDetails {
    fn new(message: &tcp::UserStats, version: &tcp::Version) -> Self {
        Self {
            version: version_text(version),
            system: system_text(version),
            address: message.address.as_deref().and_then(address),
            // The chain starts with the user's own certificate.
            certificate: message.certificates.first().map(|der| UserCertificate::from_der(der)),
            certificate_verified: message.strong_certificate(),
        }
    }
}

impl Ping {
    fn new(packets: Option<u32>, average: Option<f32>, variance: Option<f32>) -> Self {
        let packets = packets.unwrap_or_default();
        let time = average.filter(|average| packets > 0 && average.is_finite()).map(|average| {
            let deviation = variance.unwrap_or_default().max(0.0).sqrt();
            (average, if deviation.is_finite() { deviation } else { 0.0 })
        });
        Self { packets, time }
    }
}

impl Packets {
    fn new(from_client: Option<&tcp::user_stats::Stats>, to_client: Option<&tcp::user_stats::Stats>) -> Option<Self> {
        let count = |stats: &tcp::user_stats::Stats| PacketCount { good: stats.good(), late: stats.late(), lost: stats.lost() };
        Some(Self { from_client: count(from_client?), to_client: count(to_client?) })
    }
}

/// The protocol version, with the client's own name for its release when it sends one.
pub(super) fn version_text(version: &tcp::Version) -> Option<String> {
    let number = match (version.version_v2, version.version_v1) {
        // 16 bits each for major, minor and patch, then 16 unused.
        (Some(v2), _) if v2 != 0 => Some(format!("{}.{}.{}", v2 >> 48, (v2 >> 32) & 0xffff, (v2 >> 16) & 0xffff)),
        // 16 bits for major, 8 each for minor and patch.
        (_, Some(v1)) if v1 != 0 => Some(format!("{}.{}.{}", v1 >> 16, (v1 >> 8) & 0xff, v1 & 0xff)),
        _ => None,
    };
    let release = version.release.as_deref().map(bounded).filter(|release| !release.is_empty());
    match (number, release) {
        (Some(number), Some(release)) if release != number => Some(format!("{number} ({release})")),
        (number, release) => number.or(release),
    }
}

pub(super) fn system_text(version: &tcp::Version) -> Option<String> {
    joined(version.os.as_deref(), version.os_version.as_deref())
}

fn joined(first: Option<&str>, second: Option<&str>) -> Option<String> {
    let text = [first, second].into_iter().flatten().map(bounded).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// The server sends 16 bytes; an IPv4 address is mapped into them.
fn address(bytes: &[u8]) -> Option<IpAddr> {
    let bytes: [u8; 16] = bytes.try_into().ok()?;
    Some(Ipv6Addr::from(bytes).to_canonical())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(good: u32, late: u32, lost: u32) -> tcp::user_stats::Stats {
        tcp::user_stats::Stats { good: Some(good), late: Some(late), lost: Some(lost), resync: None }
    }

    #[test]
    fn a_full_answer_is_converted() {
        let mut address = vec![0; 10];
        address.extend([0xff, 0xff, 192, 0, 2, 7]);
        let message = tcp::UserStats {
            session: Some(3),
            version: Some(tcp::Version {
                version_v1: Some(0x0001_0500),
                version_v2: Some(0x0001_0005_02df_0000),
                release: Some("Mumble 1.5.735".into()),
                os: Some("Linux".into()),
                os_version: Some("Fedora 43".into()),
            }),
            address: Some(address),
            onlinesecs: Some(90),
            udp_packets: Some(10),
            udp_ping_avg: Some(20.0),
            udp_ping_var: Some(9.0),
            from_client: Some(stats(90, 4, 6)),
            from_server: Some(stats(0, 0, 0)),
            ..Default::default()
        };
        let stats = UserStats::from(&message);
        let client = stats.client.unwrap();
        assert_eq!(client.version.as_deref(), Some("1.5.735 (Mumble 1.5.735)"));
        assert_eq!(client.system.as_deref(), Some("Linux Fedora 43"));
        assert_eq!(client.address, Some("192.0.2.7".parse().unwrap()));
        assert_eq!(client.certificate, None);
        assert_eq!(stats.online, Some(Duration::from_secs(90)));
        assert_eq!(stats.idle, None);
        assert_eq!(stats.udp, Ping { packets: 10, time: Some((20.0, 3.0)) });
        assert_eq!(stats.tcp, Ping::default());
        let total = stats.total.unwrap();
        assert_eq!(total.from_client.late_and_lost_percent(), Some((4.0, 6.0)));
        assert_eq!(total.to_client.late_and_lost_percent(), None);
        assert_eq!(stats.recent, None);
    }

    #[test]
    fn an_old_client_has_only_the_first_version_field() {
        let version = tcp::Version { version_v1: Some(0x0001_0304), ..Default::default() };
        assert_eq!(version_text(&version).as_deref(), Some("1.3.4"));
        assert_eq!(version_text(&tcp::Version::default()), None);
    }

    #[test]
    fn counters_alone_keep_the_client_details() {
        let client = ClientDetails { version: Some("1.5.0".into()), ..Default::default() };
        let mut stats = UserStats { client: Some(client.clone()), bandwidth: Some(1), ..Default::default() };
        stats.update(UserStats { online: Some(Duration::from_secs(5)), ..Default::default() });
        assert_eq!(stats, UserStats { client: Some(client), online: Some(Duration::from_secs(5)), ..Default::default() });
    }

    #[test]
    fn hostile_numbers_and_bytes_do_no_harm() {
        let message = tcp::UserStats {
            version: Some(tcp::Version { release: Some("a\nb".repeat(500)), ..Default::default() }),
            address: Some(vec![1, 2, 3]),
            certificates: vec![vec![0x30, 0xff]],
            udp_packets: Some(1),
            udp_ping_avg: Some(f32::NAN),
            tcp_packets: Some(1),
            tcp_ping_avg: Some(1.0),
            tcp_ping_var: Some(-4.0),
            from_client: Some(stats(u32::MAX, u32::MAX, u32::MAX)),
            from_server: Some(stats(1, 0, 0)),
            ..Default::default()
        };
        let stats = UserStats::from(&message);
        let client = stats.client.unwrap();
        assert!(client.version.unwrap().chars().all(|c| !c.is_control()));
        assert_eq!(client.address, None);
        assert_eq!(client.certificate.unwrap().common_name, None);
        assert_eq!(stats.udp.time, None);
        assert_eq!(stats.tcp.time, Some((1.0, 0.0)));
        assert!(stats.total.unwrap().from_client.late_and_lost_percent().is_some());
    }
}
