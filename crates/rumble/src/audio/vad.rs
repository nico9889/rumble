//! Real voice-activity detection (STEP 6c), for the `voice` transmit mode — replaces "is the PTT key
//! held" with "does this audio actually sound like speech". [`Vad`] wraps `sonora-agc2`'s standalone
//! WebRTC RNN-VAD (`VoiceActivityDetectorWrapper`), which is 10 ms-only; [`Vad::analyze_20ms_frame`]
//! hides that from the rest of `audio::`/`net::voice`, which stay at the 20 ms Mumble packet
//! granularity (`audio::FRAME_SAMPLES`). [`VadGate`] adds hysteresis on top of the raw per-frame
//! probability so a brief pause mid-sentence doesn't cut transmission.
//!
//! **Sample scale**: `VoiceActivityDetectorWrapper::analyze` expects WebRTC's own convention — `f32`
//! samples at the *same numeric range* as `i16` (e.g. `-32768.0..=32767.0`), not the `-1.0..=1.0`
//! range `audio::convert::i16_to_f32` produces for the mixer/playback path. Using the wrong scale
//! wouldn't panic, just quietly feed the RNN energy features far outside what it was trained on — so
//! this module does its own plain `sample as f32` cast rather than reusing `convert::i16_to_f32`.

use std::time::{Duration, Instant};

use sonora_agc2::vad_wrapper::VoiceActivityDetectorWrapper;

use crate::audio::meter::LevelStats;
use crate::audio::{convert, SAMPLES_PER_10MS};

/// How long transmission stays open after speech probability drops below the gate's threshold —
/// long enough to cover a natural mid-sentence pause without noticeably clipping the tail of a talk
/// spurt, short enough not to needlessly key up after the speaker has actually stopped.
pub const RELEASE_HANGOVER: Duration = Duration::from_millis(200);

/// Wraps the WebRTC RNN-VAD for one capture stream. Not `Clone`/`Copy` — it's a stateful model
/// (internal resampling/reset-period bookkeeping), one instance per `VoicePath`.
pub struct Vad {
    detector: VoiceActivityDetectorWrapper,
}

impl Vad {
    pub fn new(sample_rate_hz: u32) -> Self {
        let backend = sonora_simd::detect_backend();
        Self { detector: VoiceActivityDetectorWrapper::new(backend, sample_rate_hz as i32) }
    }

    /// `pcm` must be exactly one 20 ms Mumble frame (`audio::FRAME_SAMPLES` samples, i16 mono).
    /// Splits it into the two 10 ms sub-blocks the underlying detector actually accepts and returns
    /// the higher of the two probabilities — so a word starting partway through the frame still
    /// gates transmission open for the *whole* frame, not just the half that contains it.
    pub fn analyze_20ms_frame(&mut self, pcm: &[i16]) -> f32 {
        debug_assert_eq!(pcm.len(), SAMPLES_PER_10MS * 2, "expected one 20ms Mumble frame");
        let (first, second) = pcm.split_at(SAMPLES_PER_10MS);
        let mut scratch = [0.0f32; SAMPLES_PER_10MS];
        to_webrtc_scale(first, &mut scratch);
        let first_probability = self.detector.analyze(&scratch);
        to_webrtc_scale(second, &mut scratch);
        let second_probability = self.detector.analyze(&scratch);
        first_probability.max(second_probability)
    }
}

/// WebRTC's own i16-range float convention, see this module's doc — plain cast, no normalization.
fn to_webrtc_scale(half: &[i16], out: &mut [f32; SAMPLES_PER_10MS]) {
    for (dst, &src) in out.iter_mut().zip(half) {
        *dst = src as f32;
    }
}

/// Hysteresis on top of [`Vad`]'s raw per-frame probability: attack is immediate (any frame at or
/// above `threshold` opens the gate right away — no reason to delay keying up), release waits
/// [`RELEASE_HANGOVER`] of continuously-below-threshold probability before closing.
pub struct VadGate {
    threshold: f32,
    active: bool,
    below_threshold_since: Option<Instant>,
}

impl VadGate {
    pub fn new(threshold: f32) -> Self {
        Self { threshold, active: false, below_threshold_since: None }
    }

    /// Feed one frame's speech probability and the current time (caller-supplied, never read
    /// internally — same precedent as `audio::jitter`'s timeout handling, so this stays
    /// deterministically testable). Returns whether the gate is open now.
    pub fn update(&mut self, probability: f32, now: Instant) -> bool {
        if probability >= self.threshold {
            self.active = true;
            self.below_threshold_since = None;
        } else {
            let since = *self.below_threshold_since.get_or_insert(now);
            if now.duration_since(since) >= RELEASE_HANGOVER {
                self.active = false;
            }
        }
        self.active
    }
}

/// The decision of the transmit mode "voice activation", for a call and for the echo test alike.
pub struct VoiceActivation {
    vad: Vad,
    gate: VadGate,
    /// The mix of a stereo frame, which the model does not take.
    mono: Vec<i16>,
}

impl VoiceActivation {
    pub fn new(sample_rate_hz: u32, threshold: f32) -> Self {
        Self { vad: Vad::new(sample_rate_hz), gate: VadGate::new(threshold), mono: Vec::new() }
    }

    /// Whether a frame of 20 ms with `channels` interleaved channels is sent. Shows its probability in `levels`.
    pub fn passes(&mut self, pcm: &[i16], channels: usize, levels: &LevelStats, now: Instant) -> bool {
        let mono_pcm = if channels == 1 {
            pcm
        } else {
            convert::downmix_interleaved_to_mono(pcm, channels, &mut self.mono);
            &self.mono
        };
        let probability = self.vad.analyze_20ms_frame(mono_pcm);
        levels.set_vad(Some(probability));
        let active = self.gate.update(probability, now);
        // For trying thresholds with real microphones (`RUST_LOG=rumble=debug`). A gate that stays open in a silent room
        // was once a microphone turned up so far in the system that its noise clipped.
        tracing::debug!(probability, threshold = self.gate.threshold, active, "vad frame");
        active
    }

    /// Changes `current` to what `threshold` asks for; `None` is "no voice activation". One that goes on keeps what it has heard.
    pub fn update(current: &mut Option<Self>, sample_rate_hz: u32, threshold: Option<f32>) {
        match (current.as_mut(), threshold) {
            (Some(activation), Some(threshold)) => activation.gate.threshold = threshold,
            _ => *current = threshold.map(|threshold| Self::new(sample_rate_hz, threshold)),
        }
    }

    #[cfg(test)]
    pub fn threshold(&self) -> f32 {
        self.gate.threshold
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_opens_immediately_at_or_above_threshold() {
        let mut gate = VadGate::new(0.5);
        assert!(!gate.update(0.5 - f32::EPSILON, Instant::now()));
        assert!(gate.update(0.5, Instant::now()));
    }

    #[test]
    fn gate_stays_open_through_a_brief_dip_below_threshold() {
        let mut gate = VadGate::new(0.5);
        let t0 = Instant::now();
        assert!(gate.update(0.9, t0));
        assert!(gate.update(0.1, t0 + Duration::from_millis(50)));
        assert!(gate.update(0.1, t0 + RELEASE_HANGOVER - Duration::from_millis(1)));
    }

    #[test]
    fn gate_closes_once_the_hangover_elapses_below_threshold() {
        let mut gate = VadGate::new(0.5);
        let t0 = Instant::now();
        assert!(gate.update(0.9, t0));
        // The hangover clock starts at the *first* below-threshold observation, not at `t0` — a
        // real caller updates every tick, so this models the first low-probability tick starting
        // the clock, then a later tick checking whether it has elapsed since.
        assert!(gate.update(0.1, t0 + Duration::from_millis(1)));
        assert!(!gate.update(0.1, t0 + Duration::from_millis(1) + RELEASE_HANGOVER + Duration::from_millis(1)));
    }

    #[test]
    fn a_fresh_above_threshold_frame_resets_the_hangover_clock() {
        let mut gate = VadGate::new(0.5);
        let t0 = Instant::now();
        assert!(gate.update(0.9, t0));
        assert!(gate.update(0.1, t0 + Duration::from_millis(150)));
        // Speech resumes just before the hangover would have expired: still open, and the clock
        // restarts from here rather than from the original dip.
        assert!(gate.update(0.9, t0 + Duration::from_millis(190)));
        assert!(gate.update(0.1, t0 + Duration::from_millis(340))); // 150ms after the reset, not 340ms after t0
    }

    #[test]
    fn analyze_20ms_frame_does_not_panic_on_silence_or_full_scale_noise() {
        let mut vad = Vad::new(crate::audio::SAMPLE_RATE);
        let silence = vec![0i16; crate::audio::FRAME_SAMPLES];
        let probability = vad.analyze_20ms_frame(&silence);
        assert!((0.0..=1.0).contains(&probability), "expected a probability in [0,1], got {probability}");

        let full_scale = vec![i16::MAX; crate::audio::FRAME_SAMPLES];
        let probability = vad.analyze_20ms_frame(&full_scale);
        assert!((0.0..=1.0).contains(&probability), "expected a probability in [0,1], got {probability}");
    }
}
