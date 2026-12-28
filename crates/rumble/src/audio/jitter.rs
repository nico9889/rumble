//! Per-speaker jitter buffer (STEP 6b). `librumble`'s `VoiceEvent::Audio` carries raw arrival-order
//! frames with no reordering or pacing (deliberately — see `librumble/porting/STEP_9.md`: a jitter
//! buffer needs the playback device's own clock, which the library has no visibility into). This
//! module is that missing piece: one [`SpeakerStream`] per `sender_session`, reordered by
//! `frame_number` and paced against whatever cadence the caller renders at (`render_into` takes
//! `now` and an output slice — no clock or device of its own, which is what makes this fully
//! unit-testable with no audio hardware).
//!
//! `frame_number` is a *sample position* counter, not a packet counter: upstream increments it once
//! per 10ms of audio (`AudioInput.cpp:862/1184`), so a packet spanning `k` 10ms frames occupies
//! `[frame_number, frame_number + k)`. That's what lets speakers using different frame durations
//! (10/20/40/60ms are all legal) mix into one fixed-size render block, and is also why a gap of `k`
//! missing frame numbers is exactly `k * SAMPLES_PER_10MS` samples of silence, not `k` packets.
//!
//! Everything here is stereo, and a sample is a pair ([`StereoSample`]): every count of samples is a length of time.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use crate::audio::SAMPLES_PER_10MS;
use crate::audio::convert::{self, StereoSample};
use crate::audio::head::PlacedVoice;
use crate::audio::levels::{HeardAs, PacketLevel, VoiceLevels};
use crate::audio::position::{Hearing, Vector};
use crate::audio::tap::Tap;

/// A gap this large between the next expected `frame_number` and one just received is treated as
/// upstream's `iFrameCounter` reset after 500 silent 10ms frames (`AudioInput.cpp:1004`) — a restart,
/// not thousands of "late" frames to discard one at a time. 1000 frames = 10s, comfortably larger
/// than any real reorder/loss burst but smaller than the 5s-of-silence reset it's meant to catch
/// (the reset can only ever jump *down* to a small number, never partway).
const RESTART_GAP_FRAMES: u64 = 1000;

/// The widest forward `frame_number` gap still treated as lost packets and filled with silence: no
/// more than the buffer would ever keep queued anyway (`drop_samples`, 400 ms by default). Anything
/// wider is a stream restart (see `SpeakerStream::fill_residual`).
fn max_gap_frames(config: &JitterConfig) -> u64 {
    (config.drop_samples / SAMPLES_PER_10MS) as u64
}

/// How long a speaker's audio waits for [`JitterConfig::target_samples`]: speech that ends earlier, and whose end marker
/// got lost, plays anyway. The original client gives up after 20 missing frames of 10 ms (`iMissCount`,
/// `AudioOutputSpeech.cpp`).
const MAX_BUFFERING: Duration = Duration::from_millis(200);

/// The longest that a voice is continued while its next packet does not arrive. Opus has faded it out by then. The original
/// client gives up after 10 missing frames as well.
const MAX_STRETCH_SAMPLES: usize = 10 * SAMPLES_PER_10MS;

/// How many changes wait for [`JitterBuffer::take_talking_changes`] before only the last one of each speaker is kept.
const MAX_TALKING_CHANGES: usize = 256;

/// How many emptied PCM buffers [`JitterBuffer`] keeps for reuse (STEP 9.6). A steady stream needs
/// about one per queued frame plus one being decoded; a buffer returned while this many are already
/// kept is freed. Bounds the memory held after a burst (each buffer holds up to 120 ms of PCM, about
/// 23 KB, when sized as `net::voice` sizes them).
const MAX_SPARE_PCM_BUFFERS: usize = 64;

/// Returns an emptied PCM buffer to `spare` for the next decode (see [`JitterBuffer::take_pcm_buffer`]).
fn recycle(spare: &mut Vec<Vec<StereoSample<i16>>>, mut pcm: Vec<StereoSample<i16>>) {
    if spare.len() < MAX_SPARE_PCM_BUFFERS && pcm.capacity() > 0 {
        pcm.clear();
        spare.push(pcm);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct JitterConfig {
    pub target_samples: usize,
    pub max_target_samples: usize,
    pub drop_samples: usize,
    pub spurt_timeout: Duration,
}

impl JitterConfig {
    /// Builds a config with a caller-chosen `target_samples` (STEP 7.2: `net::voice::VoiceOptions::
    /// jitter_buffer_margin_ms`, the rumble equivalent of the original client's `Settings::
    /// iJitterBufferSize` floor — see that field's doc) and every other knob at its usual constant.
    /// `target_samples` still only seeds the *starting* delay: `SpeakerStream::fill_residual`'s
    /// underrun handling keeps adapting it upward per-speaker exactly as before, capped at
    /// `max_target_samples`.
    pub fn new(target_samples: usize) -> Self {
        Self {
            target_samples,
            max_target_samples: crate::audio::JITTER_MAX_TARGET_SAMPLES,
            drop_samples: crate::audio::JITTER_DROP_SAMPLES,
            spurt_timeout: crate::audio::SPURT_TIMEOUT,
        }
    }
}

impl Default for JitterConfig {
    fn default() -> Self {
        Self::new(crate::audio::JITTER_TARGET_SAMPLES)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeakerState {
    /// Withholding output until enough audio has queued up (`target_samples`), the speech has ended, or
    /// [`MAX_BUFFERING`] is over.
    Buffering,
    Playing,
}

struct SpeakerStream {
    /// Not-yet-contiguous arrivals, keyed by each packet's starting `frame_number`.
    queue: BTreeMap<u64, Vec<StereoSample<i16>>>,
    queued_samples: usize,
    /// Contiguous, ready-to-render samples already pulled out of `queue`.
    residual: VecDeque<StereoSample<i16>>,
    state: SpeakerState,
    /// [`JitterBuffer::heard`] at this speaker's latest packet: the smallest is the speaker heard least
    /// recently, the one evicted at the stream cap (a counter, not `last_arrival`, so packets that
    /// arrive within the same instant still have an order).
    heard: u64,
    /// How loud the latest block ended; `None` before the first one.
    gain: Option<f32>,
    /// What this speaker's latest packet says about how to play it.
    level: PacketLevel,
    /// Where the speaker is in their game, from their latest packet.
    position: Option<Vector>,
    /// Only for a speaker who is heard from a position.
    placed: Option<Box<PlacedVoice>>,
    /// The `frame_number` the next contiguous sample belongs to — the render cursor. `None` until the
    /// first sample has actually been consumed: a brand-new speaker's very first packets can arrive in
    /// any order (there's nothing yet to be "late" relative to), so the cursor is seeded from whichever
    /// `frame_number` happens to be smallest once rendering actually starts pulling from `queue`, not
    /// from whichever packet happened to arrive first.
    next_frame_number: Option<u64>,
    target_samples: usize,
    first_arrival: Instant,
    last_arrival: Instant,
    /// A terminator was seen (real `is_terminator`, or a timed-out spurt) — finish once queue and
    /// residual both drain, instead of treating "nothing queued" as an underrun.
    terminated: bool,
    /// How much was played in the place of packets that had not arrived, since the latest one that was played.
    stretched_samples: usize,
    late: u32,
    dropped: u32,
    underruns: u32,
}

impl SpeakerStream {
    fn new(now: Instant, config: &JitterConfig) -> Self {
        Self {
            queue: BTreeMap::new(),
            queued_samples: 0,
            residual: VecDeque::new(),
            state: SpeakerState::Buffering,
            heard: 0,
            gain: None,
            level: PacketLevel::default(),
            position: None,
            placed: None,
            next_frame_number: None,
            target_samples: config.target_samples,
            first_arrival: now,
            last_arrival: now,
            terminated: false,
            stretched_samples: 0,
            late: 0,
            dropped: 0,
            underruns: 0,
        }
    }

    fn is_waiting(&self, now: Instant) -> bool {
        self.state == SpeakerState::Buffering
            && !self.terminated
            && self.queued_samples + self.residual.len() < self.target_samples
            && now.duration_since(self.first_arrival) < MAX_BUFFERING
    }

    /// Queues one frame. Every PCM buffer this drops or replaces goes back to `spare`.
    fn push(
        &mut self,
        frame_number: u64,
        pcm: Vec<StereoSample<i16>>,
        is_terminator: bool,
        now: Instant,
        config: &JitterConfig,
        spare: &mut Vec<Vec<StereoSample<i16>>>,
    ) {
        self.last_arrival = now;

        if let Some(next) = self.next_frame_number {
            if frame_number < next {
                if next - frame_number > RESTART_GAP_FRAMES {
                    // Upstream's frame-counter reset (see this module's doc): start over instead of
                    // counting a huge burst of "late" frames.
                    while let Some((_, stale)) = self.queue.pop_first() {
                        recycle(spare, stale);
                    }
                    self.residual.clear();
                    self.queued_samples = 0;
                    self.next_frame_number = Some(frame_number);
                } else {
                    self.late += 1;
                    recycle(spare, pcm);
                    return;
                }
            }
        }

        self.queued_samples += pcm.len();
        // A second packet with the same `frame_number` (a duplicate, e.g. one copy over UDP and one
        // through the tunnel around a transport switch) replaces the first; its samples must leave the
        // count too, or `queued_samples` drifts up and triggers needless overflow drops.
        if let Some(replaced) = self.queue.insert(frame_number, pcm) {
            self.queued_samples -= replaced.len();
            recycle(spare, replaced);
        }
        if is_terminator {
            self.terminated = true;
        }

        while self.queued_samples > config.drop_samples {
            if let Some((_, oldest)) = self.queue.pop_first() {
                self.queued_samples -= oldest.len();
                self.dropped += 1;
                recycle(spare, oldest);
            } else {
                break;
            }
        }
    }

    /// Queues what was made up for a packet that is missing before the one about to be pushed, unless that has a place already
    /// or is over.
    fn push_concealed(&mut self, frame_number: u64, pcm: Vec<StereoSample<i16>>, spare: &mut Vec<Vec<StereoSample<i16>>>) {
        let is_over = self.next_frame_number.is_some_and(|next| frame_number < next);
        if is_over || self.queue.contains_key(&frame_number) {
            recycle(spare, pcm);
        } else {
            self.queued_samples += pcm.len();
            self.queue.insert(frame_number, pcm);
        }
    }

    /// How many samples are missing for a block of `n`, when nothing else is there and the speech goes on.
    fn starved_of(&self, n: usize, now: Instant) -> Option<usize> {
        let goes_on = self.state == SpeakerState::Playing && !self.terminated && !self.is_waiting(now);
        (goes_on && self.queue.is_empty() && self.residual.len() < n && self.stretched_samples < MAX_STRETCH_SAMPLES)
            .then(|| n - self.residual.len())
    }

    /// Fills exactly `out.len()` samples into `residual` (pulling from `queue`, inserting silence for
    /// gaps and — only when nothing at all is available and this speaker isn't finishing — padding as
    /// an underrun) so the caller can always drain a full block.
    fn fill_residual(&mut self, n: usize, config: &mut JitterConfig, spare: &mut Vec<Vec<StereoSample<i16>>>) {
        while self.residual.len() < n {
            // Seed the cursor from whichever `frame_number` is smallest once there's actually
            // something to consume — see this cursor's own doc for why this can't happen at push time.
            if self.next_frame_number.is_none() {
                self.next_frame_number = self.queue.keys().next().copied();
            }

            match (self.queue.first_key_value(), self.next_frame_number) {
                (Some((&key, _)), Some(next)) if key == next => {
                    let (_, pcm) = self.queue.pop_first().unwrap();
                    self.queued_samples -= pcm.len();
                    self.stretched_samples = 0;
                    let frames_10ms = (pcm.len() / SAMPLES_PER_10MS).max(1) as u64;
                    // `frame_number` is chosen by the remote client and relayed unchanged, so it can sit
                    // right at `u64::MAX`: on overflow, drop the cursor and let the next packet reseed it
                    // instead of panicking (debug) or wrapping (release).
                    self.next_frame_number = next.checked_add(frames_10ms);
                    self.residual.extend(pcm.iter().copied());
                    recycle(spare, pcm);
                }
                (Some((&key, _)), Some(next)) => {
                    // A gap before the next queued packet: normally exactly `(key - next) * 10ms` of
                    // silence, less what was played in its place already, which would only add delay. A gap
                    // wider than the buffer could ever hold (`max_gap_frames`) isn't
                    // packet loss but a stream restart or a hostile `frame_number` jump — e.g. one
                    // packet at +200,000 frames used to allocate ~190 MB and queue 33 minutes of
                    // silence in one go. Jump the cursor without inserting any silence instead.
                    let gap_frames = key - next;
                    self.next_frame_number = Some(key);
                    let stretched = std::mem::take(&mut self.stretched_samples);
                    if gap_frames <= max_gap_frames(config) {
                        let silent = (gap_frames as usize * SAMPLES_PER_10MS).saturating_sub(stretched);
                        self.residual.extend(std::iter::repeat_n([0i16; 2], silent));
                    }
                }
                _ => {
                    if self.terminated {
                        return; // let the caller see the short/empty residual and finish.
                    }
                    self.underruns += 1;
                    self.target_samples = (self.target_samples + SAMPLES_PER_10MS).min(config.max_target_samples);
                    self.residual.extend(std::iter::repeat_n([0i16; 2], n - self.residual.len()));
                }
            }
        }
    }
}

/// Takes a gain from one value to another in equal steps.
pub(super) struct Ramp {
    gain: f32,
    target: f32,
    step: f32,
}

impl Ramp {
    /// Without a `from`, everything plays at `target`.
    pub(super) fn new(from: Option<f32>, target: f32, samples: usize) -> Self {
        let from = from.unwrap_or(target);
        Self { gain: from, target, step: (target - from) / samples.max(1) as f32 }
    }

    /// The gain of the next sample. The last one is exactly the target.
    pub(super) fn next_gain(&mut self) -> f32 {
        self.gain += self.step;
        // Rounding must not carry it past the target.
        if (self.target - self.gain) * self.step <= 0.0 {
            self.gain = self.target;
        }
        self.gain
    }
}

pub enum RenderStatus {
    /// Still buffering — contributed nothing this block.
    Silent,
    Contributed,
    /// Contributed (possibly zero, if already fully drained) and is now done — remove this speaker.
    Finished,
}

/// Per-`sender_session` jitter buffers, driven by whatever cadence the caller renders at.
pub struct JitterBuffer {
    speakers: HashMap<u32, SpeakerStream>,
    config: JitterConfig,
    talking_changes: Vec<(u32, Option<HeardAs>)>,
    /// Emptied PCM buffers of frames already rendered, dropped or replaced, handed out again by
    /// [`Self::take_pcm_buffer`] so the receive path decodes into a reused buffer instead of a fresh
    /// `Vec` per packet (STEP 9.6, CLAUDE.md hot-path rule). At most [`MAX_SPARE_PCM_BUFFERS`].
    spare_pcm: Vec<Vec<StereoSample<i16>>>,
    /// The most speaker streams kept at once ([`Self::set_max_speakers`]); `None` until set, then no
    /// cap. STEP 9.9 (WP-R03 D-5): the voice path sets it to its session's decoder cap, as a second
    /// line of defence behind its rule that only announced sessions are pushed here.
    max_speakers: Option<NonZeroUsize>,
    /// How voices with a position are heard; `None` plays them like the others.
    hearing: Option<Hearing>,
    /// Reused across blocks: one speaker's block before it gets a place.
    speaker_block: Vec<StereoSample<f32>>,
    /// Kept for the next speaker with a position.
    spare_placed: Vec<Box<PlacedVoice>>,
    /// Counts pushed packets; each speaker records it at its latest packet ([`SpeakerStream::heard`]).
    heard: u64,
}

impl JitterBuffer {
    pub fn new(config: JitterConfig) -> Self {
        Self {
            speakers: HashMap::new(),
            config,
            talking_changes: Vec::new(),
            spare_pcm: Vec::with_capacity(MAX_SPARE_PCM_BUFFERS),
            max_speakers: None,
            hearing: None,
            speaker_block: Vec::new(),
            spare_placed: Vec::new(),
            heard: 0,
        }
    }

    /// Caps the speaker streams at `max`: a packet from a new speaker while `max` streams exist first
    /// removes the stream of the speaker heard least recently, reporting `(session, None)` for it so a
    /// talking indicator cannot stick. Streams above a lowered cap are removed at once, least recently
    /// heard first. Reserves room for `2 × max + 2` streams (as librumble's decoder table), so a new
    /// speaker at the cap does not grow the map; call it when the connection is set up, not per packet.
    pub fn set_max_speakers(&mut self, max: NonZeroUsize) {
        self.max_speakers = Some(max);
        while self.speakers.len() > max.get() {
            self.evict_least_recently_heard();
        }
        let room = 2 * max.get() + 2;
        self.speakers
            .reserve(room.saturating_sub(self.speakers.len()));
    }

    /// Removes the stream of the speaker heard least recently (none when there is no stream).
    fn evict_least_recently_heard(&mut self) {
        let oldest = self
            .speakers
            .iter()
            .min_by_key(|(_, speaker)| speaker.heard)
            .map(|(&session, _)| session);
        if let Some(session) = oldest {
            tracing::debug!(
                session,
                "jitter stream cap reached, least recently heard speaker evicted"
            );
            self.remove_speaker(session);
        }
    }

    /// An empty PCM buffer with room for at least `capacity` samples: one this buffer has finished
    /// with, or a new one while none is spare. The caller fills it and hands it to [`Self::push`].
    pub fn take_pcm_buffer(&mut self, capacity: usize) -> Vec<StereoSample<i16>> {
        match self.spare_pcm.pop() {
            Some(mut pcm) => {
                pcm.clear();
                pcm.reserve(capacity);
                pcm
            }
            None => Vec::with_capacity(capacity),
        }
    }

    /// Feeds one decoded `VoiceEvent::Audio` (already split into its scalar fields, so this module
    /// never needs to depend on `mumble-client`'s types — see the crate's `audio::` module doc). The
    /// buffer is kept for reuse once its samples have been rendered (see [`Self::take_pcm_buffer`]).
    ///
    /// A new speaker while [`Self::set_max_speakers`]' cap is reached first evicts the speaker heard
    /// least recently (see there).
    pub fn push(&mut self, sender_session: u32, frame_number: u64, pcm: Vec<StereoSample<i16>>, is_terminator: bool, now: Instant) {
        let is_new = !self.speakers.contains_key(&sender_session);
        if is_new
            && self
                .max_speakers
                .is_some_and(|max| self.speakers.len() >= max.get())
        {
            self.evict_least_recently_heard();
        }
        let config = self.config;
        self.heard += 1;
        let speaker = self.speakers.entry(sender_session).or_insert_with(|| SpeakerStream::new(now, &config));
        speaker.heard = self.heard;
        if is_new {
            note_talking(&mut self.talking_changes, sender_session, Some(HeardAs::default()));
        }
        speaker.push(frame_number, pcm, is_terminator, now, &config, &mut self.spare_pcm);
    }

    /// Feeds what was made up for one packet that is missing before the next one to be pushed. Without a stream there was
    /// nothing before it that it could continue.
    pub fn push_concealed(&mut self, sender_session: u32, frame_number: u64, pcm: Vec<StereoSample<i16>>) {
        match self.speakers.get_mut(&sender_session) {
            Some(speaker) => speaker.push_concealed(frame_number, pcm, &mut self.spare_pcm),
            None => recycle(&mut self.spare_pcm, pcm),
        }
    }

    /// Lets `conceal` continue every voice that has nothing more to play in the next block of `n` samples although it goes
    /// on. It gets the session, how many samples are missing, and where to add them; what it does not add is silence.
    /// Call it right before [`Self::render_into`]. It delays nothing: these samples have to be played now.
    pub fn conceal_starved(&mut self, n: usize, now: Instant, mut conceal: impl FnMut(u32, usize, &mut Vec<StereoSample<i16>>)) {
        for (&session, speaker) in &mut self.speakers {
            let Some(missing) = speaker.starved_of(n, now) else { continue };
            let mut pcm = self.spare_pcm.pop().unwrap_or_default();
            pcm.clear();
            conceal(session, missing, &mut pcm);
            let added = pcm.len().min(missing);
            if added > 0 {
                speaker.stretched_samples += added;
                speaker.underruns += 1;
                speaker.residual.extend(&pcm[..added]);
            }
            recycle(&mut self.spare_pcm, pcm);
        }
    }

    /// How to play `sender_session` from the next block on. A change comes a few blocks early, because older packets still
    /// wait in the queue; between a speech and a whisper there is a pause anyway.
    pub fn set_level(&mut self, sender_session: u32, level: PacketLevel) {
        if let Some(speaker) = self.speakers.get_mut(&sender_session) {
            if speaker.level.heard_as != level.heard_as {
                match self.talking_changes.last_mut() {
                    // The packet that has just made them begin.
                    Some((session, Some(heard_as))) if *session == sender_session => *heard_as = level.heard_as,
                    _ => note_talking(&mut self.talking_changes, sender_session, Some(level.heard_as)),
                }
            }
            speaker.level = level;
        }
    }

    /// Where `sender_session` is from the next block on. As [`Self::set_level`], a little early.
    pub fn set_position(&mut self, sender_session: u32, position: Option<Vector>) {
        if let Some(speaker) = self.speakers.get_mut(&sender_session) {
            speaker.position = position;
        }
    }

    /// How voices with a position are heard from the next block on. `None` plays them like the others.
    pub fn set_hearing(&mut self, hearing: Option<Hearing>) {
        self.hearing = hearing;
    }

    /// Accumulates every currently-playing speaker's next `out.len()` samples into `out` (added, not
    /// overwritten — the caller zeroes it first; normalized via `convert::i16_to_f32`, so `1.0 ==
    /// i16::MAX` as `audio::mixer`'s doc promises), applying the spurt timeout and removing any
    /// speaker that finishes. Returns how many speakers actually contributed audio this call.
    ///
    /// `levels` says how loud each speaker plays. A muted one's queue/residual still drains exactly as normal,
    /// so a muted speaker's buffer never backs up and their talk-spurt boundaries (`take_talking_changes`)
    /// keep firing correctly; the same "still render, just discard" shape `drive_connection`'s own
    /// `self_deaf` handling already uses for the local user's own deafen. A speaker's gain that changes gets to
    /// its new value across the block, because a jump is heard as a click.
    ///
    /// `tap` gets each voice as loud as it is heard, but for the muted ones, which are not.
    pub fn render_into(&mut self, out: &mut [StereoSample<f32>], now: Instant, levels: &VoiceLevels, mut tap: Option<&mut Tap>) -> usize {
        let mut contributors = 0;
        let mut finished = Vec::new();
        let playing = self.speakers.iter().filter(|(_, speaker)| speaker.state == SpeakerState::Playing);
        let lowered = levels.lowered(playing.map(|(&session, speaker)| (session, speaker.level.heard_as)));
        let recorded_at = tap.as_mut().map_or(0, |tap| tap.next_heard(out.len(), now));

        for (&session, speaker) in self.speakers.iter_mut() {
            if !speaker.terminated && speaker.queue.is_empty() && now.duration_since(speaker.last_arrival) > self.config.spurt_timeout {
                speaker.terminated = true;
            }

            let status = if speaker.is_waiting(now) {
                RenderStatus::Silent
            } else {
                speaker.state = SpeakerState::Playing;
                speaker.fill_residual(out.len(), &mut self.config, &mut self.spare_pcm);

                let took = speaker.residual.len().min(out.len());
                let gain = levels.gain(session, speaker.level, lowered);
                let is_heard_already = speaker.gain.is_some();
                let mut ramp = Ramp::new(speaker.gain.replace(gain), gain, took);
                let is_heard = took > 0 && !levels.is_silent(session, speaker.level.heard_as);
                let mut recorded = tap.as_ref().filter(|_| is_heard).map(|tap| tap.block(session, recorded_at));
                self.speaker_block.clear();
                self.speaker_block.extend(speaker.residual.drain(..took).map(|sides| {
                    let gain = ramp.next_gain();
                    sides.map(|side| convert::i16_to_f32(side) * gain)
                }));
                // A recording has the voices as they came, not from the places of a game.
                if let Some(recorded) = &mut recorded {
                    for &sample in &self.speaker_block {
                        recorded.push_mixed(sample);
                    }
                }
                let filter = self.hearing.as_ref().zip(speaker.position).map(|(hearing, position)| hearing.filter(position));
                if filter.is_some() && speaker.placed.is_none() {
                    let mut voice = self.spare_placed.pop().unwrap_or_else(|| Box::new(PlacedVoice::new(out.len())));
                    voice.reset(is_heard_already);
                    speaker.placed = Some(voice);
                }
                match speaker.placed.as_mut() {
                    Some(voice) => {
                        if !voice.render(&self.speaker_block, filter, out) {
                            self.spare_placed.extend(speaker.placed.take());
                        }
                    }
                    None => {
                        for (slot, sides) in out.iter_mut().zip(&self.speaker_block) {
                            for (slot, side) in slot.iter_mut().zip(sides) {
                                *slot += side;
                            }
                        }
                    }
                }
                if let (Some(tap), Some(recorded)) = (&mut tap, recorded) {
                    tap.keep(recorded);
                }
                if is_heard {
                    contributors += 1;
                }
                if speaker.terminated && speaker.queue.is_empty() && speaker.residual.is_empty() {
                    RenderStatus::Finished
                } else {
                    RenderStatus::Contributed
                }
            };

            if matches!(status, RenderStatus::Finished) {
                finished.push(session);
            }
        }

        for session in finished {
            let placed = self.speakers.remove(&session).and_then(|speaker| speaker.placed);
            self.spare_placed.extend(placed);
            note_talking(&mut self.talking_changes, session, None);
        }

        contributors
    }

    /// Drains who began or ended talking, or is heard in another way, since the last call. `None` for the end.
    pub fn take_talking_changes(&mut self) -> Vec<(u32, Option<HeardAs>)> {
        std::mem::take(&mut self.talking_changes)
    }

    /// The stream cap set by [`Self::set_max_speakers`] (tests of the voice path's caps).
    #[cfg(test)]
    pub(crate) fn max_speakers(&self) -> Option<NonZeroUsize> {
        self.max_speakers
    }

    /// How many speakers have a stream (tests of the voice path's sender rules).
    #[cfg(test)]
    pub(crate) fn speaker_count(&self) -> usize {
        self.speakers.len()
    }

    pub fn remove_speaker(&mut self, session: u32) {
        if let Some(speaker) = self.speakers.remove(&session) {
            self.spare_placed.extend(speaker.placed);
            for pcm in speaker.queue.into_values() {
                recycle(&mut self.spare_pcm, pcm);
            }
            note_talking(&mut self.talking_changes, session, None);
        }
    }
}

/// Adds to the changes nobody has taken yet. Beyond [`MAX_TALKING_CHANGES`], the new one takes the place of an older one of
/// the same speaker.
fn note_talking(changes: &mut Vec<(u32, Option<HeardAs>)>, session: u32, talking: Option<HeardAs>) {
    let older = if changes.len() < MAX_TALKING_CHANGES { None } else { changes.iter_mut().rfind(|(speaker, _)| *speaker == session) };
    match older {
        Some((_, older)) => *older = talking,
        None => changes.push((session, talking)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> JitterConfig {
        JitterConfig {
            target_samples: SAMPLES_PER_10MS * 2, // 20ms, small so tests don't need huge inputs
            max_target_samples: SAMPLES_PER_10MS * 10,
            drop_samples: SAMPLES_PER_10MS * 20,
            spurt_timeout: Duration::from_millis(400),
        }
    }

    fn frame(len_10ms_units: usize, fill: i16) -> Vec<StereoSample<i16>> {
        vec![[fill; 2]; len_10ms_units * SAMPLES_PER_10MS]
    }

    /// `render_into` normalizes samples (`convert::i16_to_f32`, `1.0 == i16::MAX`) rather than passing
    /// through raw `i16` magnitudes — this mirrors that conversion for test assertions.
    fn norm(raw: i16) -> f32 {
        crate::audio::convert::i16_to_f32(raw)
    }

    fn render(buffer: &mut JitterBuffer, n: usize, now: Instant) -> Vec<f32> {
        render_with(buffer, n, now, &VoiceLevels::default()).0
    }

    /// What the next block sounds like on either side, which must be the same, and who contributed.
    fn render_with(buffer: &mut JitterBuffer, n: usize, now: Instant, levels: &VoiceLevels) -> (Vec<f32>, usize) {
        let mut out = vec![[0.0f32; 2]; n];
        let contributors = buffer.render_into(&mut out, now, levels, None);
        assert!(out.iter().all(|[left, right]| left == right), "the frames of these tests are alike on both sides");
        (out.into_iter().map(|[left, _]| left).collect(), contributors)
    }

    /// Volume changes, a gap and a new packet leave the two sides apart, and both get the same gain.
    #[test]
    fn left_and_right_stay_apart() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        let sides = |left, right| vec![[left, right]; 2 * SAMPLES_PER_10MS];
        buffer.push(1, 0, sides(20_000, 0), false, t0);
        buffer.push(1, 3, sides(0, -20_000), false, t0); // 10 ms are missing
        let mut out = vec![[0.0; 2]; 5 * SAMPLES_PER_10MS];
        buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
        assert!(out[..2 * SAMPLES_PER_10MS].iter().all(|&s| s == [norm(20_000), 0.0]));
        assert!(out[2 * SAMPLES_PER_10MS..3 * SAMPLES_PER_10MS].iter().all(|&s| s == [0.0; 2]));
        assert!(out[3 * SAMPLES_PER_10MS..].iter().all(|&s| s == [0.0, norm(-20_000)]));

        buffer.push(1, 5, sides(10_000, 20_000), false, t0);
        let mut levels = VoiceLevels::default();
        levels.set_volume(1, 0.5);
        let mut out = vec![[0.0; 2]; 2 * SAMPLES_PER_10MS];
        buffer.render_into(&mut out, t0, &levels, None);
        assert!(out.iter().all(|[left, right]| (left * 2.0 - right).abs() < 1e-6 && *left > 0.0));
        let [_, right] = out[SAMPLES_PER_10MS];
        assert!((right - norm(20_000) * 0.75).abs() < 1e-3, "half of the way in half of the time: {right}");
    }

    /// A speaker's position moves only that speaker, begins and ends without a click, and leaves nothing behind.
    #[test]
    fn a_speaker_with_a_position_is_heard_from_there() {
        use crate::audio::position::{Listener, PositionalOptions, Rendering};

        let block = 2 * SAMPLES_PER_10MS;
        let listener = Listener::new([0.0; 3], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]).unwrap();
        let hearing = Hearing { listener, rendering: Rendering::new(PositionalOptions::default()), channels: 2 };
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        let mut play = |number: u64, position: Option<Vector>, hearing: Option<Hearing>, is_last: bool| {
            buffer.push(1, number * 2, frame(2, 10_000), is_last, t0);
            buffer.set_position(1, position);
            buffer.set_hearing(hearing);
            let mut out = vec![[0.0; 2]; block];
            buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
            (out, buffer.speakers.get(&1).is_some_and(|speaker| speaker.placed.is_some()), buffer.spare_placed.len())
        };
        let (right, plain) = (Some([5.0, 0.0, 0.0]), norm(10_000));
        let (before, ..) = play(0, right, None, false);
        assert!(before.iter().all(|&sample| sample == [plain; 2]), "without a game of one's own, a position means nothing");
        let (moving, is_placed, _) = play(1, right, Some(hearing), false);
        assert!(is_placed && (moving[0][0] - plain).abs() < 0.01, "it goes there gradually");
        let (there, ..) = play(2, right, Some(hearing), false);
        let [far, near] = there[block - 1];
        assert!(far < 0.9 * near && near < plain, "{far} {near}");
        let (back, is_placed, spare) = play(3, None, Some(hearing), false);
        assert_eq!((back[block - 1], is_placed, spare), ([plain; 2], false, 1));
        play(4, right, Some(hearing), false);
        let (_, is_placed, spare) = play(5, right, Some(hearing), true);
        assert_eq!((is_placed, spare), (false, 1), "it ended");
    }

    /// Speech shorter than the target plays: at once when its end is known, a little later when the end marker got lost.
    #[test]
    fn short_speech_is_played_and_ends() {
        for has_terminator in [true, false] {
            let mut buffer = JitterBuffer::new(JitterConfig::default()); // waits for 40 ms
            let t0 = Instant::now();
            buffer.push(7, 0, frame(2, 1000), has_terminator, t0);
            let mut heard_at = None;
            for ms in (0..1000).step_by(20) {
                let out = render(&mut buffer, 2 * SAMPLES_PER_10MS, t0 + Duration::from_millis(ms));
                if out.iter().any(|&sample| sample != 0.0) {
                    assert_eq!(heard_at.replace(ms), None, "20 ms are played once");
                    assert!(out.iter().all(|&sample| sample == norm(1000)));
                }
            }
            assert_eq!(heard_at, Some(if has_terminator { 0 } else { MAX_BUFFERING.as_millis() as u64 }));
            assert_eq!(buffer.take_talking_changes(), [(7, Some(HeardAs::Speech)), (7, None)]);
            assert_eq!(buffer.speaker_count(), 0, "nothing is left to play before the next speech");
        }
    }

    #[test]
    fn changes_nobody_takes_do_not_pile_up() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        for i in 0..10_000 {
            buffer.push(i % 3, u64::from(i), frame(1, 1), false, t0);
            buffer.remove_speaker(i % 3);
        }
        buffer.push(1, 0, frame(1, 1), false, t0);
        let changes = buffer.take_talking_changes();
        assert!(changes.len() <= MAX_TALKING_CHANGES + 3, "{} changes", changes.len());
        let last = |session| changes.iter().rfind(|(speaker, _)| *speaker == session).map(|(_, talking)| *talking);
        assert_eq!([last(0), last(1), last(2)], [Some(None), Some(Some(HeardAs::Speech)), Some(None)], "the last word of each is kept");
    }

    /// STEP 9.6: a rendered frame's buffer comes back from `take_pcm_buffer`, emptied, with its
    /// capacity, so the receive path decodes into it instead of allocating.
    #[test]
    fn rendered_frames_return_their_buffers_for_reuse() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        let mut pcm = buffer.take_pcm_buffer(4 * SAMPLES_PER_10MS);
        let address = pcm.as_ptr();
        pcm.extend(std::iter::repeat_n([7i16; 2], 2 * SAMPLES_PER_10MS)); // reaches the 20 ms target
        buffer.push(1, 0, pcm, false, t0);
        render(&mut buffer, SAMPLES_PER_10MS, t0);
        let reused = buffer.take_pcm_buffer(4 * SAMPLES_PER_10MS);
        assert!(reused.is_empty());
        assert!(reused.capacity() >= 4 * SAMPLES_PER_10MS);
        assert_eq!(reused.as_ptr(), address, "the rendered frame's buffer, not a new one");
    }

    /// Late, dropped and removed frames return their buffers too; the spare list is bounded.
    #[test]
    fn dropped_frames_return_their_buffers_and_the_spare_list_is_bounded() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(2, 1), false, t0);
        render(&mut buffer, SAMPLES_PER_10MS, t0); // plays frame 0 (20 ms); the cursor is now at 2
        let before = buffer.spare_pcm.len();
        buffer.push(1, 0, frame(2, 1), false, t0); // late
        assert_eq!(buffer.spare_pcm.len(), before + 1);
        buffer.push(1, 5, frame(1, 1), false, t0);
        buffer.remove_speaker(1); // still queued
        assert_eq!(buffer.spare_pcm.len(), before + 2);
        for _ in 0..MAX_SPARE_PCM_BUFFERS + 10 {
            recycle(&mut buffer.spare_pcm, frame(1, 0));
        }
        assert_eq!(buffer.spare_pcm.len(), MAX_SPARE_PCM_BUFFERS);
    }

    /// A duplicate `frame_number` replaces the queued frame without counting its samples twice, so a
    /// stream of duplicates never fills the buffer up to the overflow drop.
    #[test]
    fn a_duplicate_frame_replaces_the_queued_one_without_inflating_the_count() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        for _ in 0..100 {
            buffer.push(1, 0, frame(1, 1), false, t0);
        }
        let speaker = buffer.speakers.get(&1).unwrap();
        assert_eq!(speaker.queued_samples, SAMPLES_PER_10MS);
        assert_eq!(speaker.queue.len(), 1);
        assert_eq!(speaker.dropped, 0);
    }

    /// Code review finding: one packet with a hostile forward `frame_number` jump used to turn into a
    /// single silence allocation proportional to the jump (190 MB for +200,000 frames). The gap must
    /// now be skipped, not filled, and the real audio on both sides must still play.
    #[test]
    fn a_huge_forward_frame_number_jump_is_a_restart_not_a_silence_allocation() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(2, 100), false, t0);
        buffer.push(1, 200_000, frame(2, 200), false, t0);

        let first = render(&mut buffer, SAMPLES_PER_10MS * 2, t0);
        assert!(first.iter().all(|&s| s == norm(100)));
        let second = render(&mut buffer, SAMPLES_PER_10MS * 2, t0);
        assert!(second.iter().all(|&s| s == norm(200)), "the far packet plays right away, with no silence before it");
        let speaker = buffer.speakers.get(&1).unwrap();
        assert!(speaker.residual.capacity() < SAMPLES_PER_10MS * 100, "no huge silence buffer was allocated");
    }

    #[test]
    fn a_small_forward_gap_is_still_filled_with_silence() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(2, 100), false, t0);
        buffer.push(1, 5, frame(2, 200), false, t0); // frames 2..5 lost: 30 ms of silence

        let out = render(&mut buffer, SAMPLES_PER_10MS * 7, t0);
        assert!(out[..SAMPLES_PER_10MS * 2].iter().all(|&s| s == norm(100)));
        assert!(out[SAMPLES_PER_10MS * 2..SAMPLES_PER_10MS * 5].iter().all(|&s| s == 0.0));
        assert!(out[SAMPLES_PER_10MS * 5..].iter().all(|&s| s == norm(200)));
    }

    #[test]
    fn frame_numbers_at_the_top_of_the_u64_range_do_not_overflow() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, u64::MAX - 1, frame(2, 100), false, t0);
        buffer.push(1, u64::MAX, frame(2, 200), false, t0);
        // Must not panic (debug overflow) and must keep producing audio afterwards.
        render(&mut buffer, SAMPLES_PER_10MS * 2, t0);
        render(&mut buffer, SAMPLES_PER_10MS * 2, t0);
        buffer.push(1, 0, frame(2, 300), false, t0);
        buffer.push(1, 2, frame(2, 300), false, t0);
        let out = render(&mut buffer, SAMPLES_PER_10MS * 2, t0);
        assert!(out.iter().any(|&s| s == norm(300)), "the stream recovers after the cursor overflowed");
    }

    #[test]
    fn buffering_withholds_output_until_target_reached() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        // Below target (2 frames = 20ms): only 1 frame queued.
        buffer.push(1, 0, frame(1, 100), false, t0);
        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().all(|&s| s == 0.0), "should still be buffering, contributed nothing");
    }

    #[test]
    fn reaching_the_target_starts_playback_in_frame_number_order() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0);
        buffer.push(1, 1, frame(1, 222), false, t0); // now at target (2 frames)

        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().all(|&s| s == norm(111)), "first rendered block should be the first frame's samples");

        let out2 = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out2.iter().all(|&s| s == norm(222)), "second block should be the second frame's samples");
    }

    #[test]
    fn out_of_order_frames_are_reordered_by_frame_number() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        // Frame 1 arrives before frame 0.
        buffer.push(1, 1, frame(1, 222), false, t0);
        buffer.push(1, 0, frame(1, 111), false, t0);

        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().all(|&s| s == norm(111)), "frame 0 must render before frame 1 despite arrival order");
    }

    #[test]
    fn a_late_frame_is_dropped_and_counted() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0);
        buffer.push(1, 1, frame(1, 222), false, t0);
        render(&mut buffer, SAMPLES_PER_10MS, t0); // consumes frame 0, next_frame_number now 1

        // Frame 0 arrives again, now genuinely late (not a restart: gap is tiny).
        buffer.push(1, 0, frame(1, 999), false, t0);
        assert_eq!(buffer.speakers.get(&1).unwrap().late, 1);
    }

    #[test]
    fn a_gap_of_n_frames_yields_exactly_n_times_10ms_of_silence() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0);
        buffer.push(1, 1, frame(1, 111), false, t0); // reach target, frame 0 and 1 queued
        // Skip frames 2..5 (a 3-frame gap), frame 5 arrives next.
        buffer.push(1, 5, frame(1, 222), false, t0);

        render(&mut buffer, SAMPLES_PER_10MS, t0); // frame 0
        render(&mut buffer, SAMPLES_PER_10MS, t0); // frame 1
        let gap1 = render(&mut buffer, SAMPLES_PER_10MS, t0);
        let gap2 = render(&mut buffer, SAMPLES_PER_10MS, t0);
        let gap3 = render(&mut buffer, SAMPLES_PER_10MS, t0);
        for block in [&gap1, &gap2, &gap3] {
            assert!(block.iter().all(|&s| s == 0.0), "the 3-frame gap must be exactly silence, no more no less");
        }
        let after_gap = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(after_gap.iter().all(|&s| s == norm(222)), "frame 5 must render immediately after the gap");
    }

    #[test]
    fn an_underrun_raises_the_target_and_is_capped() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS; // reach Playing after just one frame
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0);
        render(&mut buffer, SAMPLES_PER_10MS, t0); // drains the only frame, now Playing with nothing queued

        render(&mut buffer, SAMPLES_PER_10MS, t0); // underrun: nothing queued, not terminated
        let target_after_one = buffer.speakers.get(&1).unwrap().target_samples;
        assert_eq!(target_after_one, SAMPLES_PER_10MS * 2);

        // Repeated underruns keep growing the target, capped at `max_target_samples`.
        for _ in 0..20 {
            render(&mut buffer, SAMPLES_PER_10MS, t0);
        }
        let target_after_many = buffer.speakers.get(&1).unwrap().target_samples;
        assert_eq!(target_after_many, config.max_target_samples);
    }

    #[test]
    fn a_terminator_drains_then_removes_the_speaker_and_reports_talking_false() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0);
        buffer.push(1, 1, frame(1, 222), true, t0); // reaches target and terminates

        assert_eq!(buffer.take_talking_changes(), vec![(1, Some(HeardAs::Speech))]);

        render(&mut buffer, SAMPLES_PER_10MS, t0); // frame 0
        assert!(buffer.speakers.contains_key(&1), "must not remove before its audio has actually drained");
        render(&mut buffer, SAMPLES_PER_10MS, t0); // frame 1 (the terminator's own payload) drains it

        assert!(!buffer.speakers.contains_key(&1), "speaker should be removed once fully drained");
        assert_eq!(buffer.take_talking_changes(), vec![(1, None)]);
    }

    #[test]
    fn a_lost_terminator_times_out_to_the_same_result() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        config.spurt_timeout = Duration::from_millis(100);
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 111), false, t0); // no terminator -- it was lost
        render(&mut buffer, SAMPLES_PER_10MS, t0); // drains the only frame

        // Before the timeout: still present (would otherwise just be a normal underrun).
        render(&mut buffer, SAMPLES_PER_10MS, t0 + Duration::from_millis(50));
        assert!(buffer.speakers.contains_key(&1));

        // Past the timeout with nothing queued: treated as if a terminator had arrived, and removed
        // once its (empty) residual/queue confirm there's nothing left to drain.
        render(&mut buffer, SAMPLES_PER_10MS, t0 + Duration::from_millis(150));
        assert!(!buffer.speakers.contains_key(&1));
    }

    #[test]
    fn overflow_past_the_drop_threshold_drops_the_oldest_queued_frames() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        // Push far more than `drop_samples` (20 frames) worth of frames while never rendering, all far
        // enough apart from `next_frame_number` (0) to stay legitimately "queued", not "late".
        for i in 0..40u64 {
            buffer.push(1, i, frame(1, i as i16), false, t0);
        }
        let speaker = buffer.speakers.get(&1).unwrap();
        assert!(speaker.dropped > 0, "pushing far past drop_samples must have dropped the oldest frames");
        assert!(
            !speaker.queue.contains_key(&0),
            "frame 0 (the oldest) must be the one dropped, not a more recent frame"
        );
    }

    #[test]
    fn a_frame_number_reset_to_zero_mid_session_is_a_restart_not_a_flood_of_late_frames() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        // Advance the render cursor past `RESTART_GAP_FRAMES` via real, sequential consumption --
        // pushing a lone high `frame_number` without ever rendering it wouldn't move the cursor at
        // all, since it only advances by actually draining contiguous frames (see its own doc).
        let advance_past_restart_threshold = RESTART_GAP_FRAMES + 5;
        for frame_number in 0..advance_past_restart_threshold {
            buffer.push(1, frame_number, frame(1, 1), false, t0);
            render(&mut buffer, SAMPLES_PER_10MS, t0);
        }
        let cursor_before_reset = buffer.speakers.get(&1).unwrap().next_frame_number.unwrap();
        assert!(
            cursor_before_reset > RESTART_GAP_FRAMES,
            "test setup must actually push the cursor past the restart threshold via real consumption"
        );

        // A reset to frame_number 0 (upstream's 5s-silence iFrameCounter reset) must restart the
        // stream instead of being counted as ~1000 late frames.
        buffer.push(1, 0, frame(1, 222), false, t0);
        let speaker = buffer.speakers.get(&1).unwrap();
        assert_eq!(speaker.late, 0, "a reset must not be counted as a late frame");
        assert_eq!(speaker.next_frame_number, Some(0), "the render cursor must restart at the reset frame_number");
    }

    #[test]
    fn a_60ms_frame_spans_six_10ms_render_blocks() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS * 6;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(6, 77), false, t0); // one 60ms packet

        for _ in 0..6 {
            let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
            assert!(out.iter().all(|&s| s == norm(77)), "every one of the six 10ms blocks must carry this frame's audio");
        }
    }

    #[test]
    fn multiple_speakers_accumulate_into_the_same_output_instead_of_overwriting() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 100), false, t0);
        buffer.push(2, 0, frame(1, 50), false, t0);

        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().all(|&s| s == norm(100) + norm(50)), "two speakers' samples must sum, not overwrite each other");
    }

    /// STEP 7.2: `JitterConfig::new`'s `target_samples` argument (not just the hardcoded
    /// `JITTER_TARGET_SAMPLES` default) must actually be what a freshly-created speaker buffers up to
    /// before it starts playing — this is what makes the settings-page margin meaningful.
    #[test]
    fn a_custom_initial_target_from_jitter_config_new_is_honored() {
        let config = JitterConfig::new(SAMPLES_PER_10MS * 5); // 50ms, distinct from the 4-frame default
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();

        // Below the custom target (5 frames): still buffering.
        for i in 0..4u64 {
            buffer.push(1, i, frame(1, 1), false, t0);
        }
        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().all(|&s| s == 0.0), "must still be buffering below the custom target");

        // The 5th frame reaches the custom target and playback starts.
        buffer.push(1, 4, frame(1, 1), false, t0);
        let out = render(&mut buffer, SAMPLES_PER_10MS, t0);
        assert!(out.iter().any(|&s| s != 0.0), "must start playing once the custom target is reached");
    }

    #[test]
    fn render_into_returns_the_number_of_contributing_speakers() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 100), false, t0);
        buffer.push(2, 0, frame(1, 1), false, t0);

        let (_, contributors) = render_with(&mut buffer, SAMPLES_PER_10MS, t0, &VoiceLevels::default());
        assert_eq!(contributors, 2);
    }

    /// STEP 8.1: a muted speaker's samples are excluded from `out` and from the `contributors` count,
    /// but their queue still drains normally (see `render_into`'s own doc for why: this must not back
    /// up their buffer or block their talk-spurt boundaries).
    #[test]
    fn a_locally_muted_speaker_is_drained_but_excluded_from_the_mix() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 100), false, t0); // muted
        buffer.push(2, 0, frame(1, 50), false, t0); // not muted

        let mut levels = VoiceLevels::default();
        levels.set_mute(1, true);
        let (out, contributors) = render_with(&mut buffer, SAMPLES_PER_10MS, t0, &levels);

        assert!(out.iter().all(|&s| s == norm(50)), "only the unmuted speaker's samples should be in the mix");
        assert_eq!(contributors, 1, "a muted speaker must not count as a contributor");
        assert!(buffer.speakers.get(&1).unwrap().residual.is_empty(), "the muted speaker's queue must still drain normally");
    }

    /// STEP 8.1: Local Volume — a session without a volume plays unchanged, a
    /// session with one is scaled before summing.
    #[test]
    fn a_speakers_local_volume_scales_their_contribution_to_the_mix() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 100), false, t0); // half volume
        buffer.push(2, 0, frame(1, 100), false, t0); // unchanged (absent from the map)

        let mut levels = VoiceLevels::default();
        levels.set_volume(1, 0.5);
        let (out, _) = render_with(&mut buffer, SAMPLES_PER_10MS, t0, &levels);

        assert!(out.iter().all(|&s| s == norm(100) * 0.5 + norm(100)), "session 1 must be halved, session 2 unchanged");
    }

    /// A muted speaker contributes nothing regardless of any `volumes` entry — mute takes priority over
    /// volume rather than the two multiplying (see `render_into`'s own doc).
    #[test]
    fn mute_overrides_a_nonzero_local_volume_entry() {
        let mut config = test_config();
        config.target_samples = SAMPLES_PER_10MS;
        let mut buffer = JitterBuffer::new(config);
        let t0 = Instant::now();
        buffer.push(1, 0, frame(1, 100), false, t0);

        let mut levels = VoiceLevels::default();
        levels.set_mute(1, true);
        levels.set_volume(1, 2.0);
        let (out, _) = render_with(&mut buffer, SAMPLES_PER_10MS, t0, &levels);

        assert!(out.iter().all(|&s| s == 0.0), "muted must silence the speaker even with a volume entry present");
    }

    #[test]
    fn a_new_volume_is_reached_across_one_block() {
        let mut buffer = JitterBuffer::new(JitterConfig { target_samples: SAMPLES_PER_10MS, ..test_config() });
        let t0 = Instant::now();
        for i in 0..3 {
            buffer.push(1, i, frame(1, i16::MAX), false, t0);
        }
        let mut levels = VoiceLevels::default();
        let mut block = |levels: &VoiceLevels| render_with(&mut buffer, SAMPLES_PER_10MS, t0, levels).0;
        assert!(block(&levels).iter().all(|&s| s == 1.0));

        levels.set_mute(1, true);
        let falling = block(&levels);
        assert!(falling.windows(2).all(|pair| pair[1] < pair[0] && pair[0] - pair[1] < 0.01), "no step");
        assert_eq!(falling.last(), Some(&0.0));
        assert!(block(&levels).iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_recording_gets_each_voice_as_loud_as_it_is_heard_and_at_the_same_moment() {
        let mut buffer = JitterBuffer::new(JitterConfig { target_samples: SAMPLES_PER_10MS, ..test_config() });
        let t0 = Instant::now();
        for (session, value) in [(1, 10_000), (2, 1000), (3, 500)] {
            (0..3).for_each(|number| buffer.push(session, number, frame(1, value), false, t0));
        }
        let mut levels = VoiceLevels::default();
        levels.set_volume(1, 0.5);
        levels.set_mute(2, true);
        let (mut tap, mut blocks, _) = Tap::new(t0);
        let mut out = vec![[0.0; 2]; SAMPLES_PER_10MS];
        // The first block sets up what is kept for each speaker.
        buffer.render_into(&mut out, t0, &levels, None);
        let (allocations, _) = crate::alloc_count::count(|| buffer.render_into(&mut out, t0, &levels, Some(&mut tap)));
        assert_eq!(allocations, 0);
        let mut heard: Vec<_> = std::iter::from_fn(|| blocks.pop().ok()).map(|block| (block.session, block.start, block.samples().len(), block.samples()[9])).collect();
        heard.sort_by_key(|heard| heard.0);
        assert_eq!(heard, [(1, 0, SAMPLES_PER_10MS, [5000; 2]), (3, 0, SAMPLES_PER_10MS, [500; 2])], "nothing of the muted one");
    }

    #[test]
    fn the_others_are_quieter_while_a_priority_speaker_talks() {
        let mut buffer = JitterBuffer::new(JitterConfig { target_samples: SAMPLES_PER_10MS, ..test_config() });
        let t0 = Instant::now();
        for i in 0..3 {
            buffer.push(1, i, frame(1, 10_000), false, t0);
        }
        let mut levels = VoiceLevels::default();
        levels.set_priority(2, true);
        let block = |buffer: &mut JitterBuffer| render_with(buffer, SAMPLES_PER_10MS, t0, &levels).0;
        assert_eq!(block(&mut buffer)[0], norm(10_000), "nobody with priority talks");
        // Silent but talking, so that the block holds only the other voice.
        buffer.push(2, 0, frame(3, 0), false, t0);
        block(&mut buffer);
        let lowered = *block(&mut buffer).last().unwrap();
        assert!((lowered - norm(10_000) * 0.1259).abs() < 1e-3, "{lowered}");
    }

    /// STEP 9.9 (WP-R03 D-5): with a cap of N, an (N+1)th speaker leaves N streams; the speaker heard
    /// least recently (not the first one created) is evicted and reported as no longer talking.
    #[test]
    fn a_new_speaker_at_the_cap_evicts_the_least_recently_heard_one() {
        let mut buffer = JitterBuffer::new(test_config());
        buffer.set_max_speakers(NonZeroUsize::new(3).unwrap());
        let t0 = Instant::now();
        for session in [1, 2, 3] {
            buffer.push(session, 0, frame(1, 1), false, t0);
        }
        // Speaker 1 speaks again, so speaker 2 is now the one heard least recently.
        buffer.push(1, 1, frame(1, 1), false, t0);
        assert_eq!(
            buffer.take_talking_changes(),
            vec![(1, Some(HeardAs::Speech)), (2, Some(HeardAs::Speech)), (3, Some(HeardAs::Speech))]
        );

        buffer.push(4, 0, frame(1, 1), false, t0);
        assert_eq!(buffer.speakers.len(), 3);
        assert!(
            !buffer.speakers.contains_key(&2),
            "the least recently heard speaker is evicted"
        );
        assert_eq!(buffer.take_talking_changes(), vec![(2, None), (4, Some(HeardAs::Speech))]);

        // A known speaker's next packet never evicts anyone.
        buffer.push(3, 1, frame(1, 1), false, t0);
        assert_eq!(buffer.speakers.len(), 3);
        assert!(buffer.take_talking_changes().is_empty());
    }

    /// Lowering the cap removes the surplus at once, least recently heard first; without a cap the
    /// buffer keeps every speaker (the pre-STEP 9.9 behaviour, used by the tests above).
    #[test]
    fn lowering_the_cap_evicts_the_surplus_at_once() {
        let mut buffer = JitterBuffer::new(test_config());
        let t0 = Instant::now();
        for session in 1..=5 {
            buffer.push(session, 0, frame(1, 1), false, t0);
        }
        assert_eq!(buffer.speakers.len(), 5, "no cap until one is set");
        buffer.take_talking_changes();

        buffer.set_max_speakers(NonZeroUsize::new(2).unwrap());
        assert_eq!(buffer.speakers.len(), 2);
        assert_eq!(
            buffer.take_talking_changes(),
            vec![(1, None), (2, None), (3, None)]
        );
        assert!(
            buffer.speakers.capacity() >= 2 * 2 + 2,
            "room for 2 x cap + 2 streams is reserved"
        );
    }

    #[test]
    fn what_was_made_up_gives_way_to_a_late_packet() {
        let t0 = Instant::now();
        let play = |late_packet: bool| {
            let mut buffer = JitterBuffer::new(test_config());
            buffer.push_concealed(1, 0, frame(2, 5)); // nobody is speaking yet
            buffer.push(1, 0, frame(2, 100), false, t0);
            buffer.push_concealed(1, 2, frame(2, 1));
            buffer.push(1, 4, frame(2, 300), false, t0);
            if late_packet {
                buffer.push(1, 2, frame(2, 200), false, t0);
            }
            buffer.push_concealed(1, 2, frame(2, 7)); // has its place already, or is still the first one's
            let mut out = vec![[0.0; 2]; 6 * SAMPLES_PER_10MS];
            buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
            buffer.push_concealed(1, 2, frame(2, 7)); // over
            assert_eq!(buffer.speakers[&1].queued_samples, 0);
            [0, 2, 4].map(|start| out[start * SAMPLES_PER_10MS][0])
        };
        assert_eq!(play(false), [norm(100), norm(1), norm(300)]);
        assert_eq!(play(true), [norm(100), norm(200), norm(300)]);
    }

    /// A voice goes on while its next packet does not come. If the packet was lost, that took its place; if it was late, it
    /// is played. After 100 ms there is silence.
    #[test]
    fn a_starved_voice_is_continued_without_adding_delay() {
        let t0 = Instant::now();
        let block = 2 * SAMPLES_PER_10MS;
        let starved = || {
            let mut buffer = JitterBuffer::new(JitterConfig { target_samples: SAMPLES_PER_10MS, ..test_config() });
            let mut out = vec![[0.0; 2]; block];
            buffer.push(1, 0, frame(3, 100), false, t0);
            buffer.conceal_starved(block, t0, |_, _, _| panic!("there is a whole block"));
            buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
            let mut asked = Vec::new();
            for _ in 0..2 {
                buffer.conceal_starved(block, t0, |session, missing, pcm| {
                    asked.push((session, missing));
                    pcm.resize(missing, [9, 9]);
                });
                out.fill([0.0; 2]);
                buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
                assert_eq!(out[block - 1][0], norm(9));
            }
            assert_eq!(asked, [(1, SAMPLES_PER_10MS), (1, block)], "only what is missing");
            buffer
        };
        let next_block = |buffer: &mut JitterBuffer| {
            let mut out = vec![[0.0; 2]; block];
            buffer.render_into(&mut out, t0, &VoiceLevels::default(), None);
            out[0][0]
        };

        let mut lost = starved();
        // The 30 ms that were played stand for one lost packet and half of another.
        lost.push_concealed(1, 6, frame(1, 1));
        lost.push(1, 7, frame(2, 300), false, t0);
        assert_eq!(next_block(&mut lost), norm(1));

        let mut late = starved();
        late.push(1, 3, frame(2, 200), false, t0);
        assert_eq!(next_block(&mut late), norm(200));

        let mut gone = starved();
        let mut blocks = 0;
        for _ in 0..20 {
            gone.conceal_starved(block, t0, |_, missing, pcm| {
                blocks += 1;
                pcm.resize(missing, [9, 9]);
            });
            next_block(&mut gone);
        }
        assert_eq!(blocks, 4, "100 ms in all");
    }
}
