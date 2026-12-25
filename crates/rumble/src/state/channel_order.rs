//! Moving a channel in the tree (`planning/WP-R23-dragging-in-the-tree.md`).
//!
//! The order of the channels in one parent is their position, then their name. To put a channel between two others may
//! therefore need other positions for some of these too: as few as possible, because every one is a message of its own, and
//! the server drops those of a client that sends many.

use std::cmp::Ordering;

use crate::net::ChannelEdit;
use crate::state::roster::{channel_name_key, Channel, Roster};

/// Where in the tree a channel goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Into this channel, where its position and name put it.
    Into(u32),
    /// Beside this channel, in the same parent.
    Above(u32),
    Below(u32),
}

impl Roster {
    /// The parent that a channel has at `place`.
    pub fn parent_at(&self, place: Place) -> Option<u32> {
        match place {
            Place::Into(parent) => Some(parent),
            Place::Above(sibling) | Place::Below(sibling) => self.channels.get(&sibling)?.parent,
        }
    }

    /// The changes that bring the channel `moved` to `place`, its own first. `None` if it is there already, or cannot be.
    pub fn plan_move(&self, moved: u32, place: Place) -> Option<Vec<(u32, ChannelEdit)>> {
        let channel = self.channels.get(&moved)?;
        let parent = self.parent_at(place)?;
        let goes_elsewhere = channel.parent != Some(parent);
        if channel.parent.is_none() || self.channels.get(&parent)?.temporary || self.with_channels_above([parent]).contains(&moved) {
            return None;
        }
        let positions = match place {
            Place::Into(_) => Vec::new(),
            Place::Above(sibling) | Place::Below(sibling) if sibling == moved => return None,
            Place::Above(sibling) | Place::Below(sibling) => {
                let mut others: Vec<&Channel> = self.channels.values().filter(|other| other.parent == Some(parent) && other.id != moved).collect();
                others.sort_by_cached_key(|other| (other.position, channel_name_key(other)));
                let at = others.iter().position(|other| other.id == sibling)? + usize::from(matches!(place, Place::Below(_)));
                let (above, below) = others.split_at(at);
                positions_between(channel, above, below)?
            }
        };
        let mut edits: Vec<_> = positions.into_iter().map(|(id, position)| (id, ChannelEdit { position: Some(position), ..Default::default() })).collect();
        if goes_elsewhere {
            match edits.iter_mut().find(|(id, _)| *id == moved) {
                Some((_, edit)) => edit.parent = Some(parent),
                None => edits.insert(0, (moved, ChannelEdit { parent: Some(parent), ..Default::default() })),
            }
        }
        (!edits.is_empty()).then_some(edits)
    }
}

/// The new positions that put `moved` after all of `above` and before all of `below`. `None` if the numbers do not suffice.
fn positions_between(moved: &Channel, above: &[&Channel], below: &[&Channel]) -> Option<Vec<(u32, i32)>> {
    let fits = above.last().is_none_or(|last| compare(last, last.position, moved, moved.position).is_lt())
        && below.first().is_none_or(|first| compare(moved, moved.position, first, first.position).is_lt());
    if fits {
        return Some(Vec::new());
    }
    let downwards = above.last().and_then(|last| push(last, moved, below.iter().copied(), Ordering::Less));
    let upwards = below.first().and_then(|first| push(first, moved, above.iter().rev().copied(), Ordering::Greater));
    [downwards, upwards].into_iter().flatten().min_by_key(Vec::len)
}

/// Puts `moved` right beside `start`, and pushes those `next` to it away as far as needed. `side` is how `start` compares
/// with `moved` then.
fn push<'a>(start: &Channel, moved: &'a Channel, next: impl Iterator<Item = &'a Channel>, side: Ordering) -> Option<Vec<(u32, i32)>> {
    let (mut last, mut last_position) = (start, start.position);
    let mut changed = Vec::new();
    for channel in std::iter::once(moved).chain(next) {
        // Whoever is on the right side already, and all after it, can stay. Only `moved` always gets a place.
        if channel.id != moved.id && compare(last, last_position, channel, channel.position) == side {
            break;
        }
        let position = if compare(last, last_position, channel, last_position) == side {
            last_position
        } else if side.is_lt() {
            last_position.checked_add(1)?
        } else {
            last_position.checked_sub(1)?
        };
        changed.push((channel.id, position));
        (last, last_position) = (channel, position);
    }
    Some(changed)
}

fn compare(a: &Channel, a_position: i32, b: &Channel, b_position: i32) -> Ordering {
    a_position.cmp(&b_position).then_with(|| channel_name_key(a).cmp(&channel_name_key(b)))
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::ChannelState;

    use super::*;
    use crate::state::RowKind;

    /// Channels by number, parent, name and position.
    fn tree(channels: &[(u32, u32, &str, i32)]) -> Roster {
        let mut roster = Roster::default();
        roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
        for &(id, parent, name, position) in channels {
            roster.apply_channel_state(&ChannelState {
                channel_id: Some(id),
                parent: Some(parent),
                name: Some(name.into()),
                position: Some(position),
                ..Default::default()
            });
        }
        roster
    }

    fn order(roster: &Roster) -> Vec<u32> {
        let rows = roster.visible_rows(Default::default()).into_iter();
        rows.filter_map(|row| if let RowKind::Channel(id) = row.kind { Some(id) } else { None }).collect()
    }

    /// The order after the move, and how many channels were changed.
    fn moved(mut roster: Roster, channel: u32, place: Place) -> (Vec<u32>, usize) {
        let edits = roster.plan_move(channel, place).expect("something to do");
        for (id, edit) in &edits {
            roster.apply_channel_state(&ChannelState { channel_id: Some(*id), parent: edit.parent, position: edit.position, ..Default::default() });
        }
        (order(&roster), edits.len())
    }

    #[test]
    fn channels_sorted_by_name_are_moved_with_few_changes() {
        let names = [(1, 0, "a", 0), (2, 0, "b", 0), (3, 0, "c", 0), (4, 0, "d", 0), (5, 0, "e", 0)];
        assert_eq!(moved(tree(&names), 5, Place::Above(1)), (vec![0, 5, 1, 2, 3, 4], 1));
        assert_eq!(moved(tree(&names), 1, Place::Below(5)), (vec![0, 2, 3, 4, 5, 1], 1));
        assert_eq!(moved(tree(&names), 5, Place::Above(2)), (vec![0, 1, 5, 2, 3, 4], 2), "only the shorter side makes room");
        assert_eq!(moved(tree(&names), 1, Place::Below(4)), (vec![0, 2, 3, 4, 1, 5], 2));
    }

    #[test]
    fn every_move_among_channels_ends_where_it_should() {
        let trees = [
            tree(&[(1, 0, "a", 0), (2, 0, "b", 0), (3, 0, "c", 1), (4, 0, "B", 1), (5, 0, "a", 5), (6, 0, "z", -3)]),
            tree(&[(1, 0, "a", i32::MAX - 5), (2, 0, "b", i32::MAX - 5), (3, 0, "c", i32::MAX - 5), (4, 0, "d", i32::MIN + 5)]),
        ];
        for roster in trees {
            let before: Vec<u32> = order(&roster).into_iter().skip(1).collect();
            for &channel in &before {
                for &sibling in before.iter().filter(|sibling| **sibling != channel) {
                    for place in [Place::Above(sibling), Place::Below(sibling)] {
                        let mut wanted: Vec<u32> = before.iter().copied().filter(|other| *other != channel).collect();
                        let at = wanted.iter().position(|other| *other == sibling).unwrap() + usize::from(place == Place::Below(sibling));
                        wanted.insert(at, channel);
                        if wanted == before {
                            assert_eq!(roster.plan_move(channel, place), None, "{channel} is there already: {place:?}");
                        } else {
                            wanted.insert(0, 0);
                            assert_eq!(moved(roster.clone(), channel, place).0, wanted, "{channel} {place:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_channel_changes_its_parent_and_its_position_at_once() {
        let roster = tree(&[(1, 0, "a", 0), (2, 0, "b", 0), (3, 1, "c", 0), (4, 1, "d", 0)]);
        let edit = |parent, position| ChannelEdit { parent, position, ..Default::default() };
        assert_eq!(roster.plan_move(2, Place::Into(1)), Some(vec![(2, edit(Some(1), None))]));
        assert_eq!(roster.plan_move(2, Place::Above(3)), Some(vec![(2, edit(Some(1), None))]), "its name puts it there");
        assert_eq!(roster.plan_move(2, Place::Below(4)), Some(vec![(2, edit(Some(1), Some(1)))]));
    }

    #[test]
    fn impossible_places_are_refused() {
        let mut roster = tree(&[(1, 0, "a", 0), (2, 1, "b", 0), (3, 2, "c", 0), (4, 0, "d", 0)]);
        roster.apply_channel_state(&ChannelState { channel_id: Some(4), temporary: Some(true), ..Default::default() });
        for (channel, place) in [
            (0, Place::Into(1)),
            (1, Place::Into(1)),
            (1, Place::Into(3)),
            (1, Place::Above(3)),
            (1, Place::Above(1)),
            (1, Place::Above(0)),
            (1, Place::Into(4)),
            (1, Place::Into(0)),
            (1, Place::Into(9)),
            (9, Place::Into(1)),
        ] {
            assert_eq!(roster.plan_move(channel, place), None, "{channel} {place:?}");
        }
    }
}
