//! Live level metering (VU meter / VAD visualization, deferred from STEP 7.2's original loopback stage
//! — see `audio::loopback`'s and `ui::audio_wizard`'s module docs for the open note this closes):
//! carries the mic's instantaneous peak amplitude and the VAD's speech probability from wherever they're
//! actually computed (`net::voice::VoicePath::drain_capture`/`should_transmit`, `audio::loopback::
//! LoopbackController::tick` — both run on the dedicated network thread, never the `cpal` callback
//! thread itself, see those modules' own doc) out to the gpui main thread, which polls it on a timer to
//! paint `ui::vu_meter`.
//!
//! **Why atomics, not `Arc<Mutex<LiveStats>>`**: this crate has an established, deliberate preference
//! for plain values over channels/channels over `Arc<Mutex<_>>` for cross-thread config delivery (see
//! `net::voice::VoiceOptions`'s own doc) — but a live meter is a genuinely different shape of problem.
//! Nobody needs to *consume* a level exactly once, in order (which is what a channel gives you); the UI
//! only ever wants "whatever the most recent value is, right now, without waiting" on every poll tick,
//! and the producer (the network thread's pump tick) must never block or allocate to publish one (same
//! realtime-adjacent discipline `audio::capture`/`audio::playback`'s own callbacks document, even though
//! this producer isn't literally the `cpal` callback thread — see the module doc above). A `Mutex` would
//! satisfy correctness but adds a lock a slow/contended UI-side read could make the network thread's own
//! pump tick block on, for a value where a torn/stale read is completely harmless (worst case: the meter
//! shows last tick's level for one more frame). Plain `AtomicU32`/`AtomicBool` with `Relaxed` ordering
//! gives "latest value, never blocks, never allocates" for free — exactly what a meter needs and nothing
//! a `Mutex` would add. `f32` has no atomic type in `std`; storing its bit pattern in an `AtomicU32` and
//! round-tripping via `to_bits`/`from_bits` is lossless for every finite value this module ever stores
//! (peak amplitude and speech probability are both always in `[0.0, 1.0]`, never NaN/infinite).
//!
//! **Single writer per field at any given time, by construction, not by anything in this module**: a
//! live connection's `VoicePath` and the connection-independent `LoopbackController` both hold an
//! `Arc<LevelStats>` reachable from the same `AudioController`, but the network thread's own mutual-exclusion
//! between the two (`ConnectionCommand::SetLoopbackEnabled`'s doc — they already can't run at once, both
//! wanting the same physical capture ring) means this module never has two producers racing the same
//! field. `Relaxed` would tolerate that anyway (each field is independently just "last write wins", no
//! cross-field invariant to preserve), but it's worth noting this isn't relied upon.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// One 20ms frame's peak absolute amplitude, normalized to `[0.0, 1.0]` (`i16::MAX` = full scale) — the
/// same "peak absolute sample value over a short window" convention this crate's own `audio::dsp` module
/// doc already uses when reasoning about levels. Pure and allocation-free, so both producers
/// (`VoicePath::drain_capture`, `LoopbackController::tick`) can call it every frame with no cost beyond
/// the scan itself, and it's directly testable against synthetic sample arrays with no audio device.
pub fn peak_amplitude(pcm: &[i16]) -> f32 {
    let max_abs = pcm.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0) as f32;
    // `i16::MIN.unsigned_abs()` is 32768, one past `i16::MAX` (32767) — clamp rather than let a
    // full-scale-negative frame report a level fractionally above 1.0.
    (max_abs / i16::MAX as f32).min(1.0)
}

/// The live values `ui::vu_meter` polls, shared (behind an `Arc`, never a `Mutex` — see the module doc)
/// between whichever network-thread producer is currently active and every gpui window that wants to
/// show them. Cheap to construct (`Default`), so a session with no audio device at all
/// (`audio::AudioController::open` failing) still gets a harmless all-zero instance rather than needing
/// `Option` plumbed through every caller — see `net::bridge::NetworkBridge::spawn`'s doc for where that
/// normalization happens.
#[derive(Default)]
pub struct LevelStats {
    mic_peak_bits: AtomicU32,
    vad_probability_bits: AtomicU32,
    /// Whether `vad_probability_bits` currently means anything. `false` both before any `Voice`-mode
    /// frame has ever been analyzed *and* whenever the active transmit mode has no VAD at all (`Ptt`/
    /// `Continuous` never construct a `Vad` — see `net::voice::VoicePath::start`'s doc); `audio::
    /// loopback::LoopbackController` follows the identical rule for its own `Voice`-mode-only VAD
    /// reading (STEP 7.6, `LoopbackController`'s own `vad` field doc) — the flag, not a stale
    /// leftover probability, is what tells the UI to show "not applicable" instead of a number that
    /// looks current but isn't.
    vad_meaningful: AtomicBool,
}

impl LevelStats {
    /// Publishes one fresh instantaneous mic peak reading (clamped to `[0.0, 1.0]` — a defensive clamp,
    /// [`peak_amplitude`] already guarantees this range for every real caller). `Relaxed`: see the
    /// module doc for why a torn/stale read here is harmless.
    pub fn set_mic_peak(&self, peak: f32) {
        self.mic_peak_bits.store(peak.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// The most recent mic peak reading — `0.0` if nothing has ever been published (e.g. no audio
    /// device, or capture hasn't produced a frame yet).
    pub fn mic_peak(&self) -> f32 {
        f32::from_bits(self.mic_peak_bits.load(Ordering::Relaxed))
    }

    /// `Some(probability)` publishes a fresh VAD reading; `None` marks it as not currently meaningful
    /// (see [`Self::vad_meaningful`]'s doc) without needing to also write a value — callers switching
    /// into a VAD-less mode call this once at the switch, `VoicePath::drain_capture`'s `Voice` branch
    /// calls `Some(_)` every analyzed frame.
    pub fn set_vad(&self, probability: Option<f32>) {
        match probability {
            Some(p) => {
                self.vad_probability_bits.store(p.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                self.vad_meaningful.store(true, Ordering::Relaxed);
            }
            None => self.vad_meaningful.store(false, Ordering::Relaxed),
        }
    }

    /// `None` when the current transmit mode has no VAD at all (see [`Self::vad_meaningful`]'s doc) —
    /// the UI must render this as "hidden"/"n/a", never as a stale or zero probability that reads as a
    /// real measurement.
    pub fn vad(&self) -> Option<f32> {
        self.vad_meaningful.load(Ordering::Relaxed).then(|| f32::from_bits(self.vad_probability_bits.load(Ordering::Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_amplitude_of_silence_is_zero() {
        assert_eq!(peak_amplitude(&[0, 0, 0]), 0.0);
    }

    #[test]
    fn peak_amplitude_of_empty_slice_is_zero() {
        assert_eq!(peak_amplitude(&[]), 0.0);
    }

    #[test]
    fn peak_amplitude_of_full_scale_positive_is_one() {
        assert_eq!(peak_amplitude(&[i16::MAX]), 1.0);
    }

    #[test]
    fn peak_amplitude_of_full_scale_negative_is_clamped_to_one() {
        // i16::MIN.unsigned_abs() is 32768, one past i16::MAX -- must clamp, not overshoot past 1.0.
        let level = peak_amplitude(&[i16::MIN]);
        assert_eq!(level, 1.0);
    }

    #[test]
    fn peak_amplitude_picks_the_largest_magnitude_regardless_of_sign_or_position() {
        assert_eq!(peak_amplitude(&[10, -20_000, 5, 100]), peak_amplitude(&[20_000]));
    }

    #[test]
    fn peak_amplitude_is_roughly_proportional_to_amplitude() {
        let quiet = peak_amplitude(&[1_000]);
        let loud = peak_amplitude(&[20_000]);
        assert!(quiet < loud);
    }

    #[test]
    fn level_stats_defaults_to_zero_mic_peak_and_no_meaningful_vad() {
        let stats = LevelStats::default();
        assert_eq!(stats.mic_peak(), 0.0);
        assert_eq!(stats.vad(), None);
    }

    #[test]
    fn level_stats_mic_peak_round_trips() {
        let stats = LevelStats::default();
        stats.set_mic_peak(0.42);
        assert_eq!(stats.mic_peak(), 0.42);
    }

    #[test]
    fn level_stats_mic_peak_is_clamped_on_write() {
        let stats = LevelStats::default();
        stats.set_mic_peak(1.5);
        assert_eq!(stats.mic_peak(), 1.0);
        stats.set_mic_peak(-0.5);
        assert_eq!(stats.mic_peak(), 0.0);
    }

    #[test]
    fn level_stats_vad_round_trips_when_meaningful() {
        let stats = LevelStats::default();
        stats.set_vad(Some(0.75));
        assert_eq!(stats.vad(), Some(0.75));
    }

    #[test]
    fn level_stats_vad_none_clears_meaningful_flag_without_needing_a_value() {
        let stats = LevelStats::default();
        stats.set_vad(Some(0.9));
        assert_eq!(stats.vad(), Some(0.9));
        stats.set_vad(None);
        assert_eq!(stats.vad(), None, "a mode switch away from Voice must hide the stale probability, not just leave it readable");
    }
}
