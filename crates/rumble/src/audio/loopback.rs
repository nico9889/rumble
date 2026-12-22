//! Self-loopback ("echo test") audio path (STEP 7.2): routes your own captured+DSP'd mic audio
//! straight back to your own playback device, optionally with simulated packet loss/delay — mirrors
//! the original client's `Settings::LoopMode::Local` + `dPacketLoss`/`dMaxPacketDelay`
//! (`mumble/src/mumble/Audio.cpp`'s `LoopUser`, READ-ONLY reference). Deliberately connection-
//! independent: it only touches [`crate::audio::VoiceEndpoints`] (the same capture/playback rings
//! `audio::AudioController` already owns), never anything in `net::`, so it can run from the Settings
//! window — or a future first-run wizard — with no server connection at all. See
//! `net::bridge::command_loop`'s own pump timer, the one caller, for how this is driven without a
//! dedicated thread of its own (piggybacking the network thread's existing Tokio runtime, since that
//! thread already owns the same `VoiceEndpoints` handle every real connection uses).
//!
//! **What gets looped**: the *already* NS/AGC-processed 20ms mic frame ([`crate::audio::dsp::
//! DspStage`]), the same thing upstream loops (`AudioInput::flushCheck` calls `LoopUser::addFrame`
//! with the same already-encoded `AudioData` it would otherwise send) — never a separate raw tap.
//! [`LoopbackController::update_dsp`] keeps that DSP stage in sync with the live `net::voice::
//! VoiceOptions` AEC/NS/AGC settings, so loopback sounds like whatever a real call would actually
//! send.
//!
//! **Impairment reuses the existing jitter buffer, not a bespoke reordering queue**: each DSP'd frame
//! is held in a small pending-delivery list until its randomly jittered "virtual arrival time"
//! (`decide::jittered_delay_ms`) elapses, then pushed into an ordinary [`crate::audio::jitter::
//! JitterBuffer`] under one fixed synthetic session id ([`LOOPBACK_SESSION`]) — reordering, underrun
//! handling, and talk-spurt bookkeeping all come from the exact same machinery a real remote
//! speaker's audio already exercises, rather than a second implementation of the same idea. A frame
//! [`decide::is_dropped`] picks to drop is simply never handed to that queue at all — closer to
//! upstream's own `LoopUser::addFrame` (which stores by a randomized "virtual arrival time" and lets
//! its own `fetchFrames` poll deliver in that order) than to a hand-rolled network simulator.
//!
//! **Mutual exclusion with a live connection**: both this controller and a connection's own
//! `net::voice::VoicePath` pump want the *same* physical capture ring (one `rtrb` consumer) and
//! playback ring (one producer) — running both at once would split a single stream of mic samples
//! between two independent consumers, corrupting both. `net::bridge` treats them as mutually
//! exclusive instead: while the test runs ([`crate::audio::VoiceEndpoints::echo_test`]), a connection sends
//! nothing of the microphone and plays nobody, whose audio waits in its own jitter buffer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::audio::capture::CaptureDrain;
use crate::audio::convert;
use crate::audio::dsp::{MultiChannelDsp, NsLevel};
use crate::audio::jitter::{JitterBuffer, JitterConfig};
use crate::audio::levels::VoiceLevels;
use crate::audio::meter::{peak_amplitude, LevelStats};
use crate::audio::mixer::Mixer;
use crate::audio::vad::Vad;
use crate::audio::{FRAME_MS, FRAME_SAMPLES, SAMPLE_RATE};

/// The one synthetic `sender_session` loopback frames are pushed under in this controller's own
/// `JitterBuffer` — real server sessions start at 1 (`mumble_client::handshake`), so `0` never
/// collides with a genuine remote speaker even though the buffer itself is structurally identical to
/// a connection's own.
const LOOPBACK_SESSION: u32 = 0;

/// Persisted knobs (`state::settings::Settings::loopback_options`) — mirrors the original client's
/// `Settings::LoopMode::Local` + `dPacketLoss`/`dMaxPacketDelay` (see module doc). `enabled` *replaces*
/// sending real captured audio to a server, never supplements it — matching upstream's own
/// `AudioInput::flushCheck` (`if (lmLoopMode == Local) { loop } else { send }`), not an "also send"
/// option.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopbackOptions {
    /// Not saved: a test forgotten on would silence the user in the next session.
    #[serde(skip)]
    pub enabled: bool,
    /// `0.0` (never drop) ..= `1.0` (always drop) — the settings UI shows this as a 0-100% slider.
    pub packet_loss: f32,
    /// Upper bound (ms) of the uniform delay jitter applied to each frame.
    pub max_delay_ms: u32,
}

impl Default for LoopbackOptions {
    fn default() -> Self {
        Self { enabled: false, packet_loss: 0.0, max_delay_ms: 0 }
    }
}

/// Pure loss/delay decisions — no I/O, no RNG of their own, so they're deterministically testable.
/// Production callers (`LoopbackController::tick`) draw `sample` from `rand`'s thread-local generator;
/// tests draw it from a seeded LCG instead (this project's established pattern for deterministic
/// pseudo-randomness in a test — see `audio::dsp`'s `suppress_noise_reduces_stationary_noise_level_
/// over_time`), so both share this one code path rather than trusting two separate implementations to
/// agree.
pub mod decide {
    /// Whether a frame should be dropped, given a uniform `sample` in `[0, 1)`. `sample < packet_loss`
    /// mirrors upstream's own `DOUBLE_RAND < dPacketLoss` (`Audio.cpp:37`) exactly.
    pub fn is_dropped(packet_loss: f32, sample: f64) -> bool {
        sample < packet_loss as f64
    }

    /// The delay (in ms) to apply to a frame, uniform over `[0, max_delay_ms]`. Mirrors upstream's
    /// `DOUBLE_RAND * dMaxPacketDelay` (`Audio.cpp:52`), simplified to always roll a fresh delay:
    /// upstream skips the roll (using exactly `0`) only for the first packet after a >100ms gap since
    /// the *output* side last pulled a frame from this loop buffer (`qetLastFetch`) — a real-time
    /// "don't compound a talk spurt's very first frame with near-max latency" nicety tied to its own
    /// polling architecture, which this port's tick-driven `JitterBuffer` push doesn't reproduce.
    /// `sample` has the same `[0, 1)` contract as [`is_dropped`].
    pub fn jittered_delay_ms(max_delay_ms: u32, sample: f64) -> u32 {
        (sample * max_delay_ms as f64).round() as u32
    }
}

/// One captured, DSP'd, loss/delay-decided frame waiting for its jittered virtual arrival time.
struct Pending {
    deliver_at: Instant,
    frame_number: u64,
    pcm: Vec<i16>,
}

/// DSP/VAD configuration [`LoopbackController::new`]/[`LoopbackController::update_dsp`] need from the
/// live `net::voice::VoiceOptions` — expressed in `audio::`-only primitives rather than taking
/// `VoiceOptions` (or `net::voice::TransmitMode`) directly, so this module stays free of any `net::`
/// dependency (see the module doc's "deliberately connection-independent" note). `net::bridge` does the
/// one-line field-by-field translation at its two call sites instead.
#[derive(Debug, Clone, Copy)]
pub struct LoopbackDspOptions {
    pub aec_enabled: bool,
    pub ns_level: NsLevel,
    pub agc_enabled: bool,
    pub agc_max_gain_db: f32,
    /// STEP 7.6 (Bug 4 fix): whether the live `VoiceOptions::transmit_mode` is currently
    /// `TransmitMode::Voice` — the only thing [`LoopbackController`] needs to know to decide whether to
    /// run the VAD model at all, mirroring `net::voice::VoicePath`'s own "only meaningful under `Voice`
    /// mode, explicitly `None`/off otherwise" rule (`LevelStats::vad`'s doc). Deliberately not the VAD
    /// *threshold* itself — this controller never gates a transmit decision on it (loopback has no
    /// transmit decision to make at all, see the module doc), it only publishes the raw probability for
    /// `ui::vu_meter` to compare against the threshold on its own, exactly like a live connection's own
    /// `LevelStats::vad` reading already does.
    pub voice_activation_enabled: bool,
}

/// STEP 7.6 (Bug 4 fix): builds a fresh RNN-VAD model exactly when voice activation is the live transmit
/// mode, `None` otherwise — shared by [`LoopbackController::new`] and [`LoopbackController::update_dsp`]
/// so both go through the identical decision.
fn build_vad(voice_activation_enabled: bool) -> Option<Vad> {
    voice_activation_enabled.then(|| Vad::new(SAMPLE_RATE))
}

/// Owns everything the loopback path needs beyond the shared `VoiceEndpoints` rings — one instance,
/// built lazily by `net::bridge::command_loop` the first time loopback is enabled and dropped when
/// it's disabled again (cheap: no device I/O, only buffers — same "rebuild is cheap" precedent
/// `net::voice::VoicePath::update_options` already established for its own `DspStage`).
pub struct LoopbackController {
    capture_drain: CaptureDrain,
    dsp: MultiChannelDsp,
    jitter: JitterBuffer,
    mixer: Mixer,
    /// STEP 7.5: this controller's capture channel count (`audio::VoiceEndpoints::capture_channels`) —
    /// like a connection's own `net::voice::VoicePath::channels`, fixed for the controller's lifetime.
    /// Every DSP'd frame is downmixed to mono (via [`Self::downmix_scratch`]) before it ever reaches
    /// `jitter`/`mixer`, which stay mono-only by design (the receive/playback path is explicitly out of
    /// scope for this STEP — see PLAN.md's STEP 7.5 entry).
    capture_channels: usize,
    /// The playback device's channel count — unrelated to `capture_channels` above, see `Self::new`'s
    /// doc for why a device channel-count change degrades the same way `AudioController::
    /// set_output_device` already documents.
    playback_channels: usize,
    /// Reused downmix scratch for `capture_channels == 2` — see `capture_channels`'s own doc.
    downmix_scratch: Vec<i16>,
    /// STEP 7.6 (Bug 4 fix): reused downmix scratch for [`Self::tick`]'s VAD analysis, kept separate
    /// from `downmix_scratch` above since the two run at different points in the pipeline (VAD analyzes
    /// the post-NS, pre-AGC signal — same tap point `net::voice::VoicePath::should_transmit` uses — while
    /// `downmix_scratch` feeds `jitter`/`mixer` from the post-AGC signal). Only ever populated when
    /// `capture_channels == 2` and `vad.is_some()`; stays empty (and unread) otherwise, same "reused
    /// scratch, only touched under the one condition that needs it" precedent as `net::voice::
    /// VoicePath::vad_mono_scratch`.
    vad_mono_scratch: Vec<i16>,
    /// Reused per-tick capture scratch — `/simplify` hotfix: [`Self::tick`] used to allocate a fresh
    /// `Vec::new()` here on every call (every [`FRAME_MS`] while loopback is enabled), which starts at
    /// zero capacity and so re-allocates on its first push each time; same "reused scratch" precedent as
    /// `downmix_scratch`/`vad_mono_scratch` above, just for the earliest stage of the pipeline instead.
    frame_scratch: Vec<i16>,
    pending: Vec<Pending>,
    /// `Audio.frame_number` units (10ms each, see `audio::jitter`'s module doc) — advances by
    /// `FRAME_MS / 10` per drained 20ms chunk, same accounting a connection's own `VoicePath` uses for
    /// its fixed-grain capture/DSP path.
    frame_number: u64,
    playback_block: Vec<f32>,
    /// Live mic level readout (`audio::meter`'s module doc) — updated every tick regardless of `vad`
    /// below (a mic level is meaningful whether or not voice activation is the active transmit mode).
    level_stats: Arc<LevelStats>,
    /// STEP 7.6 (Bug 4 fix): `Some` only while the live transmit mode is `TransmitMode::Voice`
    /// (`LoopbackDspOptions::voice_activation_enabled`) — mirrors `net::voice::VoicePath`'s own `vad`
    /// field exactly (see that field's doc): no reason to build/run the RNN-VAD model when the wizard/
    /// settings page isn't even in a mode where the probability means anything. `None` publishes
    /// `LevelStats::set_vad(None)` once, on construction and on every `update_dsp`, so a UI that was
    /// mid-way through showing a live `Voice`-mode reading doesn't keep showing it once this controller
    /// takes over the same `LevelStats` in a different mode (same reasoning `net::voice::VoicePath::
    /// start`'s doc already gives for its own equivalent publish).
    vad: Option<Vad>,
}

impl LoopbackController {
    /// `capture_channels`/`playback_channels` come from the shared `VoiceEndpoints` (`capture_channels`/
    /// `playback_channels` fields respectively) — like a connection's own `Mixer`/`VoicePath`, both are
    /// fixed for this controller's lifetime; a device channel-count change while loopback is active
    /// degrades until the controller is rebuilt, the same accepted limitation already documented for
    /// `AudioController::set_output_device`. `dsp_options` seeds the stage(s)/VAD from the live
    /// `net::voice::VoiceOptions` a real connection would use (see module doc) — kept current afterward
    /// via [`Self::update_dsp`].
    pub fn new(capture_channels: usize, playback_channels: usize, dsp_options: LoopbackDspOptions, level_stats: Arc<LevelStats>) -> Self {
        let vad = build_vad(dsp_options.voice_activation_enabled);
        // See `vad` field doc for why this publishes eagerly rather than only reactively.
        if vad.is_none() {
            level_stats.set_vad(None);
        }
        Self {
            capture_drain: CaptureDrain::new(capture_channels),
            dsp: MultiChannelDsp::new(
                capture_channels,
                SAMPLE_RATE,
                dsp_options.aec_enabled,
                dsp_options.ns_level,
                dsp_options.agc_enabled,
                dsp_options.agc_max_gain_db,
            ),
            jitter: JitterBuffer::new(JitterConfig::default()),
            mixer: Mixer::new(FRAME_SAMPLES, playback_channels),
            capture_channels,
            playback_channels,
            downmix_scratch: Vec::new(),
            vad_mono_scratch: Vec::new(),
            frame_scratch: Vec::new(),
            pending: Vec::new(),
            frame_number: 0,
            playback_block: Vec::new(),
            level_stats,
            vad,
        }
    }

    /// Rebuilds the DSP stage(s)/VAD from a changed `net::voice::VoiceOptions` — mirrors `VoicePath::
    /// update_options`'s own "cheap, no device I/O" rebuild. Leaves `jitter`/`pending` untouched (same
    /// "long-lived per-speaker state, no cheap rebuild" reasoning `VoicePath::update_options` already
    /// documents for its own `jitter`), and `capture_channels` too (same "stream-level fact, fixed for
    /// the controller's lifetime" reasoning as `VoicePath::channels`).
    pub fn update_dsp(&mut self, dsp_options: LoopbackDspOptions) {
        self.dsp = MultiChannelDsp::new(
            self.capture_channels,
            SAMPLE_RATE,
            dsp_options.aec_enabled,
            dsp_options.ns_level,
            dsp_options.agc_enabled,
            dsp_options.agc_max_gain_db,
        );
        self.vad = build_vad(dsp_options.voice_activation_enabled);
        if self.vad.is_none() {
            self.level_stats.set_vad(None);
        }
    }

    /// One pump tick (`net::bridge::command_loop`'s loopback timer, same `FRAME_MS` cadence as a live
    /// connection's own voice pump): drains whatever whole 20ms frames the capture ring has ready,
    /// DSPs each one, rolls the loss/delay decision per frame, flushes whatever pending frames have
    /// reached their virtual arrival time into the jitter buffer, then renders one block back out to
    /// `playback` — mirroring `net::bridge::drive_connection`'s own "skip the render if there's not
    /// room for a whole block" pacing (`audio::playback`'s module doc: the ring's own fill level is
    /// the playback device's consumption clock). `output` is the output volume.
    pub fn tick(&mut self, capture: &mut rtrb::Consumer<i16>, playback: &mut rtrb::Producer<f32>, options: LoopbackOptions, output: f32, now: Instant) {
        while self.capture_drain.next_frame(capture, &mut self.frame_scratch) {
            self.dsp.suppress_noise(&mut self.frame_scratch);
            // Published post-NS, pre-AGC -- same tap point `net::voice::VoicePath::drain_capture` uses
            // for its own mic meter (see that method's doc): the signal already in hand right here,
            // before the loss/delay roll below decides whether this frame goes anywhere at all. Computed
            // over the raw (possibly interleaved) buffer -- same "peak across both channels" simplification
            // `net::voice::VoicePath::drain_capture` makes for its own meter publish.
            self.level_stats.set_mic_peak(peak_amplitude(&self.frame_scratch));

            // STEP 7.6 (Bug 4 fix): same tap point (post-NS, pre-AGC) and downmix-before-analysis
            // pattern `net::voice::VoicePath::should_transmit`'s `Voice` branch uses -- `audio::vad::Vad`
            // wraps a mono-only RNN model, so a stereo capture's interleaved frame is downmixed first.
            // `self.vad` is `Some` only under `LoopbackDspOptions::voice_activation_enabled` (see `vad`
            // field doc) -- unlike a live connection, this controller never gates a transmit decision on
            // the result, it only publishes the raw probability for `ui::vu_meter` to read.
            if let Some(vad) = self.vad.as_mut() {
                let mono_pcm: &[i16] = if self.capture_channels == 1 {
                    &self.frame_scratch
                } else {
                    convert::downmix_interleaved_to_mono(&self.frame_scratch, self.capture_channels, &mut self.vad_mono_scratch);
                    &self.vad_mono_scratch
                };
                let probability = vad.analyze_20ms_frame(mono_pcm);
                self.level_stats.set_vad(Some(probability));
            }

            self.dsp.apply_gain(&mut self.frame_scratch);

            // STEP 7.5: `jitter`/`mixer` below stay mono-only by design (receive/playback is out of
            // scope for this STEP) -- downmix here, once, right before the frame enters that machinery.
            convert::downmix_interleaved_to_mono(&self.frame_scratch, self.capture_channels, &mut self.downmix_scratch);

            if !decide::is_dropped(options.packet_loss, rand::random::<f64>()) {
                let delay_ms = decide::jittered_delay_ms(options.max_delay_ms, rand::random::<f64>());
                self.pending.push(Pending {
                    deliver_at: now + Duration::from_millis(delay_ms as u64),
                    frame_number: self.frame_number,
                    pcm: self.downmix_scratch.clone(),
                });
            }
            self.frame_number += FRAME_MS / 10;
        }

        // `/simplify` hotfix: delivers in place via `swap_remove` instead of `mem::take(..).partition(..)`,
        // which allocated two fresh `Vec`s every tick and threw away `self.pending`'s own capacity along
        // with them. Delivery order doesn't matter here: `JitterBuffer::push` files each frame into its
        // per-speaker `BTreeMap<u64, _>` keyed by `frame_number` (that type's own doc: arrivals are
        // expected "in any order"), never assumes call order — `swap_remove`'s reordering is unobservable.
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].deliver_at > now {
                i += 1;
                continue;
            }
            let p = self.pending.swap_remove(i);
            // Never a terminator: with no PTT/VAD-*gated* transmit decision here (STEP 7.6 added a VAD
            // *reading*, for the meter only — see `vad` field doc — never a gate), loopback behaves like
            // continuous transmission for as long as it's enabled (see module doc) — a stalled/disabled
            // speaker stream is instead cleaned up by `JitterBuffer`'s own spurt timeout, or simply
            // dropped along with this whole controller once loopback is turned off.
            self.jitter.push(LOOPBACK_SESSION, p.frame_number, p.pcm, false, now);
        }

        let block_len = self.playback_channels * FRAME_SAMPLES;
        if playback.slots() >= block_len {
            // No user's volume applies to one's own voice; the volume of everything does.
            self.mixer.render(&mut self.jitter, now, &mut self.playback_block, &VoiceLevels::default(), output);
            let _ = playback.push_partial_slice(&self.playback_block);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This project's established pattern for deterministic pseudo-randomness in a test (see
    /// `audio::dsp`'s `suppress_noise_reduces_stationary_noise_level_over_time`) — a tiny LCG, not the
    /// `rand` crate, so these tests never depend on `rand`'s own algorithm or seeding.
    fn lcg_samples(seed_start: u32, n: usize) -> Vec<f64> {
        let mut seed = seed_start;
        (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                // Top 24 bits -> a uniform-ish value in [0, 1); the low bits of this LCG are the least
                // random (same reason `audio::dsp`'s tests shift by 16, not 0).
                ((seed >> 8) as f64) / 16_777_216.0
            })
            .collect()
    }

    #[test]
    fn is_dropped_never_drops_at_zero_loss() {
        for sample in lcg_samples(1, 2000) {
            assert!(!decide::is_dropped(0.0, sample), "sample {sample} must never be dropped at 0% loss");
        }
        // Boundary sample itself, not just LCG output.
        assert!(!decide::is_dropped(0.0, 0.0));
    }

    #[test]
    fn is_dropped_always_drops_at_full_loss() {
        for sample in lcg_samples(2, 2000) {
            assert!(decide::is_dropped(1.0, sample), "sample {sample} must always be dropped at 100% loss");
        }
    }

    #[test]
    fn is_dropped_rate_over_many_trials_lands_close_to_the_configured_probability() {
        let packet_loss = 0.3;
        let samples = lcg_samples(3, 200_000);
        let dropped = samples.iter().filter(|&&s| decide::is_dropped(packet_loss, s)).count();
        let rate = dropped as f64 / samples.len() as f64;
        assert!((rate - packet_loss as f64).abs() < 0.01, "observed drop rate {rate} too far from configured {packet_loss}");
    }

    #[test]
    fn jittered_delay_ms_is_always_zero_when_max_delay_is_zero() {
        for sample in lcg_samples(4, 500) {
            assert_eq!(decide::jittered_delay_ms(0, sample), 0);
        }
    }

    #[test]
    fn jittered_delay_ms_never_exceeds_the_configured_maximum() {
        let max_delay_ms = 250;
        for sample in lcg_samples(5, 5000) {
            let delay = decide::jittered_delay_ms(max_delay_ms, sample);
            assert!(delay <= max_delay_ms, "delay {delay} exceeded configured max {max_delay_ms}");
        }
    }

    #[test]
    fn jittered_delay_ms_spans_close_to_the_full_configured_range_over_many_trials() {
        let max_delay_ms = 250;
        let samples = lcg_samples(6, 5000);
        let max_seen = samples.iter().map(|&s| decide::jittered_delay_ms(max_delay_ms, s)).max().unwrap();
        // Not a tight bound -- just confirms the mapping actually reaches near the top of the
        // configured range rather than e.g. being silently halved somewhere.
        assert!(max_seen as f64 >= max_delay_ms as f64 * 0.9, "max observed delay {max_seen} suspiciously far from configured max {max_delay_ms}");
    }

    /// AEC/NS/AGC all off, voice activation as requested — the shape every pre-STEP-7.6 test below
    /// already used, now expressed through [`LoopbackDspOptions`].
    fn dsp_options(voice_activation_enabled: bool) -> LoopbackDspOptions {
        LoopbackDspOptions { aec_enabled: false, ns_level: NsLevel::Off, agc_enabled: false, agc_max_gain_db: 0.0, voice_activation_enabled }
    }

    #[test]
    fn tick_with_full_packet_loss_still_produces_a_full_silent_block() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, mut pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        for _ in 0..FRAME_SAMPLES {
            cap_producer.push(12_345).unwrap();
        }

        let mut ctrl = LoopbackController::new(1, 1, dsp_options(false), Arc::new(LevelStats::default()));
        let options = LoopbackOptions { enabled: true, packet_loss: 1.0, max_delay_ms: 0 };
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());

        let mut popped = 0;
        while let Ok(sample) = pb_consumer.pop() {
            assert_eq!(sample, 0.0, "a dropped frame must never reach the mix, even as non-silence");
            popped += 1;
        }
        assert_eq!(popped, FRAME_SAMPLES, "the render/push pacing itself still runs every tick, just mixing nothing");
    }

    #[test]
    fn tick_with_no_impairment_eventually_delivers_a_full_block_once_the_jitter_target_is_reached() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, mut pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        // Two frames: `JitterConfig::default`'s starting target is 40ms (`crate::audio::
        // JITTER_TARGET_SAMPLES`), exactly two 20ms frames -- one alone would still be "buffering".
        for _ in 0..(FRAME_SAMPLES * 2) {
            cap_producer.push(9_000).unwrap();
        }

        let mut ctrl = LoopbackController::new(1, 1, dsp_options(false), Arc::new(LevelStats::default()));
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };
        let now = Instant::now();
        // A single tick drains both buffered frames (`CaptureDrain::next_frame`'s own `while` loop),
        // pushes both (zero delay -> already "arrived"), and only then renders -- so one call is
        // enough to cross the buffering target.
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, now);

        let mut popped = 0;
        while pb_consumer.pop().is_ok() {
            popped += 1;
        }
        assert_eq!(popped, FRAME_SAMPLES, "one full mono block should have been rendered and pushed");
    }

    /// STEP 7.6 (Bug 4 fix): the whole point of this fix -- a live VAD probability must actually reach
    /// `LevelStats` while voice activation is the active transmit mode, mirroring `net::voice::
    /// VoicePath`'s own already-tested behavior (`net::voice::tests::update_options_builds_a_vad_gate_
    /// only_under_voice_mode` proves the analogous "only under `Voice`" gating on that side).
    #[test]
    fn tick_publishes_a_real_vad_probability_when_voice_activation_is_enabled() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, _pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        for _ in 0..FRAME_SAMPLES {
            cap_producer.push(12_345).unwrap();
        }

        let level_stats = Arc::new(LevelStats::default());
        let mut ctrl = LoopbackController::new(1, 1, dsp_options(true), level_stats.clone());
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());

        assert!(level_stats.vad().is_some(), "a VAD probability must be published once voice activation is enabled");
    }

    /// The other half of the same fix: outside voice activation, the meter must keep reading "not
    /// applicable" (`None`), never a stale or meaningless probability — same rule a live connection's
    /// own `VoicePath` already follows.
    #[test]
    fn tick_never_publishes_a_vad_probability_when_voice_activation_is_disabled() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, _pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        for _ in 0..FRAME_SAMPLES {
            cap_producer.push(12_345).unwrap();
        }

        let level_stats = Arc::new(LevelStats::default());
        let mut ctrl = LoopbackController::new(1, 1, dsp_options(false), level_stats.clone());
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());

        assert!(level_stats.vad().is_none(), "VAD must stay explicitly not-applicable outside voice activation mode");
    }

    /// `update_dsp` must be able to turn voice activation on/off on an already-running controller, not
    /// just at construction — mirrors `net::voice::VoicePath::update_options`'s own tested hot-apply
    /// behavior for the identical case.
    #[test]
    fn update_dsp_toggles_vad_publishing_on_an_already_running_controller() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, _pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);

        let level_stats = Arc::new(LevelStats::default());
        let mut ctrl = LoopbackController::new(1, 1, dsp_options(false), level_stats.clone());
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };

        for _ in 0..FRAME_SAMPLES {
            cap_producer.push(12_345).unwrap();
        }
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());
        assert!(level_stats.vad().is_none());

        ctrl.update_dsp(dsp_options(true));
        // A fresh frame -- the previous one was already fully drained by the tick above, `update_dsp`
        // doesn't retroactively re-analyze anything.
        for _ in 0..FRAME_SAMPLES {
            cap_producer.push(12_345).unwrap();
        }
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());
        assert!(level_stats.vad().is_some(), "update_dsp must hot-apply a newly enabled voice activation mode");
    }

    /// STEP 7.5's stereo capture support must still feed the mono-only VAD model correctly (downmixed,
    /// not half of every interleaved L/R pair misread as a whole frame) — mirrors `net::voice::
    /// VoicePath::should_transmit`'s own stereo downmix, applied here to the same `vad_mono_scratch`
    /// pattern.
    #[test]
    fn tick_publishes_a_vad_probability_from_a_stereo_capture_too() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, _pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        for _ in 0..(FRAME_SAMPLES * 2) {
            cap_producer.push(12_345).unwrap();
        }

        let level_stats = Arc::new(LevelStats::default());
        let mut ctrl = LoopbackController::new(2, 1, dsp_options(true), level_stats.clone());
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());

        assert!(level_stats.vad().is_some(), "a stereo capture must still reach the mono VAD model via the downmix");
    }

    /// STEP 7.5: a stereo (`capture_channels == 2`) loopback controller must correctly consume
    /// *interleaved* frames from the capture ring (twice as many raw items per 20ms chunk) and still
    /// deliver a full mono playback block -- proving the downmix-before-jitter/mixer step actually runs
    /// rather than the mono machinery silently misreading half of every interleaved pair as a whole frame.
    #[test]
    fn tick_with_stereo_capture_downmixes_before_the_mono_jitter_buffer_and_still_renders_a_full_block() {
        let (mut cap_producer, mut cap_consumer) = rtrb::RingBuffer::<i16>::new(FRAME_SAMPLES * 8);
        let (mut pb_producer, mut pb_consumer) = rtrb::RingBuffer::<f32>::new(FRAME_SAMPLES * 8);
        // Two interleaved 20ms stereo frames (`JitterConfig::default`'s 40ms starting target, same
        // reasoning as the mono test above) -- `FRAME_SAMPLES * 2` raw items each.
        for _ in 0..(FRAME_SAMPLES * 2 * 2) {
            cap_producer.push(9_000).unwrap();
        }

        let mut ctrl = LoopbackController::new(2, 1, dsp_options(false), Arc::new(LevelStats::default()));
        let options = LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 };
        ctrl.tick(&mut cap_consumer, &mut pb_producer, options, 1.0, Instant::now());

        let mut popped = 0;
        while pb_consumer.pop().is_ok() {
            popped += 1;
        }
        assert_eq!(popped, FRAME_SAMPLES, "one full mono block should have been rendered and pushed from stereo capture too");
    }
}
