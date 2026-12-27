# WP-R24: received voice in stereo

**Status: done** (2026-12-27). The owner heard that a stereo source sounds centered and a little muffled in rumble, compared with the official client.

## Why it was mono

Twice, and either alone was enough:

- `VoiceSession` decodes mono unless told otherwise, and the jitter buffer and the mixer were made for that (limit accepted in STEP 7.5).
- `f32_config_at_sample_rate` took the first configuration of a device. A sound server on Linux offers one channel first, so rumble opened every
  output with one, and also a microphone that was to be recorded in stereo.

## Measured before the change (synthetic signals, the same packets for both clients)

- libopus's mono decoding is a correct downmix: the average of the two sides. The comment in `net/voice.rs` that spoke of wrong samples was mistaken.
- On music, rumble was at most 0.4 dB below the official client in any band. What was lost was the width, and what differs between the sides: with a
  short delay between them up to 4 dB in a band. That this is what sounded muffled is likely, not proven.
- Nothing else in the path changes the sound when packets come regularly.

## What changed

- Decoding, jitter buffer, mixer and microphone test are stereo. A sample there is a pair (`convert::StereoSample`), so every count is still a length
  of time. Speech sent in mono is on both sides.
- **Full separation**, chosen by the owner: each side is played as it was sent, like the official client with "Headphones". Without that option it
  plays 72 % of one side and 28 % of the other on each loudspeaker.
- A device gets two channels if it offers them, else more, of which the first two are used, else one, which gets the middle. The mixer lays every
  block out for the device of that moment: changing to one with other channels no longer needs a new connection.
- The echo canceller still gets one channel, the middle of what is played.
- The warning about a microphone that is not really stereo looks at the default configuration of the device, since a sound server converts.
- librumble (WP-L13): the decoders do not invert phase, so that the middle loses nothing. librumble-bot does not decode: nothing to align.

Checked live with a real server and PulseAudio, 440 Hz on the left and 1000 Hz on the right at the same level: before, one channel with both at half the
level on each loudspeaker; after, two channels, each tone at its level on its own side and nothing on the other.

## Not done: missing packets

The same measurements showed that a missing or late packet leaves a hole of silence, and that raising `target_samples` after an underrun has no effect
until the next speech. The official client lets Opus fill the hole and also waits longer on a bad network.

**The owner does not want rumble to wait longer: low latency comes first.** Filling the hole needs no waiting and stays possible, with an addition to
librumble that decodes a lost packet of a sender.
