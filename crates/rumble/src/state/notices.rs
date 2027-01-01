//! What rumble tells the user about, and how: a line in the chat, a sound, a notification of the desktop.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::roster::RosterEvent;
use crate::audio::levels::HeardAs;
use crate::sound::SoundEvent;

/// A kind of event, the more personal ones first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    PrivateMessage,
    Acted,
    Whisper,
    Moved,
    Recording,
    ChannelMessage,
    FriendConnected,
    Connection,
    ChannelTraffic,
    ServerTraffic,
    OthersActed,
    Listening,
    Refused,
    OwnMute,
    SpeakingWhileMuted,
    PushToTalk,
}

/// The ways of telling that are on, or that there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Ways {
    pub chat: bool,
    pub sound: bool,
    pub desktop: bool,
}

impl Ways {
    const ALL: Self = Self { chat: true, sound: true, desktop: true };

    fn or(self, other: Self) -> Self {
        Self { chat: self.chat || other.chat, sound: self.sound || other.sound, desktop: self.desktop || other.desktop }
    }

    fn and(self, other: Self) -> Self {
        Self { chat: self.chat && other.chat, sound: self.sound && other.sound, desktop: self.desktop && other.desktop }
    }
}

impl NoticeKind {
    /// In the order of the settings page.
    pub const ALL: [Self; 16] = [
        Self::PrivateMessage,
        Self::ChannelMessage,
        Self::Whisper,
        Self::FriendConnected,
        Self::ChannelTraffic,
        Self::ServerTraffic,
        Self::Moved,
        Self::Acted,
        Self::OthersActed,
        Self::Recording,
        Self::Listening,
        Self::Connection,
        Self::Refused,
        Self::OwnMute,
        Self::SpeakingWhileMuted,
        Self::PushToTalk,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::PrivateMessage => "Private messages",
            Self::ChannelMessage => "Channel messages",
            Self::Whisper => "Somebody whispers to you",
            Self::FriendConnected => "A friend connects",
            Self::ChannelTraffic => "People entering or leaving your channel",
            Self::ServerTraffic => "People connecting or disconnecting",
            Self::Moved => "Moving to another channel",
            Self::Acted => "Being muted or kicked",
            Self::OthersActed => "Others being muted or kicked",
            Self::Recording => "Somebody records",
            Self::Listening => "Listening to channels",
            Self::Connection => "Connection made or lost",
            Self::Refused => "Refused by the server",
            Self::OwnMute => "Your own mute and deafen",
            Self::SpeakingWhileMuted => "Speaking while muted",
            Self::PushToTalk => "Push to talk",
        }
    }

    /// The ways there are for it: a message is always in the chat, and what the user does needs no notification.
    pub fn offered(self) -> Ways {
        match self {
            Self::PrivateMessage | Self::ChannelMessage => Ways { chat: false, ..Ways::ALL },
            Self::Refused => Ways { desktop: false, ..Ways::ALL },
            Self::OwnMute | Self::SpeakingWhileMuted | Self::PushToTalk => Ways { sound: true, ..Ways::default() },
            Self::Whisper
            | Self::FriendConnected
            | Self::ChannelTraffic
            | Self::ServerTraffic
            | Self::Moved
            | Self::Acted
            | Self::OthersActed
            | Self::Recording
            | Self::Listening
            | Self::Connection => Ways::ALL,
        }
    }

    fn default_ways(self) -> Ways {
        let desktop = match self {
            Self::PrivateMessage
            | Self::ChannelMessage
            | Self::FriendConnected
            | Self::Moved
            | Self::Acted
            | Self::Recording
            | Self::Connection => true,
            Self::Whisper | Self::ChannelTraffic | Self::ServerTraffic | Self::OthersActed | Self::Listening | Self::Refused | Self::OwnMute | Self::SpeakingWhileMuted | Self::PushToTalk => false,
        };
        // A whisper is heard anyway.
        Ways { chat: true, sound: self != Self::Whisper, desktop }.and(self.offered())
    }

    /// Whether this is somebody coming or going, which a full server has too much of.
    fn is_traffic(self) -> bool {
        matches!(self, Self::ChannelTraffic | Self::ServerTraffic)
    }
}

/// What the user chose on the "Notifications" page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeSettings {
    /// Only the kinds that were changed.
    ways: BTreeMap<NoticeKind, Ways>,
    /// Of rumble's sounds, before the output volume.
    pub volume: f32,
    /// Whether people coming and going make no sound while more than `crowd` users are connected.
    pub quiet_in_a_crowd: bool,
    pub crowd: u32,
    /// Whether a notification of the desktop shows what a message says.
    pub show_message_text: bool,
}

impl Default for NoticeSettings {
    fn default() -> Self {
        Self { ways: BTreeMap::new(), volume: 1.0, quiet_in_a_crowd: true, crowd: 20, show_message_text: true }
    }
}

impl NoticeSettings {
    pub fn ways(&self, kind: NoticeKind) -> Ways {
        self.ways.get(&kind).copied().unwrap_or_else(|| kind.default_ways()).and(kind.offered())
    }

    pub fn set_ways(&mut self, kind: NoticeKind, ways: Ways) {
        self.ways.insert(kind, ways);
    }

    /// How to tell about `notice` while `users` are connected.
    pub fn ways_for(&self, notice: &Notice, users: usize) -> Ways {
        let crowded = self.quiet_in_a_crowd && users > self.crowd as usize;
        let ways = |kind: NoticeKind| {
            let ways = self.ways(kind);
            Ways { sound: ways.sound && !(crowded && kind.is_traffic()), ..ways }
        };
        let as_friend = if notice.friend { ways(NoticeKind::FriendConnected) } else { Ways::default() };
        as_friend.or(ways(notice.kind))
    }
}

/// Something to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: NoticeKind,
    /// Whether it is a friend connecting too.
    pub friend: bool,
    pub sound: Option<SoundEvent>,
    /// The line in the chat.
    pub line: Option<String>,
    /// `None` for what the user did.
    pub desktop: Option<DesktopText>,
    /// The user it comes from.
    pub from: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopText {
    pub title: String,
    pub body: String,
}

impl Notice {
    pub fn new(kind: NoticeKind, sound: SoundEvent) -> Self {
        Self { kind, friend: false, sound: Some(sound), line: None, desktop: None, from: None }
    }
}

/// Whom a change of a user is about.
#[derive(Debug, Clone, Copy, Default)]
pub struct Parties {
    pub me: Option<u32>,
    /// Who did it, if the server says so.
    pub actor: Option<u32>,
    /// To whom it was done.
    pub user: u32,
    /// Whether `user` is a friend.
    pub friend: bool,
}

/// What to tell about `event`.
pub fn roster_notice(event: RosterEvent, parties: Parties) -> Notice {
    let about_me = parties.me == Some(parties.user);
    let by_me = parties.actor.is_some() && parties.actor == parties.me;
    let connects = matches!(event.sound, SoundEvent::UserJoin | SoundEvent::ChannelJoinConnect);
    let kind = match event.sound {
        SoundEvent::ChannelJoin | SoundEvent::ChannelJoinConnect | SoundEvent::ChannelLeave | SoundEvent::ChannelLeaveDisconnect => NoticeKind::ChannelTraffic,
        SoundEvent::UserJoin | SoundEvent::UserLeave | SoundEvent::UserRenamed => NoticeKind::ServerTraffic,
        SoundEvent::SelfChannelJoin | SoundEvent::SelfChannelJoinOther => NoticeKind::Moved,
        SoundEvent::ChannelListeningAdd | SoundEvent::ChannelListeningRemove => NoticeKind::Listening,
        // The same sounds are for what is done to the local user and what they do to others.
        SoundEvent::YouKicked | SoundEvent::YouMuted | SoundEvent::YouMutedOther if about_me => NoticeKind::Acted,
        SoundEvent::YouKicked
        | SoundEvent::YouMuted
        | SoundEvent::YouMutedOther
        | SoundEvent::UserKicked
        | SoundEvent::OtherMutedOther
        | SoundEvent::OtherSelfMute => NoticeKind::OthersActed,
        SoundEvent::SelfMute | SoundEvent::SelfUnmute | SoundEvent::SelfDeaf | SoundEvent::SelfUndeaf => NoticeKind::OwnMute,
        SoundEvent::PttOn | SoundEvent::PttOff => NoticeKind::PushToTalk,
        SoundEvent::SpeakingWhileMuted => NoticeKind::SpeakingWhileMuted,
        SoundEvent::ServerConnected | SoundEvent::ServerDisconnected => NoticeKind::Connection,
        SoundEvent::PermissionDenied => NoticeKind::Refused,
        SoundEvent::Recording => NoticeKind::Recording,
        SoundEvent::TextMessage => NoticeKind::ChannelMessage,
        SoundEvent::PrivateTextMessage => NoticeKind::PrivateMessage,
    };
    let title = event.message.as_deref().map(|line| line.trim_end_matches('.').to_string());
    Notice {
        kind,
        friend: connects && parties.friend,
        sound: Some(event.sound),
        desktop: title.filter(|_| !by_me).map(|title| DesktopText { title, body: String::new() }),
        line: event.message,
        from: if about_me { parties.actor } else { Some(parties.user) },
    }
}

/// Who whispers to the local user, to tell it once and not at each sentence.
#[derive(Debug, Default)]
pub struct Whispers(BTreeMap<u32, Instant>);

impl Whispers {
    /// How long somebody must have been silent to begin again.
    const PAUSE: Duration = Duration::from_secs(60);

    /// Notes how `session` is heard now, and says whether they begin to whisper.
    pub fn begins(&mut self, session: u32, talking: Option<HeardAs>, now: Instant) -> bool {
        let last = self.0.get(&session).copied();
        if last.is_some() || talking == Some(HeardAs::Whisper) {
            self.0.insert(session, now);
        }
        let paused = last.is_none_or(|last| now.duration_since(last) >= Self::PAUSE);
        if paused && talking != Some(HeardAs::Whisper) {
            self.0.remove(&session);
        }
        paused && talking == Some(HeardAs::Whisper)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(sound: SoundEvent) -> RosterEvent {
        RosterEvent { sound, message: Some("Something happened.".into()) }
    }

    fn parties(actor: Option<u32>, user: u32) -> Parties {
        Parties { me: Some(1), actor, user, friend: false }
    }

    #[test]
    fn each_kind_tells_at_first_what_the_owner_chose() {
        let settings = NoticeSettings::default();
        let desktop: Vec<_> = NoticeKind::ALL.into_iter().filter(|kind| settings.ways(*kind).desktop).collect();
        use NoticeKind::*;
        assert_eq!(desktop, [PrivateMessage, ChannelMessage, FriendConnected, Moved, Acted, Recording, Connection]);
        let silent: Vec<_> = NoticeKind::ALL.into_iter().filter(|kind| !settings.ways(*kind).sound).collect();
        assert_eq!(silent, [Whisper]);
    }

    #[test]
    fn what_is_not_offered_stays_off_whatever_the_file_says() {
        let mut settings = NoticeSettings::default();
        settings.set_ways(NoticeKind::OwnMute, Ways::ALL);
        assert_eq!(settings.ways(NoticeKind::OwnMute), Ways { sound: true, ..Ways::default() });
    }

    #[test]
    fn the_same_sound_is_another_kind_when_the_local_user_does_it() {
        let kicked = roster_notice(event(SoundEvent::YouKicked), parties(Some(2), 1));
        assert_eq!((kicked.kind, kicked.from), (NoticeKind::Acted, Some(2)));
        assert_eq!(kicked.desktop.expect("done by somebody else").title, "Something happened");
        let kicks = roster_notice(event(SoundEvent::YouKicked), parties(Some(1), 2));
        assert_eq!((kicks.kind, kicks.desktop), (NoticeKind::OthersActed, None));
        assert_eq!(roster_notice(event(SoundEvent::SelfChannelJoin), parties(Some(1), 1)).desktop, None);
    }

    #[test]
    fn a_full_server_silences_people_coming_and_going_but_not_friends() {
        let mut settings = NoticeSettings::default();
        let stranger = roster_notice(event(SoundEvent::UserJoin), parties(None, 2));
        let friend = roster_notice(event(SoundEvent::UserJoin), Parties { friend: true, ..parties(None, 2) });
        assert!(settings.ways_for(&stranger, 20).sound);
        assert_eq!(settings.ways_for(&stranger, 21), Ways { chat: true, ..Ways::default() });
        assert_eq!(settings.ways_for(&friend, 21), Ways::ALL);
        settings.quiet_in_a_crowd = false;
        assert!(settings.ways_for(&stranger, 1000).sound);
        // Turned off as people connecting, a friend still counts as a friend.
        settings.set_ways(NoticeKind::ServerTraffic, Ways::default());
        assert_eq!(settings.ways_for(&stranger, 2), Ways::default());
        assert_eq!(settings.ways_for(&friend, 2), Ways::ALL);
        // Only connecting is news of a friend.
        assert!(!roster_notice(event(SoundEvent::UserLeave), Parties { friend: true, ..parties(None, 2) }).friend);
    }

    #[test]
    fn a_whisper_is_told_once_for_each_conversation() {
        let mut whispers = Whispers::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        assert!(!whispers.begins(2, Some(HeardAs::Speech), at(0)));
        assert!(whispers.begins(2, Some(HeardAs::Whisper), at(1)));
        assert!(!whispers.begins(2, None, at(50)));
        assert!(!whispers.begins(2, Some(HeardAs::Whisper), at(100)), "50 seconds after the end");
        assert!(whispers.begins(3, Some(HeardAs::Whisper), at(100)));
        assert!(!whispers.begins(2, None, at(101)));
        assert!(!whispers.begins(2, Some(HeardAs::Speech), at(200)));
        assert!(whispers.begins(2, Some(HeardAs::Whisper), at(201)));
    }

    #[test]
    fn a_file_with_some_of_it_keeps_the_rest_as_at_first() {
        let settings: NoticeSettings = toml::from_str("crowd = 50\n[ways.whisper]\nchat = true\nsound = true\n").expect("valid");
        assert_eq!((settings.crowd, settings.volume), (50, 1.0));
        assert_eq!(settings.ways(NoticeKind::Whisper), Ways { desktop: false, ..Ways::ALL });
        assert_eq!(settings.ways(NoticeKind::Moved), Ways::ALL);
        let written = toml::to_string(&settings).expect("it can be written");
        assert_eq!(toml::from_str::<NoticeSettings>(&written).expect("valid"), settings);
    }
}
