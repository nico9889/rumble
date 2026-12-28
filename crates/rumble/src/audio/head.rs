//! Lets a voice come from a direction with headphones: each ear gets it as it would arrive there, a little later on the far
//! side and with the pitches that head and ears let through from that direction (STEP 15).
//!
//! The filters are measured ones. `assets/head_profiles/README.md` says where they come from and how the files are made.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::audio::convert::StereoSample;

/// The length of a filter.
const TAPS: usize = 64;
/// The longest delay of an ear, in samples: 1 ms. The largest one of the profiles is 0.8 ms.
const MAX_DELAY: usize = 48;
/// How many samples before a block its first sample needs.
const PAST: usize = TAPS - 1 + MAX_DELAY;

/// The directions of a profile: from below, upward in steps of 15 degrees, and clockwise from the front in steps of 7.5.
const ELEVATIONS: usize = 13;
const AZIMUTHS: usize = 48;
const DIRECTIONS: usize = ELEVATIONS * AZIMUTHS;
/// Both ears, a delay of two bytes and [`TAPS`] values of two bytes.
const PROFILE_BYTES: usize = DIRECTIONS * 2 * 2 * (1 + TAPS);

/// Whose ears the sound is made for. People hear directions best with a head like their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HeadProfile {
    #[default]
    One,
    Two,
    Three,
    Four,
    Five,
}

impl HeadProfile {
    pub const ALL: [Self; 5] = [Self::One, Self::Two, Self::Three, Self::Four, Self::Five];

    fn data(self) -> &'static [u8; PROFILE_BYTES] {
        match self {
            Self::One => include_bytes!("../../assets/head_profiles/1.bin"),
            Self::Two => include_bytes!("../../assets/head_profiles/2.bin"),
            Self::Three => include_bytes!("../../assets/head_profiles/3.bin"),
            Self::Four => include_bytes!("../../assets/head_profiles/4.bin"),
            Self::Five => include_bytes!("../../assets/head_profiles/5.bin"),
        }
    }
}

/// What one ear hears from one direction.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ear {
    /// In samples.
    delay: f32,
    /// The last one first, as the samples come.
    taps: [f32; TAPS],
}

const NOTHING: Ear = Ear { delay: 0.0, taps: [0.0; TAPS] };

/// The filters of a [`HeadProfile`], the left ear first.
pub struct Head(Vec<[Ear; 2]>);

impl std::fmt::Debug for Head {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Head").finish_non_exhaustive()
    }
}

impl Head {
    /// The filters of `profile`. They stay in memory once they are loaded, 0.3 MB each, so that the threads that play never
    /// have to free them.
    pub fn of(profile: HeadProfile) -> &'static Self {
        static LOADED: [OnceLock<Head>; HeadProfile::ALL.len()] = [const { OnceLock::new() }; HeadProfile::ALL.len()];
        LOADED[profile as usize].get_or_init(|| Self::load(profile))
    }

    fn load(profile: HeadProfile) -> Self {
        let (delays, taps) = profile.data().split_at(DIRECTIONS * 2 * 2);
        let mut ears = delays.chunks_exact(2).zip(taps.chunks_exact(TAPS * 2)).map(|(delay, taps)| {
            let mut ear = NOTHING;
            ear.delay = f32::from(u16::from_le_bytes([delay[0], delay[1]])) / 256.0;
            for (slot, tap) in ear.taps.iter_mut().rev().zip(taps.chunks_exact(2)) {
                *slot = f32::from(i16::from_le_bytes([tap[0], tap[1]])) / 8192.0;
            }
            ear
        });
        Self((0..DIRECTIONS).map(|_| [ears.next().unwrap_or(NOTHING), ears.next().unwrap_or(NOTHING)]).collect())
    }

    /// The filter for a direction in radians, clockwise from the front and upward, mixed from the four around it.
    pub fn filter(&self, azimuth: f32, elevation: f32, volume: f32) -> Filter {
        let row = ((elevation + FRAC_PI_2) / std::f32::consts::PI).clamp(0.0, 1.0) * (ELEVATIONS - 1) as f32;
        let column = (azimuth / TAU).rem_euclid(1.0) * AZIMUTHS as f32;
        let (low, left) = ((row as usize).min(ELEVATIONS - 2), column as usize);
        let (up, across) = (row - low as f32, column - left as f32);
        let mut mixed = [NOTHING; 2];
        for (row, column, share) in [
            (low, left, (1.0 - up) * (1.0 - across)),
            (low, left + 1, (1.0 - up) * across),
            (low + 1, left, up * (1.0 - across)),
            (low + 1, left + 1, up * across),
        ] {
            for (mixed, ear) in mixed.iter_mut().zip(&self.0[row * AZIMUTHS + column % AZIMUTHS]) {
                mixed.delay += share * ear.delay;
                for (mixed, tap) in mixed.taps.iter_mut().zip(&ear.taps) {
                    *mixed += share * volume * tap;
                }
            }
        }
        // Whole samples: between two of them, the high pitches would get lost.
        Filter(mixed.map(|ear| ((ear.delay.round() as usize).min(MAX_DELAY), ear.taps)))
    }
}

/// What each side does to a voice: how many samples later it comes, and its filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filter([(usize, [f32; TAPS]); 2]);

impl Filter {
    /// Only makes the two sides louder or quieter.
    pub fn sides(gains: [f32; 2]) -> Self {
        Self(gains.map(|gain| {
            let mut taps = [0.0; TAPS];
            taps[TAPS - 1] = gain;
            (0, taps)
        }))
    }

    /// The sample at `index` of a block for the side `side`. `samples` is the block with [`PAST`] samples before it.
    fn apply(&self, side: usize, samples: &[f32], index: usize) -> f32 {
        let (delay, taps) = &self.0[side];
        let end = PAST + index + 1 - delay;
        // Eight sums at a time, which the compiler turns into vector instructions.
        let mut sums = [0.0; 8];
        for (samples, taps) in samples[end - TAPS..end].chunks_exact(8).zip(taps.chunks_exact(8)) {
            for ((sum, sample), tap) in sums.iter_mut().zip(samples).zip(taps) {
                *sum += sample * tap;
            }
        }
        sums.iter().sum()
    }

    #[cfg(test)]
    pub(super) fn sums(&self) -> [f32; 2] {
        self.0.map(|(_, taps)| taps.iter().sum())
    }

    #[cfg(test)]
    pub(super) fn is_finite(&self) -> bool {
        self.0.iter().all(|(_, taps)| taps.iter().all(|tap| tap.is_finite()))
    }
}

/// The state of a voice that has a position, or had one in the block before.
pub struct PlacedVoice {
    /// The end of the blocks before, and the latest block, in mono.
    samples: Vec<f32>,
    /// How the latest block ended: `None` outside for no block yet, inside for no position.
    placed: Option<Option<Filter>>,
}

impl PlacedVoice {
    /// With room for blocks of `block_samples`.
    pub fn new(block_samples: usize) -> Self {
        let mut samples = Vec::with_capacity(PAST + block_samples);
        samples.resize(PAST, 0.0);
        Self { samples, placed: None }
    }

    /// Forgets the voice, to be used for another one. If that `is_heard_already` without a position, it does not start at its
    /// place but goes there.
    pub fn reset(&mut self, is_heard_already: bool) {
        self.samples.clear();
        self.samples.resize(PAST, 0.0);
        self.placed = is_heard_already.then_some(None);
    }

    /// Adds `block` to `out` as `filter` says, or as it is without one. A change is made gradually across the block. Returns
    /// whether the voice is still to be placed: if not, the next block without a position can do without this.
    pub fn render(&mut self, block: &[StereoSample<f32>], filter: Option<Filter>, out: &mut [StereoSample<f32>]) -> bool {
        // What the latest call needed of the past is not needed anymore, except for its end.
        let past = self.samples.len() - PAST;
        self.samples.copy_within(past.., 0);
        self.samples.truncate(PAST);
        self.samples.extend(block.iter().map(|[left, right]| (left + right) / 2.0));

        let before = self.placed.replace(filter).unwrap_or(filter);
        let play = |filter: &Option<Filter>, side: usize, index: usize| match filter {
            Some(filter) => filter.apply(side, &self.samples, index),
            None => block[index][side],
        };
        let stays = before == filter;
        let step = 1.0 / block.len().max(1) as f32;
        for index in 0..block.len().min(out.len()) {
            let share = (index + 1) as f32 * step;
            for (side, out) in out[index].iter_mut().enumerate() {
                let sample = play(&filter, side, index);
                *out += if stays { sample } else { sample * share + play(&before, side, index) * (1.0 - share) };
            }
        }
        filter.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use super::*;

    const BLOCK: usize = 960;

    /// Noise that is the same each time.
    fn noise(samples: usize) -> Vec<StereoSample<f32>> {
        let mut state = 1_u32;
        std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            [(state >> 16) as f32 / 65_536.0 - 0.5; 2]
        })
        .take(samples)
        .collect()
    }

    fn power(block: &[StereoSample<f32>], side: usize) -> f32 {
        block.iter().map(|sample| sample[side] * sample[side]).sum::<f32>() / block.len() as f32
    }

    /// Each sample less the one before: what is left is mostly high.
    fn high(block: &[StereoSample<f32>]) -> Vec<StereoSample<f32>> {
        block.windows(2).map(|pair| [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]]).collect()
    }

    fn from_direction(head: &Head, azimuth: f32, elevation: f32) -> Vec<StereoSample<f32>> {
        let input = noise(BLOCK * 4);
        let mut out = vec![[0.0; 2]; input.len()];
        let mut voice = PlacedVoice::new(BLOCK);
        let filter = head.filter(azimuth, elevation, 1.0);
        for (block, out) in input.chunks(BLOCK).zip(out.chunks_mut(BLOCK)) {
            assert!(voice.render(block, Some(filter), out));
        }
        out
    }

    #[test]
    fn every_profile_has_a_near_and_a_far_ear_and_a_back() {
        for profile in HeadProfile::ALL {
            let head = Head::of(profile);
            assert!(head.0.iter().flatten().all(|ear| ear.delay < MAX_DELAY as f32 && ear.taps.iter().any(|&tap| tap != 0.0)));
            let [front, right, back, left] = [0.0, FRAC_PI_2, PI, -FRAC_PI_2].map(|azimuth| from_direction(head, azimuth, 0.0));
            assert!(power(&right, 1) > 6.0 * power(&right, 0), "{profile:?}");
            assert!(power(&left, 0) > 6.0 * power(&left, 1), "{profile:?}");
            let sides = power(&front, 0) / power(&front, 1);
            assert!((0.5..2.0).contains(&sides), "{profile:?}: {sides}");
            assert!(power(&high(&back), 0) < 0.8 * power(&high(&front), 0), "{profile:?}: behind is duller");
            let [(late, _), (early, _)] = head.filter(FRAC_PI_2, 0.0, 1.0).0;
            assert!((25..40).contains(&(late - early)), "{profile:?}: 0.5 to 0.8 ms, not {late} {early}");
        }
    }

    #[test]
    fn a_direction_between_two_measured_ones_is_between_them() {
        let head = Head::of(HeadProfile::default());
        let step = TAU / AZIMUTHS as f32;
        let measured = |column: usize| head.0[6 * AZIMUTHS + column % AZIMUTHS][1].taps[TAPS - 1];
        let mixed = |azimuth: f32| head.filter(azimuth, 0.0, 1.0).0[1].1[TAPS - 1];
        assert!((mixed(0.0) - measured(0)).abs() < 1e-4);
        assert!((mixed(3.0 * step) - measured(3)).abs() < 1e-4);
        assert!((mixed(3.5 * step) - (measured(3) + measured(4)) / 2.0).abs() < 1e-4);
        assert!((mixed(-0.5 * step) - (measured(47) + measured(0)) / 2.0).abs() < 1e-4, "around the front");
        // The ends of the ranges, and what rounding makes of them.
        for azimuth in [-TAU, -PI, -1e-9, PI, TAU, 1e9] {
            for elevation in [-FRAC_PI_2 - 1e-6, -FRAC_PI_2, FRAC_PI_2, FRAC_PI_2 + 1e-6] {
                assert!(head.filter(azimuth, elevation, 1.0).is_finite());
            }
        }
    }

    #[test]
    fn blocks_of_any_length_make_the_same_sound() {
        let head = Head::of(HeadProfile::Three);
        let filter = Some(head.filter(1.0, 0.3, 0.5));
        let input = noise(3000);
        let sound = |lengths: &[usize]| {
            let mut voice = PlacedVoice::new(BLOCK);
            let mut out = vec![[0.0; 2]; input.len()];
            let mut start = 0;
            let mut lengths = lengths.iter().cycle();
            while start < input.len() {
                let end = (start + lengths.next().unwrap()).min(input.len());
                voice.render(&input[start..end], filter, &mut out[start..end]);
                start = end;
            }
            out
        };
        assert_eq!(sound(&[3000]), sound(&[1, 960, 7, 100]));
    }

    #[test]
    fn sides_leave_the_sound_as_it_is() {
        let mut voice = PlacedVoice::new(BLOCK);
        let mut out = vec![[1.0; 2]; 3];
        voice.render(&[[0.5, 0.1], [0.2, 0.2], [0.0, 0.0]], Some(Filter::sides([1.0, 0.5])), &mut out);
        for (out, expected) in out.iter().flatten().zip([1.3, 1.15, 1.2, 1.1, 1.0, 1.0]) {
            assert!((out - expected).abs() < 1e-6, "in mono, and added to what is there: {out} {expected}");
        }
    }

    #[test]
    fn a_change_makes_no_step() {
        let head = Head::of(HeadProfile::default());
        let block = vec![[0.5; 2]; BLOCK];
        let mut voice = PlacedVoice::new(BLOCK);
        let mut out = Vec::new();
        for filter in [None, Some(head.filter(FRAC_PI_2, 0.0, 1.0)), Some(head.filter(-FRAC_PI_2, 0.0, 0.2)), None] {
            // Twice each, so that the first block of a voice, which starts at once, is over.
            for _ in 0..2 {
                let mut part = vec![[0.0; 2]; BLOCK];
                assert_eq!(voice.render(&block, filter, &mut part), filter.is_some());
                out.extend(part);
            }
        }
        for pair in out.windows(2) {
            assert!((pair[0][0] - pair[1][0]).abs() < 0.01 && (pair[0][1] - pair[1][1]).abs() < 0.01, "{pair:?}");
        }
        assert_eq!(out.last(), Some(&[0.5; 2]));
    }

    #[test]
    fn playing_allocates_nothing() {
        let head = Head::of(HeadProfile::default());
        let block = noise(BLOCK);
        let mut out = vec![[0.0; 2]; BLOCK];
        let mut voice = PlacedVoice::new(BLOCK);
        let (allocations, ()) = crate::alloc_count::count(|| {
            for step in 0..20 {
                voice.render(&block, Some(head.filter(step as f32, 0.1, 1.0)), &mut out);
            }
            voice.reset(false);
            voice.render(&block, None, &mut out);
        });
        assert_eq!(allocations, 0);
    }
}
