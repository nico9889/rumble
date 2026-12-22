//! Whom the local user's voice goes to when it does not go to their channel (`planning/WP-R14-whisper-and-shout.md`).

use std::collections::{BTreeSet, VecDeque};

use mumble_client::mumble_proto::tcp::{voice_target, VoiceTarget};

use crate::audio::levels::HeardAs;

/// A channel to shout to, and what it brings with it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AudienceChannel {
    pub id: u32,
    /// The channels linked to it too.
    pub linked: bool,
    /// Its sub-channels too.
    pub below: bool,
    /// Only the members of this group.
    pub group: Option<String>,
}

/// The users and channels that hear a whisper or a shout. Empty when nobody does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audience {
    pub sessions: BTreeSet<u32>,
    pub channels: BTreeSet<AudienceChannel>,
}

impl Audience {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.channels.is_empty()
    }

    /// How most of them hear it.
    pub(super) fn heard_as(&self) -> HeardAs {
        if self.channels.is_empty() { HeardAs::Whisper } else { HeardAs::Shout }
    }

    fn message(&self, number: u32) -> VoiceTarget {
        let users = voice_target::Target { session: self.sessions.iter().copied().collect(), ..Default::default() };
        let channels = self.channels.iter().map(|channel| voice_target::Target {
            channel_id: Some(channel.id),
            links: channel.linked.then_some(true),
            children: channel.below.then_some(true),
            group: channel.group.clone(),
            ..Default::default()
        });
        let users = (!users.session.is_empty()).then_some(users);
        VoiceTarget { id: Some(number), targets: users.into_iter().chain(channels).collect() }
    }
}

/// The numbers from 1 to this one stand for an audience: 0 is normal speech and 31 the server's echo.
const LAST_NUMBER: u32 = 30;

/// Which audience each number stands for on one connection, the one used last at the end.
#[derive(Debug, Default)]
pub(super) struct VoiceTargets(VecDeque<(u32, Audience)>);

impl VoiceTargets {
    /// The number to send voice to `audience` with, and what the server must be told first, if it does not know it.
    ///
    /// An audience that changes gets another number, so packets still on their way do not reach the new one.
    pub(super) fn number_for(&mut self, audience: &Audience) -> (u32, Option<VoiceTarget>) {
        if let Some(known) = self.0.iter().position(|(_, known)| known == audience).and_then(|at| self.0.remove(at)) {
            let number = known.0;
            self.0.push_back(known);
            return (number, None);
        }
        let unused = u32::try_from(self.0.len()).ok().map(|used| used + 1).filter(|number| *number <= LAST_NUMBER);
        let number = unused.or_else(|| self.0.pop_front().map(|(number, _)| number)).unwrap_or(LAST_NUMBER);
        self.0.push_back((number, audience.clone()));
        (number, Some(audience.message(number)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn users(sessions: &[u32]) -> Audience {
        Audience { sessions: sessions.iter().copied().collect(), ..Default::default() }
    }

    #[test]
    fn an_audience_is_told_once_and_the_one_unused_for_longest_makes_room() {
        let mut targets = VoiceTargets::default();
        for session in 1..=30 {
            let (number, message) = targets.number_for(&users(&[session]));
            assert_eq!(number, session);
            assert_eq!(message.unwrap().id, Some(number));
        }
        assert_eq!(targets.number_for(&users(&[1])), (1, None));
        assert_eq!(targets.number_for(&users(&[99])).0, 2, "1 has just been used");
        assert_eq!(targets.number_for(&users(&[1])), (1, None));
        assert!(targets.number_for(&users(&[2])).1.is_some(), "its number went to somebody else");
        assert_eq!(targets.0.len(), 30);
    }

    #[test]
    fn the_message_names_users_and_channels() {
        let mut audience = users(&[4, 2]);
        assert_eq!(audience.heard_as(), HeardAs::Whisper);
        audience.channels.insert(AudienceChannel { id: 0, linked: true, below: false, group: Some("admin".into()) });
        assert_eq!(audience.heard_as(), HeardAs::Shout);
        let message = audience.message(3);
        let [to_users, to_channel] = message.targets.as_slice() else { panic!("{message:?}") };
        assert_eq!((to_users.session.as_slice(), to_users.channel_id), ([2, 4].as_slice(), None));
        assert_eq!((to_channel.channel_id, to_channel.links, to_channel.children), (Some(0), Some(true), None));
        assert_eq!(to_channel.group.as_deref(), Some("admin"));
    }
}
