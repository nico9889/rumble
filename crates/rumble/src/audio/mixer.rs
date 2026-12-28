//! Mixes every currently-playing speaker (via [`crate::audio::jitter::JitterBuffer`]) into one output
//! block ready for the playback device. Speakers accumulate in `f32` where `1.0 == i16::MAX` — roughly
//! 24 bits of headroom, so the *sum* itself never overflows regardless of speaker count; the only
//! lossy step is the final clamp in [`crate::audio::convert::saturate_to_i16`] (not used directly
//! here — the playback path stays in `f32` all the way to the device, see `playback.rs`). Hard clip,
//! no limiter/AGC: that's DSP and belongs to STEP 6c.
//!
//! The mix is stereo. Each side of a voice is played as it was sent, like the official client with its headphones option;
//! without that option it lets a part of each side through to the other.
//!
//! STEP 6c phase 3: [`Mixer::last_rendered_mono`] exposes the middle of the clamped mix as the far-end reference signal AEC
//! needs: it models one acoustic echo path.

use std::time::Instant;

use crate::audio::convert::{StereoSample, middle, stereo_to_interleaved};
use crate::audio::jitter::{JitterBuffer, Ramp};
use crate::audio::levels::VoiceLevels;
use crate::audio::tap::Tap;

/// Reusable accumulators, allocated once and reused every block, so a render call itself allocates nothing beyond what
/// `Vec::reserve` needs on the very first call.
pub struct Mixer {
    stereo: Vec<StereoSample<f32>>,
    mono: Vec<f32>,
    /// The output volume of the latest block; `None` before the first one.
    output: Option<f32>,
}

impl Mixer {
    pub fn new(block_samples: usize) -> Self {
        Self { stereo: vec![[0.0; 2]; block_samples], mono: vec![0.0; block_samples], output: None }
    }

    /// Lets every playing speaker in `jitter` add into the zeroed accumulator as loud as `levels` says, applies the `output`
    /// volume, clamps to `[-1.0, 1.0]`, and lays the block out in `out` for a device with `channels` channels, which can be
    /// others in the next block. Returns how many speakers contributed. The volume comes before the echo canceller's
    /// reference ([`Self::last_rendered_mono`]), which must be what the loudspeaker plays.
    ///
    /// A recording's `tap` gets the voices before they are mixed.
    #[expect(clippy::too_many_arguments, reason = "the parts of one tick, each with its own owner")]
    pub fn render(
        &mut self,
        jitter: &mut JitterBuffer,
        now: Instant,
        out: &mut Vec<f32>,
        channels: usize,
        levels: &VoiceLevels,
        output: f32,
        tap: Option<&mut Tap>,
    ) -> usize {
        self.stereo.fill([0.0; 2]);
        let contributors = jitter.render_into(&mut self.stereo, now, levels, tap);
        let mut ramp = Ramp::new(self.output.replace(output), output, self.stereo.len());
        for (sides, mono) in self.stereo.iter_mut().zip(&mut self.mono) {
            let gain = ramp.next_gain();
            *sides = sides.map(|sample| (sample * gain).clamp(-1.0, 1.0));
            *mono = middle(*sides);
        }
        stereo_to_interleaved(&self.stereo, channels, out);
        contributors
    }

    /// The middle of the clamped mix from the most recent [`Self::render`] call — the far-end reference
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

    fn frame(fill: i16) -> Vec<StereoSample<i16>> {
        vec![[fill; 2]; SAMPLES_PER_10MS]
    }

    #[test]
    fn no_speakers_is_exact_silence() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let mut out = Vec::new();
        let contributors = mixer.render(&mut jitter, Instant::now(), &mut out, 2, &VoiceLevels::default(), 1.0, None);
        assert_eq!(contributors, 0);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(out.len(), SAMPLES_PER_10MS * 2);
    }

    #[test]
    fn two_moderate_speakers_sum_without_clipping() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);
        jitter.push(2, 0, frame(8000), false, t0);

        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, 1, &VoiceLevels::default(), 1.0, None);
        let expected = crate::audio::convert::i16_to_f32(8000) * 2.0;
        assert!((out[0] - expected).abs() < 1e-6);
    }

    #[test]
    fn four_full_scale_speakers_clip_instead_of_wrapping() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        for session in 0..4u32 {
            jitter.push(session, 0, frame(i16::MAX), false, t0);
        }

        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, 1, &VoiceLevels::default(), 1.0, None);
        assert!(out.iter().all(|&s| s == 1.0), "four full-scale speakers must hard-clip to 1.0, never wrap or exceed it");
    }

    #[test]
    fn the_accumulators_are_reused_not_reallocated_across_calls() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let buffers = |mixer: &Mixer| (mixer.stereo.as_ptr(), mixer.mono.as_ptr());
        let before = buffers(&mixer);
        let mut out = Vec::new();
        mixer.render(&mut jitter, Instant::now(), &mut out, 1, &VoiceLevels::default(), 1.0, None);
        mixer.render(&mut jitter, Instant::now(), &mut out, 1, &VoiceLevels::default(), 1.0, None);
        assert_eq!(buffers(&mixer), before);
    }

    /// STEP 8.1: `Mixer::render` forwards `muted` through to `JitterBuffer::render_into` unchanged —
    /// the actual exclusion logic is `jitter`'s own responsibility and already covered there
    /// (`a_locally_muted_speaker_is_drained_but_excluded_from_the_mix`); this just proves the plumbing.
    #[test]
    fn a_muted_speaker_is_excluded_from_the_mixed_output() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0); // muted
        jitter.push(2, 0, frame(1000), false, t0); // not muted

        let mut out = Vec::new();
        let mut levels = VoiceLevels::default();
        levels.set_mute(1, true);
        mixer.render(&mut jitter, t0, &mut out, 1, &levels, 1.0, None);
        let expected = crate::audio::convert::i16_to_f32(1000);
        assert!((out[0] - expected).abs() < 1e-6, "only the unmuted speaker should be in the mix");
    }

    /// STEP 8.1: `Mixer::render` forwards `volumes` through unchanged too — see `JitterBuffer::
    /// render_into`'s own `a_speakers_local_volume_scales_their_contribution_to_the_mix` for the
    /// underlying scaling logic.
    #[test]
    fn a_speakers_local_volume_scales_the_mixed_output() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);

        let mut out = Vec::new();
        let mut levels = VoiceLevels::default();
        levels.set_volume(1, 0.5);
        mixer.render(&mut jitter, t0, &mut out, 1, &levels, 1.0, None);
        let expected = crate::audio::convert::i16_to_f32(8000) * 0.5;
        assert!((out[0] - expected).abs() < 1e-6);
    }

    #[test]
    fn the_output_volume_scales_the_mix_and_the_echo_reference() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        jitter.push(1, 0, frame(8000), false, t0);
        jitter.push(1, 1, frame(8000), false, t0);
        let mut out = Vec::new();
        mixer.render(&mut jitter, t0, &mut out, 1, &VoiceLevels::default(), 0.5, None);
        let half = crate::audio::convert::i16_to_f32(8000) * 0.5;
        assert!(out.iter().all(|&s| s == half));
        assert_eq!(mixer.last_rendered_mono(), out);

        mixer.render(&mut jitter, t0, &mut out, 1, &VoiceLevels::default(), 0.0, None);
        assert!(out[0] < half && out[0] > half * 0.9, "a new volume is reached without a step");
        assert_eq!(out.last(), Some(&0.0));
    }

    #[test]
    fn each_side_of_a_voice_stays_where_it_is_and_the_echo_reference_is_the_middle() {
        let mut mixer = Mixer::new(SAMPLES_PER_10MS);
        let mut jitter = JitterBuffer::new(immediate_config());
        let t0 = Instant::now();
        for i in 0..3 {
            jitter.push(1, i, vec![[8000, 0]; SAMPLES_PER_10MS], false, t0);
        }
        let left = crate::audio::convert::i16_to_f32(8000);
        // The device changes meanwhile.
        for (channels, expected) in [(2, vec![left, 0.0]), (1, vec![left / 2.0]), (4, vec![left, 0.0, 0.0, 0.0])] {
            let mut out = Vec::new();
            mixer.render(&mut jitter, t0, &mut out, channels, &VoiceLevels::default(), 1.0, None);
            assert_eq!(out.len(), SAMPLES_PER_10MS * channels);
            assert!(out.chunks(channels).all(|frame| frame == expected), "{channels} channels");
            assert!(mixer.last_rendered_mono().iter().all(|&sample| sample == left / 2.0));
        }
    }
}
