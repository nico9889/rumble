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

use std::collections::HashMap;
use std::collections::HashSet;
use std::time::Instant;

use crate::audio::convert::expand_mono_to_interleaved;
use crate::audio::jitter::JitterBuffer;

/// Reusable accumulator + device-layout buffer — both allocated once and reused every block, so a
/// render call itself allocates nothing beyond what `Vec::reserve` needs on the very first call.
pub struct Mixer {
    mono: Vec<f32>,
    channels: usize,
}

impl Mixer {
    pub fn new(block_samples: usize, channels: usize) -> Self {
        Self { mono: vec![0.0; block_samples], channels }
    }

    /// Zeroes the mono accumulator, lets every playing speaker in `jitter` add into it, clamps to
    /// `[-1.0, 1.0]`, and expands to `channels` interleaved samples in `out`. Returns how many
    /// speakers contributed. `muted` (STEP 8.1's Local Mute) excludes those sessions from the mix, and
    /// `volumes` (STEP 8.1's Local Volume) scales the rest — see `JitterBuffer::render_into`'s doc.
    pub fn render(
        &mut self,
        jitter: &mut JitterBuffer,
        now: Instant,
        out: &mut Vec<f32>,
        muted: &HashSet<u32>,
        volumes: &HashMap<u32, f32>,
    ) -> usize {
        self.mono.iter_mut().for_each(|s| *s = 0.0);
        let contributors = jitter.render_into(&mut self.mono, now, muted, volumes);
        for sample in &mut self.mono {
            *sample = sample.clamp(-1.0, 1.0);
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
        let contributors = mixer.render(&mut jitter, Instant::now(), &mut out, &HashSet::new(), &HashMap::new());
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
        mixer.render(&mut jitter, t0, &mut out, &HashSet::new(), &HashMap::new());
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
        mixer.render(&mut jitter, t0, &mut out, &HashSet::new(), &HashMap::new());
        assert!(out.iter().all(|&s| s == 1.0), "four full-scale speakers must hard-clip to 1.0, never wrap or exceed it");
    }

    #[test]
    fn the_mono_accumulator_is_reused_not_reallocated_across_calls() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS, 1);
        let mut jitter = JitterBuffer::new(immediate_config());
        let cap_before = mixer.mono.capacity();
        let mut out = Vec::new();
        mixer.render(&mut jitter, Instant::now(), &mut out, &HashSet::new(), &HashMap::new());
        mixer.render(&mut jitter, Instant::now(), &mut out, &HashSet::new(), &HashMap::new());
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
        mixer.render(&mut jitter, t0, &mut out, &HashSet::from([1u32]), &HashMap::new());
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
        mixer.render(&mut jitter, t0, &mut out, &HashSet::new(), &HashMap::from([(1u32, 0.5)]));
        let expected = crate::audio::convert::i16_to_f32(8000) * 0.5;
        assert!((out[0] - expected).abs() < 1e-6);
    }
}
