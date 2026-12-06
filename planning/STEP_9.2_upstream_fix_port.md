# STEP 9.2 — Porting upstream Mumble fixes (and closely related bugs)

Status: **done** (implementation + automated tests; live checks of device recovery, IPv6 voice and the
connect timeout against a real server still to be done — see "Live verification" at the bottom).

Opened by a triage of upstream Mumble (`mumble-voip/mumble` from `dedc8fbf`, the source of librumble's
`proto/*.proto`, to `ca092bfa`, the merge of PR #7541) and `libmumble` for fixes to bugs `rumble`
inherited. The triage found two inherited bugs (A1, A2), three related bugs with no upstream counterpart
(X1-X3) and one optional hardening (H1). A code review running at the same time added a jitter-buffer
crash and asked for dead-connection detection alongside X3. Every finding was checked against the code
before fixing it; all of them held. No `/grill-me` session: every fix has an upstream or review-given
shape, and none needs a design choice not already covered by `PLAN.md`.

## 1. A2 — state keyed by recycled session/channel ids (upstream PR #7402, `4e90a996`; listener part of #7517)

A Mumble server hands a departed user's session id to the next user who connects and reuses a temporary
channel's id once it is gone. `rumble` kept everything keyed by those ids:

- `net::bridge::drive_connection`'s Local Mute set and Local Volume map: a newcomer with a recycled
  session started locally muted or volume-adjusted. Both now live in a small `LocalAudioPrefs` type with
  `set_mute`/`set_volume`/`forget_session`; the `UserRemove` arm calls `forget_session`.
- `ui::RosterView`'s `session_only_prefs` (certificate-less users) and selection: dropped on
  `UserRemove` through `RosterView::forget_session`.
- `RosterView`'s `collapsed`/`hidden_channels`/`pinned_channels` and selection, and every user's
  `listening_channels`: `Roster::apply_channel_remove` now returns the removed subtree
  (`Option<BTreeSet<u32>>`, `None` = refused as before) and strips it from `listening_channels` itself;
  `RosterView::forget_channels` prunes the view sets.

The pruning lives in two pure functions in `state::roster` (`forget_channels`, `forget_session`), so it
is tested without gpui; `RosterView`'s methods are one-line wrappers and `main.rs` only calls them.

## 2. Jitter buffer: hostile forward `frame_number` jump (code review, severity High)

`frame_number` is chosen by the remote client and relayed unchanged. A backward jump was already a
restart, but a forward gap was filled with silence in one allocation: one packet at +200,000 frames took
about 190 MB and queued 33 minutes of silence, and `gap_frames as usize * 480` could overflow.
`next + frames_10ms` also overflowed for frame numbers near `u64::MAX` (a panic in debug builds).

`SpeakerStream::fill_residual` now treats a forward gap wider than the buffer's own maximum depth
(`drop_samples`, 400 ms by default) as a restart and jumps the cursor without inserting silence;
smaller gaps are filled as before. The cursor advance uses `checked_add` and reseeds from the next
packet on overflow. Found in code review; no upstream fix in the triaged range.

## 3. X3 — connect timeout and dead-connection detection

There was no timeout on TCP connect, TLS or the Mumble handshake (librumble leaves it to the caller), so
a server that accepted TCP and never answered left the UI "connecting" forever. All three stages now
share one 30 s deadline, the original client's default (`Settings::iConnectionTimeoutDurationMsec`,
`ServerHandler::serverConnectionTimeoutOnConnect`); running out is a normal `ServerDisconnected` reason
naming the stage ("Connection to host:port timed out (TLS handshake, no answer within 30 s).").

At the review's request the same commit adds dead-connection detection that mirrors the original
client: `drive_connection` counts TCP pings the server has not answered and disconnects with "Server is
not responding to TCP pings." once 4 are in flight (`iMaxInFlightTCPPings`, checked in
`ServerHandler::sendPingInternal`, reset on every received `Ping`). Related upstream change: PR #7417
(the server now drops clients that don't authenticate within 10 s).

Deviation from the original: upstream's 30 s timer covers the TCP connect and the TLS handshake (it is
started with the connect and stopped on `encrypted`; the Mumble handshake is then bounded by the ping rule,
20-25 s); `rumble` covers connect + TLS + handshake with one deadline, since librumble had no timeout of
its own anywhere in that path.

*Corrected in STEP 9.6:* this paragraph first said that upstream's timer covers "the TCP connect only".
That was wrong; it covers TCP and TLS (librumble `porting/plans/WP-L03-connection-timeouts.md` §2.1, §2.4).
Since STEP 9.6 these rules live in librumble (WP-L03) and rumble keeps the 30 s overall deadline on top of
them; see `STEP_9.6_librumble_alignment.md`.

## 4. X1 — voice over IPv6

`VoicePath::start` bound the UDP socket to `0.0.0.0` and then connected it by resolving the hostname
again. For an IPv6 server the connect failed and the connection got no voice at all (not even the
receive-only tunnel). `VoiceSetup` now carries the TCP stream's `peer_addr()`; the socket binds `[::]:0`
or `0.0.0.0:0` to match it and connects to exactly that address, as upstream's `ServerHandler` does for
an IPv6 TCP peer (the UDP path touched by PR #7345). This also removes the second DNS lookup, which could
pick a different address than the TCP connection used.

## 5. X2 — `mumble://[::1]:port` links

`servers::parse_mumble_url` split host and port with `rsplit_once(':')`, keeping the brackets in the host
and rejecting `[::1]` without a port. A new `split_host_port` parses RFC 3986 IP-literals (brackets
stripped, content must be an IPv6 address, optional `:port`) and rejects an unbracketed host with several
colons as ambiguous. Found while checking upstream PR #7288 (upstream's own URL parsing was fine).

## 6. A1 — audio device loss (upstream PR #7134, `33db0dd3`)

Two parts, two commits:

- **Speech burst termination** (`net::voice::VoicePath::drain_capture`, which now takes the caller's
  clock): when no capture frame arrives for 200 ms (`CAPTURE_STALL_TIMEOUT`), the spurt ends whatever the
  transmit mode or PTT key says — one terminator packet (silent if there was nothing left to pad) and
  `is_transmitting()` false, which clears the local talking indicator. It resumes by itself once frames
  flow again. Upstream ends the spurt on the device-loss notification; cpal has none, so the gap stands
  in for it.
- **Stream recovery** (new `audio::recovery`, `AudioController::poll_recovery`): each cpal stream gets a
  `StreamHealth` (an atomic "broken" flag set by the error callback for anything but a buffer
  under/overrun, and an atomic callback counter bumped by the data callback — one relaxed add, still
  realtime-safe). `StreamWatch` flags a stream as lost when it is broken or has had no callback for 3 s.
  `main.rs` polls every 2 s; a lost stream is reopened on the configured device, falling back to the
  system default (`reopen_with_fallback`), retried on every poll while it fails. While the default stands
  in, the configured device is looked for again every 10 s and switched back to when it reappears. Saved
  device names are never changed. Outcomes go to the chat log ("Audio input device was lost and has been
  reopened.", "... using the system default ... until it comes back.", "... lost (...). Retrying in the
  background.", "... is back; switched to it again."), rate-limited so a device that dies right after
  every reopen isn't announced every two seconds.

Deviations from upstream: polling instead of OS device notifications (cpal 0.17 has none), and a
data-callback stall watchdog in addition to the error flag, because ALSA reports an unplugged device as a
stream of backend-specific errors or a stream that just stops. Known limitation, same as a manual output
device change since STEP 7.1: if the replacement output device has a different channel count, a live
connection's mixer keeps the old count until the next reconnect. Recovery only exists when an audio
device was available at startup (no `AudioController` otherwise — unchanged).

## 7. H1 — certificate hash changes (hardening after upstream PR #7541, `1051f779`)

`Roster::apply_user_state` accepted a `hash` in every `UserState`. Servers without #7541 relay a hash a
client sets in its own `UserState`, and `rumble` keys the persisted Local Mute/Ignore/Volume/Nickname on
it, so a locally muted user could escape the mute (or borrow someone else's prefs) by announcing a new
hash. Once a session has a non-empty hash, a different or empty one is now ignored and logged. A recycled
session starts clean because `UserRemove` drops the user entry.

## Skipped

Nothing from the assigned list. The triage's FEATURE items (not saving passwords, Ctrl+wheel volume,
Force TCP, QoS marking, etc.) were out of scope for this STEP and are not recorded here; that decision
belongs to the coordinator.

## Test coverage

509 tests in `rumble` (up from 475 at the start of this STEP); `cargo clippy --all-targets` shows only
the same pre-existing warning (an enum variant name ending with the enum's name) as before. New tests:

- A2: `apply_channel_remove` returns the subtree and drops listeners (listen, remove, re-create the id,
  not listening); `forget_channels` prunes all three sets and a selection inside the subtree but keeps an
  unrelated one (including a *user* row with the same number); `forget_session` drops only that session's
  prefs and selection; `LocalAudioPrefs` forgets a session and stores only non-default volumes. Not
  covered: the gpui wiring in `main.rs`/`RosterView` (thin calls) and the `UserRemove` arm in
  `drive_connection` (a one-line call; a full end-to-end test would need an encrypted voice exchange).
- Jitter: a +200,000 frame jump plays both packets back to back with no large allocation; a small gap is
  still filled with exactly the right amount of silence; frame numbers at `u64::MAX` don't panic and the
  stream recovers.
- X3: `run_connection_with_timeout` against a local TCP listener that never speaks TLS reports a
  "timed out (TLS handshake ...)" disconnect within the deadline; `drive_connection` against a duplex
  server that swallows pings disconnects after exactly 4 unanswered pings (tokio paused clock, enabled by
  adding `test-util` to tokio's dev-dependency features). Not covered: the TCP-connect and handshake
  stages' own timeout branches (same `timeout_at` pattern, no cheap way to make a connect hang locally).
- X1: bind-family choice (pure); `VoicePath::start` sends to exactly the given IPv4 peer with no manual
  reconnect; the same test over `[::1]` **skips itself** when the machine has no IPv6 loopback, which is
  the case in this sandbox — the IPv6 path is therefore only covered by the pure test here.
- X2: `[::1]:1234`, `[::1]`, credentials + path + query with `[2001:db8::1]`, user@`[...]` without a port,
  malformed forms (unclosed bracket, port without colon, empty port, non-IP in brackets, unbracketed
  IPv6), plain IPv4 host with port.
- A1: stall mid-spurt sends exactly one full-length terminator after 200 ms and not before, only once, and
  transmission resumes when frames return; same under PTT with the key held; PTT with no capture at all
  doesn't stay transmitting. `audio::recovery`: fatal vs. non-fatal errors, a healthy stream never needs a
  reopen, a fatal error does (even with callbacks still running), a stall trips at exactly 3 s, and the
  configured/default/no-device fallback policy. `AudioController`: the configured-device probe throttling
  and the chat-report rate limiting. Not covered: the actual cpal device enumeration/reopen and the
  callbacks themselves — they need real hardware (same limitation as every `cpal` path since STEP 6b).
- H1: a known hash can be neither changed nor cleared; a hash is accepted when none is known yet, and
  re-sending the same one is not a change.

## Live verification

Not done in this session (no audio hardware, no IPv6, no live server reachable from the sandbox). To
check live:

- Unplug and replug a USB headset during a call (and/or switch the PipeWire/PulseAudio default device):
  the chat log reports the loss/reopen, audio comes back without restarting, the local talking indicator
  goes off within ~200 ms of the mic disappearing, and the headset is picked up again once replugged.
- Connect to a murmur over IPv6 (an IPv6 literal favorite and a `mumble://[addr]:port` link): voice works
  in both directions over UDP.
- Connect to a host:port that accepts TCP but never answers (e.g. `nc -l`): "timed out" after 30 s.
- Pull the network cable (or drop packets with a firewall rule) while connected: "Server is not
  responding to TCP pings." after about 20-25 s.
