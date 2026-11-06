//! Pure sample-format conversions shared by the playback (and, in a later phase, capture) paths. No
//! `cpal`/device types here — see the crate's `audio::` module doc for why that seam matters.

/// `i16` full-scale (`i16::MAX`) maps to `1.0`.
#[inline]
pub fn i16_to_f32(sample: i16) -> f32 {
    sample as f32 / i16::MAX as f32
}

/// Clamps to `[-1.0, 1.0]` before scaling back to `i16` range — the one lossy step in the mix path
/// (`audio::mixer`'s doc): everything upstream of this accumulates in `f32`, which has enough
/// headroom that only genuine multi-speaker clipping ever reaches this clamp.
#[inline]
pub fn saturate_to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16
}

/// Duplicates one mono `f32` block across `channels` interleaved output channels — every voice
/// stream this app produces or mixes is mono (§4.3: Mumble audio is always single-channel), so this
/// is the one channel-layout adaptation actually needed for whatever the output device wants.
pub fn expand_mono_to_interleaved(mono: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(mono.len() * channels);
    for &sample in mono {
        for _ in 0..channels {
            out.push(sample);
        }
    }
}

/// Downmixes an interleaved multi-channel `i16` buffer to mono by averaging each frame's channels —
/// STEP 7.5's one channel-layout adaptation on the *capture* side, needed wherever a channel-count-
/// agnostic consumer still only understands mono: `net::voice::VoicePath::should_transmit`'s VAD (the
/// RNN model is mono-only, not something this STEP replaces) and `audio::loopback::LoopbackController`
/// (whose jitter buffer/mixer stay mono-only by design — the receive path is explicitly out of scope,
/// see PLAN.md's STEP 7.5 entry). A no-op copy when `channels <= 1` (the pre-STEP-7.5 case, and
/// defensive against a stray `0`). `out` is cleared and reused across calls, same "no allocation once
/// warmed up" convention as `capture::CaptureDrain`.
pub fn downmix_interleaved_to_mono(interleaved: &[i16], channels: usize, out: &mut Vec<i16>) {
    out.clear();
    if channels <= 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    out.reserve(interleaved.len() / channels);
    for frame in interleaved.chunks_exact(channels) {
        let sum: i32 = frame.iter().map(|&s| s as i32).sum();
        out.push((sum / channels as i32) as i16);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i16_to_f32_round_trips_through_saturate_to_i16() {
        for sample in [i16::MIN, -1000, -1, 0, 1, 1000, i16::MAX] {
            let f = i16_to_f32(sample);
            assert!((saturate_to_i16(f) - sample).abs() <= 1, "round trip drifted for {sample}: got {}", saturate_to_i16(f));
        }
    }

    #[test]
    fn saturate_to_i16_clamps_out_of_range_values() {
        assert_eq!(saturate_to_i16(2.0), i16::MAX);
        assert_eq!(saturate_to_i16(-2.0), -i16::MAX);
        assert_eq!(saturate_to_i16(0.0), 0);
    }

    #[test]
    fn expand_mono_to_interleaved_duplicates_each_sample_per_channel() {
        let mut out = Vec::new();
        expand_mono_to_interleaved(&[0.1, 0.2], 2, &mut out);
        assert_eq!(out, vec![0.1, 0.1, 0.2, 0.2]);
    }

    #[test]
    fn expand_mono_to_interleaved_passes_through_unchanged_for_mono_devices() {
        let mut out = Vec::new();
        expand_mono_to_interleaved(&[0.1, 0.2, 0.3], 1, &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn expand_mono_to_interleaved_reuses_the_output_buffer_without_growing_capacity_unnecessarily() {
        let mut out = Vec::with_capacity(4);
        expand_mono_to_interleaved(&[0.1, 0.2], 2, &mut out);
        let cap_after_first = out.capacity();
        expand_mono_to_interleaved(&[0.1, 0.2], 2, &mut out);
        assert_eq!(out.capacity(), cap_after_first, "a same-size call must not reallocate");
    }

    #[test]
    fn downmix_interleaved_to_mono_averages_each_stereo_pair() {
        let mut out = Vec::new();
        downmix_interleaved_to_mono(&[100, 200, -50, 50], 2, &mut out);
        assert_eq!(out, vec![150, 0]);
    }

    #[test]
    fn downmix_interleaved_to_mono_is_a_passthrough_for_mono_input() {
        let mut out = Vec::new();
        downmix_interleaved_to_mono(&[1, -2, 3], 1, &mut out);
        assert_eq!(out, vec![1, -2, 3]);
    }

    #[test]
    fn downmix_interleaved_to_mono_treats_zero_channels_as_a_passthrough_too() {
        let mut out = Vec::new();
        downmix_interleaved_to_mono(&[7, 8], 0, &mut out);
        assert_eq!(out, vec![7, 8]);
    }

    #[test]
    fn downmix_interleaved_to_mono_of_identical_channels_returns_that_same_value() {
        let mut out = Vec::new();
        downmix_interleaved_to_mono(&[500, 500, -500, -500], 2, &mut out);
        assert_eq!(out, vec![500, -500], "L == R must downmix to exactly that value, not drift from rounding");
    }
}
