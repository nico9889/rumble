//! Builds the `cpal` input stream and its realtime-safe boundary into the rest of the app, plus
//! [`CaptureDrain`] (pure, testable against a real `rtrb::RingBuffer` — no device needed).
//!
//! **Realtime safety**: the input callback downmixes to mono, or (STEP 7.5) takes/duplicates a
//! stereo pair (plain arithmetic on the callback's own borrowed slice) and pushes the result one raw
//! `i16` at a time into an already-allocated `rtrb::Producer` — no allocation, no lock, no blocking. A
//! full ring silently drops the overflow sample (an overrun); there is nothing to *deallocate* on this
//! thread either way, since `i16` pushes never move a heap value.
//!
//! **STEP 7.5 — stereo capture**: the ring's raw `i16` items are interleaved per [`CaptureChannels`]
//! (1 item per audio sample for `Mono`, 2 — L then R — for `Stereo`), never per the *device's own*
//! channel count, which only matters at the moment a device frame is converted (see
//! [`ring_samples_for_frame`]'s doc). A device that only offers one channel still fills both sides of a
//! `Stereo` ring by duplicating that channel — the caller (`audio::AudioController`) surfaces this fact
//! (`CaptureStreamInfo::duplicated_from_mono`) so the settings UI can warn that this isn't real stereo
//! separation.

use std::sync::Arc;

use cpal::traits::{DeviceTrait, StreamTrait};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::{Deserialize, Serialize};

use crate::audio::device::{self, AudioError};
use crate::audio::recovery::StreamHealth;
use crate::audio::{FRAME_SAMPLES, convert};

/// Matches `playback::PLAYBACK_RING_MS`'s reasoning: generous, since the net thread's drain paces
/// itself against whatever the capture device actually produces rather than relying on this bound.
pub const CAPTURE_RING_MS: usize = 250;

/// User-selectable capture channel count (STEP 7.5, `state::settings::Settings::capture_channels`) —
/// default `Mono`, this app's only behavior before this STEP. Deliberately independent of the actual
/// capture device's own channel count: selecting `Stereo` on a mono-only device duplicates the single
/// channel into both L/R (see [`ring_samples_for_frame`]) rather than being rejected or silently
/// downgraded back to `Mono` — the user asked for this explicitly (a duplicated signal is still what
/// they asked to hear/record on both channels, just with a warning that it isn't real stereo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CaptureChannels {
    #[default]
    Mono,
    Stereo,
}

impl CaptureChannels {
    /// How many raw `i16` items one audio sample occupies in the capture ring — `1` or `2`, never the
    /// device's own channel count.
    pub fn count(self) -> usize {
        match self {
            CaptureChannels::Mono => 1,
            CaptureChannels::Stereo => 2,
        }
    }
}

/// What one device-native frame becomes in the capture ring, per [`ring_samples_for_frame`] — either
/// exactly matches [`CaptureChannels::count`] for the mode that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingFrame {
    Mono(i16),
    Stereo(i16, i16),
}

/// Converts one device-native interleaved frame (`frame.len() == device_channels`) into the sample(s)
/// pushed into the capture ring this tick, given the selected [`CaptureChannels`]. Pure — no device, no
/// allocation — so this is exercised directly by unit tests; the realtime callback in
/// [`build_input_stream_on`] just calls it once per `chunks_exact(device_channels)` frame.
///
/// - `Mono`: unchanged pre-STEP-7.5 behavior — averages every device channel down to one sample,
///   whatever the device's real channel count.
/// - `Stereo` on a device with >= 2 channels: the first two device channels become L/R verbatim (any
///   channels past the second are ignored, same "first two" convention `mumble`'s own upstream capture
///   never had to make since it was always mono).
/// - `Stereo` on a 1-channel device: that one channel is duplicated into both L and R — a real signal
///   on both channels, but with zero stereo separation (the caller surfaces this as a warning, see
///   [`CaptureStreamInfo::duplicated_from_mono`]).
pub fn ring_samples_for_frame(frame: &[f32], device_channels: usize, mode: CaptureChannels) -> RingFrame {
    match mode {
        CaptureChannels::Mono => {
            let mono = frame.iter().sum::<f32>() / device_channels as f32;
            RingFrame::Mono(convert::saturate_to_i16(mono))
        }
        CaptureChannels::Stereo => {
            if device_channels >= 2 {
                RingFrame::Stereo(convert::saturate_to_i16(frame[0]), convert::saturate_to_i16(frame[1]))
            } else {
                let mono = convert::saturate_to_i16(frame.first().copied().unwrap_or(0.0));
                RingFrame::Stereo(mono, mono)
            }
        }
    }
}

/// Puts one frame into the ring, or drops it whole when it does not fit: half of a stereo frame would swap the two sides
/// of everything after it.
fn push_frame(producer: &mut Producer<i16>, frame: RingFrame) {
    let _ = match frame {
        RingFrame::Mono(sample) => producer.push_entire_slice(&[sample]),
        RingFrame::Stereo(left, right) => producer.push_entire_slice(&[left, right]),
    };
}

/// What a freshly opened capture stream reports back to `audio::AudioController` — how many raw `i16`
/// items the ring actually carries per audio sample (`mode.count()`, restated here so a caller doesn't
/// need to keep `mode` around separately) and whether `Stereo` had to fall back to duplicating a mono
/// device (see [`ring_samples_for_frame`]'s doc).
pub struct CaptureStreamInfo {
    pub channels: usize,
    pub duplicated_from_mono: bool,
}

/// Opens `device` at [`crate::audio::SAMPLE_RATE`] and starts capturing immediately — `audio::
/// AudioController` is the only caller, passing either the system default or a user-picked device
/// (STEP 7.1's "Dispositivi audio" settings page). Returns the live `cpal::Stream` (must be kept alive —
/// dropping it stops capture), the ring consumer the network thread drains via [`CaptureDrain`], and
/// [`CaptureStreamInfo`] describing what actually ended up in the ring (STEP 7.5).
///
/// `health` (upstream Mumble PR #7134 port, see `audio::recovery`) is fed from both callbacks so
/// `AudioController` can tell when this stream died and needs reopening.
pub fn build_input_stream_on(
    device: cpal::Device,
    mode: CaptureChannels,
    health: Arc<StreamHealth>,
) -> Result<(cpal::Stream, Consumer<i16>, CaptureStreamInfo), AudioError> {
    let emit_channels = mode.count();
    let config = device::f32_config_at_sample_rate(&device, "input", false, emit_channels as u16)?;
    let device_channels = config.channels() as usize;
    let stream_config = config.config();

    // A sound server gives a mono microphone two channels if asked; its default configuration tells how many it has.
    let is_mono = device_channels < 2 || device.default_input_config().is_ok_and(|default| default.channels() < 2);
    let duplicated_from_mono = mode == CaptureChannels::Stereo && is_mono;

    let capacity = crate::audio::SAMPLE_RATE as usize / 1000 * CAPTURE_RING_MS * emit_channels;
    let (mut producer, consumer) = RingBuffer::<i16>::new(capacity);

    let stream = device
        .build_input_stream(
            stream_config,
            {
                let health = health.clone();
                move |data: &[f32], _info: &cpal::InputCallbackInfo| {
                    health.note_callback();
                    for frame in data.chunks_exact(device_channels) {
                        push_frame(&mut producer, ring_samples_for_frame(frame, device_channels, mode));
                    }
                }
            },
            move |err: cpal::Error| health.note_error("capture", &err),
            None,
        )
        .map_err(AudioError::Build)?;

    stream.play().map_err(AudioError::Play)?;
    Ok((stream, consumer, CaptureStreamInfo { channels: emit_channels, duplicated_from_mono }))
}

/// Pops whole [`FRAME_SAMPLES`]-sized frames out of a capture ring, one Opus frame's worth
/// ([`crate::audio::FRAME_MS`]) at a time, keeping any partial tail for the next call.
///
/// **STEP 7.5**: `FRAME_SAMPLES` is a *time-based* (per-channel) sample count, unchanged by
/// `channels` — a "frame" here is `FRAME_SAMPLES * channels` raw interleaved `i16` items, fixed at
/// construction time (matching this connection's capture channel count for its whole lifetime, same
/// "fixed for the connection" precedent as `net::voice::VoicePath::packet_samples`).
pub struct CaptureDrain {
    partial: Vec<i16>,
    channels: usize,
}

impl CaptureDrain {
    /// `channels` is `1` for mono, `2` for stereo (see [`CaptureChannels::count`]) — clamped to at
    /// least `1` defensively, since a `0` would make [`Self::frame_len`] a permanently-satisfied `0`
    /// and every call trivially "succeed" with an empty frame.
    pub fn new(channels: usize) -> Self {
        Self { partial: Vec::new(), channels: channels.max(1) }
    }

    fn frame_len(&self) -> usize {
        FRAME_SAMPLES * self.channels
    }

    /// Pops one full frame into `frame` (cleared first, reused across calls — no allocation once
    /// warmed up) if the ring has enough samples ready; otherwise leaves `frame` untouched and
    /// returns `false`. Whatever was popped past a full frame's worth stays buffered for next time.
    pub fn next_frame(&mut self, ring: &mut Consumer<i16>, frame: &mut Vec<i16>) -> bool {
        while self.partial.len() < self.frame_len() {
            match ring.pop() {
                Ok(sample) => self.partial.push(sample),
                Err(_) => return false,
            }
        }
        frame.clear();
        frame.append(&mut self.partial);
        true
    }

    /// Forgets the partial frame.
    pub fn clear(&mut self) {
        self.partial.clear();
    }

    /// Zero-pads whatever partial samples are currently buffered up to a full frame — used to emit a
    /// PTT-release terminator immediately instead of waiting for the next frame boundary. Returns
    /// `false` (leaving `frame` untouched) if nothing at all is buffered.
    pub fn flush_padded(&mut self, frame: &mut Vec<i16>) -> bool {
        if self.partial.is_empty() {
            return false;
        }
        frame.clear();
        frame.append(&mut self.partial);
        frame.resize(self.frame_len(), 0);
        true
    }
}

/// Drops every sample currently buffered in the capture ring, keeping whole interleaved frames
/// (`channels` samples each) so a stereo ring stays L/R-aligned. Called when a connection's voice path
/// starts (review M9): the ring fills while disconnected (the capture stream runs for the app's whole
/// lifetime) and that stale audio must never be transmitted. Returns how many samples were dropped.
pub fn discard_buffered(ring: &mut Consumer<i16>, channels: usize) -> usize {
    let channels = channels.max(1);
    let available = ring.slots();
    let n = available - available % channels;
    match ring.read_chunk(n) {
        Ok(chunk) => {
            chunk.commit_all();
            n
        }
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discard_buffered_empties_the_ring_in_whole_frames() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(16);
        for sample in 0..7 {
            producer.push(sample).unwrap();
        }
        assert_eq!(discard_buffered(&mut consumer, 2), 6, "an odd trailing sample is a half frame and stays");
        assert_eq!(consumer.pop().ok(), Some(6));
        assert_eq!(discard_buffered(&mut consumer, 1), 0);
        producer.push(1).unwrap();
        assert_eq!(discard_buffered(&mut consumer, 1), 1);
        assert!(consumer.is_empty());
    }

    #[test]
    fn a_stereo_frame_that_does_not_fit_is_dropped_whole() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(3);
        push_frame(&mut producer, RingFrame::Stereo(1, -1));
        push_frame(&mut producer, RingFrame::Stereo(2, -2));
        assert_eq!((consumer.pop(), consumer.pop()), (Ok(1), Ok(-1)));
        push_frame(&mut producer, RingFrame::Stereo(3, -3));
        assert_eq!((consumer.pop(), consumer.pop()), (Ok(3), Ok(-3)), "left stays left");
        assert!(consumer.is_empty());
    }

    #[test]
    fn two_and_a_half_frames_in_yields_two_frames_out_with_the_tail_retained() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(FRAME_SAMPLES * 4);
        let samples: Vec<i16> = (0..(FRAME_SAMPLES * 2 + FRAME_SAMPLES / 2) as i16).collect();
        for s in &samples {
            producer.push(*s).unwrap();
        }

        let mut drain = CaptureDrain::new(1);
        let mut frame = Vec::new();

        assert!(drain.next_frame(&mut consumer, &mut frame));
        assert_eq!(frame, samples[..FRAME_SAMPLES]);

        assert!(drain.next_frame(&mut consumer, &mut frame));
        assert_eq!(frame, samples[FRAME_SAMPLES..FRAME_SAMPLES * 2]);

        // Only half a frame left -- not enough for a third full frame.
        assert!(!drain.next_frame(&mut consumer, &mut frame));
        assert_eq!(drain.partial.len(), FRAME_SAMPLES / 2);
    }

    #[test]
    fn flush_padded_zero_pads_the_tail_to_exactly_frame_samples() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(FRAME_SAMPLES);
        for s in 0..10i16 {
            producer.push(s).unwrap();
        }

        let mut drain = CaptureDrain::new(1);
        let mut frame = Vec::new();
        assert!(!drain.next_frame(&mut consumer, &mut frame), "not a full frame yet");

        assert!(drain.flush_padded(&mut frame));
        assert_eq!(frame.len(), FRAME_SAMPLES);
        assert_eq!(&frame[..10], &(0..10i16).collect::<Vec<_>>()[..]);
        assert!(frame[10..].iter().all(|&s| s == 0));
    }

    #[test]
    fn flush_padded_is_false_when_nothing_is_buffered() {
        let mut drain = CaptureDrain::new(1);
        let mut frame = vec![42]; // pre-existing content must be left alone
        assert!(!drain.flush_padded(&mut frame));
        assert_eq!(frame, vec![42]);
    }

    /// STEP 7.5: a stereo `CaptureDrain` must wait for `FRAME_SAMPLES * 2` raw (interleaved) items, not
    /// `FRAME_SAMPLES` -- otherwise it would hand back half a real 20ms chunk and desync L/R.
    #[test]
    fn stereo_drain_waits_for_twice_the_raw_samples_and_yields_interleaved_pairs() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(FRAME_SAMPLES * 4);
        let mut drain = CaptureDrain::new(2);
        let mut frame = Vec::new();

        // Only `FRAME_SAMPLES` raw items pushed -- would be a whole frame for a *mono* drain, but is
        // only half an interleaved stereo one.
        for s in 0..FRAME_SAMPLES as i16 {
            producer.push(s).unwrap();
        }
        assert!(!drain.next_frame(&mut consumer, &mut frame), "half an interleaved frame must not be enough");

        // The other half arrives: now there's exactly one full interleaved stereo frame buffered.
        for s in (FRAME_SAMPLES as i16)..(FRAME_SAMPLES * 2) as i16 {
            producer.push(s).unwrap();
        }
        producer.push(9999).unwrap(); // one extra raw item, left in the ring once the frame above is full

        assert!(drain.next_frame(&mut consumer, &mut frame));
        assert_eq!(frame, (0..(FRAME_SAMPLES * 2) as i16).collect::<Vec<_>>());

        // The extra raw item was never popped (the frame above was already complete without it) --
        // still sitting in the ring, not yet in `partial`. A further call starts pulling it in.
        assert!(!drain.next_frame(&mut consumer, &mut frame));
        assert_eq!(drain.partial, vec![9999]);
    }

    #[test]
    fn stereo_flush_padded_zero_pads_to_the_full_interleaved_length() {
        let (mut producer, mut consumer) = RingBuffer::<i16>::new(FRAME_SAMPLES * 2);
        producer.push(1).unwrap();
        producer.push(2).unwrap();
        producer.push(3).unwrap();

        let mut drain = CaptureDrain::new(2);
        let mut frame = Vec::new();
        assert!(!drain.next_frame(&mut consumer, &mut frame));

        assert!(drain.flush_padded(&mut frame));
        assert_eq!(frame.len(), FRAME_SAMPLES * 2);
        assert_eq!(&frame[..3], &[1, 2, 3]);
        assert!(frame[3..].iter().all(|&s| s == 0));
    }

    #[test]
    fn ring_samples_for_frame_mono_mode_averages_every_device_channel() {
        match ring_samples_for_frame(&[1.0, 0.0], 2, CaptureChannels::Mono) {
            RingFrame::Mono(sample) => assert_eq!(sample, convert::saturate_to_i16(0.5)),
            other => panic!("expected Mono, got {other:?}"),
        }
    }

    #[test]
    fn ring_samples_for_frame_stereo_mode_on_a_multichannel_device_takes_the_first_two_channels() {
        match ring_samples_for_frame(&[0.5, -0.5, 0.25], 3, CaptureChannels::Stereo) {
            RingFrame::Stereo(l, r) => {
                assert_eq!(l, convert::saturate_to_i16(0.5));
                assert_eq!(r, convert::saturate_to_i16(-0.5));
            }
            other => panic!("expected Stereo, got {other:?}"),
        }
    }

    #[test]
    fn ring_samples_for_frame_stereo_mode_on_a_mono_device_duplicates_the_one_channel() {
        match ring_samples_for_frame(&[0.75], 1, CaptureChannels::Stereo) {
            RingFrame::Stereo(l, r) => {
                assert_eq!(l, convert::saturate_to_i16(0.75));
                assert_eq!(r, convert::saturate_to_i16(0.75));
            }
            other => panic!("expected Stereo, got {other:?}"),
        }
    }
}
