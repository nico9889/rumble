//! Noise suppression + automatic gain control on the capture path (STEP 6c phase 2), via `sonora`'s
//! port of WebRTC's audio processing pipeline. STEP 6c phase 3 added the far-end (render) tap and
//! delay estimate the echo canceller needs — [`DspStage::process_render`]/[`DspStage::set_delay_ms`]
//! feed the *same* `noise_suppressor` instance that already runs `suppress_noise`, matching AEC3's
//! required placement in WebRTC's own fixed internal order (HPF -> AEC -> NS -> AGC2, all inside one
//! `AudioProcessing`'s capture call): echo cancellation must see the mic signal *before* noise
//! suppression touches it, and both need to live in the same instance the render call informs.
//!
//! STEP 6c phase 4 turns the echo canceller on (`Config.echo_canceller`), gated by the `aec_enabled`
//! constructor parameter — on by default, toggleable from `ui::settings`'s "Voice" page since STEP 7.1
//! (was the `RUMBLE_AEC` env var before then). AEC's effectiveness can only be judged by ear (real
//! speakers, never headphones — there's no echo to cancel without one), so this escape hatch exists in
//! case a live session finds it not worth keeping on by default without touching phases 1-3 at all.
//!
//! **Two separate stages, not one combined pipeline — AGC runs after the transmit decision, not
//! before.** An earlier single-pipeline version ran NS+AGC together, then fed the VAD (STEP 6c
//! phase 1) whatever came out. Live testing found the VAD then mistook keyboard clicks for speech
//! far more often than expected; a synthetic probe confirmed why: AGC2's adaptive digital gain
//! "pumps" upward during quiet gaps (it has no way to tell "quiet speech that needs boosting" from
//! "quiet noise that shouldn't get any"), so a click arriving after a few seconds of near-silence got
//! amplified ~2.6x compared to the same click fed fresh — and the VAD read the amplified version as
//! more speech-like. Splitting the pipeline fixes the *amplification* half of that at the root
//! (matching the user's own diagnosis): [`DspStage::suppress_noise`] runs unconditionally on every
//! captured frame, before the transmit decision (VAD, when active, analyzes this already-denoised but
//! not-yet-gained signal); [`DspStage::apply_gain`] only ever runs on frames that already passed that
//! decision, so its internal adaptive gain state only ever tracks *actually-transmitted* audio and
//! never gets a chance to ramp up during a gap in the first place. This does **not** eliminate the
//! VAD's own baseline susceptibility to broadband transients (a fresh, un-amplified click already
//! read as fairly probable speech on its own) — that's a separate, inherent VAD limitation, not an
//! AGC interaction, and not something this phase attempts to fix.

use serde::{Deserialize, Serialize};
use nnnoiseless::DenoiseState;
use sonora::config::{AdaptiveDigital, EchoCanceller, GainController2, NoiseSuppression, NoiseSuppressionLevel};
use sonora::{AudioProcessing, Config, StreamConfig};

use crate::audio::SAMPLES_PER_10MS;

/// What removes the noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NsFilter {
    Off,
    /// The suppression of `sonora`.
    #[default]
    Standard,
    /// The same, and behind it the neural network RNNoise, see [`DspStage::remove_noise`]. Alone RNNoise leaves the hiss of an
    /// amplifier almost as it is, which `sonora` removes (WP-R22).
    RnNoise,
}

/// How strongly `sonora` suppresses, whichever filter follows. A stronger one also takes more of a quiet voice away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NsLevel {
    Low,
    Moderate,
    #[default]
    High,
    VeryHigh,
}

/// The noise suppression as the user sets it. The level is kept while the filter is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "SavedNoiseOptions")]
pub struct NoiseOptions {
    #[serde(rename = "ns_filter")]
    pub filter: NsFilter,
    #[serde(rename = "ns_level")]
    pub level: NsLevel,
}

impl NoiseOptions {
    fn to_sonora(self) -> Option<NoiseSuppression> {
        let level = match self.level {
            NsLevel::Low => NoiseSuppressionLevel::Low,
            NsLevel::Moderate => NoiseSuppressionLevel::Moderate,
            NsLevel::High => NoiseSuppressionLevel::High,
            NsLevel::VeryHigh => NoiseSuppressionLevel::VeryHigh,
        };
        (self.filter != NsFilter::Off).then(|| NoiseSuppression { level, ..Default::default() })
    }

    /// By how much the filter delays the voice. The strength does not matter, but the echo canceller does: both split the sound
    /// into bands, and only the first to do so costs that time. RNNoise keeps 10 ms back, behind the standard filter.
    pub fn delay_ms(self, aec_enabled: bool) -> u32 {
        let standard = if aec_enabled { 6 } else { 7 };
        match self.filter {
            NsFilter::Off => 0,
            NsFilter::Standard => standard,
            NsFilter::RnNoise => standard + 10,
        }
    }

    fn rnnoise(self) -> Option<RnNoise> {
        (self.filter == NsFilter::RnNoise).then(RnNoise::new)
    }
}

/// By how much the echo canceller delays the voice.
pub fn echo_canceller_delay_ms(aec_enabled: bool) -> u32 {
    if aec_enabled { 9 } else { 0 }
}

/// [`NoiseOptions`] in the settings file. Before the filter had its own key, the level said "Off" and "RnNoise" too.
#[derive(Deserialize)]
struct SavedNoiseOptions {
    ns_filter: Option<NsFilter>,
    ns_level: SavedNsLevel,
}

#[derive(Deserialize)]
enum SavedNsLevel {
    Off,
    Low,
    Moderate,
    High,
    VeryHigh,
    RnNoise,
}

impl From<SavedNoiseOptions> for NoiseOptions {
    fn from(saved: SavedNoiseOptions) -> Self {
        let (filter, level) = match saved.ns_level {
            SavedNsLevel::Off => (NsFilter::Off, NsLevel::default()),
            SavedNsLevel::Low => (NsFilter::Standard, NsLevel::Low),
            SavedNsLevel::Moderate => (NsFilter::Standard, NsLevel::Moderate),
            SavedNsLevel::High => (NsFilter::Standard, NsLevel::High),
            SavedNsLevel::VeryHigh => (NsFilter::Standard, NsLevel::VeryHigh),
            SavedNsLevel::RnNoise => (NsFilter::RnNoise, NsLevel::Moderate),
        };
        Self { filter: saved.ns_filter.unwrap_or(filter), level }
    }
}

/// Two independent `sonora::AudioProcessing` instances for the capture (near-end/microphone) path —
/// mono, this app's one fixed sample rate. See the module doc for why they're separate rather than
/// one combined NS+AGC pipeline.
///
/// STEP 7.1: the noise suppression/`agc_enabled`/`agc_max_gain_db` (previously hardcoded `NoiseSuppressionLevel::
/// High` and an always-on default-tuned AGC) are now real settings, hot-reloadable via
/// `VoicePath::update_options` ([`Self::update`]) — cheap, since building a stage
/// does no device I/O, only allocates `sonora`'s internal buffers.
pub struct DspStage {
    noise_suppressor: AudioProcessing,
    /// Only with [`NsFilter::RnNoise`].
    rnnoise: Option<RnNoise>,
    /// `None` when `agc_enabled` is false — [`Self::apply_gain`] then becomes a no-op passthrough,
    /// mirroring how `echo_canceller`/`noise_suppression` already model "off" as `None` inside
    /// `sonora`'s own `Config`.
    gain_stage: Option<AudioProcessing>,
    sample_rate_hz: u32,
    /// What `noise_suppressor` was built with: echo cancellation and noise suppression.
    suppression: (bool, NoiseOptions),
    /// The maximum that `gain_stage` was built with.
    gain: Option<f32>,
}

impl DspStage {
    pub fn new(sample_rate_hz: u32, aec_enabled: bool, noise: NoiseOptions, agc_enabled: bool, agc_max_gain_db: f32) -> Self {
        let gain = agc_enabled.then_some(agc_max_gain_db);
        Self {
            noise_suppressor: build_noise_suppressor(sample_rate_hz, aec_enabled, noise),
            rnnoise: noise.rnnoise(),
            gain_stage: gain.map(|max_gain_db| build_gain_stage(sample_rate_hz, max_gain_db)),
            sample_rate_hz,
            suppression: (aec_enabled, noise),
            gain,
        }
    }

    /// Changes the settings. A stage whose settings stay the same keeps what it has learnt: a new noise suppressor lets the
    /// noise through until it knows it, a new echo canceller the echo, and a new gain starts from its initial value.
    pub fn update(&mut self, aec_enabled: bool, noise: NoiseOptions, agc_enabled: bool, agc_max_gain_db: f32) {
        if self.suppression != (aec_enabled, noise) {
            self.suppression = (aec_enabled, noise);
            self.noise_suppressor = build_noise_suppressor(self.sample_rate_hz, aec_enabled, noise);
            self.rnnoise = noise.rnnoise();
        }
        let gain = agc_enabled.then_some(agc_max_gain_db);
        if self.gain != gain {
            self.gain = gain;
            self.gain_stage = gain.map(|max_gain_db| build_gain_stage(self.sample_rate_hz, max_gain_db));
        }
    }

    /// In-place noise suppression over one 20 ms Mumble frame (`audio::FRAME_SAMPLES` i16 mono
    /// samples) — run this on *every* captured frame, unconditionally, before making the transmit
    /// decision (see the module doc). Splits into the two 10 ms sub-blocks `sonora` actually accepts
    /// (same constraint as `audio::vad::Vad::analyze_20ms_frame`).
    pub fn suppress_noise(&mut self, pcm: &mut [i16]) {
        Self::process_in_10ms_halves(&mut self.noise_suppressor, pcm);
    }

    /// RNNoise over one 20 ms frame, if it is the chosen suppression. Like [`Self::suppress_noise`] for *every* captured frame,
    /// since it learns the noise too, but **after** the transmit decision: it makes what is left of a click sound more like a
    /// voice, and behind it the voice activity opened for two to three times as many clicks (WP-R22). It delays by 10 ms.
    pub fn remove_noise(&mut self, pcm: &mut [i16]) {
        if let Some(rnnoise) = self.rnnoise.as_mut() {
            rnnoise.process(pcm);
        }
    }

    /// In-place gain control over one 20 ms Mumble frame — run this only on frames that already
    /// passed the transmit decision (see the module doc for why: this stage's internal adaptive gain
    /// must only ever see audio that's actually being sent, never silence/gap frames, or it pumps). A
    /// no-op when AGC is disabled (`gain_stage` is `None`).
    pub fn apply_gain(&mut self, pcm: &mut [i16]) {
        if let Some(gain_stage) = self.gain_stage.as_mut() {
            Self::process_in_10ms_halves(gain_stage, pcm);
        }
    }

    /// Feeds the far-end (playback) signal to the same instance `suppress_noise` uses (STEP 6c
    /// phase 3) — the reference the echo canceller (when `aec_enabled`) models the acoustic echo
    /// path against. `pcm` is read-only: unlike the capture side, there's nothing to write back — the
    /// actual audio already went to the playback device via `audio::mixer::Mixer`/`audio::playback`,
    /// this call only ever informs the AEC model.
    pub fn process_render(&mut self, pcm: &[i16]) {
        debug_assert_eq!(pcm.len(), SAMPLES_PER_10MS * 2, "expected one 20ms far-end block");
        let mut scratch = [0i16; SAMPLES_PER_10MS];
        let (first, second) = pcm.split_at(SAMPLES_PER_10MS);
        self.noise_suppressor.process_render_i16(first, &mut scratch).expect("fixed 48kHz mono render config");
        self.noise_suppressor.process_render_i16(second, &mut scratch).expect("fixed 48kHz mono render config");
    }

    /// Sets the AEC delay estimate in milliseconds (STEP 6c phase 3) — see `net::connection`'s pump tick
    /// for how it's derived from the capture/playback ring fill levels. `sonora` itself clamps to
    /// `[0, 500]` and only reports whether clamping happened (not a real error), so the result is
    /// deliberately discarded here rather than propagated.
    pub fn set_delay_ms(&mut self, delay_ms: i32) {
        let _ = self.noise_suppressor.set_stream_delay_ms(delay_ms);
    }

    /// Shared 20ms-to-2x10ms plumbing for both capture stages. The capture stream config is fixed at
    /// construction to this app's one sample rate, so an `Err` here would only ever mean a static
    /// misconfiguration bug, not a runtime condition worth propagating — `.expect`, not `?`.
    fn process_in_10ms_halves(processor: &mut AudioProcessing, pcm: &mut [i16]) {
        debug_assert_eq!(pcm.len(), SAMPLES_PER_10MS * 2, "expected one 20ms Mumble frame");
        let mut scratch = [0i16; SAMPLES_PER_10MS];
        let (first, second) = pcm.split_at_mut(SAMPLES_PER_10MS);
        scratch.copy_from_slice(first);
        processor.process_capture_i16(&scratch, first).expect("fixed 48kHz mono capture config");
        scratch.copy_from_slice(second);
        processor.process_capture_i16(&scratch, second).expect("fixed 48kHz mono capture config");
    }
}

/// RNNoise for one channel. It takes 10 ms at a time, as samples in the range of `i16`.
struct RnNoise {
    state: Box<DenoiseState<'static>>,
    input: [f32; SAMPLES_PER_10MS],
    output: [f32; SAMPLES_PER_10MS],
}

const _: () = assert!(DenoiseState::FRAME_SIZE == SAMPLES_PER_10MS);

impl RnNoise {
    fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            input: [0.0; SAMPLES_PER_10MS],
            output: [0.0; SAMPLES_PER_10MS],
        }
    }

    fn process(&mut self, pcm: &mut [i16]) {
        debug_assert_eq!(pcm.len(), SAMPLES_PER_10MS * 2, "expected one 20ms Mumble frame");
        for half in pcm.as_chunks_mut::<SAMPLES_PER_10MS>().0 {
            for (input, &sample) in self.input.iter_mut().zip(half.iter()) {
                *input = f32::from(sample);
            }
            self.state.process_frame(&mut self.output, &self.input);
            for (sample, &output) in half.iter_mut().zip(&self.output) {
                *sample = output.round() as i16; // `as` keeps a value that is too large at the limit
            }
        }
    }
}

fn build_noise_suppressor(sample_rate_hz: u32, aec_enabled: bool, noise: NoiseOptions) -> AudioProcessing {
    let stream_config = StreamConfig::new(sample_rate_hz, 1);
    AudioProcessing::builder()
        .config(Config {
            echo_canceller: aec_enabled.then(|| EchoCanceller { enforce_high_pass_filtering: true, ..Default::default() }),
            noise_suppression: noise.to_sonora(),
            ..Default::default()
        })
        .capture_config(stream_config)
        .render_config(stream_config)
        .build()
}

fn build_gain_stage(sample_rate_hz: u32, max_gain_db: f32) -> AudioProcessing {
    AudioProcessing::builder()
        .config(Config {
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital { max_gain_db, ..Default::default() }),
                ..Default::default()
            }),
            ..Default::default()
        })
        .capture_config(StreamConfig::new(sample_rate_hz, 1))
        .build()
}

/// One or two independent [`DspStage`]s (STEP 7.5: stereo capture) — always exactly `channels()`
/// stages, each processing its own de-interleaved channel completely independently. Per the user's
/// explicit direction: NS/AGC/AEC are never bypassed or combined into one multi-channel processor for
/// `Stereo` capture, even though this roughly doubles CPU cost on that path — `sonora::AudioProcessing`
/// is built per this module's own doc as one fixed-mono `StreamConfig` throughout the codebase, and nothing
/// about a voice NS/AGC/AEC pipeline benefits from (or was ever validated with) a genuinely multi-channel
/// instance, so two mono instances is both the simpler and the intentionally-chosen design here. `channels
/// == 1` (the pre-STEP-7.5 case) skips the de-interleave/re-interleave round trip entirely — it's not just
/// an optimization, it keeps mono capture byte-for-byte identical to every STEP before this one.
pub struct MultiChannelDsp {
    stages: Vec<DspStage>,
    /// Reused de-interleave scratch buffers — only ever populated when `stages.len() == 2`.
    left: Vec<i16>,
    right: Vec<i16>,
}

impl MultiChannelDsp {
    pub fn new(channels: usize, sample_rate_hz: u32, aec_enabled: bool, noise: NoiseOptions, agc_enabled: bool, agc_max_gain_db: f32) -> Self {
        let channels = channels.clamp(1, 2);
        let stages = (0..channels).map(|_| DspStage::new(sample_rate_hz, aec_enabled, noise, agc_enabled, agc_max_gain_db)).collect();
        Self { stages, left: Vec::new(), right: Vec::new() }
    }

    /// See [`DspStage::update`].
    pub fn update(&mut self, aec_enabled: bool, noise: NoiseOptions, agc_enabled: bool, agc_max_gain_db: f32) {
        for stage in &mut self.stages {
            stage.update(aec_enabled, noise, agc_enabled, agc_max_gain_db);
        }
    }

    #[cfg(test)]
    pub fn channels(&self) -> usize {
        self.stages.len()
    }

    /// In-place noise suppression over one interleaved 20ms frame (`FRAME_SAMPLES` `i16` samples for each
    /// channel) — see [`DspStage::suppress_noise`]'s doc for the "run on every frame, unconditionally"
    /// contract, which applies per-channel here exactly the same way.
    pub fn suppress_noise(&mut self, interleaved: &mut [i16]) {
        self.for_each_channel(interleaved, DspStage::suppress_noise);
    }

    /// See [`DspStage::remove_noise`]: every frame, after the transmit decision.
    pub fn remove_noise(&mut self, interleaved: &mut [i16]) {
        self.for_each_channel(interleaved, DspStage::remove_noise);
    }

    /// In-place gain control over one interleaved 20ms frame — see [`DspStage::apply_gain`]'s doc.
    pub fn apply_gain(&mut self, interleaved: &mut [i16]) {
        self.for_each_channel(interleaved, DspStage::apply_gain);
    }

    /// Feeds the far-end (playback) reference to *every* channel's stage with the *same* mono signal —
    /// the physical room echo picked up by each mic channel comes from the one same set of speakers, so
    /// there is exactly one far-end reference regardless of how many capture channels are being
    /// processed (see [`DspStage::process_render`]'s own doc for what the call itself does).
    pub fn process_render(&mut self, far_end_mono: &[i16]) {
        for stage in &mut self.stages {
            stage.process_render(far_end_mono);
        }
    }

    /// Sets the same AEC delay estimate on every channel's stage — see [`DspStage::set_delay_ms`]'s doc.
    pub fn set_delay_ms(&mut self, delay_ms: i32) {
        for stage in &mut self.stages {
            stage.set_delay_ms(delay_ms);
        }
    }

    /// De-interleaves (when stereo), runs `op` on each channel's own `DspStage` independently, then
    /// re-interleaves back into `interleaved` in place. The mono case (`stages.len() == 1`) skips the
    /// round trip entirely and just runs `op` directly on `interleaved`.
    fn for_each_channel(&mut self, interleaved: &mut [i16], mut op: impl FnMut(&mut DspStage, &mut [i16])) {
        match self.stages.as_mut_slice() {
            [mono] => op(mono, interleaved),
            [left_stage, right_stage] => {
                self.left.clear();
                self.right.clear();
                for &[l, r] in interleaved.as_chunks::<2>().0 {
                    self.left.push(l);
                    self.right.push(r);
                }
                op(left_stage, &mut self.left);
                op(right_stage, &mut self.right);
                for (dst, (&l, &r)) in interleaved.as_chunks_mut::<2>().0.iter_mut().zip(self.left.iter().zip(&self.right)) {
                    dst[0] = l;
                    dst[1] = r;
                }
            }
            _ => unreachable!("MultiChannelDsp::new clamps to exactly 1 or 2 stages"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF: NoiseOptions = NoiseOptions { filter: NsFilter::Off, level: NsLevel::High };
    const HIGH: NoiseOptions = NoiseOptions { filter: NsFilter::Standard, level: NsLevel::High };
    const RNNOISE: NoiseOptions = NoiseOptions { filter: NsFilter::RnNoise, level: NsLevel::Moderate };

    /// The settings show these delays. Short rising tones go through the filters; the delay is where the output is most like
    /// the input. (Not where it is loudest: RNNoise changes how a sound
    /// rises and falls.)
    #[test]
    fn the_filters_delay_as_much_as_they_say() {
        const TONE: usize = 1920;
        const EVERY: usize = 24_000;
        const LEAD: usize = 48_000;
        const LONGEST_DELAY: usize = 48 * 40;
        let length = LEAD + 5 * EVERY;
        let input: Vec<i16> = (0..length)
            .map(|at| {
                let hiss = ((at * 7919) % 7) as f32 - 3.0;
                let in_tone = at.checked_sub(LEAD).map(|at| at % EVERY).filter(|&at| at < TONE);
                let tone = in_tone.map_or(0.0, |at| {
                    let part = at as f32 / TONE as f32;
                    let seconds = at as f32 / 48_000.0;
                    let window = (std::f32::consts::PI * part).sin().powi(2);
                    window * 9000.0 * (std::f32::consts::TAU * (400.0 + 800.0 * part) * seconds).sin()
                });
                (hiss + tone) as i16
            })
            .collect();
        let delay_ms = |output: &[i16]| -> f64 {
            let mut delays: Vec<usize> = (LEAD..length)
                .step_by(EVERY)
                .map(|from| {
                    let likeness = |delay: usize| -> i64 {
                        input[from..from + TONE].iter().zip(&output[from + delay..]).map(|(&sent, &heard)| i64::from(sent) * i64::from(heard)).sum()
                    };
                    (0..LONGEST_DELAY).step_by(4).max_by_key(|&delay| likeness(delay)).expect("there are delays to try")
                })
                .collect();
            delays.sort_unstable();
            delays[delays.len() / 2] as f64 / 48.0
        };
        for aec in [false, true] {
            for filter in [NsFilter::Off, NsFilter::Standard, NsFilter::RnNoise] {
                let noise = NoiseOptions { filter, level: NsLevel::Moderate };
                let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, aec, noise, false, 0.0);
                let mut output = input.clone();
                for frame in output.as_chunks_mut::<{ crate::audio::FRAME_SAMPLES }>().0 {
                    // As in a call, where the speakers are heard also while they are silent: the echo canceller waits for them.
                    dsp.process_render(&[0; crate::audio::FRAME_SAMPLES]);
                    dsp.suppress_noise(frame);
                    dsp.remove_noise(frame);
                }
                let measured = delay_ms(&output);
                let said = f64::from(noise.delay_ms(aec) + echo_canceller_delay_ms(aec));
                assert!((measured - said).abs() < 1.0, "{filter:?}, echo cancellation {aec}: {measured} ms, not {said}");
            }
        }
    }

    #[test]
    fn the_noise_suppression_is_read_as_it_was_saved_before_and_now() {
        let read = |text: &str| toml::from_str::<NoiseOptions>(text).expect(text);
        assert_eq!(read("ns_level = \"Off\""), OFF);
        assert_eq!(read("ns_level = \"High\""), HIGH);
        assert_eq!(read("ns_level = \"RnNoise\""), RNNOISE);
        for filter in [NsFilter::Off, NsFilter::Standard, NsFilter::RnNoise] {
            for level in [NsLevel::Low, NsLevel::Moderate, NsLevel::High, NsLevel::VeryHigh] {
                let options = NoiseOptions { filter, level };
                assert_eq!(read(&toml::to_string(&options).expect("plain values")), options);
            }
        }
    }

    fn rms(samples: &[i16]) -> f64 {
        let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum_sq / samples.len() as f64).sqrt()
    }

    /// Turning a knob of the gain, even one that is switched off, used to make the noise come back for a moment.
    #[test]
    fn a_stage_keeps_what_it_learnt_when_only_another_setting_changes() {
        let mut seed: u32 = 7;
        let mut noise = || -> Vec<i16> {
            (0..crate::audio::FRAME_SAMPLES)
                .map(|_| {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    ((seed >> 16) % 2000) as i16 - 1000
                })
                .collect()
        };
        let mut dsp = MultiChannelDsp::new(1, crate::audio::SAMPLE_RATE, false, HIGH, false, 50.0);
        let mut loudest_of = |dsp: &mut MultiChannelDsp, frames: usize| {
            (0..frames).fold(0.0, |loudest: f64, _| {
                let mut frame = noise();
                dsp.suppress_noise(&mut frame);
                loudest.max(rms(&frame))
            })
        };
        let while_learning = loudest_of(&mut dsp, 150);
        dsp.update(false, HIGH, false, 20.0);
        let after_gain = loudest_of(&mut dsp, 50);
        assert!(after_gain * 2.0 < while_learning, "the noise came back: {after_gain}, and {while_learning} at the start");
        dsp.update(false, OFF, false, 20.0);
        let without = loudest_of(&mut dsp, 50);
        assert!(without > after_gain * 2.0, "the new level is not used: {without} after {after_gain}");
    }

    /// White noise, for which RNNoise alone needs more than ten seconds.
    #[test]
    fn rnnoise_silences_steady_noise() {
        for aec in [false, true] {
            let mut dsp = MultiChannelDsp::new(2, crate::audio::SAMPLE_RATE, aec, RNNOISE, false, 0.0);
            let mut seed: u32 = 3;
            let (mut before, mut after) = (0.0, 0.0);
            for _ in 0..150 {
                let mut frame: Vec<i16> = (0..crate::audio::FRAME_SAMPLES * 2)
                    .map(|_| {
                        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                        ((seed >> 16) % 600) as i16 - 300
                    })
                    .collect();
                before = rms(&frame);
                dsp.suppress_noise(&mut frame);
                dsp.remove_noise(&mut frame);
                after = rms(&frame);
            }
            assert!(after * 10.0 < before, "{before} before, {after} after, echo cancellation {aec}");
        }
    }

    #[test]
    fn only_rnnoise_changes_the_sound_after_the_decision() {
        let original: Vec<i16> = (0..crate::audio::FRAME_SAMPLES as i16).map(|n| (n % 100) * 50).collect();
        for level in [OFF, HIGH] {
            let mut frame = original.clone();
            DspStage::new(crate::audio::SAMPLE_RATE, false, level, false, 0.0).remove_noise(&mut frame);
            assert_eq!(frame, original, "{level:?}");
        }
    }

    /// No assertion on perceptual quality here — not measurable via a unit test (see the STEP's own
    /// closing doc). These only guard against the pipeline erroring/panicking and against a frame
    /// coming back a different length than it went in.
    #[test]
    fn suppress_noise_preserves_frame_length_on_silence() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut frame = vec![0i16; crate::audio::FRAME_SAMPLES];
        dsp.suppress_noise(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
    }

    #[test]
    fn apply_gain_preserves_frame_length_on_silence() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut frame = vec![0i16; crate::audio::FRAME_SAMPLES];
        dsp.apply_gain(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
    }

    #[test]
    fn process_render_does_not_panic_on_silence_or_full_scale_input() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        dsp.process_render(&vec![0i16; crate::audio::FRAME_SAMPLES]);
        dsp.process_render(&vec![i16::MAX; crate::audio::FRAME_SAMPLES]);
    }

    /// Real startup ordering in `net::connection`'s pump tick: capture can arrive before the first
    /// playback block has ever been rendered (e.g. no remote speaker has talked yet), so `suppress_noise`
    /// must not require a prior `process_render` call even with the echo canceller on.
    #[test]
    fn suppress_noise_with_aec_enabled_does_not_require_a_prior_process_render_call() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        let mut frame = vec![500i16; crate::audio::FRAME_SAMPLES];
        dsp.suppress_noise(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
    }

    #[test]
    fn set_delay_ms_does_not_panic_within_or_outside_the_valid_range() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        dsp.set_delay_ms(0);
        dsp.set_delay_ms(250);
        dsp.set_delay_ms(500);
        dsp.set_delay_ms(-10); // sonora clamps out-of-range values internally, not our concern here
        dsp.set_delay_ms(10_000);
    }

    #[test]
    fn interleaved_render_and_capture_calls_do_not_panic() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        for i in 0..20 {
            let mut capture_frame = vec![(i * 41) as i16; crate::audio::FRAME_SAMPLES];
            let render_frame = vec![(i * 53) as i16; crate::audio::FRAME_SAMPLES];
            dsp.set_delay_ms(40);
            dsp.process_render(&render_frame);
            dsp.suppress_noise(&mut capture_frame);
            dsp.apply_gain(&mut capture_frame);
        }
    }

    /// The adaptive gain (up to `max_gain_db`, about 316 times at the default 50 dB) must not turn the
    /// silence of a microphone without input, or the noise of its converter, into something audible.
    #[test]
    fn apply_gain_keeps_silence_silent_and_converter_noise_faint() {
        let mut on_true_silence = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut max_abs_on_silence: i16 = 0;
        for _ in 0..300 {
            let mut frame = vec![0i16; crate::audio::FRAME_SAMPLES];
            on_true_silence.apply_gain(&mut frame);
            max_abs_on_silence = max_abs_on_silence.max(frame.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0) as i16);
        }
        assert_eq!(max_abs_on_silence, 0);

        let mut on_quantization_noise = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut seed: u32 = 55;
        let mut max_abs_on_noise: i16 = 0;
        let mut max_rms_on_noise: f64 = 0.0;
        for _ in 0..300 {
            let mut frame: Vec<i16> = (0..crate::audio::FRAME_SAMPLES)
                .map(|_| {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    (((seed >> 16) as i16 as i32 % 7) - 3) as i16 // +-3, ADC self-noise scale
                })
                .collect();
            on_quantization_noise.apply_gain(&mut frame);
            max_abs_on_noise = max_abs_on_noise.max(frame.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0) as i16);
            let sum_sq: f64 = frame.iter().map(|&s| (s as f64) * (s as f64)).sum();
            max_rms_on_noise = max_rms_on_noise.max((sum_sq / frame.len() as f64).sqrt());
        }
        let audible = f64::from(i16::MAX) / 316.0; // -50 dB of full scale
        assert!(max_rms_on_noise < audible, "+-3 became {max_rms_on_noise:.1} rms, at most {max_abs_on_noise}");
    }

    #[test]
    fn both_stages_do_not_panic_on_full_scale_input() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut frame = vec![i16::MAX; crate::audio::FRAME_SAMPLES];
        dsp.suppress_noise(&mut frame);
        dsp.apply_gain(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
    }

    #[test]
    fn repeated_frames_through_both_stages_do_not_panic_as_internal_state_accumulates() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        for i in 0..50 {
            let mut frame = vec![((i * 37) % 2000) as i16; crate::audio::FRAME_SAMPLES];
            dsp.suppress_noise(&mut frame);
            dsp.apply_gain(&mut frame);
            assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
        }
    }

    /// Confirms `suppress_noise` alone still does real work (not a perceptual-quality assertion --
    /// just that stationary noise measurably drops as the noise-floor estimate converges, the same
    /// property the pre-split single-pipeline version had).
    #[test]
    fn suppress_noise_reduces_stationary_noise_level_over_time() {
        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        let mut seed: u32 = 999;
        let mut next = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (((seed >> 16) as i16 as i32 % 2000) - 1000) as i16
        };
        let mut first_output_rms = 0.0;
        let mut last_output_rms = 0.0;
        for i in 0..200 {
            let mut frame: Vec<i16> = (0..crate::audio::FRAME_SAMPLES).map(|_| next()).collect();
            dsp.suppress_noise(&mut frame);
            let output_rms = rms(&frame);
            if i == 0 {
                first_output_rms = output_rms;
            }
            if i == 199 {
                last_output_rms = output_rms;
            }
        }
        assert!(
            last_output_rms < first_output_rms * 0.5,
            "expected NS to converge to a much lower level on continuous stationary noise: first={first_output_rms:.1} last={last_output_rms:.1}"
        );
    }

    /// The VAD gate must not stay open with no real speech over a session lasting minutes. Runs the *real* pipeline
    /// (`suppress_noise` -> `Vad::analyze_20ms_frame` -> `VadGate::update` -> `apply_gain` only while
    /// open), exactly as `VoicePath::drain_capture` wires them, against ~2 minutes of synthetic
    /// ADC-self-noise-scale quiet background (+-3) with no "speech" in it.
    #[test]
    fn realistic_pipeline_over_two_minutes_of_quiet_background_does_not_stay_stuck_open() {
        use std::time::{Duration, Instant};

        use crate::audio::vad::{Vad, VadGate};

        let mut dsp = DspStage::new(crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        let mut vad = Vad::new(crate::audio::SAMPLE_RATE);
        let mut gate = VadGate::new(0.5);
        let mut seed: u32 = 2024;

        let t0 = Instant::now();
        let mut longest_open_run = 0u32;
        let mut current_open_run = 0u32;
        let mut total_open_frames = 0u32;
        const TOTAL_FRAMES: u32 = 6000; // 6000 * 20ms = 2 minutes

        for i in 0..TOTAL_FRAMES {
            let mut frame: Vec<i16> = (0..crate::audio::FRAME_SAMPLES)
                .map(|_| {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    (((seed >> 16) as i16 as i32 % 7) - 3) as i16 // +-3, ADC self-noise scale
                })
                .collect();
            dsp.suppress_noise(&mut frame);
            let probability = vad.analyze_20ms_frame(&frame);
            // Synthetic timeline, not wall-clock: keeps the test fast and deterministic while still
            // exercising `VadGate`'s real hangover-duration logic against simulated elapsed time.
            let now = t0 + Duration::from_millis(i as u64 * 20);
            let active = gate.update(probability, now);
            if active {
                dsp.apply_gain(&mut frame);
                total_open_frames += 1;
                current_open_run += 1;
                longest_open_run = longest_open_run.max(current_open_run);
            } else {
                current_open_run = 0;
            }
        }

        // A click may open the gate, but not for longer than its own hangover and a little more.
        assert!(longest_open_run * 20 <= 1_000, "open for {} ms without a break", longest_open_run * 20);
        assert!(total_open_frames <= TOTAL_FRAMES / 100, "open for {total_open_frames} of {TOTAL_FRAMES} frames");
    }

    fn interleave(left: &[i16], right: &[i16]) -> Vec<i16> {
        left.iter().zip(right).flat_map(|(&l, &r)| [l, r]).collect()
    }

    #[test]
    fn multi_channel_dsp_mono_preserves_frame_length_on_silence() {
        let mut dsp = MultiChannelDsp::new(1, crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        assert_eq!(dsp.channels(), 1);
        let mut frame = vec![0i16; crate::audio::FRAME_SAMPLES];
        dsp.suppress_noise(&mut frame);
        dsp.apply_gain(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES);
    }

    #[test]
    fn multi_channel_dsp_stereo_preserves_interleaved_frame_length() {
        let mut dsp = MultiChannelDsp::new(2, crate::audio::SAMPLE_RATE, false, HIGH, true, 50.0);
        assert_eq!(dsp.channels(), 2);
        let mut frame = vec![0i16; crate::audio::FRAME_SAMPLES * 2];
        dsp.suppress_noise(&mut frame);
        dsp.apply_gain(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES * 2);
    }

    #[test]
    fn multi_channel_dsp_stereo_does_not_panic_on_full_scale_input() {
        let mut dsp = MultiChannelDsp::new(2, crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        let mut frame = vec![i16::MAX; crate::audio::FRAME_SAMPLES * 2];
        dsp.suppress_noise(&mut frame);
        dsp.apply_gain(&mut frame);
        assert_eq!(frame.len(), crate::audio::FRAME_SAMPLES * 2);
    }

    #[test]
    fn multi_channel_dsp_stereo_process_render_and_set_delay_do_not_panic() {
        let mut dsp = MultiChannelDsp::new(2, crate::audio::SAMPLE_RATE, true, HIGH, true, 50.0);
        dsp.set_delay_ms(40);
        dsp.process_render(&vec![0i16; crate::audio::FRAME_SAMPLES]);
        dsp.process_render(&vec![i16::MAX; crate::audio::FRAME_SAMPLES]);
    }

    /// Proves each channel really runs its own independent `DspStage`, not one processor fed a
    /// downmixed/duplicated signal internally: feeding loud stationary noise on the left channel and
    /// true silence on the right, the left channel's own noise-suppression convergence (already proven
    /// mono-only by `suppress_noise_reduces_stationary_noise_level_over_time` above) must still show up
    /// after round-tripping through `MultiChannelDsp`, while the right channel -- which only ever saw
    /// silence -- stays exactly silent throughout (no cross-talk from the left channel's adaptation).
    #[test]
    fn multi_channel_dsp_processes_each_channel_independently() {
        let mut dsp = MultiChannelDsp::new(2, crate::audio::SAMPLE_RATE, false, HIGH, false, 50.0);
        let mut seed: u32 = 4242;
        let mut next_noise = || {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            (((seed >> 16) as i16 as i32 % 2000) - 1000) as i16
        };

        let mut first_left_rms = 0.0;
        let mut last_left_rms = 0.0;
        for i in 0..200 {
            let left: Vec<i16> = (0..crate::audio::FRAME_SAMPLES).map(|_| next_noise()).collect();
            let right = vec![0i16; crate::audio::FRAME_SAMPLES];
            let mut frame = interleave(&left, &right);

            dsp.suppress_noise(&mut frame);

            // De-interleave back out for inspection.
            let out_left: Vec<i16> = frame.iter().step_by(2).copied().collect();
            let out_right: Vec<i16> = frame.iter().skip(1).step_by(2).copied().collect();

            assert!(out_right.iter().all(|&s| s == 0), "the silent right channel must stay exactly silent, not pick up the left channel's noise");

            let left_rms = rms(&out_left);
            if i == 0 {
                first_left_rms = left_rms;
            }
            if i == 199 {
                last_left_rms = left_rms;
            }
        }
        assert!(
            last_left_rms < first_left_rms * 0.5,
            "left channel's own noise suppression must still converge same as the mono case: first={first_left_rms:.1} last={last_left_rms:.1}"
        );
    }
}
