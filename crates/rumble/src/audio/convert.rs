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

/// One moment of received voice: the left sample, then the right one. A list of these has as many entries as the time it
/// lasts has samples, whatever the number of channels.
pub type StereoSample<T> = [T; 2];

/// Appends PCM with one or two interleaved channels to `out`. Mono sounds the same on both sides.
pub fn append_as_stereo(interleaved: &[i16], channels: usize, out: &mut Vec<StereoSample<i16>>) {
    if channels == 2 {
        out.extend_from_slice(interleaved.as_chunks().0);
    } else {
        out.extend(interleaved.iter().map(|&sample| [sample, sample]));
    }
}

/// The middle of the two sides.
pub fn middle([left, right]: StereoSample<f32>) -> f32 {
    (left + right) / 2.0
}

/// Lays `stereo` out for a device with `channels` channels: one gets the middle, and of more than two only the first two, left
/// and right in every usual layout, get anything.
pub fn stereo_to_interleaved(stereo: &[StereoSample<f32>], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    out.reserve(stereo.len() * channels);
    if channels == 1 {
        out.extend(stereo.iter().copied().map(middle));
        return;
    }
    for sides in stereo {
        out.extend((0..channels).map(|channel| sides.get(channel).copied().unwrap_or(0.0)));
    }
}

/// Downmixes an interleaved multi-channel `i16` buffer to mono by averaging each frame's channels —
/// STEP 7.5's one channel-layout adaptation on the *capture* side, needed wherever a channel-count-
/// agnostic consumer still only understands mono: `net::voice::VoicePath::should_transmit`'s VAD (the
/// RNN model is mono-only, not something this STEP replaces). A no-op copy when `channels <= 1` (the pre-STEP-7.5 case, and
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
    fn stereo_reaches_the_left_and_right_of_every_device() {
        let stereo = [[0.1, 0.3], [-0.5, 0.5]];
        for (channels, expected) in [
            (1, vec![0.2, 0.0]),
            (2, vec![0.1, 0.3, -0.5, 0.5]),
            (6, vec![0.1, 0.3, 0.0, 0.0, 0.0, 0.0, -0.5, 0.5, 0.0, 0.0, 0.0, 0.0]),
        ] {
            let mut out = vec![9.0; 3];
            stereo_to_interleaved(&stereo, channels, &mut out);
            assert_eq!(out, expected, "{channels} channels");
        }
    }

    #[test]
    fn mono_is_on_both_sides_and_stereo_keeps_its_sides() {
        let mut out = Vec::new();
        append_as_stereo(&[1, 2], 1, &mut out);
        append_as_stereo(&[3, 4, 5, 6], 2, &mut out);
        assert_eq!(out, [[1, 1], [2, 2], [3, 4], [5, 6]]);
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
