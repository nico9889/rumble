# WP-R22: voice activation that lets fewer noises through

**Status: the echo test is done (section 5)**, the rest waits for the decisions in section 3. Findings and measurements: `reviews/2026-12_audio_capture_review.md`.

librumble and librumble-bot: nothing. The bot has no microphone, and voice activation is `rumble`'s own.

## 1. Steps

1. **The preview tells the truth.** The echo test uses the same decision as a call when the mode is voice activation. The meter shows whether something is
   sent, holds short peaks, and empties when nothing feeds it.
2. **The gate opens at 0.8 and stays open above a lower value; the gain starts lower** (D-3, D-4).
3. **The voice activity listens before the noise suppression**, after echo cancellation and high-pass: two sonora instances instead of one. The high-pass
   also runs without echo cancellation.
4. **Two frames in a row open the gate, and what was said meanwhile is sent too** (D-2).
5. **RNNoise as a choice of noise suppression** (D-5), for clicks during speech. Not for now.
6. **A setting rebuilds only its own stage**, so the gain and the echo canceller keep what they learnt.

The statements that the review found wrong are corrected with the step that touches them.

## 2. Checks

Tests of the gate (start, end, one frame, two frames, what was kept back), of packet sizes and of a changed whisper target; the probe again with the final
code; a live check with the official server; echo with speakers by the owner.

## 3. Decisions of the owner

**D-1. The echo test in voice activation.**
1. **(recommended)** One hears only what a call would send.
2. Everything is heard, as today.
3. A switch in the settings.

**Answer (2026-12-24): 1.** Otherwise the test does not show the real situation.

**D-2. Keeping sound back to recognise a click.** Only in voice activation, not with push-to-talk.
1. **(recommended)** 40 ms: two frames decide, and the start of words is cut less than today.
2. 20 ms: one frame decides; some more noises pass.
3. Nothing: only the thresholds change, and most thuds still pass.

**D-3. The threshold.**
1. **(recommended)** One field as today, which is where it opens; the value for staying open follows from it. A saved 0.5, today's default, becomes 0.8;
   any other value stays.
2. Two fields, as upstream.

**D-4. The gain at the start.**
1. **(recommended)** +6 dB: quiet voices take 2 to 4 seconds to reach their level.
2. 0 dB: 4 to 8 seconds, and no boost of a first click.
3. +15 dB, as today.

**D-5. RNNoise (crate `nnnoiseless` 0.5.2, BSD-3-Clause, pure Rust, 133 KB, brings `easyfft`).**
1. **(recommended)** Yes, as a choice in the settings after steps 1 to 4; whether it becomes the default is decided after listening to it.
2. No: clicks during speech stay.

**Answer (2026-12-24): not for now**, more analysis first. D-2 to D-4 are open.

**Also looked at: `reuse-rs` 0.4.0** (NVIDIA RE-USE, asked by the owner on 2026-12-24): no. It only suppresses noise, so sonora would stay for echo,
gain and voice activity. Its README gives 8.4 to 14.7 ms for each 20 ms at 16 kHz on an Apple M3, 21.4 ms with 8 layers without Apple's library, and
140 to 165 MB of memory; sonora needs 0.13 to 0.21 ms for each 10 ms. The weights of the real-time model are for non-commercial use only, which does not
fit distributing them with a program under the GPL; the models under a free license do not run in real time.

## 4. To analyse: devices with more than one microphone

In mono, `audio/capture.rs` (`ring_samples_for_frame`) averages all channels of the device. If one of them is a microphone near the keyboard, its noises
are mixed with the voice before any filter. "Stereo" keeps two channels apart but sends both. Neither lets the user choose one microphone. To check with a
recording of the separate channels: how much louder clicks and taps are in one than in the other, compared with speech. A choice of the channel would be
a new step, before the thresholds are set.

Before that comes what the operating system offers. On some laptops with a Realtek ALC287 the microphones are on two inputs of the codec, and only one
of them is the default ([alsa-ucm-conf issue 892](https://github.com/alsa-project/alsa-ucm-conf/issues/892)). The input level matters too: on such
hardware 100 % can stand for +60 dB, so that 44 % still amplifies by about 39 dB.

Checked on one such laptop: the codec has two internal inputs, its "Capture Source" selects one of them, and that is the pair by the screen. The
microphone near the keyboard is not mixed in, so averaging the channels is not the cause there. What remains is the high input level and noise that
travels through the case. Next: a real recording of taps and of dragging on a touchpad, run through the probe.

## 5. Log

**Echo test (2026-12-24).** `audio/vad.rs` has `VoiceActivation`, the model with its gate; the call (`net/voice.rs`) and the echo test
(`audio/loopback.rs`) both ask it. What it holds back is not heard, and the gain does not see it, as in a call. With push-to-talk and continuous
transmission everything is heard as before. The first screen that shows it is "Enable loopback" on the "Voice" page; the audio wizard uses the same test.
1052 tests pass. Live, with 12 synthetic clicks in 6 seconds: 12 are heard with continuous transmission, 2 with voice activation.
Not done yet from step 1: the meter does not show whether something is sent, and keeps its last value when nothing feeds it.
