//! The keys for users and channels: whisper, shout, listen, join (`planning/WP-R14-whisper-and-shout.md`).

use std::collections::BTreeSet;

use mumble_client::permissions::Permissions;
use serde::{Deserialize, Serialize};

use crate::net::{Audience, AudienceChannel};
use crate::state::{KeyCombo, Roster, RowKind};

const ROOT_CHANNEL: u32 = 0;

/// A key and what it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetKey {
    /// By which the desktop knows the key again, if it works in every program. Another action gets another id: the desktop
    /// keeps the text that it was given first. Empty only in settings from before STEP 12, until they are loaded.
    #[serde(default)]
    pub id: String,
    /// Empty while no key is set.
    #[serde(default)]
    pub combo: KeyCombo,
    pub action: TargetAction,
}

impl TargetKey {
    pub fn new(combo: KeyCombo, action: TargetAction) -> Self {
        Self { id: uuid::Uuid::new_v4().to_string(), combo, action }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetAction {
    /// While held, whispers or shouts to `SpeechTarget`.
    Speak(SpeechTarget),
    /// Begins to listen to a channel, or stops.
    Listen(ChannelChoice),
    Join(ChannelChoice),
}

/// Whom a whisper or a shout is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechTarget {
    /// The user or channel selected in the tree.
    Selected,
    Users(Vec<SavedUser>),
    Channel(ShoutTarget),
}

/// A user, recognised on every server by their certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedUser {
    pub cert_hash: String,
    /// The name they had when they were chosen.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShoutTarget {
    #[serde(default)]
    pub linked: bool,
    #[serde(default)]
    pub below: bool,
    /// Only the members of this group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub channel: ChannelChoice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelChoice {
    /// The one the local user is in.
    Mine,
    /// The one around it.
    AboveMine,
    Root,
    /// One of `server`, which is `net::server_key`: other servers use the same numbers for other channels.
    Saved { server: String, id: u32, name: String },
}

impl ChannelChoice {
    /// The channel on the present connection to `server`, if it is there.
    pub fn resolve(&self, roster: &Roster, server: &str) -> Option<u32> {
        let id = match self {
            Self::Mine => roster.my_channel_id()?,
            Self::AboveMine => roster.channels.get(&roster.my_channel_id()?)?.parent?,
            Self::Root => ROOT_CHANNEL,
            Self::Saved { server: saved_on, id, .. } if saved_on == server => *id,
            Self::Saved { .. } => return None,
        };
        roster.channels.contains_key(&id).then_some(id)
    }

    fn text(&self) -> &str {
        match self {
            Self::Mine => "your channel",
            Self::AboveMine => "the channel above yours",
            Self::Root => "the root channel",
            Self::Saved { name, .. } => name,
        }
    }
}

impl TargetAction {
    /// What the key does, in words.
    pub fn label(&self) -> String {
        match self {
            Self::Speak(SpeechTarget::Selected) => "Whisper or shout to the selected user or channel".to_string(),
            Self::Speak(SpeechTarget::Users(users)) => format!("Whisper to {}", in_words(users.iter().map(|user| user.name.as_str()))),
            Self::Speak(SpeechTarget::Channel(target)) => {
                let members = target.group.as_ref().map(|group| format!("the members of {group} in ")).unwrap_or_default();
                let more = [(target.linked, "its linked channels"), (target.below, "its sub-channels")];
                let places = std::iter::once(target.channel.text()).chain(more.into_iter().filter(|(on, _)| *on).map(|(_, text)| text));
                format!("Shout to {members}{}", in_words(places))
            }
            Self::Listen(channel) => format!("Listen to {}", channel.text()),
            Self::Join(channel) => format!("Join {}", channel.text()),
        }
    }

    /// The only server where the key does something, if there is one.
    pub fn server(&self) -> Option<&str> {
        match self {
            Self::Speak(SpeechTarget::Channel(ShoutTarget { channel, .. })) | Self::Listen(channel) | Self::Join(channel) => match channel {
                ChannelChoice::Saved { server, .. } => Some(server),
                ChannelChoice::Mine | ChannelChoice::AboveMine | ChannelChoice::Root => None,
            },
            Self::Speak(SpeechTarget::Selected | SpeechTarget::Users(_)) => None,
        }
    }
}

/// "Anna", "Anna and Marco", "Anna, Marco and Lia".
pub fn in_words<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_string(),
        Some((last, first)) => format!("{} and {last}", first.join(", ")),
    }
}

/// Whom the keys held now reach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reach {
    pub audience: Audience,
    pub users: Vec<String>,
    pub channels: Vec<String>,
    /// Somebody is there, but the server does not let the local user whisper or shout to them.
    pub refused: bool,
    /// The channels where the server has not said yet whether it does.
    pub unknown: BTreeSet<u32>,
}

impl Reach {
    /// Whom `targets` reach on the present connection to `server`, with `selected` selected in the tree.
    pub fn of<'a>(targets: impl IntoIterator<Item = &'a SpeechTarget>, roster: &Roster, selected: Option<RowKind>, server: &str) -> Self {
        let mut reach = Self::default();
        for target in targets {
            match target {
                SpeechTarget::Selected => match selected {
                    Some(RowKind::Channel(id)) => reach.add_channel(AudienceChannel { id, linked: false, below: false, group: None }, roster),
                    Some(row) => reach.add_users(roster, |session, _| Some(session) == row.session()),
                    None => {}
                },
                SpeechTarget::Users(users) => reach.add_users(roster, |_, cert_hash| users.iter().any(|user| Some(user.cert_hash.as_str()) == cert_hash)),
                SpeechTarget::Channel(target) => {
                    if let Some(id) = target.channel.resolve(roster, server) {
                        reach.add_channel(AudienceChannel { id, linked: target.linked, below: target.below, group: target.group.clone() }, roster);
                    }
                }
            }
        }
        reach
    }

    fn add_users(&mut self, roster: &Roster, wanted: impl Fn(u32, Option<&str>) -> bool) {
        for user in roster.users.values().filter(|user| roster.my_session != Some(user.session) && wanted(user.session, user.cert_hash.as_deref())) {
            if self.is_allowed_in(user.channel_id, roster) && self.audience.sessions.insert(user.session) {
                self.users.push(user.name.clone());
            }
        }
    }

    fn add_channel(&mut self, channel: AudienceChannel, roster: &Roster) {
        let name = roster.channel_display_name(channel.id).unwrap_or_default();
        // The server asks for the permission in each channel, so the others may still be reached.
        let reaches_more = channel.linked || channel.below;
        if (self.is_allowed_in(channel.id, roster) || (reaches_more && !am_superuser(roster))) && self.audience.channels.insert(channel) && !self.channels.iter().any(|known| known == name) {
            self.channels.push(name.to_string());
        }
    }

    fn is_allowed_in(&mut self, channel_id: u32, roster: &Roster) -> bool {
        // The SuperUser may do everything but speak and whisper, and the right to change a channel does not include them.
        let allowed = !am_superuser(roster)
            && match roster.permissions_in(channel_id) {
                Some(granted) => granted.contains(Permissions::WHISPER),
                None => {
                    self.unknown.insert(channel_id);
                    true
                }
            };
        self.refused |= !allowed;
        allowed
    }
}

fn am_superuser(roster: &Roster) -> bool {
    roster.my_session.and_then(|me| roster.users.get(&me)).is_some_and(|me| me.is_superuser())
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;

    const HERE: &str = "here:64738";

    /// Root (0) with Lobby (1), and Staff (2) in it. "me" (1) is in Lobby, Anna (2) in Staff, Bob (3) in the root.
    fn roster() -> Roster {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Lobby"), (2, Some(1), "Staff")] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
        }
        for (session, name, channel_id) in [(1, "me", 1), (2, "Anna", 2), (3, "Bob", 0)] {
            roster.apply_user_state(&UserState {
                session: Some(session),
                name: Some(name.into()),
                channel_id: Some(channel_id),
                hash: Some(format!("cert of {name}")),
                ..Default::default()
            });
        }
        roster
    }

    fn users(names: &[&str]) -> SpeechTarget {
        SpeechTarget::Users(names.iter().map(|name| SavedUser { cert_hash: format!("cert of {name}"), name: (*name).into() }).collect())
    }

    fn channel(channel: ChannelChoice) -> SpeechTarget {
        SpeechTarget::Channel(ShoutTarget { linked: false, below: false, group: None, channel })
    }

    fn sessions(reach: &Reach) -> Vec<u32> {
        reach.audience.sessions.iter().copied().collect()
    }

    fn channels(reach: &Reach) -> Vec<u32> {
        reach.audience.channels.iter().map(|channel| channel.id).collect()
    }

    #[test]
    fn users_are_found_by_their_certificate_and_never_the_local_one() {
        let mut roster = roster();
        let target = users(&["Anna", "me", "Carol"]);
        assert_eq!(sessions(&Reach::of([&target], &roster, None, HERE)), [2]);

        roster.apply_user_remove(2);
        let nobody = Reach::of([&target], &roster, None, HERE);
        assert!(nobody.audience.is_empty() && !nobody.refused);

        // The server gave the session of Anna to somebody else, and Anna another one.
        for (session, name) in [(2, "Dave"), (9, "Anna")] {
            let state = UserState { session: Some(session), name: Some(name.into()), hash: Some(format!("cert of {name}")), ..Default::default() };
            roster.apply_user_state(&state);
        }
        assert_eq!(sessions(&Reach::of([&target], &roster, None, HERE)), [9]);
    }

    #[test]
    fn the_selection_is_a_user_a_channel_or_nobody() {
        let roster = roster();
        let of = |selected| Reach::of([&SpeechTarget::Selected], &roster, selected, HERE);
        assert_eq!(sessions(&of(Some(RowKind::User(3)))), [3]);
        assert_eq!(sessions(&of(Some(RowKind::Listener { session: 3, channel_id: 2 }))), [3]);
        assert_eq!(channels(&of(Some(RowKind::Channel(2)))), [2]);
        assert!(of(Some(RowKind::User(1))).audience.is_empty(), "oneself");
        assert!(of(None).audience.is_empty());
    }

    #[test]
    fn a_channel_is_found_from_where_the_user_is_or_on_its_own_server() {
        let mut roster = roster();
        let of = |choice, roster: &Roster| channels(&Reach::of([&channel(choice)], roster, None, HERE));
        assert_eq!(of(ChannelChoice::Mine, &roster), [1]);
        assert_eq!(of(ChannelChoice::AboveMine, &roster), [0]);
        assert_eq!(of(ChannelChoice::Root, &roster), [0]);
        let saved = |server: &str, id| ChannelChoice::Saved { server: server.into(), id, name: "Staff".into() };
        assert_eq!(of(saved(HERE, 2), &roster), [2]);
        assert!(of(saved("elsewhere:64738", 2), &roster).is_empty(), "the same number is another channel there");
        assert!(of(saved(HERE, 7), &roster).is_empty());

        roster.apply_user_state(&UserState { session: Some(1), channel_id: Some(0), ..Default::default() });
        assert!(of(ChannelChoice::AboveMine, &roster).is_empty(), "nothing is above the root");
    }

    #[test]
    fn keys_held_together_reach_everybody_once() {
        let targets = [users(&["Anna"]), users(&["Anna", "Bob"]), channel(ChannelChoice::Mine), channel(ChannelChoice::Mine)];
        let reach = Reach::of(&targets, &roster(), None, HERE);
        assert_eq!((sessions(&reach), channels(&reach)), (vec![2, 3], vec![1]));
        assert_eq!((reach.users.len(), reach.channels.len()), (2, 1));
    }

    #[test]
    fn those_whom_the_server_would_leave_out_are_not_promised() {
        let mut roster = roster();
        assert_eq!(Reach::of([&users(&["Anna"])], &roster, None, HERE).unknown, BTreeSet::from([2]));

        roster.apply_permissions(2, Permissions::WRITE | Permissions::SPEAK);
        roster.apply_permissions(0, Permissions::WHISPER);
        let some = Reach::of([&users(&["Anna", "Bob"])], &roster, None, HERE);
        assert_eq!((some.users, some.refused, some.unknown.is_empty()), (vec!["Bob".to_string()], true, true));

        let staff = ChannelChoice::Saved { server: HERE.into(), id: 2, name: "Staff".into() };
        assert!(Reach::of([&channel(staff.clone())], &roster, None, HERE).audience.is_empty());
        let with_more = SpeechTarget::Channel(ShoutTarget { linked: false, below: true, group: None, channel: staff });
        assert_eq!(channels(&Reach::of([&with_more], &roster, None, HERE)), [2], "the sub-channels may allow it");

        roster.apply_user_state(&UserState { session: Some(1), user_id: Some(0), ..Default::default() });
        let superuser = Reach::of([&users(&["Bob"]), &with_more], &roster, None, HERE);
        assert!(superuser.audience.is_empty() && superuser.refused);
    }

    #[test]
    fn a_key_says_what_it_does() {
        assert_eq!(TargetAction::Speak(users(&["Anna", "Bob", "Lia"])).label(), "Whisper to Anna, Bob and Lia");
        let staff = ChannelChoice::Saved { server: HERE.into(), id: 2, name: "Staff".into() };
        let shout = |linked, below, group: Option<&str>| {
            TargetAction::Speak(SpeechTarget::Channel(ShoutTarget { linked, below, group: group.map(Into::into), channel: staff.clone() }))
        };
        assert_eq!(shout(false, true, None).label(), "Shout to Staff and its sub-channels");
        assert_eq!(shout(true, true, Some("admin")).label(), "Shout to the members of admin in Staff, its linked channels and its sub-channels");
        assert_eq!(shout(false, false, None).server(), Some(HERE));
        assert_eq!(TargetAction::Join(ChannelChoice::Root).label(), "Join the root channel");
        assert_eq!(TargetAction::Join(ChannelChoice::Root).server(), None);
    }
}
