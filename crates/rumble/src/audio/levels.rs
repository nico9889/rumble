//! How loud each voice plays: what the local user set, who has priority, and the volume of everything (STEP 9.22).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// What the others are lowered to while a priority speaker talks: 18 dB less, as in the official client.
const LOWERED: f32 = 0.125_892_54;

/// The most a volume can amplify, for one user and for everything.
pub const MAX_VOLUME: f32 = 2.0;

/// The volume of everything rumble plays, from 0 to [`MAX_VOLUME`]. Clones share the value: the settings write it while
/// the network thread and the sound cues read it.
#[derive(Debug, Clone)]
pub struct OutputVolume(Arc<AtomicU32>);

impl Default for OutputVolume {
    fn default() -> Self {
        Self(Arc::new(AtomicU32::new(1.0_f32.to_bits())))
    }
}

impl OutputVolume {
    pub fn set(&self, volume: f32) {
        self.0.store(valid_volume(volume).to_bits(), Ordering::Relaxed);
    }

    pub fn value(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// `volume` within the limits. One that is not a number, from a settings file edited by hand, changes nothing.
pub fn valid_volume(volume: f32) -> f32 {
    if volume.is_nan() { 1.0 } else { volume.clamp(0.0, MAX_VOLUME) }
}

/// Why the local user hears a voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeardAs {
    /// Said in the local user's channel or a linked one.
    #[default]
    Speech,
    /// Sent to a channel from outside.
    Shout,
    /// Sent to the local user.
    Whisper,
    /// Said in a channel the local user listens to without being there.
    Listened,
}

impl HeardAs {
    /// From the context of a voice packet, as librumble hands it over.
    pub fn from_context(context: u32) -> Self {
        match context {
            1 => Self::Shout,
            2 => Self::Whisper,
            3 => Self::Listened,
            _ => Self::Speech,
        }
    }
}

/// What a voice packet says about how to play it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PacketLevel {
    pub heard_as: HeardAs,
    /// What the server asks to multiply the voice by: the volume the local user gave a channel they listen to.
    pub volume: f32,
}

impl Default for PacketLevel {
    fn default() -> Self {
        Self { heard_as: HeardAs::default(), volume: 1.0 }
    }
}

/// Which voices play lower now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lowered {
    /// Those of users without priority.
    others: bool,
    /// Those of listened channels.
    listened: bool,
}

/// The volume of each user's voice, by session. Belongs to one connection, because sessions do.
#[derive(Debug, Default)]
pub struct VoiceLevels {
    muted: HashSet<u32>,
    /// Only the volumes that change something.
    volumes: HashMap<u32, f32>,
    priority: HashSet<u32>,
    /// The local user is talking as a priority speaker and wants the others lower meanwhile.
    lowered_by_me: bool,
    /// Listened channels play lower while somebody else is heard.
    lower_listened: bool,
    friends: HashSet<u32>,
    /// Whispers from anybody else are not played.
    whispers_only_from_friends: bool,
}

impl VoiceLevels {
    pub fn set_mute(&mut self, session: u32, muted: bool) {
        if muted {
            self.muted.insert(session);
        } else {
            self.muted.remove(&session);
        }
    }

    pub fn set_volume(&mut self, session: u32, volume: f32) {
        let volume = valid_volume(volume);
        if (volume - 1.0).abs() < f32::EPSILON {
            self.volumes.remove(&session);
        } else {
            self.volumes.insert(session, volume);
        }
    }

    pub fn set_priority(&mut self, session: u32, priority: bool) {
        if priority {
            self.priority.insert(session);
        } else {
            self.priority.remove(&session);
        }
    }

    pub fn has_priority(&self, session: u32) -> bool {
        self.priority.contains(&session)
    }

    pub fn set_lowered_by_me(&mut self, lowered: bool) {
        self.lowered_by_me = lowered;
    }

    pub fn set_lower_listened(&mut self, lower: bool) {
        self.lower_listened = lower;
    }

    pub fn set_friend(&mut self, session: u32, friend: bool) {
        if friend {
            self.friends.insert(session);
        } else {
            self.friends.remove(&session);
        }
    }

    pub fn set_whispers_only_from_friends(&mut self, only: bool) {
        self.whispers_only_from_friends = only;
    }

    /// Drops everything about a user who left: the server gives the session to somebody else (upstream PR #7402).
    pub fn forget_session(&mut self, session: u32) {
        self.muted.remove(&session);
        self.volumes.remove(&session);
        self.priority.remove(&session);
        self.friends.remove(&session);
    }

    /// Whether the local user does not want to hear `session` in this way.
    pub fn is_silent(&self, session: u32, heard_as: HeardAs) -> bool {
        let unwanted_whisper = heard_as == HeardAs::Whisper && self.whispers_only_from_friends && !self.friends.contains(&session);
        unwanted_whisper || self.muted.contains(&session)
    }

    /// Which voices play lower while `talking` play.
    pub fn lowered(&self, talking: impl Iterator<Item = (u32, HeardAs)>) -> Lowered {
        let mut lowered = Lowered { others: self.lowered_by_me, listened: false };
        for (session, heard_as) in talking.filter(|(session, heard_as)| !self.is_silent(*session, *heard_as)) {
            lowered.others |= self.has_priority(session);
            lowered.listened |= self.lower_listened && heard_as != HeardAs::Listened;
        }
        lowered
    }

    /// How much to multiply the voice of `session` by. `lowered` comes from [`Self::lowered`].
    pub fn gain(&self, session: u32, packet: PacketLevel, lowered: Lowered) -> f32 {
        if self.is_silent(session, packet.heard_as) {
            return 0.0;
        }
        let volume = self.volumes.get(&session).copied().unwrap_or(1.0) * valid_volume(packet.volume);
        // A whisper is meant for few, so it stays clear, as in the official client.
        let for_priority = lowered.others && !self.has_priority(session) && packet.heard_as != HeardAs::Whisper;
        let for_channel = lowered.listened && packet.heard_as == HeardAs::Listened;
        // Once, also when both apply: twice would be silence.
        if for_priority || for_channel { volume * LOWERED } else { volume }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEECH: PacketLevel = PacketLevel { heard_as: HeardAs::Speech, volume: 1.0 };
    const WHISPER: PacketLevel = PacketLevel { heard_as: HeardAs::Whisper, volume: 1.0 };
    const LISTENED: PacketLevel = PacketLevel { heard_as: HeardAs::Listened, volume: 0.5 };

    fn talking(levels: &VoiceLevels, sessions: &[(u32, PacketLevel)]) -> Lowered {
        levels.lowered(sessions.iter().map(|(session, packet)| (*session, packet.heard_as)))
    }

    #[test]
    fn a_priority_speaker_lowers_everybody_else_but_a_whisper() {
        let mut levels = VoiceLevels::default();
        levels.set_priority(1, true);
        levels.set_volume(2, 0.5);
        assert_eq!(talking(&levels, &[(2, SPEECH), (3, SPEECH)]), Lowered::default(), "the priority speaker is silent");

        let lowered = talking(&levels, &[(1, SPEECH), (2, SPEECH)]);
        assert_eq!(levels.gain(1, SPEECH, lowered), 1.0);
        assert_eq!(levels.gain(2, SPEECH, lowered), 0.5 * LOWERED);
        assert_eq!(levels.gain(2, WHISPER, lowered), 0.5);
        assert!((20.0 * levels.gain(3, SPEECH, lowered).log10() + 18.0).abs() < 1e-4);
    }

    #[test]
    fn only_whispers_of_others_than_friends_can_be_unwanted() {
        let mut levels = VoiceLevels::default();
        levels.set_friend(1, true);
        assert_eq!(levels.gain(2, WHISPER, Lowered::default()), 1.0, "everybody may, by default");
        levels.set_whispers_only_from_friends(true);
        assert_eq!(levels.gain(1, WHISPER, Lowered::default()), 1.0);
        assert_eq!(levels.gain(2, WHISPER, Lowered::default()), 0.0);
        assert_eq!(levels.gain(2, SPEECH, Lowered::default()), 1.0);
        assert_eq!(levels.gain(2, PacketLevel { heard_as: HeardAs::Shout, volume: 1.0 }, Lowered::default()), 1.0);
        levels.forget_session(1);
        assert_eq!(levels.gain(1, WHISPER, Lowered::default()), 0.0, "the session belongs to somebody else now");
    }

    #[test]
    fn a_priority_speaker_muted_for_me_lowers_nobody() {
        let mut levels = VoiceLevels::default();
        levels.set_priority(1, true);
        levels.set_mute(1, true);
        assert_eq!(talking(&levels, &[(1, SPEECH), (2, SPEECH)]), Lowered::default());
    }

    #[test]
    fn talking_with_priority_lowers_the_others_without_a_voice_playing() {
        let mut levels = VoiceLevels::default();
        levels.set_lowered_by_me(true);
        assert_eq!(levels.gain(2, SPEECH, talking(&levels, &[])), LOWERED);
    }

    #[test]
    fn listened_channels_are_lower_only_while_somebody_else_is_heard_and_if_wanted() {
        let mut levels = VoiceLevels::default();
        let both = [(1, SPEECH), (2, LISTENED)];
        assert_eq!(levels.gain(2, LISTENED, talking(&levels, &both)), 0.5, "the volume of the channel applies");

        levels.set_lower_listened(true);
        assert_eq!(levels.gain(2, LISTENED, talking(&levels, &[(2, LISTENED), (3, LISTENED)])), 0.5);
        let lowered = talking(&levels, &both);
        assert_eq!(levels.gain(2, LISTENED, lowered), 0.5 * LOWERED);
        assert_eq!(levels.gain(1, SPEECH, lowered), 1.0);

        levels.set_priority(1, true);
        assert_eq!(levels.gain(2, LISTENED, talking(&levels, &both)), 0.5 * LOWERED, "lowered once, not twice");
        levels.set_mute(1, true);
        assert_eq!(levels.gain(2, LISTENED, talking(&levels, &both)), 0.5);
    }

    #[test]
    fn a_server_cannot_ask_for_more_than_the_most_a_volume_can_be() {
        let packet = PacketLevel { volume: 1000.0, ..SPEECH };
        assert_eq!(VoiceLevels::default().gain(1, packet, Lowered::default()), MAX_VOLUME);
    }

    #[test]
    fn a_departed_session_leaves_nothing_to_the_next_user() {
        let mut levels = VoiceLevels::default();
        for session in [7, 8] {
            levels.set_mute(session, true);
            levels.set_volume(session, 0.25);
            levels.set_priority(session, true);
        }
        levels.forget_session(7);
        assert_eq!((levels.gain(7, SPEECH, Lowered::default()), levels.has_priority(7)), (1.0, false));
        assert!(levels.is_silent(8, HeardAs::Speech) && levels.has_priority(8), "other sessions are untouched");
    }

    #[test]
    fn only_volumes_that_change_something_are_kept() {
        let mut levels = VoiceLevels::default();
        levels.set_volume(7, 0.5);
        levels.set_volume(7, 1.0);
        assert!(levels.volumes.is_empty());
    }

    #[test]
    fn the_output_volume_is_shared_and_limited() {
        let volume = OutputVolume::default();
        let reader = volume.clone();
        assert_eq!(reader.value(), 1.0);
        for (set, value) in [(0.3, 0.3), (-1.0, 0.0), (9.0, MAX_VOLUME), (f32::NAN, 1.0), (f32::INFINITY, MAX_VOLUME)] {
            volume.set(set);
            assert_eq!(reader.value(), value);
        }
    }
}
