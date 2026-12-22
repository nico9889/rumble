//! Finding channels and users by a part of their name.

use std::collections::BTreeSet;

use super::roster::{Roster, RowKind, User};

/// What a search found, for the tree to show nothing else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matches {
    /// The channels and users whose name contains the text.
    pub rows: BTreeSet<RowKind>,
    /// The channels that match, hold a user who does, or are above one of these.
    pub channels: BTreeSet<u32>,
}

/// The channels and users whose name contains `text`, whatever the case. Users are found by their `nickname` too. `None` if
/// there is nothing to look for.
pub fn find(roster: &Roster, text: &str, nickname: impl Fn(&User) -> Option<String>) -> Option<Matches> {
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    let contains = |name: &str| name.to_lowercase().contains(&text);
    let channels: Vec<u32> = roster.channels.values().filter(|channel| contains(&channel.name)).map(|channel| channel.id).collect();
    let users: Vec<&User> = roster.users.values().filter(|user| contains(&user.name) || nickname(user).is_some_and(|name| contains(&name))).collect();
    let above = roster.with_channels_above(channels.iter().copied().chain(users.iter().map(|user| user.channel_id)));
    let rows = channels.into_iter().map(RowKind::Channel).chain(users.iter().map(|user| RowKind::User(user.session))).collect();
    Some(Matches { rows, channels: above })
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;
    use crate::state::{Row, RowFilters};

    /// Root, "Games" with "Chess" in it and "Music", which nobody is in. Anna is in "Chess".
    fn roster() -> Roster {
        let mut roster = Roster::default();
        for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Games"), (2, Some(1), "Chess"), (3, Some(0), "Music")] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
        }
        for (session, name, channel_id) in [(1, "me", 0), (2, "Anna", 2)] {
            roster.apply_user_state(&UserState { session: Some(session), name: Some(name.into()), channel_id: Some(channel_id), ..Default::default() });
        }
        roster.my_session = Some(1);
        roster
    }

    fn shown(roster: &Roster, text: &str) -> Vec<(usize, RowKind)> {
        let matches = find(roster, text, |user| (user.session == 2).then(|| "Queen".to_string())).expect("there is a text");
        let collapsed = BTreeSet::from([1]);
        let rows = roster.visible_rows(RowFilters { collapsed: &collapsed, matches: Some(&matches), ..Default::default() });
        rows.into_iter().map(|Row { depth, kind }| (depth, kind)).collect()
    }

    #[test]
    fn a_match_is_shown_with_the_channels_above_it_even_in_a_collapsed_one() {
        let roster = roster();
        let anna = vec![(0, RowKind::Channel(0)), (1, RowKind::Channel(1)), (2, RowKind::Channel(2)), (3, RowKind::User(2))];
        assert_eq!(shown(&roster, "ANN"), anna);
        assert_eq!(shown(&roster, " queen "), anna, "by the nickname");
        assert_eq!(shown(&roster, "music"), [(0, RowKind::Channel(0)), (1, RowKind::Channel(3))]);
        assert_eq!(shown(&roster, "chess"), anna[..3], "without the users of the channel");
        assert!(shown(&roster, "nobody").is_empty());
        assert_eq!(find(&roster, "  ", |_| None), None);
    }

    #[test]
    fn a_very_deep_tree_is_searched_without_overflowing_the_stack() {
        let mut roster = Roster::default();
        for id in 0..50_000_u32 {
            let name = if id == 49_999 { "bottom" } else { "x" };
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: id.checked_sub(1), name: Some(name.into()), ..Default::default() });
        }
        assert_eq!(find(&roster, "bottom", |_| None).expect("there is a text").channels.len(), 50_000);
    }
}
