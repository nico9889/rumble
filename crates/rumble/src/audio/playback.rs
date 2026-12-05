//! Builds the `cpal` output stream and its realtime-safe boundary into the rest of the app. Not
//! unit-testable (needs a real audio device — see `device.rs`'s doc); kept as thin as possible.
//!
//! **Realtime safety**: the output callback only pops from an already-allocated `rtrb::Consumer` and
//! zero-fills any underrun — no allocation, no lock, no blocking, and (crucially) no `Vec<i16>`/`f32`
//! frame is ever dropped on this thread, since the ring only ever holds plain `f32` samples.

use std::sync::Arc;

use cpal::traits::{DeviceTrait, StreamTrait};
use rtrb::{Producer, RingBuffer};

use crate::audio::device::{self, AudioError};
use crate::audio::recovery::StreamHealth;

/// One playback ring buffer's capacity, in samples (post-interleaving, i.e. already multiplied by the
/// device's channel count) — sized generously (`PLAYBACK_RING_MS`) since the net thread's pump paces
/// itself to the device's actual drain rate (see `net::voice`'s render tick) rather than relying on
/// this bound for correctness.
pub const PLAYBACK_RING_MS: usize = 250;

/// Opens `device` at [`crate::audio::SAMPLE_RATE`] and starts playing immediately — `audio::
/// AudioController` is the only caller, passing either the system default or a user-picked device
/// (STEP 7.1's "Dispositivi audio" settings page). Returns the live `cpal::Stream` (must be kept alive by
/// the caller — dropping it stops playback), the ring producer the network thread pushes mixed audio
/// into, and the device's channel count (needed to size each render block correctly).
///
/// `health` (upstream Mumble PR #7134 port, see `audio::recovery`) is fed from both callbacks so
/// `AudioController` can tell when this stream died and needs reopening.
pub fn build_output_stream_on(device: cpal::Device, health: Arc<StreamHealth>) -> Result<(cpal::Stream, Producer<f32>, usize), AudioError> {
    let config = device::f32_config_at_sample_rate(&device, "output", true)?;
    let channels = config.channels() as usize;
    let stream_config = config.config();

    let capacity = crate::audio::SAMPLE_RATE as usize / 1000 * PLAYBACK_RING_MS * channels;
    let (producer, mut consumer) = RingBuffer::<f32>::new(capacity);

    let stream = device
        .build_output_stream(
            &stream_config,
            {
                let health = health.clone();
                move |data: &mut [f32], _info: &cpal::OutputCallbackInfo| {
                    health.note_callback();
                    let (_, remainder) = consumer.pop_partial_slice(data);
                    for sample in remainder {
                        *sample = 0.0; // underrun: silence, never stale or uninitialized data
                    }
                }
            },
            move |err: cpal::StreamError| health.note_error("playback", &err),
            None,
        )
        .map_err(AudioError::Build)?;

    stream.play().map_err(AudioError::Play)?;
    Ok((stream, producer, channels))
}
