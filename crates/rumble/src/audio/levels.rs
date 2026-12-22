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

/// The volume of each user's voice, by session. Belongs to one connection, because sessions do.
#[derive(Debug, Default)]
pub struct VoiceLevels {
    muted: HashSet<u32>,
    /// Only the volumes that change something.
    volumes: HashMap<u32, f32>,
    priority: HashSet<u32>,
    /// The local user is talking as a priority speaker and wants the others lower meanwhile.
    lowered_by_me: bool,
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

    /// Drops everything about a user who left: the server gives the session to somebody else (upstream PR #7402).
    pub fn forget_session(&mut self, session: u32) {
        self.muted.remove(&session);
        self.volumes.remove(&session);
        self.priority.remove(&session);
    }

    pub fn is_muted(&self, session: u32) -> bool {
        self.muted.contains(&session)
    }

    /// Whether the voice of somebody without priority is lowered while `talking` play.
    pub fn lowers_others(&self, mut talking: impl Iterator<Item = u32>) -> bool {
        self.lowered_by_me || (!self.priority.is_empty() && talking.any(|session| self.has_priority(session) && !self.is_muted(session)))
    }

    /// How much to multiply the voice of `session` by. `others_lowered` comes from [`Self::lowers_others`].
    pub fn gain(&self, session: u32, others_lowered: bool) -> f32 {
        if self.is_muted(session) {
            return 0.0;
        }
        let volume = self.volumes.get(&session).copied().unwrap_or(1.0);
        if others_lowered && !self.has_priority(session) { volume * LOWERED } else { volume }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_priority_speaker_lowers_everybody_else() {
        let mut levels = VoiceLevels::default();
        levels.set_priority(1, true);
        levels.set_volume(2, 0.5);
        assert!(!levels.lowers_others([2, 3].into_iter()), "the priority speaker is silent");

        let lowered = levels.lowers_others([1, 2].into_iter());
        assert!(lowered);
        assert_eq!(levels.gain(1, lowered), 1.0);
        assert_eq!(levels.gain(2, lowered), 0.5 * LOWERED);
        assert!((20.0 * levels.gain(3, lowered).log10() + 18.0).abs() < 1e-4);
    }

    #[test]
    fn a_priority_speaker_muted_for_me_lowers_nobody() {
        let mut levels = VoiceLevels::default();
        levels.set_priority(1, true);
        levels.set_mute(1, true);
        assert!(!levels.lowers_others([1, 2].into_iter()));
    }

    #[test]
    fn talking_with_priority_lowers_the_others_without_a_voice_playing() {
        let mut levels = VoiceLevels::default();
        levels.set_lowered_by_me(true);
        assert!(levels.lowers_others(std::iter::empty()));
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
        assert_eq!((levels.gain(7, false), levels.has_priority(7)), (1.0, false));
        assert!(levels.is_muted(8) && levels.has_priority(8), "other sessions are untouched");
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
