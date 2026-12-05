# STEP 6c — Voice DSP: real VAD, NS, AGC, AEC

Stated goal in PLAN.md: AEC/NS/AGC and a real VAD (speech energy/probability), on top of the core voice
path built in STEP 6b. Split into 5 phases via `/grill-me` before starting; each phase has its
own commit, with build/test/clippy clean before moving to the next, and a live check
as soon as there was something verifiable.

## Course correction: the DSP library

PLAN.md had recorded, since the project's initial grilling session, `webrtc-audio-processing`
(C++ bindings from the `tonarino` package) as the choice for AEC+NS+AGC. Before implementing, I read the real
source instead of trusting the README:

- **No VAD.** `src/stats.rs` only exposes `echo_return_loss`, `echo_return_loss_enhancement`,
  `residual_echo_likelihood`, `delay_ms` — nothing about voice/vad/speech/probability, neither in the crate nor in the
  separate configuration crate. The README's "…and more!" line is obsolete: upstream WebRTC
  deprecated the standalone VAD years ago.
- **Windows known-broken**, not just untested: `webrtc-audio-processing-sys/build.rs` has no
  MSVC branch, the `bundled` feature requires meson+ninja+pkg-config, and GitHub issue #34 "Windows
  build" has been open since 2023 with no solution.

Discarded given the stated cross-platform priority (even though not testable in this environment) and
the real VAD as an explicit goal. Replaced with **`sonora`/`sonora-agc2`**
(`github.com/dignifiedquire/sonora`): a from-scratch port of WebRTC's AEC3+NS+AGC2, pure Rust,
no C/C++ dependencies, upstream CI covers Linux/macOS/Windows/Android/iOS — the strongest
cross-platform story among all the options evaluated. A `git` dependency pinned to an explicit `rev`
on both crates (`70c673606e1db8442a8ba20659b2bc7355555274`) — unlike the `gpui` case of
STEP 5.9, here the explicit pin works: no other part of the graph already depends on `sonora`/
`sonora-agc2` with a different source, so there is no risk of non-unified duplicate instances.

## What was done

**Phase 1 — real VAD + transmit mode.** `audio::vad::Vad` wraps WebRTC's RNN-VAD
(`sonora-agc2::vad_wrapper::VoiceActivityDetectorWrapper`), hiding its 10ms-block constraint
behind `analyze_20ms_frame` (split into two halves, maximum probability of the two). `VadGate`
adds hysteresis: immediate attack, release after 200ms of continuous below-threshold probability.
`net::voice::TransmitMode` (`Ptt`/`Voice(threshold)`/`Continuous`, from `RUMBLE_TRANSMIT_MODE`) replaces
the bare `ptt_down` in the transmit decision of `VoicePath::drain_capture`. The local "is
talking" indicator, which previously fired from the raw edge of the PTT key, now reflects the real transmit
decision (`VoicePath::is_transmitting`) — necessary because in `Voice`/`Continuous` mode the two
no longer coincide.

**Phase 2 — NS + AGC on the capture path, in two separate stages.** `audio::dsp::DspStage` owns
two independent instances of `sonora::AudioProcessing`: `suppress_noise` (always, on every captured
frame, before the transmit decision — the VAD analyzes the already-cleaned signal) and
`apply_gain` (only on frames that have already passed that decision). **Real bug found live,
not hypothesized, and fixed on the user's direct suggestion**: a first version ran NS+AGC
as a single pipeline, then passed the result to the VAD. The adaptive gain of AGC2 "pumps" upwards
during silences (it has no way to tell "quiet speech to amplify" from "quiet noise
not to amplify"), so the same synthetic keyboard click read ~0.70 VAD probability when fresh
versus ~0.75 **and 2.6× louder** after a few seconds of silence had let the gain
rise. Splitting the two pipelines solves the problem at the root: `apply_gain`, seeing only audio
actually transmitted, never gets the chance to pump during a silence.

**Phase 3 — far-end tap and delay estimation for the AEC.** `Mixer::last_rendered_mono` exposes the
already-accumulated pre-interleave mono block — the correct far-end reference for a single acoustic echo path
(not the per-channel post-expansion version for the device). `DspStage::process_render`/
`set_delay_ms` feed the *same* `suppress_noise` instance, to respect WebRTC's fixed internal
order (HPF → AEC → NS → AGC2, all inside a single `process_capture_i16` call). The delay is
the sum of the fill levels of the two rings (how much buffered audio still separates "decided" from
"device") plus a fixed margin for the device's I/O latency — recomputed on every tick, not a
constant. `process_render` runs only when a block is actually pushed to the device: while deafened, the audio
never actually reaches the speaker, so there is no real echo to model.

**Phase 4 — AEC enabled.** `Config.echo_canceller` in `DspStage::new`, behind `aec_enabled` (from
`RUMBLE_AEC`, on by default, `off` to disable it without touching phases 1-3). The parameters
`transmit_mode`+`aec_enabled` are grouped into a new `VoiceOptions` so as not to let the number of arguments of
`drive_connection` grow beyond clippy's threshold.

**Phase 5 — wrap-up.** This document, `PLAN.md` updated, `target/debug/rumble` +
`run-with-certificate.sh` (with `RUMBLE_AEC` documented).

## In-depth investigation: the ~1kHz hardware tone

During Phase 2, a live test reported the VAD "always on" (then, after the fix of the
AGC-before-VAD bug, "volatile, sometimes stays open for a long time on long sessions"), even with the microphone
volume zeroed via the hardware knob. Full diagnosis, in order (no step
required a code change until the last one):

1. Grep over the entire non-`#[cfg(test)]` source for a forgotten tone generator/test
   artifact — none found.
2. Synthetic test extended to minutes of simulated session (a `#[test]` can advance fake
   `Instant`s much faster than real time) — no drift/instability in the gating logic itself.
3. **Independent recording of the raw microphone** (`parecord` on the real PipeWire source,
   verified via `pactl`, not assumed) inspected with `ffmpeg -af astats` and a spectrogram
   (`showspectrumpic`) — found a constant tone at ~1kHz (electrical whine from the USB audio card),
   completely independent of any application code.
4. **A/B comparison with rumble running vs terminated** — identical spectrum and RMS in both
   cases, ruling out that rumble's own CPU/USB activity influences the phenomenon.
5. The real recording of the tone, run through the real pipeline (`suppress_noise` →
   `Vad::analyze_20ms_frame`) for ~7 simulated minutes, converges to a VAD probability of **0.0000** — NS
   suppresses it completely offline.
6. At the user's request, a temporary WAV dump was added (`RUMBLE_DEBUG_DUMP_CAPTURE_DIR`, header
   written by hand, no new dependency; removed at the end of the investigation) to directly compare
   what rumble captures/processes live — a real reduction of ~26dB was confirmed in a
   real session, with a residual "tonal noise" texture (a known artifact intrinsic to spectral-subtraction
   NS algorithms) as the only remaining discrepancy.

**No rumble bug found in this investigation** — the tone is a real hardware trait, handled
correctly by the NS pipeline. See the project memory for the full diagnosis playbook,
reusable for future "mysterious" audio symptoms.

## Known limits, honestly declared

- **Live verification of the AEC still pending.** It requires real speakers (never headphones — otherwise
  there is no echo to cancel) and a second Mumble client in the same channel; explicitly deferred
  by the user to a future session. The code is complete, tested (231 tests) and verified stable
  live (no crashes, normal session) with the AEC on by default — only the perceptual effectiveness
  of the echo cancellation remains to be judged by ear.
- **Residual tonal noise.** A broadband texture remains in some time windows after heavy
  suppression of stationary noise — a known limit intrinsic to spectral-subtraction NS algorithms
  (WebRTC's too), not addressed further in this STEP.
- **No further correction of the VAD's base sensitivity to broadband transients**
  (e.g. keyboard clicks): even without any AGC amplification, a "fresh" synthetic transient already
  read ~0.70 probability — an intrinsic limit of any VAD of this class towards sounds
  acoustically similar to a consonant onset, not solvable without a model dedicated to
  keyboard noise suppression (out of scope).
- **Limits already known from STEP 6b, not touched here**: sending via UDPTunnel-over-TCP is impossible (
  *receiving* works for free); no resampler (the device is asked for a native 48kHz config).

## Test coverage (231 tests in total, up from 214 at the start of the STEP)

**Tested**: `audio::vad` (gate hysteresis on synthetic probabilities; the real detector does not
panic on silence/full-scale noise); `audio::dsp` (both stages do not panic and
preserve the frame length on silence/full-scale noise/repeated inputs; `suppress_noise`
really converges to a lower level on synthetic stationary noise; `process_render`/
`set_delay_ms` do not panic inside and outside the valid range; the AEC being on does not require a
prior `process_render`); `net::voice` (dispatch of `TransmitMode` over all three variants,
including the content-independent `Continuous` mode).

**Not tested via `cargo test`, honestly declared**: the perceptual effectiveness of NS/AGC/AEC — not
measurable without a human ear, only live (see above); the additional latency introduced by the DSP
— not measured quantitatively.

`cargo clippy --workspace --all-targets` clean, apart from the one pre-existing warning
(`chat::model::Block::CodeBlock`, not touched by this STEP).
