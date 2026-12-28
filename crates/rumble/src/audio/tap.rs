//! Takes the voices for a recording on their way to the loudspeaker and to the server.
//!
//! This runs where the sound must not wait: a [`Tap`] neither allocates nor locks nor blocks. It copies into a ring that is
//! allocated once, and what finds the ring full is left out and counted.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::convert::{saturate_to_i16, StereoSample};
use super::{FRAME_SAMPLES, SAMPLE_RATE};

/// How many blocks may wait for the disk: 4 s of ten people talking at once, about 8 MB.
const WAITING_BLOCKS: usize = 2048;

/// How far a voice may be from the clock before it is put right, in samples: 100 ms, as upstream.
const MAX_DRIFT: u64 = SAMPLE_RATE as u64 / 10;

/// Up to 20 ms of one voice.
pub struct Block {
    /// The session of whoever talks.
    pub session: u32,
    /// When it begins, in samples since the start of the recording.
    pub start: u64,
    /// How many [`Tap::note`]s came before it.
    pub notes: u64,
    length: usize,
    samples: [StereoSample<i16>; FRAME_SAMPLES],
}

impl Block {
    fn new(session: u32, start: u64, notes: u64) -> Self {
        Self { session, start, notes, length: 0, samples: [[0; 2]; FRAME_SAMPLES] }
    }

    pub fn samples(&self) -> &[StereoSample<i16>] {
        &self.samples[..self.length]
    }

    /// Adds a sample. Without room for it, it is left out.
    pub fn push(&mut self, sample: StereoSample<i16>) {
        if let Some(slot) = self.samples.get_mut(self.length) {
            *slot = sample;
            self.length += 1;
        }
    }

    /// Like [`Self::push`], for a sample as the mixer has it.
    pub fn push_mixed(&mut self, sample: StereoSample<f32>) {
        self.push(sample.map(saturate_to_i16));
    }
}

/// How much sound was left out because the disk did not keep up.
#[derive(Debug, Clone, Default)]
pub struct LeftOut(Arc<AtomicU64>);

impl LeftOut {
    fn add(&self, samples: usize) {
        self.0.fetch_add(samples as u64, Ordering::Relaxed);
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.0.load(Ordering::Relaxed) as f64 / f64::from(SAMPLE_RATE))
    }
}

/// The end of the ring that the voices go into.
pub struct Tap {
    blocks: rtrb::Producer<Block>,
    left_out: LeftOut,
    begun: Instant,
    /// Where the next block of what is heard begins.
    heard: u64,
    /// Where the local user's voice goes on, `None` while they are silent.
    own: Option<u64>,
    notes: u64,
}

impl Tap {
    /// A tap for a recording that begins at `begun`, with the other end of its ring.
    pub fn new(begun: Instant) -> (Self, rtrb::Consumer<Block>, LeftOut) {
        Self::with_room_for(WAITING_BLOCKS, begun)
    }

    fn with_room_for(blocks: usize, begun: Instant) -> (Self, rtrb::Consumer<Block>, LeftOut) {
        let (producer, consumer) = rtrb::RingBuffer::new(blocks);
        let left_out = LeftOut::default();
        (Self { blocks: producer, left_out: left_out.clone(), begun, heard: 0, own: None, notes: 0 }, consumer, left_out)
    }

    /// Something about the people changes here, which the writer hears of on another way: the blocks before it are of the
    /// old state and those after it of the new one.
    pub fn note(&mut self) {
        self.notes += 1;
    }

    /// Whether nobody takes the blocks any more.
    pub fn is_abandoned(&self) -> bool {
        self.blocks.is_abandoned()
    }

    /// Where the next `length` samples that are heard begin. All who are heard together share it, so they stay aligned.
    pub fn next_heard(&mut self, length: usize, now: Instant) -> u64 {
        let start = kept_to_the_clock(self.heard, samples_since(self.begun, now));
        self.heard = start + length as u64;
        start
    }

    /// An empty block for `session`, to be filled and given to [`Self::keep`].
    pub fn block(&self, session: u32, start: u64) -> Block {
        Block::new(session, start, self.notes)
    }

    pub fn keep(&mut self, block: Block) {
        if block.length == 0 {
            return;
        }
        if let Err(rtrb::PushError::Full(block)) = self.blocks.push(block) {
            self.left_out.add(block.length);
        }
    }

    /// Keeps a packet of the local user's voice, which has just been captured. `is_last` tells the end of a speech.
    pub fn keep_own(&mut self, session: u32, interleaved: &[i16], channels: usize, is_last: bool, now: Instant) {
        let length = (interleaved.len() / channels) as u64;
        let captured_at = samples_since(self.begun, now).saturating_sub(length);
        let start = self.own.map_or(captured_at, |own| kept_to_the_clock(own, captured_at));
        self.own = (!is_last).then_some(start + length);
        let chunks = interleaved.chunks(FRAME_SAMPLES * channels);
        for (start, chunk) in (start..).step_by(FRAME_SAMPLES).zip(chunks) {
            let mut block = Block::new(session, start, self.notes);
            for sample in chunk.chunks_exact(channels) {
                block.push([sample[0], *sample.last().expect("a chunk has a sample for each channel")]);
            }
            self.keep(block);
        }
    }
}

/// `position`, or `clock` if they are too far apart.
fn kept_to_the_clock(position: u64, clock: u64) -> u64 {
    if position.abs_diff(clock) > MAX_DRIFT { clock } else { position }
}

/// How many samples the time from `begun` to `now` has.
pub fn samples_since(begun: Instant, now: Instant) -> u64 {
    (now.saturating_duration_since(begun).as_micros() * u128::from(SAMPLE_RATE) / 1_000_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_count;

    fn at(begun: Instant, millis: u64) -> Instant {
        begun + Duration::from_millis(millis)
    }

    #[test]
    fn what_is_heard_follows_the_blocks_and_not_the_jitter_of_the_clock() {
        let begun = Instant::now();
        let (mut tap, _blocks, _) = Tap::new(begun);
        assert_eq!(tap.next_heard(960, at(begun, 5)), 0);
        assert_eq!(tap.next_heard(960, at(begun, 60)), 960);
        assert_eq!(tap.next_heard(960, at(begun, 60)), 1920);
        assert_eq!(tap.next_heard(960, at(begun, 1000)), 48_000, "playback stood still");
        assert_eq!(tap.next_heard(960, at(begun, 1020)), 48_960);
    }

    #[test]
    fn my_voice_begins_by_the_clock_and_is_continuous_until_its_end() {
        let begun = Instant::now();
        let (mut tap, mut blocks, _) = Tap::new(begun);
        let packet = [3; 2880];
        tap.keep_own(7, &packet, 1, false, at(begun, 1060));
        tap.keep_own(7, &packet[..960], 1, true, at(begun, 1100));
        tap.keep_own(7, &packet[..960], 2, false, at(begun, 1110));
        let mut kept = Vec::new();
        while let Ok(block) = blocks.pop() {
            assert!(block.session == 7 && block.samples().iter().all(|sample| *sample == [3, 3]));
            kept.push((block.start, block.samples().len()));
        }
        assert_eq!(kept, [(48_000, 960), (48_960, 960), (49_920, 960), (50_880, 960), (52_800, 480)]);
    }

    #[test]
    fn a_full_ring_loses_sound_and_says_how_much() {
        let (mut tap, mut blocks, left_out) = Tap::with_room_for(2, Instant::now());
        for start in 0..5 {
            let mut block = tap.block(1, start * 960);
            (0..960).for_each(|_| block.push_mixed([2.0, -0.5]));
            block.push([1, 1]);
            tap.keep(block);
        }
        assert_eq!(left_out.duration(), Duration::from_millis(60));
        let first = blocks.pop().expect("the first is there");
        assert_eq!((first.start, first.samples().len(), first.samples()[0]), (0, 960, [i16::MAX, -16_383]));
        assert!(!tap.is_abandoned());
        drop(blocks);
        assert!(tap.is_abandoned());
    }

    #[test]
    fn it_allocates_nothing() {
        let begun = Instant::now();
        let (mut tap, _blocks, _) = Tap::with_room_for(4, begun);
        let packet = [1; 960];
        let (allocations, ()) = alloc_count::count(|| {
            for round in 0..10 {
                let start = tap.next_heard(960, at(begun, round * 20));
                let block = tap.block(1, start);
                tap.keep(block);
                tap.keep_own(2, &packet, 1, false, at(begun, round * 20));
            }
        });
        assert_eq!(allocations, 0);
    }
}
