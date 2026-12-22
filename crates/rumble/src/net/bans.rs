//! The server's list of bans (`planning/WP-R12-moderation.md`).
//!
//! The server knows only the whole list: one asks for it, and sends a whole new one. So a change is kept until the
//! present list has arrived, and applied to that one: what others changed meanwhile stays.

use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use mumble_client::mumble_proto::tcp::{ban_list::BanEntry, BanList};

/// The server reads longer ones as over already: it counts what is left in an `int`.
pub const LONGEST_BAN: Duration = Duration::from_secs(i32::MAX as u64);

/// The mask of a single address. The server counts the bits of IPv6 also for an IPv4 address.
const ONE_ADDRESS: u32 = 128;

/// Stands for "no address". Mumble 1.5 silently drops a ban without one, although it compares the certificate whatever the
/// address is. Nobody connects from here: RFC 6666 sets `100::/64` aside for traffic to throw away.
const NO_ADDRESS: Ipv6Addr = Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0);

/// One ban, as the server has it: what rumble does not understand has to survive a change of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Ban(BanEntry);

/// What a new ban says. It needs an address or a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBan {
    pub address: Option<IpAddr>,
    /// The hash that the server gives for the user's certificate.
    pub certificate: Option<String>,
    /// Only for whoever reads the list, like the reason.
    pub name: String,
    pub reason: String,
    pub start: DateTime<Utc>,
    /// `None` is for ever. At most [`LONGEST_BAN`].
    pub duration: Option<Duration>,
}

impl From<NewBan> for Ban {
    fn from(ban: NewBan) -> Self {
        let NewBan { address, certificate, name, reason, start, duration } = ban;
        let address = match address {
            Some(IpAddr::V4(address)) => address.to_ipv6_mapped(),
            Some(IpAddr::V6(address)) => address,
            None => NO_ADDRESS,
        };
        Self(BanEntry {
            address: address.octets().to_vec(),
            mask: ONE_ADDRESS,
            name: Some(name),
            hash: Some(certificate.unwrap_or_default()),
            reason: Some(reason),
            start: Some(start.to_rfc3339_opts(SecondsFormat::Secs, true)),
            duration: Some(duration.map_or(0, |duration| duration.min(LONGEST_BAN).as_secs() as u32)),
        })
    }
}

impl Ban {
    /// Whether both shut out the same people. The server keeps only the first of such bans, or lets the longer one win.
    fn has_same_target(&self, other: &Self) -> bool {
        let target = |ban: &Self| (ban.0.address.clone(), ban.0.mask, ban.0.hash().to_string());
        target(self) == target(other)
    }
}

/// Changes that wait for the server's present list.
#[derive(Debug, Default)]
pub(super) struct PendingBans(Vec<PendingBan>);

#[derive(Debug)]
struct PendingBan {
    ban: Ban,
    /// Who to take off the server after it, because a new ban does not do that.
    kick: Option<u32>,
}

/// What to send once the present list has arrived.
pub(super) struct BanUpdate {
    pub list: BanList,
    /// Each with the reason.
    pub kicks: Vec<(u32, String)>,
}

impl PendingBans {
    pub fn add(&mut self, ban: Ban, kick: Option<u32>) {
        self.0.push(PendingBan { ban, kick });
    }

    /// For when the server refuses to give the list.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Applies the changes to the `present` list. `None` if there are none.
    pub fn apply_to(&mut self, present: BanList) -> Option<BanUpdate> {
        if self.0.is_empty() {
            return None;
        }
        let mut bans: Vec<Ban> = present.bans.into_iter().map(Ban).collect();
        let mut kicks = Vec::new();
        for PendingBan { ban, kick } in self.0.drain(..) {
            kicks.extend(kick.map(|session| (session, ban.0.reason().to_string())));
            bans.retain(|old| !old.has_same_target(&ban));
            bans.push(ban);
        }
        let list = BanList { bans: bans.into_iter().map(|ban| ban.0).collect(), query: Some(false) };
        Some(BanUpdate { list, kicks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_ban(address: Option<&str>, certificate: Option<&str>) -> NewBan {
        NewBan {
            address: address.map(|address| address.parse().unwrap()),
            certificate: certificate.map(Into::into),
            name: "bob".into(),
            reason: "spam".into(),
            start: "2026-12-22T10:00:00Z".parse().unwrap(),
            duration: Some(Duration::from_secs(3600)),
        }
    }

    #[test]
    fn a_ban_is_written_as_the_server_reads_it() {
        let Ban(entry) = new_ban(Some("192.0.2.7"), None).into();
        assert_eq!(entry.address, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 0, 2, 7]);
        assert_eq!((entry.mask, entry.hash(), entry.duration()), (128, "", 3600));
        assert_eq!(entry.start(), "2026-12-22T10:00:00Z");

        let Ban(entry) = NewBan { duration: None, ..new_ban(None, Some("ab")) }.into();
        assert_eq!((entry.address, entry.mask), (NO_ADDRESS.octets().to_vec(), 128), "Mumble 1.5 drops a ban without an address");
        assert_eq!((entry.hash.as_deref(), entry.duration), (Some("ab"), Some(0)));

        let Ban(entry) = NewBan { duration: Some(Duration::MAX), ..new_ban(None, Some("ab")) }.into();
        assert_eq!(entry.duration(), i32::MAX as u32);
    }

    #[test]
    fn a_change_keeps_the_rest_of_the_present_list() {
        let strange = BanEntry { address: vec![1, 2], mask: 999, start: Some("yesterday".into()), ..Default::default() };
        let Ban(old) = NewBan { duration: None, ..new_ban(None, Some("ab")) }.into();
        let present = BanList { bans: vec![strange.clone(), old], query: None };

        let mut pending = PendingBans::default();
        assert!(pending.apply_to(present.clone()).is_none(), "nobody asked for a change");
        pending.add(new_ban(None, Some("ab")).into(), Some(4));
        let update = pending.apply_to(present.clone()).unwrap();
        assert_eq!(update.kicks, [(4, "spam".to_string())]);
        let Ban(new) = new_ban(None, Some("ab")).into();
        assert_eq!(update.list, BanList { bans: vec![strange, new], query: Some(false) }, "the new ban takes the place of the old");
        assert!(pending.apply_to(present).is_none(), "applied once");
    }
}
