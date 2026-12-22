//! Mixes every currently-playing speaker (via [`crate::audio::jitter::JitterBuffer`]) into one output
//! block ready for the playback device. Speakers accumulate in `f32` where `1.0 == i16::MAX` — roughly
//! 24 bits of headroom, so the *sum* itself never overflows regardless of speaker count; the only
//! lossy step is the final clamp in [`crate::audio::convert::saturate_to_i16`] (not used directly
//! here — the playback path stays in `f32` all the way to the device, see `playback.rs`). Hard clip,
//! no limiter/AGC: that's DSP and belongs to STEP 6c.
//!
//! STEP 6c phase 3: [`Mixer::last_rendered_mono`] exposes the clamped pre-interleave mix as the
//! far-end reference signal AEC needs — the mono mix is the right tap point (not the post-expansion,
//! per-device-channel `out` buffer): AEC models one acoustic echo path, and duplicating the same
//! signal across channels would only make the reference redundant, not more accurate.

use std::time::Instant;

use crate::audio::convert::expand_mono_to_interleaved;
use crate::audio::jitter::{JitterBuffer, Ramp};
use crate::audio::levels::VoiceLevels;

/// Reusable accumulator + device-layout buffer — both allocated once and reused every block, so a
/// render call itself allocates nothing beyond what `Vec::reserve` needs on the very first call.
pub struct Mixer {
    mono: Vec<f32>,
    channels: usize,
    /// The output volume of the latest block; `None` before the first one.
    output: Option<f32>,
}

impl Mixer {
    pub fn new(block_samples: usize, channels: usize) -> Self {
        Self { mono: vec![0.0; block_samples], channels, output: None }
    }

    /// Zeroes the mono accumulator, lets every playing speaker in `jitter` add into it as loud as `levels` says,
    /// applies the `output` volume, clamps to `[-1.0, 1.0]`, and expands to `channels` interleaved samples in
    /// `out`. Returns how many speakers contributed. The volume comes before the echo canceller's reference
    /// ([`Self::last_rendered_mono`]), which must be what the loudspeaker plays.
    pub fn render(&mut self, jitter: &mut JitterBuffer, now: Instant, out: &mut Vec<f32>, levels: &VoiceLevels, output: f32) -> usize {
        self.mono.iter_mut().for_each(|s| *s = 0.0);
        let contributors = jitter.render_into(&mut self.mono, now, levels);
        let mut ramp = Ramp::new(self.output.replace(output), output, self.mono.len());
        for sample in &mut self.mono {
            *sample = (*sample * ramp.next_gain()).clamp(-1.0, 1.0);
        }
        expand_mono_to_interleaved(&self.mono, self.channels, out);
        contributors
    }

    /// The clamped mono mix from the most recent [`Self::render`] call — the far-end reference
    /// signal AEC needs (STEP 6c phase 3), still in `f32` (`1.0 == i16::MAX`, this module's own doc).
    pub fn last_rendered_mono(&self) -> &[f32] {
        &self.mono
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::audio::SAMPLES_PER_10MS;
    use crate::audio::jitter::JitterConfig;

    fn immediate_config() -> JitterConfig {
        JitterConfig {
            target_samples: SAMPLES_PER_10MS,
            max_target_samples: SAMPLES_PER_10MS * 10,
            drop_samples: SAMPLES_PER_10MS * 20,
            spurt_timeout: Duration::from_millis(400),
        }
    }

    fn frame(fill: i16) -> Vec<i16> {
        vec![fill; SAMPLES_PER_10MS]
    }

    #[test]
    fn no_speakers_is_exact_silence() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 2);
        let mut jitter = JitterBuffer::new(immediate_config());
        let mut out = Vec::new();
        let contributors = mixer.render(&mut jitter, Instant::now(), &mut out, &VoiceLevels::default(), 1.0);
        assert_eq!(contributors, 0);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(out.len(), SAMPLES_PER_10MS * 2);
    }

    #[test]
    fn two_moderate_speakers_sum_without_clipping() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);
        jitter.push(2, 0, frame(8000), false, t0);

        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, &VoiceLevels::default(), 1.0);
        let expected = crate::audio::convert::i16_to_f32(8000) * 2.0;
        assert!((out[0] - expected).abs() < 1e-6);
    }

    #[test]
    fn four_full_scale_speakers_clip_instead_of_wrapping() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        for session in 0..4u32 {
            jitter.push(session, 0, frame(i16::MAX), false, t0);
        }

        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, &VoiceLevels::default(), 1.0);
        assert!(out.iter().all(|&s| s == 1.0), "four full-scale speakers must hard-clip to 1.0, never wrap or exceed it");
    }

    #[test]
    fn the_mono_accumulator_is_reused_not_reallocated_across_calls() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let cap_before = mixer.mono.capacity();
        let mut out = Vec::new();
        mixer.render(&mut jitter, Instant::now(), &mut out, &VoiceLevels::default(), 1.0);
        mixer.render(&mut jitter, Instant::now(), &mut out, &VoiceLevels::default(), 1.0);
        assert_eq!(mixer.mono.capacity(), cap_before);
    }

    /// STEP 8.1: `Mixer::render` forwards `muted` through to `JitterBuffer::render_into` unchanged —
    /// the actual exclusion logic is `jitter`'s own responsibility and already covered there
    /// (`a_locally_muted_speaker_is_drained_but_excluded_from_the_mix`); this just proves the plumbing.
    #[test]
    fn a_muted_speaker_is_excluded_from_the_mixed_output() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0); // muted
        jitter.push(2, 0, frame(1000), false, t0); // not muted

        let mut out = Vec::new();
        let mut levels = VoiceLevels::default();
        levels.set_mute(1, true);
        mixer.render(&mut jitter, t0, &mut out, &levels, 1.0);
        let expected = crate::audio::convert::i16_to_f32(1000);
        assert!((out[0] - expected).abs() < 1e-6, "only the unmuted speaker should be in the mix");
    }

    /// STEP 8.1: `Mixer::render` forwards `volumes` through unchanged too — see `JitterBuffer::
    /// render_into`'s own `a_speakers_local_volume_scales_their_contribution_to_the_mix` for the
    /// underlying scaling logic.
    #[test]
    fn a_speakers_local_volume_scales_the_mixed_output() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);

        let mut out = Vec::new();
        let mut levels = VoiceLevels::default();
        levels.set_volume(1, 0.5);
        mixer.render(&mut jitter, t0, &mut out, &levels, 1.0);
        let expected = crate::audio::convert::i16_to_f32(8000) * 0.5;
        assert!((out[0] - expected).abs() < 1e-6);
    }

    #[test]
    fn the_output_volume_scales_the_mix_and_the_echo_reference() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);
        jitter.push(1, 1, frame(8000), false, t0);
        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, &VoiceLevels::default(), 0.5);
        let half = crate::audio::convert::i16_to_f32(8000) * 0.5;
        assert!(out.iter().all(|&s| s == half));
        assert_eq!(mixer.last_rendered_mono(), out);

        mixer.render(&mut jitter, t0, &mut out, &VoiceLevels::default(), 0.0);
        assert!(out[0] < half && out[0] > half * 0.9, "a new volume is reached without a step");
        assert_eq!(out.last(), Some(&0.0));
    }
}
