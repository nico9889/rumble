//! Which entries the roster's context menus show (WP-R04, wave 1, `planning/WP-R04-parity-waves.md` section 4).
//!
//! An entry is present only when it can work on this target now. These functions only choose;
//! `ui::roster_actions` turns the choice into menu items.
//!
//! While the server has not said what is allowed, everyday entries are shown and administrative ones are not. The
//! open menu is rebuilt when the answer arrives.

use mumble_client::permissions::Permissions;

use crate::net::MuteChange;
use crate::state::{Roster, User};

/// The root channel, whose permissions also cover the server-wide actions.
pub(crate) const ROOT_CHANNEL: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserEntry {
    MuteMyself,
    DeafenMyself,
    Comment,
    ChooseAvatar,
    RemoveAvatar,
    Register,
    SendMessage,
    MuteForMe,
    IgnoreMessages,
    Volume,
    Nickname,
    WhisperKey,
    Friend,
    JoinTheirChannel,
    MoveToMyChannel,
    Information,
    Moderate(ModerationEntry),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModerationEntry {
    ServerMute,
    ServerDeafen,
    PrioritySpeaker,
    Register,
    RemoveComment,
    RemoveAvatar,
    Kick,
    Ban,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChannelEntry {
    Join,
    Listen,
    SendMessage,
    ShoutKey,
    CopyLink,
    Description,
    Pin,
    Hide,
    Link,
    Unlink,
    /// Ends all the links of the channel.
    UnlinkAll,
    Add,
    Edit,
    AccessRules,
    Remove,
}

/// The menu of the local user's own row under a channel they listen to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListenerEntry {
    Volume,
    StopListening,
}

/// A user's menu: groups of entries with a separator between them, then the "Moderation" submenu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UserMenu {
    pub groups: Vec<Vec<UserEntry>>,
    pub moderation: Vec<ModerationEntry>,
}

/// An everyday action: offered unless the server said no.
pub(crate) fn may(permissions: Option<Permissions>, needed: Permissions) -> bool {
    permissions.is_none_or(|granted| allows(granted, needed))
}

/// An administrative action: offered only once the server said yes.
pub(crate) fn may_administer(permissions: Option<Permissions>, needed: Permissions) -> bool {
    permissions.is_some_and(|granted| allows(granted, needed))
}

/// `WRITE` stands for every permission an entry here needs, as in the official client.
fn allows(granted: Permissions, needed: Permissions) -> bool {
    granted.contains(needed) || granted.contains(Permissions::WRITE)
}

/// Collects the entries whose condition holds.
fn present<E: Copy>(entries: &[(E, bool)]) -> Vec<E> {
    entries.iter().filter(|(_, applies)| *applies).map(|(entry, _)| *entry).collect()
}

/// The menu of the user `session`. Empty for a user who has left.
pub(crate) fn user_menu(roster: &Roster, session: u32) -> UserMenu {
    let Some(user) = roster.users.get(&session) else { return UserMenu::default() };
    let there = roster.permissions_in(user.channel_id);
    // The server refuses every one of these actions on the SuperUser.
    let moderates_there = !user.is_superuser() && may_administer(there, Permissions::MUTE_DEAFEN);

    if roster.my_session == Some(session) {
        // Undoing what the server did to oneself; silencing oneself is what Mute and Deafen are for.
        let lifting = present(&[
            (UserEntry::Moderate(ModerationEntry::ServerMute), moderates_there && (user.mute || user.suppress)),
            (UserEntry::Moderate(ModerationEntry::ServerDeafen), moderates_there && user.deaf),
            (UserEntry::Moderate(ModerationEntry::PrioritySpeaker), moderates_there),
        ]);
        let profile = present(&[
            (UserEntry::Comment, true),
            // The server drops an avatar of the SuperUser without a word.
            (UserEntry::ChooseAvatar, !user.is_superuser()),
            (UserEntry::RemoveAvatar, !user.is_superuser() && user.avatar.exists()),
            (UserEntry::Register, may_register(roster, user)),
        ]);
        let groups = [vec![UserEntry::MuteMyself, UserEntry::DeafenMyself], profile, lifting, vec![UserEntry::Information]];
        return UserMenu { groups: groups.into_iter().filter(|group| !group.is_empty()).collect(), moderation: Vec::new() };
    }

    let root = roster.permissions_in(ROOT_CHANNEL);
    let elsewhere = roster.my_channel_id().is_some_and(|mine| mine != user.channel_id);
    let everyday = present(&[
        (UserEntry::SendMessage, may(there, Permissions::TEXT_MESSAGE)),
        (UserEntry::MuteForMe, true),
        (UserEntry::IgnoreMessages, true),
        (UserEntry::Volume, true),
        (UserEntry::Nickname, true),
        // Someone without a certificate cannot be recognised the next time.
        (UserEntry::Friend, user.cert_hash.is_some()),
        (UserEntry::WhisperKey, user.cert_hash.is_some()),
    ]);
    let moving = present(&[
        (UserEntry::JoinTheirChannel, elsewhere && may(there, Permissions::ENTER)),
        // The server also wants the right to enter for the moved user, or to move people into the target channel;
        // only it can tell.
        (UserEntry::MoveToMyChannel, elsewhere && !user.is_superuser() && may_administer(there, Permissions::MOVE)),
    ]);
    let may_ban = !user.is_superuser() && may_administer(root, Permissions::BAN);
    let may_kick = may_ban || (!user.is_superuser() && may_administer(root, Permissions::KICK));
    let may_reset = !user.is_superuser() && may_administer(root, Permissions::RESET_USER_CONTENT);
    let moderation = present(&[
        (ModerationEntry::ServerMute, moderates_there),
        (ModerationEntry::ServerDeafen, moderates_there),
        (ModerationEntry::PrioritySpeaker, moderates_there),
        // The server knows a registered user by the certificate.
        (ModerationEntry::Register, user.user_id.is_none() && user.cert_hash.is_some() && may_administer(root, Permissions::REGISTER)),
        (ModerationEntry::RemoveComment, may_reset && user.comment.exists()),
        (ModerationEntry::RemoveAvatar, may_reset && user.avatar.exists()),
        (ModerationEntry::Kick, may_kick),
        (ModerationEntry::Ban, may_ban),
    ]);
    UserMenu { groups: [everyday, moving, vec![UserEntry::Information]].into_iter().filter(|group| !group.is_empty()).collect(), moderation }
}

/// Whether the server will let `user`, who is the local user, register. It cannot be undone, so it is offered only once
/// the server has said yes.
fn may_register(roster: &Roster, user: &User) -> bool {
    user.user_id.is_none() && user.cert_hash.is_some() && may_administer(roster.permissions_in(ROOT_CHANNEL), Permissions::SELF_REGISTER)
}

/// The menu of the channel `channel_id`, in groups. Empty for a channel that is gone.
pub(crate) fn channel_menu(roster: &Roster, channel_id: u32) -> Vec<Vec<ChannelEntry>> {
    let Some(channel) = roster.channels.get(&channel_id) else { return Vec::new() };
    let there = roster.permissions_in(channel_id);
    let listening = roster.is_listening_to(channel_id);
    let everyday = present(&[
        (ChannelEntry::Join, roster.my_channel_id() != Some(channel_id) && !channel.is_locked() && may(there, Permissions::ENTER)),
        // Whoever already listens can always stop.
        (ChannelEntry::Listen, listening || may(there, Permissions::LISTEN)),
        (ChannelEntry::SendMessage, may(there, Permissions::TEXT_MESSAGE)),
        // Unlike the others, this right is not part of the right to change the channel.
        (ChannelEntry::ShoutKey, there.is_none_or(|granted| granted.contains(Permissions::WHISPER))),
        (ChannelEntry::CopyLink, true),
        (ChannelEntry::Description, channel.description.exists()),
    ]);
    let not_root = channel_id != ROOT_CHANNEL;
    let display = present(&[(ChannelEntry::Pin, not_root), (ChannelEntry::Hide, not_root)]);
    let administration = present(&[
        (ChannelEntry::Add, may_add_channel(roster, channel_id)),
        (ChannelEntry::Edit, may_administer(there, Permissions::WRITE)),
        (ChannelEntry::AccessRules, may_change_rules(roster, channel_id)),
        (ChannelEntry::Remove, not_root && may_administer(there, Permissions::WRITE)),
    ]);
    let links = present(&[
        (ChannelEntry::Link, may_link(roster, channel_id)),
        (ChannelEntry::Unlink, link_to_mine(roster, channel_id).is_some()),
        (ChannelEntry::UnlinkAll, !channel.links.is_empty() && may_administer(there, Permissions::LINK_CHANNEL)),
    ]);
    [everyday, display, links, administration].into_iter().filter(|group| !group.is_empty()).collect()
}

/// Whoever may change the root may change the rules everywhere: nobody can lock them out of a channel.
fn may_change_rules(roster: &Roster, channel_id: u32) -> bool {
    [channel_id, ROOT_CHANNEL].into_iter().any(|id| may_administer(roster.permissions_in(id), Permissions::WRITE))
}

fn may_link_in(roster: &Roster, channel_id: u32) -> bool {
    may_administer(roster.permissions_in(channel_id), Permissions::LINK_CHANNEL)
}

/// Whether the server will let the local user link `channel_id` with their own channel.
fn may_link(roster: &Roster, channel_id: u32) -> bool {
    let Some(mine) = roster.my_channel_id().filter(|mine| *mine != channel_id) else { return false };
    let linked = roster.channels.get(&channel_id).is_some_and(|channel| channel.links.contains(&mine));
    !linked && may_link_in(roster, channel_id) && may_link_in(roster, mine)
}

/// The link between `channel_id` and the local user's channel, if they may end it: first the end where they have the
/// right to, because the server looks at that one only.
pub(crate) fn link_to_mine(roster: &Roster, channel_id: u32) -> Option<(u32, u32)> {
    let mine = roster.my_channel_id()?;
    roster.channels.get(&channel_id)?.links.get(&mine)?;
    [(channel_id, mine), (mine, channel_id)].into_iter().find(|(end, _)| may_link_in(roster, *end))
}

/// Whether the server will let the local user add a channel in `parent`, permanent or not. It wants to recognise who adds
/// one, and a temporary channel has no sub-channels.
fn may_add_channel(roster: &Roster, parent: u32) -> bool {
    let known_to_the_server = roster.my_session.and_then(|me| roster.users.get(&me)).is_some_and(|me| me.user_id.is_some() || me.cert_hash.is_some());
    let there = roster.permissions_in(parent);
    known_to_the_server
        && roster.channels.get(&parent).is_some_and(|channel| !channel.temporary)
        && (may_administer(there, Permissions::MAKE_CHANNEL) || may_administer(there, Permissions::MAKE_TEMP_CHANNEL))
}

/// Whether the local user may add temporary channels only in `parent`.
pub(crate) fn temporary_only(roster: &Roster, parent: u32) -> bool {
    !may_administer(roster.permissions_in(parent), Permissions::MAKE_CHANNEL)
}

/// The menu of the local user's own row under the listened channel `channel_id`. The others' rows have the menu of the
/// user.
pub(crate) fn listener_menu(roster: &Roster, channel_id: u32) -> Vec<ListenerEntry> {
    let listening = roster.is_listening_to(channel_id);
    present(&[(ListenerEntry::Volume, listening && roster.has_listening_volumes()), (ListenerEntry::StopListening, listening)])
}

/// Whether the server will answer a question about the connection of `session`. It answers a refused one with a permission
/// error, which rumble shows, so nothing is asked while the permissions are unknown.
pub(crate) fn may_see_statistics(roster: &Roster, session: u32) -> bool {
    let Some(user) = roster.users.get(&session) else { return false };
    roster.my_session == Some(session)
        || may_administer(roster.permissions_in(user.channel_id), Permissions::ENTER)
        || may_administer(roster.permissions_in(ROOT_CHANNEL), Permissions::BAN)
}

/// What "Mute on the server" does to `user`: it lifts whatever silences them, or mutes them.
pub(crate) fn mute_change(user: &User) -> MuteChange {
    if user.mute || user.suppress {
        MuteChange::Lift { mute: user.mute, suppress: user.suppress }
    } else {
        MuteChange::Mute
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;

    const ME: u32 = 1;
    const BOB: u32 = 2;
    const CAROL: u32 = 3;
    const OTHER_CHANNEL: u32 = 5;

    fn user(session: u32, name: &str, channel_id: u32) -> UserState {
        UserState { session: Some(session), name: Some(name.into()), channel_id: Some(channel_id), ..Default::default() }
    }

    /// "me" and Carol in the root, Bob in another channel; nothing is known about permissions.
    fn roster() -> Roster {
        let mut roster = Roster { my_session: Some(ME), ..Default::default() };
        roster.apply_channel_state(&ChannelState { channel_id: Some(ROOT_CHANNEL), name: Some("Root".into()), ..Default::default() });
        roster.apply_channel_state(&ChannelState {
            channel_id: Some(OTHER_CHANNEL),
            parent: Some(ROOT_CHANNEL),
            name: Some("Other".into()),
            ..Default::default()
        });
        roster.apply_user_state(&user(ME, "me", ROOT_CHANNEL));
        roster.apply_user_state(&user(CAROL, "carol", ROOT_CHANNEL));
        roster.apply_user_state(&user(BOB, "bob", OTHER_CHANNEL));
        roster
    }

    fn roster_with(root: Permissions, other: Permissions) -> Roster {
        let mut roster = roster();
        roster.apply_permissions(ROOT_CHANNEL, root);
        roster.apply_permissions(OTHER_CHANNEL, other);
        roster
    }

    /// What Murmur grants by default.
    fn ordinary() -> Permissions {
        Permissions::TRAVERSE | Permissions::ENTER | Permissions::SPEAK | Permissions::WHISPER | Permissions::TEXT_MESSAGE | Permissions::LISTEN
    }

    fn has(menu: &UserMenu, entry: UserEntry) -> bool {
        menu.groups.iter().flatten().any(|e| *e == entry)
    }

    fn channel_has(roster: &Roster, channel_id: u32, entry: ChannelEntry) -> bool {
        channel_menu(roster, channel_id).iter().flatten().any(|e| *e == entry)
    }

    #[test]
    fn an_ordinary_user_sees_everyday_entries_and_no_moderation() {
        let menu = user_menu(&roster_with(ordinary(), ordinary()), BOB);
        assert_eq!(
            menu.groups,
            vec![
                vec![UserEntry::SendMessage, UserEntry::MuteForMe, UserEntry::IgnoreMessages, UserEntry::Volume, UserEntry::Nickname],
                vec![UserEntry::JoinTheirChannel],
                vec![UserEntry::Information],
            ]
        );
        assert!(menu.moderation.is_empty());
    }

    #[test]
    fn someone_in_my_channel_can_be_neither_joined_nor_moved_here() {
        let menu = user_menu(&roster_with(Permissions::WRITE, Permissions::WRITE), CAROL);
        assert!(!has(&menu, UserEntry::JoinTheirChannel));
        assert!(!has(&menu, UserEntry::MoveToMyChannel));
        assert_eq!(menu.groups.len(), 2, "no empty group, so no stray separator");
    }

    #[test]
    fn a_description_is_offered_only_where_there_is_one() {
        let mut roster = roster();
        assert!(!channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Description));
        roster.apply_channel_state(&ChannelState { channel_id: Some(OTHER_CHANNEL), description_hash: Some(vec![1]), ..Default::default() });
        assert!(channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Description));
    }

    #[test]
    fn links_follow_the_state_and_the_rights() {
        let links = |roster: &Roster, id| {
            let all = [ChannelEntry::Link, ChannelEntry::Unlink, ChannelEntry::UnlinkAll];
            all.into_iter().filter(|entry| channel_has(roster, id, *entry)).collect::<Vec<_>>()
        };
        let link = Permissions::LINK_CHANNEL;
        let connect = |mut roster: Roster| {
            roster.apply_channel_state(&ChannelState { channel_id: Some(OTHER_CHANNEL), links_add: vec![ROOT_CHANNEL], ..Default::default() });
            roster
        };
        assert_eq!(links(&roster_with(link, link), OTHER_CHANNEL), [ChannelEntry::Link]);
        assert!(links(&roster_with(link, link), ROOT_CHANNEL).is_empty(), "one's own channel");
        assert!(links(&roster_with(link, Permissions::NONE), OTHER_CHANNEL).is_empty(), "both ends need the right");
        assert!(links(&roster_with(Permissions::NONE, link), OTHER_CHANNEL).is_empty(), "both ends need the right");

        let both = connect(roster_with(link, link));
        assert_eq!(links(&both, OTHER_CHANNEL), [ChannelEntry::Unlink, ChannelEntry::UnlinkAll]);
        assert_eq!(links(&both, ROOT_CHANNEL), [ChannelEntry::UnlinkAll]);
        let mine_only = connect(roster_with(link, Permissions::NONE));
        assert_eq!(links(&mine_only, OTHER_CHANNEL), [ChannelEntry::Unlink]);
        assert_eq!(link_to_mine(&mine_only, OTHER_CHANNEL), Some((ROOT_CHANNEL, OTHER_CHANNEL)));
        assert!(links(&connect(roster_with(Permissions::NONE, Permissions::NONE)), OTHER_CHANNEL).is_empty());
    }

    #[test]
    fn channels_are_administered_only_with_the_right_to() {
        let administration = |roster: &Roster, id| {
            let all = [ChannelEntry::Add, ChannelEntry::Edit, ChannelEntry::AccessRules, ChannelEntry::Remove];
            all.into_iter().filter(|entry| channel_has(roster, id, *entry)).collect::<Vec<_>>()
        };
        let known = |mut roster: Roster| {
            roster.apply_user_state(&UserState { hash: Some("ab".into()), ..user(ME, "me", ROOT_CHANNEL) });
            roster
        };
        assert!(administration(&known(roster()), OTHER_CHANNEL).is_empty(), "unknown permissions");
        assert!(administration(&known(roster_with(ordinary(), ordinary())), OTHER_CHANNEL).is_empty());

        let owner = known(roster_with(Permissions::WRITE, Permissions::WRITE));
        assert_eq!(administration(&owner, OTHER_CHANNEL), [ChannelEntry::Add, ChannelEntry::Edit, ChannelEntry::AccessRules, ChannelEntry::Remove]);
        let locked_out = known(roster_with(Permissions::WRITE, Permissions::ENTER));
        assert!(channel_has(&locked_out, OTHER_CHANNEL, ChannelEntry::AccessRules));
        assert_eq!(administration(&owner, ROOT_CHANNEL), [ChannelEntry::Add, ChannelEntry::Edit, ChannelEntry::AccessRules], "the root stays");
        assert!(!temporary_only(&owner, OTHER_CHANNEL));

        let mut guest = known(roster_with(Permissions::NONE, Permissions::MAKE_TEMP_CHANNEL));
        assert_eq!(administration(&guest, OTHER_CHANNEL), [ChannelEntry::Add]);
        assert!(temporary_only(&guest, OTHER_CHANNEL));
        guest.apply_channel_state(&ChannelState { channel_id: Some(OTHER_CHANNEL), temporary: Some(true), ..Default::default() });
        assert!(administration(&guest, OTHER_CHANNEL).is_empty(), "nothing goes into a temporary channel");

        let nobody = roster_with(Permissions::MAKE_CHANNEL, Permissions::NONE);
        assert!(administration(&nobody, ROOT_CHANNEL).is_empty(), "without a certificate");
    }

    #[test]
    fn a_locked_channel_cannot_be_joined() {
        let mut roster = roster();
        assert!(channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Join));
        roster.apply_channel_state(&ChannelState { channel_id: Some(OTHER_CHANNEL), can_enter: Some(false), ..Default::default() });
        assert!(!channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Join));
    }

    #[test]
    fn statistics_are_asked_for_only_when_the_server_will_answer() {
        assert!(may_see_statistics(&roster(), ME));
        assert!(!may_see_statistics(&roster(), BOB), "unknown permissions");
        assert!(may_see_statistics(&roster_with(Permissions::NONE, Permissions::ENTER), BOB));
        assert!(!may_see_statistics(&roster_with(Permissions::ENTER, Permissions::TRAVERSE), BOB));
        assert!(may_see_statistics(&roster_with(Permissions::BAN, Permissions::NONE), BOB));
        assert!(!may_see_statistics(&roster(), 99), "a user who left");
    }

    #[test]
    fn unknown_permissions_show_everyday_entries_only() {
        let menu = user_menu(&roster(), BOB);
        assert!(has(&menu, UserEntry::SendMessage));
        assert!(has(&menu, UserEntry::JoinTheirChannel));
        assert!(!has(&menu, UserEntry::MoveToMyChannel));
        assert!(menu.moderation.is_empty());
    }

    #[test]
    fn each_entry_follows_its_own_permission() {
        let denied = roster_with(Permissions::NONE, Permissions::NONE);
        let menu = user_menu(&denied, BOB);
        assert!(!has(&menu, UserEntry::SendMessage));
        assert!(!has(&menu, UserEntry::JoinTheirChannel));
        assert!(has(&menu, UserEntry::MuteForMe), "local entries need no permission");

        let menu = user_menu(&roster_with(Permissions::NONE, Permissions::MOVE), BOB);
        assert!(has(&menu, UserEntry::MoveToMyChannel));
        assert!(menu.moderation.is_empty());

        let menu = user_menu(&roster_with(Permissions::NONE, Permissions::MUTE_DEAFEN), BOB);
        assert_eq!(menu.moderation, vec![ModerationEntry::ServerMute, ModerationEntry::ServerDeafen, ModerationEntry::PrioritySpeaker]);

        let menu = user_menu(&roster_with(Permissions::KICK, Permissions::NONE), BOB);
        assert_eq!(menu.moderation, vec![ModerationEntry::Kick]);

        let menu = user_menu(&roster_with(Permissions::BAN, Permissions::NONE), BOB);
        assert_eq!(menu.moderation, vec![ModerationEntry::Kick, ModerationEntry::Ban], "the server lets whoever bans kick");
    }

    #[test]
    fn registering_and_removing_content_need_something_to_act_on() {
        let menu = |bob: UserState, root| {
            let mut roster = roster_with(root, Permissions::NONE);
            roster.apply_user_state(&UserState { session: Some(BOB), ..bob });
            user_menu(&roster, BOB).moderation
        };
        let known = UserState { hash: Some("ab".into()), ..Default::default() };
        assert_eq!(menu(known.clone(), Permissions::REGISTER), [ModerationEntry::Register]);
        assert!(menu(UserState::default(), Permissions::REGISTER).is_empty(), "no certificate");
        assert!(menu(UserState { user_id: Some(5), ..known.clone() }, Permissions::REGISTER).is_empty(), "registered already");
        assert!(menu(known, Permissions::SELF_REGISTER).is_empty());

        let comment = UserState { comment: Some("hi".into()), ..Default::default() };
        assert_eq!(menu(comment.clone(), Permissions::RESET_USER_CONTENT), [ModerationEntry::RemoveComment]);
        assert!(menu(comment, Permissions::MOVE).is_empty());
        let avatar = UserState { texture_hash: Some(vec![1; 20]), ..Default::default() };
        assert_eq!(menu(avatar, Permissions::RESET_USER_CONTENT), [ModerationEntry::RemoveAvatar]);
    }

    #[test]
    fn kicking_depends_on_the_root_and_muting_on_their_channel() {
        let menu = user_menu(&roster_with(Permissions::MUTE_DEAFEN, Permissions::KICK), BOB);
        assert!(menu.moderation.is_empty());
    }

    #[test]
    fn write_gives_every_entry() {
        let menu = user_menu(&roster_with(Permissions::WRITE, Permissions::WRITE), BOB);
        assert!(has(&menu, UserEntry::SendMessage));
        assert!(has(&menu, UserEntry::MoveToMyChannel));
        assert_eq!(menu.moderation.len(), 5);
    }

    #[test]
    fn the_superuser_has_every_entry_without_an_answer_from_the_server() {
        let mut roster = roster();
        roster.apply_user_state(&UserState { session: Some(ME), user_id: Some(0), ..Default::default() });
        assert_eq!(user_menu(&roster, BOB).moderation.len(), 5);
    }

    #[test]
    fn nobody_moderates_or_moves_the_superuser() {
        let mut roster = roster_with(Permissions::WRITE, Permissions::WRITE);
        roster.apply_user_state(&UserState { session: Some(BOB), user_id: Some(0), ..Default::default() });
        let menu = user_menu(&roster, BOB);
        assert!(menu.moderation.is_empty());
        assert!(!has(&menu, UserEntry::MoveToMyChannel));
        assert!(has(&menu, UserEntry::JoinTheirChannel));
    }

    #[test]
    fn my_own_menu_has_my_switches_and_lifts_what_the_server_did() {
        let switches = vec![UserEntry::MuteMyself, UserEntry::DeafenMyself];
        let profile = vec![UserEntry::Comment, UserEntry::ChooseAvatar];
        let information = vec![UserEntry::Information];
        assert_eq!(user_menu(&roster_with(ordinary(), ordinary()), ME).groups, vec![switches.clone(), profile.clone(), information.clone()]);

        let mut roster = roster_with(Permissions::WRITE, Permissions::NONE);
        let priority = UserEntry::Moderate(ModerationEntry::PrioritySpeaker);
        assert_eq!(user_menu(&roster, ME).groups, vec![switches.clone(), profile.clone(), vec![priority], information.clone()]);

        roster.apply_user_state(&UserState { session: Some(ME), suppress: Some(true), deaf: Some(true), ..Default::default() });
        let (mute, deafen) = (UserEntry::Moderate(ModerationEntry::ServerMute), UserEntry::Moderate(ModerationEntry::ServerDeafen));
        assert_eq!(user_menu(&roster, ME).groups, vec![switches, profile, vec![mute, deafen, priority], information]);
    }

    #[test]
    fn registering_is_offered_only_when_it_can_work() {
        let certificate = UserState { session: Some(ME), hash: Some("aa".into()), ..Default::default() };
        let allowed = Permissions::SELF_REGISTER;
        let mut roster = roster_with(allowed, Permissions::NONE);
        assert!(!has(&user_menu(&roster, ME), UserEntry::Register), "no certificate");
        roster.apply_user_state(&certificate);
        assert!(has(&user_menu(&roster, ME), UserEntry::Register));
        roster.apply_user_state(&UserState { session: Some(ME), user_id: Some(4), ..Default::default() });
        assert!(!has(&user_menu(&roster, ME), UserEntry::Register), "registered already");

        for mut roster in [self::roster(), roster_with(ordinary(), allowed)] {
            roster.apply_user_state(&certificate);
            assert!(!has(&user_menu(&roster, ME), UserEntry::Register), "unknown or refused in the root");
        }
    }

    #[test]
    fn an_avatar_is_removed_only_if_there_is_one_and_the_superuser_has_none() {
        let mut roster = roster();
        assert!(!has(&user_menu(&roster, ME), UserEntry::RemoveAvatar));
        roster.apply_user_state(&UserState { session: Some(ME), texture_hash: Some(vec![1]), ..Default::default() });
        assert!(has(&user_menu(&roster, ME), UserEntry::RemoveAvatar));
        roster.apply_user_state(&UserState { session: Some(ME), user_id: Some(0), ..Default::default() });
        let menu = user_menu(&roster, ME);
        assert!(!has(&menu, UserEntry::ChooseAvatar) && !has(&menu, UserEntry::RemoveAvatar));
    }

    #[test]
    fn only_someone_with_a_certificate_can_be_a_friend() {
        let mut roster = roster();
        assert!(!has(&user_menu(&roster, BOB), UserEntry::Friend));
        roster.apply_user_state(&UserState { session: Some(BOB), hash: Some("bb".into()), ..Default::default() });
        assert!(has(&user_menu(&roster, BOB), UserEntry::Friend));
        roster.apply_user_state(&UserState { session: Some(ME), hash: Some("aa".into()), ..Default::default() });
        assert!(!has(&user_menu(&roster, ME), UserEntry::Friend));
    }

    #[test]
    fn a_channel_offers_what_its_permissions_allow() {
        let roster = roster_with(ordinary(), ordinary());
        assert_eq!(
            channel_menu(&roster, OTHER_CHANNEL),
            vec![
                vec![ChannelEntry::Join, ChannelEntry::Listen, ChannelEntry::SendMessage, ChannelEntry::ShoutKey, ChannelEntry::CopyLink],
                vec![ChannelEntry::Pin, ChannelEntry::Hide],
            ]
        );
        let closed = roster_with(ordinary(), Permissions::NONE);
        assert_eq!(channel_menu(&closed, OTHER_CHANNEL)[0], vec![ChannelEntry::CopyLink]);
        let unknown = self::roster();
        assert!(channel_has(&unknown, OTHER_CHANNEL, ChannelEntry::Join), "everyday entries wait for no answer");
    }

    #[test]
    fn the_root_can_be_neither_pinned_nor_hidden_and_my_channel_not_joined() {
        let roster = roster_with(ordinary(), ordinary());
        assert_eq!(
            channel_menu(&roster, ROOT_CHANNEL),
            vec![vec![ChannelEntry::Listen, ChannelEntry::SendMessage, ChannelEntry::ShoutKey, ChannelEntry::CopyLink]]
        );
    }

    #[test]
    fn a_listened_channel_has_a_volume_only_where_the_server_keeps_it() {
        let mut roster = roster();
        assert_eq!(listener_menu(&roster, OTHER_CHANNEL), []);
        roster.apply_user_state(&UserState { session: Some(ME), listening_channel_add: vec![OTHER_CHANNEL], ..Default::default() });
        assert_eq!(listener_menu(&roster, OTHER_CHANNEL), [ListenerEntry::StopListening]);
        roster.voice_transport = Some(crate::net::VoiceTransportState::Forced);
        assert_eq!(listener_menu(&roster, OTHER_CHANNEL), [ListenerEntry::Volume, ListenerEntry::StopListening]);
    }

    #[test]
    fn a_listener_can_always_stop_listening() {
        let mut roster = roster_with(ordinary(), Permissions::NONE);
        assert!(!channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Listen));
        roster.apply_user_state(&UserState { session: Some(ME), listening_channel_add: vec![OTHER_CHANNEL], ..Default::default() });
        assert!(channel_has(&roster, OTHER_CHANNEL, ChannelEntry::Listen));
    }

    #[test]
    fn targets_that_are_gone_have_no_menu() {
        assert_eq!(user_menu(&roster(), 99), UserMenu::default());
        assert!(channel_menu(&roster(), 99).is_empty());
    }

    /// B1: the entry used to send "mute" every time, so nobody could be unmuted.
    #[test]
    fn muting_a_silenced_user_lifts_exactly_what_silences_them() {
        let mut roster = roster();
        assert_eq!(mute_change(&roster.users[&BOB]), MuteChange::Mute);
        roster.apply_user_state(&UserState { session: Some(BOB), mute: Some(true), ..Default::default() });
        assert_eq!(mute_change(&roster.users[&BOB]), MuteChange::Lift { mute: true, suppress: false });
        roster.apply_user_state(&UserState { session: Some(BOB), mute: Some(false), suppress: Some(true), ..Default::default() });
        assert_eq!(mute_change(&roster.users[&BOB]), MuteChange::Lift { mute: false, suppress: true });
    }
}
