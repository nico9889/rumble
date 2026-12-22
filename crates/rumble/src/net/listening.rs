//! The channels a user listens to without being there, and how loud each plays, in the messages of the server.

use std::collections::BTreeMap;

use mumble_client::mumble_proto::tcp::user_state::VolumeAdjustment;
use mumble_client::mumble_proto::tcp::UserState;

use crate::audio::levels::valid_volume;

/// The smallest volume of a listened channel. The server reads 0 as "unchanged", so silence is to stop listening.
pub const MIN_LISTENING_VOLUME: f32 = 0.05;

/// Applies the changes of `state` to the listened channels of its user, with the volume of each.
pub fn apply_listening(listening: &mut BTreeMap<u32, f32>, state: &UserState) {
    for channel_id in &state.listening_channel_add {
        listening.entry(*channel_id).or_insert(1.0);
    }
    for adjustment in &state.listening_volume_adjustment {
        let channel = adjustment.listening_channel.and_then(|id| listening.get_mut(&id));
        if let (Some(volume), Some(new)) = (channel, adjustment.volume_adjustment) {
            *volume = if new > 0.0 { valid_volume(new) } else { 1.0 };
        }
    }
    for channel_id in &state.listening_channel_remove {
        listening.remove(channel_id);
    }
}

pub(super) fn listening_volume(channel_id: u32, volume: f32) -> VolumeAdjustment {
    let volume = valid_volume(volume).max(MIN_LISTENING_VOLUME);
    VolumeAdjustment { listening_channel: Some(channel_id), volume_adjustment: Some(volume) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(channel_id: u32, volume: f32) -> VolumeAdjustment {
        VolumeAdjustment { listening_channel: Some(channel_id), volume_adjustment: Some(volume) }
    }

    #[test]
    fn listened_channels_follow_the_server() {
        let mut listening = BTreeMap::new();
        let state = UserState {
            listening_channel_add: vec![3, 4, 5],
            // Channel 9 is not listened to; the others cannot be taken as they are.
            listening_volume_adjustment: vec![volume(3, 0.5), volume(4, 100.0), volume(5, 0.0), volume(9, 0.5)],
            ..Default::default()
        };
        apply_listening(&mut listening, &state);
        assert_eq!(listening, BTreeMap::from([(3, 0.5), (4, 2.0), (5, 1.0)]));

        apply_listening(&mut listening, &UserState { listening_channel_add: vec![3], listening_channel_remove: vec![4], ..Default::default() });
        assert_eq!(listening, BTreeMap::from([(3, 0.5), (5, 1.0)]), "said again, a channel keeps its volume");
    }

    #[test]
    fn silence_is_never_sent() {
        assert_eq!(listening_volume(3, 0.0), volume(3, MIN_LISTENING_VOLUME));
    }
}
