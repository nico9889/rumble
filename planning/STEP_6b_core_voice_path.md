# STEP 6b — Core voice path

Stated goal in PLAN.md: **actually hear each other**. Split into 5 phases via `/grill-me` before
starting (see the plan approved in session); each phase has its own commit, with build/test/clippy
clean before moving to the next, and a live check against the real test server as soon as there was
something audible to verify.

## What was done

**Phase 1 — UDP + `VoiceSession` in `drive_connection`, synthetic source.** `net::voice::VoicePath`
owns one `VoiceSession` per connection plus the two policies that `librumble/porting/STEP_9.md`
explicitly leaves to the caller: `UdpPolicy` (`udp_confirmed`, confirmed only by a
`VoiceEvent::Ping` arriving on the real socket, never by the TCP tunnel) and `ResyncPolicy` (5 failed decrypts
within a 5s cooldown → `build_resync_request`). `drive_connection` gains an optional `voice_setup`
parameter; three new `select!` arms (UDP recv, pump every 20ms, UDP ping/policy), each
with the `if` guard of `tokio::select!` so that they are simply never polled when voice is
unavailable — the six existing `duplex` tests pass `None` and remain unchanged. `Message::CryptSetup`/
`UdpTunnel`, previously discarded in the catch-all arm, are now routed to `apply_crypt_setup_update`/
`decode_packet`; the keepalive TCP `Ping` now carries real `PingStats` from `crypt_state()` instead of the
zero default.

**Phase 2 — real jitter-buffered playback.** `audio::jitter::JitterBuffer`/`SpeakerStream`: one
buffer per `sender_session`, reordered by `frame_number` (a *sample position* counter, not
a packet counter — upstream increments it once every 10ms, so a packet of k frames occupies
`[frame_number, frame_number+k)`, and a gap of k missing frames is exactly k·480 samples of
silence, not k packets). It prebuffers up to a target before playing, a target that grows on
underrun (with a cap), discards the oldest frames beyond a threshold, and closes a talk spurt on
`is_terminator` or on timeout (lost terminator). A `frame_number` reset far behind the
cursor is treated as upstream's `iFrameCounter` reset after 500 silent frames, not
as an avalanche of "late" frames — a real correctness case, covered by a dedicated test.
`audio::mixer::Mixer` accumulates in `f32` (`1.0 == i16::MAX`, ~24 bits of headroom: the sum never
overflows regardless of the number of speakers), clips only once at the end, and expands from mono to the
device's channel layout. `audio::device`/`playback` are deliberately thin (not testable,
a real device is needed — PLAN.md already lists them among the legitimately uncovered areas): the output callback only does
`pop` from an `rtrb::Consumer` and zero-fills on underrun, with no allocation/lock/blocking.

**Phase 3 — microphone capture + push-to-talk.** `audio::capture::CaptureDrain` (pure, tested against
a real `rtrb::RingBuffer`) pulls whole 20ms frames while keeping the partial tail;
`flush_padded` zeroes the remainder to emit the terminator on release without waiting for the next
boundary. `VoicePath::drain_capture` is deliberately synchronous (no socket I/O) so the
caller can run it while holding the `VoiceEndpoints` mutex guard, and then `await` only
on the actual send *after* releasing it — a `std::sync::Mutex` must never be held across an
`.await`. The capture ring is always drained, independently of PTT (so it does not overflow while
not transmitting); frames are discarded when not transmitting. `ConnectionCommand::
SetPushToTalk`/`NetworkBridge::set_push_to_talk` follow the mold of `MoveToChannel`/`SetSelfMute`.
Hold-to-talk key (`F8` by default, override `RUMBLE_PTT_KEY`) via `on_key_down`/`on_key_up` on the
root of `RumbleWindow` — not an action binding, because `gpui` actions fire only on
key-down and PTT also needs the release edge; `is_held` filters out the operating system's auto-repeat.

**Phase 4 — "is talking" indicator, PTT sounds, remaining `NetEvent`s.** `NetEvent::TalkingChanged`:
for the local user it fires directly from the edge of the `SetPushToTalk` command (immediate, it does not
wait for the next pump tick); for each remote speaker it is drained every tick from
`JitterBuffer::take_talking_changes` (accumulated by `push()` regardless of whether there is a
render in that tick, hence drained unconditionally). It flows into `Roster::apply_talking`
(silent no-op on an unknown session) and `User::talking`, shown in the roster with the theme token
`green` + semibold weight (PLAN.md UI guidelines: never hardcoded colors) — the same highlighter
as the original, not a new convention. `SoundEvent::PttOn`/`PttOff` (assets already present since
STEP 1, never referenced) played optimistically from the key edge itself, same precedent as
`SelfMute`/`SelfDeaf` (no echo from the server for either).

**Phase 5 — polish.** Deafen now silences listening: the `Mixer` render still continues
(so each speaker's jitter buffer keeps draining normally and talk/not-talk
detection stays correct even while deafened) but the mixed audio is discarded instead of being
pushed to the device. `scripts/run-with-certificate.sh` gains `RUMBLE_PTT_KEY` (read directly by
`main.rs`, no `RUMBLE_AUTO_CONNECT_*` prefix needed).

## Accepted limits (from PLAN.md, not addressed in this STEP)

- **Sending via UDPTunnel-over-TCP is impossible**: `Connection::send_raw` requires `M: prost::Message`
  while the tunnel payload is raw bytes, and `Connection` does not expose `&mut S`. *Receiving* via the
  tunnel works for free; sending does not — made visible to the user via `NetEvent::UdpStateChanged`
  instead of failing silently.
- **No resampler**: the device is asked for a native 48kHz `f32` config; otherwise
  `AudioError::UnsupportedConfig` with the sample rates actually supported, not silently distorted audio.

## Conscious simplifications, left open for STEP 6c

- **Jitter buffer gaps filled with silence, not Opus PLC**: `VoiceSession` owns the
  per-sender decoders and does not expose a "decode a lost packet" entry point — it would need an addition to
  `librumble`.
- **Adaptive jitter buffer target only goes up**: an underrun raises the target (up to a cap),
  there is no gentle descent when the network becomes stable again — not needed to prove
  the goal of this STEP, but a permanent network degradation would leave the latency higher
  than necessary.
- **Hard-clip mixing, no limiter/AGC**: real DSP, explicitly the scope of STEP 6c along with
  AEC/NS/VAD (the library is not yet chosen, PLAN.md already states this).
- **`open_voice_io` is all-or-nothing**: input and output fail together if either is missing,
  instead of modeling partial availability (e.g. speakers only, no microphone) — a deliberate choice to keep the code
  simple in this STEP.

## Live verification (against the real test server, `TestBot` identity of `pymumble-typed`, channel 1)

Each phase was verified live as soon as there was something verifiable, not only at the end of the
STEP:
- **Phase 1**: synthetic 440Hz tone transmitted continuously, heard by the user with a real Mumble client
  in the same channel — proves the whole encode/OCB2-encrypt/send/relay/decrypt chain before
  touching an audio device.
- **Phase 2**: rumble launched with a real output device (host, not devcontainer — see the note
  below), the user confirms "I hear the audio from the other clients" — real jitter buffer + mixer + playback
  confirmed end-to-end.
- **Phase 3**: real microphone captured, PTT pressed, the user hears themselves through the other
  client — capture path confirmed in both directions.

**Environment note, not a bug**: the devcontainer has no ALSA→PipeWire bridge installed
(`pipewire-alsa`/`libasound2-plugins` missing), so `cpal::default_output_device()`/
`default_input_device()` find nothing in there even though the PipeWire socket is mounted. The
user's real desktop session (Wayland + PipeWire), on the other hand, has everything needed — the binary
already compiled in the devcontainer (same shared filesystem) runs perfectly when launched
directly on the host. The `Dockerfile` was not modified for this — out of scope for this
STEP, the devcontainer remains intended mainly for reproducible build/test/clippy, not for live audio
verification.

**Confirmed live on Wayland** (not just hypothesized): the PTT key is simply not delivered to the
application when the window does not have focus — not a `rumble`/`gpui` bug but Wayland's own security
model (no client can observe input outside its own focus without the `xdg-desktop-portal`
`GlobalShortcuts` API, mediated by the compositor). Global shortcuts remain STEP 12.

**Temporary session aid, not to be reused without reason**: two env hooks added to `main.rs`
solely for this verification — `RUMBLE_AUTO_CONNECT_CERT_DER_PATH`/`KEY_DER_PATH` (presents
a raw DER identity, bypassing `IdentityStore`/PKCS#12, to use the already-registered `TestBot` identity of
`pymumble-typed` without importing it into this machine's persistent store) and
`RUMBLE_AUTO_CONNECT_CHANNEL_ID` (moves to a specific channel right after the initial sync).
Same category as the other `RUMBLE_AUTO_CONNECT_*` hooks already present — temporary, superseded by a
real identity/channel selector (STEP 8/9).

## Test coverage (214 tests in total, up from 174 at the start of the STEP)

**Tested**: `audio::convert` (round-trip, saturation at the limits, channel expansion, buffer reuse);
`audio::mixer` (sum without clipping, clipping instead of wraparound, exact silence, accumulator
reuse); `audio::jitter` (13 tests: reordering, delay, gap = exact silence, prebuffer,
underrun raising the target with a cap, terminator that drains and removes, lost terminator that times out,
overflow that discards the oldest, `frame_number` reset treated as a restart, 60ms frame over six 10ms
blocks, multiple speakers summing, contributor count); `audio::capture::
CaptureDrain` (partial frames, `flush_padded`) against a real `rtrb::RingBuffer`; `net::voice`
(`UdpPolicy`/`ResyncPolicy`, a round-trip over a real loopback `UdpSocket`, `drain_capture` in its
four PTT variants); `net::bridge` (the six original `duplex` tests unchanged with `voice: None`, plus
a new integration test that routes an `UnexpectedShape` `CryptSetup` mid-connection through to the
actual response); `state::roster::apply_talking`; `state::ConnectionState::apply`'s no-op on
`TalkingChanged`.

**Not tested, honestly declared**: `audio::device` (config selection) and the `cpal` stream
constructors — a real device is needed, absent from the devcontainer (PLAN.md already lists this); the cpal
callbacks themselves — operating system realtime threads; audibility/latency/echo end-to-end — verified
manually live (see above), not by `cargo test`; the PTT keyboard path — depends on window focus
and on platform key delivery (confirmed manually, not automatable).

`cargo clippy --workspace --all-targets` clean, apart from the one pre-existing warning
(`chat::model::Block::CodeBlock`, not touched by this STEP) and `UdpPolicy::confirmed` — left
`#[allow(dead_code)]` with an explicit rationale as a natural accessor for a future diagnostics UI
(STEP 9), same precedent as `NetworkBridge::disconnect`.

## Addendum — "is talking" visual feedback in the roster

Opened right after the STEP was closed at the user's explicit request, once voice
was already audible live: there was no way for the user to *see* who is transmitting, also useful
as a diagnostic of their own audio sources (if you don't see your own indicator light up
when pressing PTT, the problem is upstream, not in the network).

**Verified first against the original client** (`mumble/src/mumble/UserModel.cpp`), not assumed: it swaps
the row icon entirely based on `Settings::TalkState` (`talking_off`/`talking_on`/
`talking_alt`/`talking_whisper`/`talking_muted`, colors green/blue/amber/purple/gray respectively)
— it never touches any profile image, which in the original is never visible in the row
(only in the tooltip, `UserModel.cpp:618-663`). This confirms what the user reported, but is not
directly reusable: `rumble` always shows the avatar/placeholder in that slot (STEP 5.2), unlike
the original. Final choice (the user's, between the two options proposed): the border of the round avatar
container lights up with the theme token `success` while the user is talking —
`Avatar` (`gpui-component`) already draws a 1px border (`.border_1().border_color(background)`,
`avatar.rs`), replaced with `.border_2().border_color(cx.theme().success)` when `User::talking`,
no layout hacks. The previous green+bold text highlighting on the name (introduced in Phase 4 of this
STEP) was removed so as not to have two competing visual signals for the same
state.

**Real bug found and fixed by verifying live, not hypothesized**: the side request to
"make the row margins reach the edges of the container" revealed a pre-existing problem
(from STEP 5.2/5.5), not only an aesthetic one. Removing the `.px_2()` on the `uniform_list` container
(added in STEP 5.5 to detach the highlighted background from the sidebar border) was not enough
on its own — a live screenshot showed the always-on background of the channel row
(`.bg(secondary)`, STEP 5.2) still stopping short of both edges. Real cause: `uniform_list`
(`gpui`'s `elements/uniform_list.rs`) lays out each row with `layout_as_root`, not as a normal flex
child — a `ListItem` with no explicit width therefore sizes itself to its content instead of
stretching to the row's available space. Fixed by adding `.w_full()` to every `ListItem`
returned by `render_row`, not with other padding: rows now occupy the full available
width, and the background of each one truly reaches both edges of the sidebar.

No new automated tests (pure `gpui` rendering, no non-UI logic introduced — a reason
as valid as a written list of tests, per the PLAN.md convention); verified live against
the real test server in two passes (colored ring confirmed on the first attempt; margins confirmed
only on the second, after the `.w_full()` fix). 214 tests in total (unchanged), clippy clean.
