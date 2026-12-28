//! "Try it" of positional audio (STEP 15): a voice that says where it is, from there, to choose the sound profile by. It
//! needs neither a game nor a server.

use std::f32::consts::{FRAC_PI_2, PI};
use std::io::Cursor;
use std::num::NonZero;
use std::time::Duration;

use rodio::{DeviceSinkBuilder, DeviceSinkError, MixerDeviceSink, Source};

use crate::audio::convert::{StereoSample, stereo_to_interleaved};
use crate::audio::head::PlacedVoice;
use crate::audio::levels::OutputVolume;
use crate::audio::position::{Latest, Place, PositionalAudio, SAME_PLACE};
use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};

/// `assets/demo/README.md` says where it comes from. 48 kHz, mono.
const RECORDING: &[u8] = include_bytes!("../../assets/demo/directions.ogg");

/// From where the voice speaks in each quarter of the recording, as it says: in front, on the right, behind, on the left.
const AZIMUTHS: [f32; 4] = [0.0, FRAC_PI_2, PI, -FRAC_PI_2];

/// Plays the voice, over and over, until it is dropped.
pub struct Demo {
    _sink: MixerDeviceSink,
}

impl Demo {
    /// On `device`, beside the voices of a connection. Changed settings are heard at once, also while positional audio is off.
    pub fn start(device: cpal::Device, settings: PositionalAudio, volume: OutputVolume) -> Result<Self, DeviceSinkError> {
        let mut sink = DeviceSinkBuilder::from_device(device)?.open_stream()?;
        sink.log_on_drop(false);
        let channels = sink.config().channel_count();
        sink.mixer().add(DemoVoice::new(settings, volume, channels));
        Ok(Self { _sink: sink })
    }
}

struct DemoVoice {
    recording: Vec<StereoSample<f32>>,
    /// Where the next block of the recording starts.
    next: usize,
    settings: Latest,
    volume: OutputVolume,
    voice: PlacedVoice,
    block: Vec<StereoSample<f32>>,
    /// The latest block as the device wants it, and how much of it has been played.
    interleaved: Vec<f32>,
    played: usize,
    channels: NonZero<u16>,
}

impl DemoVoice {
    fn new(settings: PositionalAudio, volume: OutputVolume, channels: NonZero<u16>) -> Self {
        let recording = rodio::Decoder::new(Cursor::new(RECORDING)).map(|sound| sound.map(|sample| [sample; 2]).collect());
        Self {
            // The file is part of the program, and a test decodes it.
            recording: recording.unwrap_or_default(),
            next: 0,
            settings: Latest::new(settings),
            volume,
            voice: PlacedVoice::new(FRAME_SAMPLES),
            block: vec![[0.0; 2]; FRAME_SAMPLES],
            interleaved: Vec::with_capacity(FRAME_SAMPLES * usize::from(channels.get())),
            played: 0,
            channels,
        }
    }

    fn render(&mut self) {
        self.settings.update();
        let end = (self.next + FRAME_SAMPLES).min(self.recording.len());
        let quarter = self.next * AZIMUTHS.len() / self.recording.len().max(1);
        let place = Place { distance: SAME_PLACE, azimuth: AZIMUTHS[quarter.min(AZIMUTHS.len() - 1)], elevation: 0.0 };
        let filter = self.settings.rendering().filter(place, usize::from(self.channels.get()));
        let volume = self.volume.value();
        self.block.fill([0.0; 2]);
        self.voice.render(&self.recording[self.next..end], Some(filter), &mut self.block);
        for sides in &mut self.block {
            *sides = sides.map(|sample| (sample * volume).clamp(-1.0, 1.0));
        }
        stereo_to_interleaved(&self.block, usize::from(self.channels.get()), &mut self.interleaved);
        self.played = 0;
        self.next = if end == self.recording.len() { 0 } else { end };
    }
}

impl Iterator for DemoVoice {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.played == self.interleaved.len() {
            self.render();
        }
        let sample = self.interleaved.get(self.played).copied();
        self.played += 1;
        sample
    }
}

impl Source for DemoVoice {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> NonZero<u16> {
        self.channels
    }

    fn sample_rate(&self) -> NonZero<u32> {
        const { NonZero::new(SAMPLE_RATE).unwrap() }
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_voice_goes_around_and_starts_again() {
        let sound = rodio::Decoder::new(Cursor::new(RECORDING)).unwrap();
        assert_eq!((sound.sample_rate().get(), sound.channels().get()), (SAMPLE_RATE, 1));
        let mut demo = DemoVoice::new(PositionalAudio::default(), OutputVolume::default(), NonZero::new(2).unwrap());
        let quarter = demo.recording.len() / 4;
        for round in 0..2 {
            let powers = [(); 4].map(|()| {
                let mut powers = [0.0_f32; 2];
                for _ in 0..quarter {
                    for power in &mut powers {
                        *power += demo.next().unwrap().powi(2);
                    }
                }
                powers
            });
            let [front, right, behind, left] = powers.map(|[left, right]| right / left);
            assert!((0.5..2.0).contains(&front) && (0.5..2.0).contains(&behind), "{round}: {powers:?}");
            assert!(right > 2.0 && left < 0.5, "{round}: {powers:?}");
        }
    }

    #[test]
    fn playing_allocates_nothing() {
        let mut demo = DemoVoice::new(PositionalAudio::default(), OutputVolume::default(), NonZero::new(6).unwrap());
        demo.next();
        let (allocations, last) = crate::alloc_count::count(|| (0..FRAME_SAMPLES * 6 * 5).map_while(|_| demo.next()).count());
        assert_eq!((allocations, last), (0, FRAME_SAMPLES * 6 * 5));
    }
}
