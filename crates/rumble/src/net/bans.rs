//! The server's list of bans (`planning/WP-R12-moderation.md`).
//!
//! The server knows only the whole list: one asks for it, and sends a whole new one. So a change is kept until the
//! present list has arrived, and applied to that one: what others changed meanwhile stays.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use mumble_client::mumble_proto::tcp::{ban_list::BanEntry, BanList};

use crate::net::registered_users::server_time;

/// The server reads longer ones as over already: it counts what is left in an `int`.
pub const LONGEST_BAN: Duration = Duration::from_secs(i32::MAX as u64);

/// The server ignores a ban of more addresses than this many leading bits leave.
const SHORTEST_PREFIX: u8 = 8;

/// The server counts the bits of IPv6 also for an IPv4 address, which it maps into the last 32.
const IPV4_OFFSET: u8 = 96;

/// Stands for "no address". Mumble 1.5 silently drops a ban without one, although it compares the certificate whatever the
/// address is. Nobody connects from here: RFC 6666 sets `100::/64` aside for traffic to throw away.
const NO_ADDRESS: Ipv6Addr = Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0);

/// One address, or all that begin with the same bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressRange {
    address: IpAddr,
    prefix: u8,
}

impl From<IpAddr> for AddressRange {
    fn from(address: IpAddr) -> Self {
        Self { address, prefix: Self::longest_prefix(address) }
    }
}

impl AddressRange {
    fn longest_prefix(address: IpAddr) -> u8 {
        if address.is_ipv4() { 32 } else { 128 }
    }

    fn from_server(address: &[u8], mask: u32) -> Option<Self> {
        let address = Ipv6Addr::from(<[u8; 16]>::try_from(address).ok()?);
        let mask = u8::try_from(mask).ok().filter(|mask| (SHORTEST_PREFIX..=128).contains(mask))?;
        if address.is_unspecified() || address == NO_ADDRESS {
            return None;
        }
        Some(match address.to_ipv4_mapped() {
            Some(ipv4) if mask >= IPV4_OFFSET => Self { address: ipv4.into(), prefix: mask - IPV4_OFFSET },
            _ => Self { address: address.into(), prefix: mask },
        })
    }

    fn to_server(self) -> (Ipv6Addr, u32) {
        match self.address {
            IpAddr::V4(address) => (address.to_ipv6_mapped(), (self.prefix + IPV4_OFFSET).into()),
            IpAddr::V6(address) => (address, self.prefix.into()),
        }
    }
}

/// As people write it: "192.0.2.7", or "192.0.2.0/24" for a range.
impl fmt::Display for AddressRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.address)?;
        if self.prefix < Self::longest_prefix(self.address) { write!(f, "/{}", self.prefix) } else { Ok(()) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseAddressRangeError;

impl FromStr for AddressRange {
    type Err = ParseAddressRangeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (address, prefix) = match text.trim().split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text.trim(), None),
        };
        let address: IpAddr = address.parse().map_err(|_| ParseAddressRangeError)?;
        if address.is_unspecified() {
            return Err(ParseAddressRangeError);
        }
        let longest = Self::longest_prefix(address);
        let prefix = prefix.map_or(Ok(longest), |prefix| prefix.parse().map_err(|_| ParseAddressRangeError))?;
        if !(SHORTEST_PREFIX..=longest).contains(&prefix) {
            return Err(ParseAddressRangeError);
        }
        Ok(Self { address, prefix })
    }
}

/// One ban, as the server has it: what rumble does not understand has to survive a change of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Ban(BanEntry);

/// What a new ban says. It needs an address or a certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBan {
    pub address: Option<AddressRange>,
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
        let (address, mask) = address.map_or((NO_ADDRESS, 128), AddressRange::to_server);
        Self(BanEntry {
            address: address.octets().to_vec(),
            mask,
            name: Some(name),
            hash: Some(certificate.unwrap_or_default()),
            reason: Some(reason),
            start: Some(start.to_rfc3339_opts(SecondsFormat::Secs, true)),
            duration: Some(duration.map_or(0, |duration| duration.min(LONGEST_BAN).as_secs() as u32)),
        })
    }
}

impl Ban {
    pub fn address(&self) -> Option<AddressRange> {
        AddressRange::from_server(&self.0.address, self.0.mask)
    }

    pub fn certificate(&self) -> Option<&str> {
        self.0.hash.as_deref().filter(|hash| !hash.is_empty())
    }

    pub fn name(&self) -> &str {
        self.0.name()
    }

    pub fn reason(&self) -> &str {
        self.0.reason()
    }

    pub fn start(&self) -> Option<DateTime<Utc>> {
        server_time(self.0.start())
    }

    /// `None` is for ever.
    pub fn duration(&self) -> Option<Duration> {
        Some(Duration::from_secs(self.0.duration().into())).filter(|duration| !duration.is_zero())
    }

    /// `None` is never, or that the server's start makes no sense.
    pub fn end(&self) -> Option<DateTime<Utc>> {
        self.start()?.checked_add_signed(chrono::Duration::from_std(self.duration()?).ok()?)
    }

    /// Whether both shut out the same people. The server keeps only the first of such bans, or lets the longer one win.
    fn has_same_target(&self, other: &Self) -> bool {
        let target = |ban: &Self| (ban.0.address.clone(), ban.0.mask, ban.0.hash().to_string());
        target(self) == target(other)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BanChange {
    /// In place of what the list has for the same people. `kick` is taken off the server, which a new ban does not do.
    Add { ban: Ban, kick: Option<u32> },
    Replace { old: Ban, new: Ban },
    Remove(Vec<Ban>),
}

/// The questions to the server about its list, and the changes that wait for the answer.
#[derive(Debug, Default)]
pub(super) struct BanQuestions {
    /// An answer to an earlier question may be older than a change made since: only the last one counts.
    unanswered: usize,
    changes: Vec<BanChange>,
}

#[derive(Debug, PartialEq)]
pub(super) enum BanAnswer {
    /// A newer one is on its way.
    Outdated,
    List(Vec<Ban>),
    /// What to send now: the new list, then the kicks, each with the reason. Then the list has to be asked for again.
    Update { list: BanList, kicks: Vec<(u32, String)> },
}

impl BanQuestions {
    pub fn change(&mut self, change: BanChange) {
        self.changes.push(change);
    }

    /// The question to send.
    pub fn ask(&mut self) -> BanList {
        self.unanswered += 1;
        BanList { query: Some(true), ..Default::default() }
    }

    /// The server does not let this user ask: the changes are off.
    pub fn refused(&mut self) {
        self.unanswered = self.unanswered.saturating_sub(1);
        self.changes.clear();
    }

    pub fn answered(&mut self, present: BanList) -> BanAnswer {
        self.unanswered = self.unanswered.saturating_sub(1);
        if self.unanswered > 0 {
            return BanAnswer::Outdated;
        }
        let mut bans: Vec<Ban> = present.bans.into_iter().map(Ban).collect();
        if self.changes.is_empty() {
            return BanAnswer::List(bans);
        }
        let mut kicks = Vec::new();
        for change in self.changes.drain(..) {
            match change {
                BanChange::Add { ban, kick } => {
                    kicks.extend(kick.map(|session| (session, ban.reason().to_string())));
                    put(&mut bans, ban);
                }
                BanChange::Replace { old, new } => {
                    bans.retain(|ban| *ban != old);
                    put(&mut bans, new);
                }
                BanChange::Remove(removed) => bans.retain(|ban| !removed.contains(ban)),
            }
        }
        BanAnswer::Update { list: BanList { bans: bans.into_iter().map(|ban| ban.0).collect(), query: Some(false) }, kicks }
    }
}

fn put(bans: &mut Vec<Ban>, ban: Ban) {
    bans.retain(|old| !old.has_same_target(&ban));
    bans.push(ban);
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

    fn list(bans: impl IntoIterator<Item = Ban>) -> BanList {
        BanList { bans: bans.into_iter().map(|ban| ban.0).collect(), query: Some(false) }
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
    fn a_ban_is_read_back() {
        let ban = Ban::from(new_ban(Some("192.0.2.0/24"), Some("ab")));
        assert_eq!((ban.0.mask, ban.address()), (120, "192.0.2.0/24".parse().ok()));
        assert_eq!((ban.certificate(), ban.name(), ban.reason()), (Some("ab"), "bob", "spam"));
        assert_eq!(ban.end(), "2026-12-22T11:00:00Z".parse().ok());

        let ban = Ban::from(NewBan { duration: None, ..new_ban(None, None) });
        assert_eq!((ban.address(), ban.certificate(), ban.duration(), ban.end()), (None, None, None, None));
    }

    #[test]
    fn addresses_are_written_as_people_do() {
        for text in ["192.0.2.7", "192.0.2.0/24", "10.0.0.0/8", "2001:db8::1", "2001:db8::/32"] {
            let range: AddressRange = text.parse().unwrap();
            assert_eq!(range.to_string(), text);
            let (address, mask) = range.to_server();
            assert_eq!(AddressRange::from_server(&address.octets(), mask), Some(range), "{text}");
        }
        assert_eq!(" 192.0.2.7/32 ".parse::<AddressRange>().unwrap().to_string(), "192.0.2.7");
        for text in ["", "bob", "192.0.2.7/", "192.0.2.7/33", "192.0.2.7/7", "2001:db8::/129", "0.0.0.0", "::", "192.0.2.7/24/1"] {
            assert!(text.parse::<AddressRange>().is_err(), "{text}");
        }
        // Wider than all of IPv4.
        let (address, _) = "192.0.2.7".parse::<AddressRange>().unwrap().to_server();
        assert_eq!(AddressRange::from_server(&address.octets(), 90).unwrap().to_string(), "::ffff:192.0.2.7/90");
        assert_eq!(AddressRange::from_server(&[1, 2], 128), None);
        assert_eq!(AddressRange::from_server(&address.octets(), 999), None);
    }

    #[test]
    fn a_change_keeps_the_rest_of_the_present_list() {
        let strange = Ban(BanEntry { address: vec![1, 2], mask: 999, start: Some("yesterday".into()), ..Default::default() });
        let old = Ban::from(NewBan { duration: None, ..new_ban(None, Some("ab")) });
        let other = Ban::from(new_ban(Some("192.0.2.7"), None));
        let present = || list([strange.clone(), old.clone(), other.clone()]);

        let mut questions = BanQuestions::default();
        questions.ask();
        assert_eq!(questions.answered(present()), BanAnswer::List(vec![strange.clone(), old.clone(), other.clone()]));

        let new = Ban::from(new_ban(None, Some("ab")));
        questions.change(BanChange::Add { ban: new.clone(), kick: Some(4) });
        questions.ask();
        let expected = BanAnswer::Update { list: list([strange.clone(), other.clone(), new.clone()]), kicks: vec![(4, "spam".into())] };
        assert_eq!(questions.answered(present()), expected, "the new ban takes the place of the old");

        let moved = Ban::from(new_ban(Some("192.0.2.8"), None));
        questions.change(BanChange::Replace { old: other.clone(), new: moved.clone() });
        questions.change(BanChange::Remove(vec![old.clone(), new]));
        questions.ask();
        assert_eq!(questions.answered(present()), BanAnswer::Update { list: list([strange, moved]), kicks: Vec::new() });
    }

    #[test]
    fn a_change_waits_for_the_last_answer() {
        let ban = |certificate| Ban::from(new_ban(None, Some(certificate)));
        let mut questions = BanQuestions::default();
        questions.ask();
        questions.change(BanChange::Remove(vec![ban("ab")]));
        questions.ask();
        assert_eq!(questions.answered(list([ban("ab")])), BanAnswer::Outdated);
        let expected = BanAnswer::Update { list: list([ban("cd")]), kicks: Vec::new() };
        assert_eq!(questions.answered(list([ban("ab"), ban("cd")])), expected);

        questions.change(BanChange::Remove(vec![ban("cd")]));
        questions.ask();
        questions.refused();
        questions.ask();
        assert_eq!(questions.answered(list([ban("cd")])), BanAnswer::List(vec![ban("cd")]), "refused, so off");
    }
}
