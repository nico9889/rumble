# Review of the capture pipeline: why short noises get through (2026-12-24)

Question: clicks of mouse and keyboard and taps on a touchpad seem to pass both the noise suppression and the voice activation. No product code was
changed. What to do about it is in `planning/WP-R22-voice-activation.md`; the probe and its full table are in `tools/audio-probe/`.

## In short

- **The echo test plays everything.** It is the only preview without a connection, and it has no gate: 100 % of the clicks are heard, about 15 dB
  louder than the suppression left them. In a call the gate stops most of them.
- **The noise suppression is not made for clicks.** It removes steady noise (at -50 dBFS, to -69) and lowers real clicks by 1 to 8 dB. "Very high" is
  no better than "High" for them.
- **One frame of 20 ms above the threshold opens the gate for 220 ms.** 5 to 24 % of real mouse clicks open it, 7 to 48 % of keys, and 80 to 100 % of
  low thuds and taps at normal levels.

## The order today

`net/voice.rs` (`drain_capture`), frames of 20 ms at 48 kHz:

1. sonora: high-pass, echo cancellation, noise suppression (`audio/dsp.rs`, `suppress_noise`). **With echo cancellation off there is no high-pass.**
2. The level meter: peak after the suppression.
3. Voice activity (RNN), on the suppressed signal; the higher of two 10 ms scores (`audio/vad.rs`).
4. The gate: one threshold, 0.5, opens at once, holds 200 ms.
5. Gain, only on frames that are sent. **It starts at +15 dB**, sonora's default, which `rumble` does not set.

Frame sizes and sample scales are right. A change of any setting on the "Voice" page builds all stages again, so the gain is back at +15 dB and the echo
canceller starts from nothing.

## Causes, by effect

1. **The echo test has no gate** (`audio/loopback.rs`, `tick`; by design, says its comment). Upstream's local loopback has one.
2. **The gain undoes the suppression.** Peak of a mouse click: recorded -18 dBFS, suppressed -21.3, sent -11.0. A key: -18, then -5.9.
3. **The suppression hardly touches clicks.** Mouse 2.9 to 8.2 dB, keys 0.7 to 2.7, low taps 0.3 to 1.6.
4. **The gate knows no attack time and no second threshold.** A noise that opens it sends 250 to 300 ms.
5. **The suppression makes the voice activity more nervous.** Fed before it, 3 % instead of 13 % of mouse clicks at -18 dBFS open the gate, with the same
   start of speech.
6. **A quiet room is worse.** With noise at -80 dBFS 32 % of those clicks open it, 13 % at -65, 5 % at -50.

## The preview against a call

| | In a call | Echo test, wizard | Neither |
|---|---|---|---|
| Level shown | after suppression | same | the last value stays |
| Threshold and hold | applied | not applied | none |
| Reference for the echo canceller | yes | never fed | none |

The bar of the voice activity shows the probability, never whether something is sent: during the hold it is below the mark while audio goes out. It has
no peak hold, so a click of one frame may not show. The level bar turns green for every click at -18 dBFS, which looks like "sent". This part comes from
reading the code.

## What the gate could do

Percent of the noises that open it, at peaks of -6 / -18 / -30 dBFS. Speech: how much of its start is cut (median / 90th percentile) and how much is lost.

| Gate | Mouse | Keys | Door knocks | Thuds (synth.) | Tonal taps (synth.) | Start cut, ms | Speech lost |
|---|---|---|---|---|---|---|---|
| **Now** | 24/13/5 | 48/7/14 | 100/94/88 | 100/80/53 | 100/100/100 | 40/80 | 2.8 % |
| B0: opens at 0.8, stays open above 0.5 | 5/5/2 | 17/3/7 | 82/65/65 | 43/23/17 | 100/97/100 | 40/100 | 3.4 % |
| A1: B0, fed before the suppression, 20 ms kept back | 3/0/0 | 7/3/3 | 65/47/29 | 10/7/0 | 93/83/73 | 20/100 | 2.1 % |
| **A2: A1 with two frames in a row, 40 ms kept back** | **0/0/0** | **3/3/3** | **53/29/18** | **0/0/0** | 83/77/67 | **20/100** | **2.2 %** |
| C: RNNoise's own probability, as A2 | 2/0/0 | 3/0/0 | 24/0/12 | 3/0/0 | 93/77/50 | 20/100 | 2.4 % |
| E: `earshot`, 0.7 / 0.4, as A2 | 10/6/2 | 28/7/3 | 24/47/41 | 0/13/7 | 3/7/40 | 0/60 | 0.7 % |

A gate cannot remove a click **during** speech. RNNoise can: behind the echo canceller it lowered loud mouse clicks and keys by 13 to 25 dB, but knocks by
2.7 and tonal taps by 0.3. Without a high-pass in front its probability kept the gate open all the time on pink noise, so it is not proposed as the gate.
sonora has no transient suppressor; it was removed upstream.

Upstream has two thresholds and a hold too, and no minimum duration. It offers RNNoise as a choice.

## Statements in our documents that do not hold

- "AGC2 pumps upwards in silence" (`audio/dsp.rs`, `STEP_6c`, `PLAN.md`): measured, the gain stays at +15.0 dB through 38 s of noise and clicks. It is the
  initial gain that makes clicks loud.
- "Clicks are not solvable without a dedicated model" (`STEP_6c`): A2 solves most of it for mouse, keys and thuds.
- "The voice activity should see the suppressed signal" (`STEP_6c`, `audio/dsp.rs`): for clicks the opposite measured better.
- "The same thing upstream loops" (`audio/loopback.rs`): upstream's is gated, and ours has no reference for the echo.

## Limits

- Real: 63 mouse clicks, 29 keys, 17 door knocks (ESC-50, CC BY-NC, only measured, not kept), typing, about 50 utterances of speech. Levels were set by us.
- Synthetic: thuds, taps on a touchpad, room noise. No real recording of a touchpad was found; tonal taps are the weak point of every gate here.
- Not checked: real echo through speakers, how RNNoise sounds, stereo, A2 together with RNNoise. The gate was simulated in Python with the rule of
  `VadGate`.
