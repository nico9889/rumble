# STEP 9.6 — Alignment to librumble WP-L03 (connection timeouts) and WP-L04 (allocation-free voice)

Status: **done** (implementation + automated tests; live checks against a real server still to be done — see
"Live verification" at the bottom).

Done on 2026-12-06 on work branch `wip/step-9.6`. The `mumble-client` pin moves from librumble `188f1da` to
`6132f2e` (librumble main, the merge of WP-L03 and WP-L04). Both work packages are additive and rumble compiled
unchanged against them (their T7/T8 consumer checks); this STEP takes up what they offer, as their alignment
sections ask (librumble `porting/WP-L03.md` and `porting/WP-L04.md`, "Follow-ups"; plans
`porting/plans/WP-L03-connection-timeouts.md` §7.1 and `porting/plans/WP-L04-allocation-free-voice.md` §7.1).
Owner decision taken in WP-L03 and kept here: D-7 (B), an overall 30 s deadline on top of librumble's per-stage
bounds. No `/grill-me` session: both alignments are specified by the librumble plans.

## 1. Pin move (`e215baa`)

`rev = "6132f2ea06733456066b8ff39e8aeac30ff2b6c2"` and `cargo update -p mumble-client`. Besides the three
librumble crates, the lock only re-points the dependency lists of `prost-build`, `prost-derive` and `tempfile` at
versions already in the lock (`heck` 0.5, `itertools` 0.13, `getrandom` 0.4); no crate is added or removed. At the
pin move alone (no rumble change) the voice path already dropped from 2-4 allocations per packet to 1 (WP-L04's
owned API wrappers); the tests of §3 measured that 1.

## 2. WP-L03: connection time rules from librumble (`4aad2af`)

**Before:** rumble's own `CONNECT_TIMEOUT` (30 s) as one deadline over three `tokio::time::timeout_at` wrappers
(`TcpStream::connect((host, port))` with DNS, the TLS handshake, `Connection::from_stream`), `set_nodelay` and
`peer_addr` by hand, and a `tokio::time::interval` with a counter of unanswered TCP pings
(`MAX_IN_FLIGHT_TCP_PINGS`, default `MissedTickBehavior::Burst`).

**Now** (`net::bridge`):

- `run_connection_with_deadline` builds `Timeouts::default().with_deadline(now + 30 s)` (`connect::CONNECT_TIMEOUT`)
  and calls `connect::connect_host(host, port, tls_config, &timeouts)`, which resolves the name, tries each address
  with one 30 s window for TCP connect plus TLS handshake (upstream's connect timer covers both), sets
  `TCP_NODELAY` and returns the stream with the address it reached (`VoiceSetup { peer }`, unchanged for the UDP
  socket and IPv6). The trust-store check stays between `connect_host` and `Connection::establish(…,
  ConnectionOptions::default(), &timeouts)`, which bounds the Mumble handshake to 25 s
  (`Timeouts::handshake_bound`). The same `timeouts` value goes to both calls, so the 30 s deadline spans
  everything, the certificate check included.
- `describe_connect_error` maps `ConnectError` to the texts rumble already showed. `TimedOut { stage, after,
  overall }` keeps "Connection to host:port timed out (<stage>, no answer within <n> s)."; `<n>` is 30 when the
  overall deadline ended the stage and the stage's own bound otherwise (25 for a Mumble handshake that started
  within 5 s). The stage names are `ConnectStage`'s `Display`: "host name resolution", "TCP connect",
  "TLS handshake", "Mumble handshake". `Tcp` → "TCP connect to host:port failed: …", `Tls` → "TLS handshake
  failed: …", `Handshake` → `describe_handshake_error` (unchanged), plus two new texts for the resolution
  failures ("Could not resolve host: …"), which tokio used to report as a TCP connect failure.
- `client_cert_tls` shrinks to `config_for(identity)`, an adapter to librumble's
  `tls::client_config_with_client_auth`; its private copy of the accept-any-certificate verifier is gone (the
  module's premise "librumble can't be modified" no longer held). The anonymous path uses `tls::client_config()`.
  Its test (the identity is presented as a TLS client certificate) is kept and now runs through
  `tls::connect_with_config`.
- `drive_connection` uses `ping::KeepAlive::new(&Timeouts::default())`: a TCP `Ping` every 5 s, the first after
  5 s, `Tick::Dead` at the tick that finds 4 unanswered (`ping::MAX_IN_FLIGHT_PINGS`) → "Server is not responding
  to TCP pings." (text unchanged); every received `Ping` calls `keepalive.on_pong()`.
- The `select!` is `biased;`. Arm order: voice pump timer, UDP ping timer, `next_event`, keep-alive tick, UDP
  receive, connection commands. **Deviation from plan §7.1**, which puts `next_event` first: the two periodic voice
  timers are ready at most once per period, so polling them first cannot starve any other arm, while a busy TCP
  stream polled first could delay the 20 ms voice pump. What the plan needs is kept: `next_event` comes before the
  keep-alive tick, so a pong that has arrived is counted before a tick that would otherwise find it missing.
- `rustls-pki-types` is no longer a direct dependency (`rustls::pki_types` re-exports it) and `tokio-rustls`
  moved to `[dev-dependencies]` (only `client_cert_tls`'s test server uses it). Both stay in the graph through
  `mumble-client`; the lock only loses the edge from `rumble`.

STEP 9.2 §3 is corrected: upstream's 30 s timer covers TCP **and** TLS, not "the TCP connect only".

### Behaviour changes the owner may notice

- **A server that completes TLS but never finishes the Mumble handshake** is now dropped 25 s after the TLS
  handshake (usually about 25-26 s after clicking Connect), with "(Mumble handshake, no answer within 25 s)".
  Before: 30 s after the start and "within 30 s". If TCP + TLS took more than 5 s, the 30 s deadline still comes
  first and the text says 30 s, as before.
- **DNS failures** read "Could not resolve host: <error>" instead of "TCP connect to host:port failed: failed to
  lookup address information: …"; a resolver that hangs is named "host name resolution" instead of "TCP connect".
- **An invalid host name** (not a DNS name or IP literal) is refused before any connection is opened; the text
  loses its rustls suffix ("invalid server hostname \"…\"").
- **An identity whose key rustls cannot use** fails before the TCP connect ("TLS handshake failed: the identity's
  certificate cannot be used: …"), so it no longer costs one of Murmur's 10 connection attempts per 120 s.
- **Keep-alive:** a late tick (stalled process or runtime) is delayed, not caught up in a burst, so a stall no
  longer counts several pings at once and drops a healthy server. Timing otherwise unchanged (first ping after
  5 s, disconnect about 20-25 s after the server goes silent).
- **Several addresses:** in practice unchanged. `connect_host` would move to the next address after a timeout too,
  but with a 30 s window per address under a 30 s overall deadline, a first address that blackholes still uses the
  whole 30 s (the timeout is an overall one, which ends the loop). After a TCP error (refused, unreachable) the
  next address is tried, as tokio's `connect((host, port))` did before.
- Unchanged: the Cancel button (it aborts the task, which drops the connect future), the title states, the
  certificate prompt, UDP voice in the TCP peer's address family, UDP→tunnel fallback, mute/deafen sent before the
  roster burst, the AR-03a legacy-server notice, all handshake-rejection texts.

## 3. WP-L04: allocation-free voice send and receive (`d327645`, `2f5ddc2`)

**Send** (`net::voice::VoicePath`): `encode_frame` uses `encode_audio_frame_into` and the UDP ping
`encode_ping_into` (new `encode_udp_ping`, used by `send_udp_ping`), both into one `packet_scratch: BytesMut`
created with `MAX_UDP_PACKET_SIZE` capacity and shared with `encode_tunnel_frame` (the old `tunnel_scratch`).
`encode_frame` now returns `&[u8]`, like `encode_tunnel_frame`; `drive_connection` sends the slice.

**Receive:** `handle_incoming` uses `decode_packet_into` / `decode_tunnel_packet_into`. The PCM buffer comes from
the jitter buffer: `JitterBuffer::take_pcm_buffer(capacity)` hands out an emptied buffer it has finished with (or a
new one), `push` takes it as before, and every place that used to drop a frame's `Vec` now keeps it for reuse —
after rendering (`fill_residual`), for a late frame, an overflow drop, a stream restart, a replaced duplicate and
`remove_speaker`. A non-audio packet (ping, legacy codec, error) returns the buffer at once
(`recycle_pcm_buffer`). At most 64 spare buffers are kept (`MAX_SPARE_PCM_BUFFERS`); each is created with
`voice::MAX_FRAME_SAMPLES_PER_CHANNEL` (5 760 samples, 120 ms mono, about 11 KB), so a decode never grows it.
rumble decodes mono (librumble's `DecodeChannels` default), as the jitter buffer and mixer expect (stereo since `WP-R24-stereo.md`).
`IncomingOutcome::Audio { samples }` comes from `DecodedVoice::Audio { pcm_len }`. The jitter buffer still does
not depend on `mumble-client` types (the capacity is a parameter).

**Bug fixed on the way:** a second frame with the same `frame_number` replaced the queued one in the `BTreeMap`
but its samples stayed in `queued_samples`, which drifted up and caused needless overflow drops (lost audio) for
a speaker whose frames arrived twice (e.g. once over UDP and once through the tunnel around a transport switch).
The replaced frame now leaves the count.

### Allocation counts (measured)

Counting allocator: `alloc_count` (test-only), a copy of librumble's `tests/alloc_free_voice.rs` harness. rumble is
a binary crate, so it is the global allocator of the unit-test binary; it counts only while armed, per thread, so
other tests are unaffected. libopus allocations (C `malloc`) are not visible to it.

Workload of `the_receive_path_allocates_nothing_per_packet_or_tick`: three continuous speakers (20 ms mono Opus
frames, one per speaker per 20 ms tick), a swapped pair every 10 ticks, one late frame every 10 ticks, one lost
frame every 25 ticks, a server UDP ping every 7 ticks; per tick, every packet through `handle_incoming`, then
`Mixer::render` of one 20 ms block and `take_talking_changes`, as `drive_connection`'s pump does. 50 warm-up ticks,
500 measured ticks (1 551 packets), over UDP (decrypted) and through the tunnel (plaintext).

| Per call | librumble `188f1da` (WP-L04 base, librumble's own count) | At the pin move (`e215baa`) | After this STEP |
| --- | --- | --- | --- |
| `handle_incoming`, audio packet, UDP | 4 (decrypt, prost `Audio`, `opus_data`, PCM) | 1 (1 480 in 1 551 calls) | **0** |
| `handle_incoming`, audio packet, tunnel | 3 | 1 (1 480 in 1 551 calls) | **0** |
| `handle_incoming`, ping | 1 | 0 | 0 |
| `Mixer::render` + jitter buffer, per 20 ms tick | not measured | 0 | 0 |
| `take_talking_changes`, per tick (no edge) | not measured | 0 | 0 |
| `encode_frame` (UDP datagram) | 3 | 1 | **0** |
| `encode_tunnel_frame` | 0 (STEP 9.3) | 0 | 0 |
| UDP ping encode | 2 | 1 | **0** |

The steady-state `BTreeMap` of the jitter buffer does not allocate: its root node is kept when the queue empties
and a speaker's queue stays well below a node's 11 entries. Nothing in the network→jitter→mixer path allocates per
packet or per tick any more.

### Residual: talk-spurt edges

`a_talk_spurt_allocates_only_at_its_edges` (one speaker, six spurts of 50 frames with a terminator, then the drain):
**5 allocations per talk spurt** after the first (10 for the first, while the buffers warm up); **0 for every frame
inside a spurt**. By reading the code, the five are: the `(session, true)` talking change (the list was handed out
by `mem::take` and is empty), the stream's `BTreeMap` root node at its first frame, its `residual` `VecDeque` when
playback starts (the second frame, when the 40 ms target is reached), the `finished` list in `render_into` and the
`(session, false)` talking change at the end. A spurt lasts seconds, so this is a few allocations per second at
worst with many speakers, and it is the cost STEP 9.4 §6 already accepted ("only on talk-spurt edges").

Proposal, not done (it changes the jitter buffer's speaker lifecycle, not just a buffer): keep retired
`SpeakerStream`s in a small spare list and reset them instead of creating new ones (keeps the node and the
`VecDeque`), keep `finished` as a field, and let `take_talking_changes` drain into a caller-owned `Vec` instead of
`mem::take`. That would make the edges allocation-free as well.

Other residuals, unchanged and outside rumble: the TCP read path copies each tunnelled frame inside librumble
(WP-L04 R-1); a new sender's Opus decoder is a C allocation (R-2); the first packet of a new sender may grow the
decoder map once.

## Skipped / follow-ups

- **`VoiceSession::forget_sender` is not called on `UserRemove`.** `drive_connection` drops the departed user's
  jitter stream but not their Opus decoder in the `VoiceSession`, so a recycled session id (STEP 9.2 A2) is decoded
  with the previous speaker's decoder state for its first frames. librumble now offers `forget_sender`; a one-line
  call in the `UserRemove` arm, not done here because it is outside this STEP's scope.
- The talk-spurt proposal above.
- `cargo fmt --check` still fails on the whole crate, as at baseline (see below); a one-off `cargo fmt` commit is
  the owner's call.

## Test coverage

| | Baseline (`origin/main` `32e10d7`, and at the pin move) | After |
| --- | --- | --- |
| `cargo test -p rumble` | 563 | 574 (+11) |
| `cargo clippy -p rumble --all-targets` | 1 warning (`enum_variant_names`, `chat/model.rs:87`) | the same 1 warning |
| `cargo fmt --check` | fails: 1 355 hunks in 60 files (not enforced since STEP 9.3) | fails: 1 369 hunks; the new `alloc_count.rs` is clean, the rest follow the surrounding files' existing (non-rustfmt) style |

New tests:

- WP-L03 (`bridge`, 4): a refused TCP connect keeps its "TCP connect to host:port failed" text through
  `connect_host`; a timeout names its stage and shows 30 s for the overall deadline, 25 s for the handshake bound,
  "host name resolution" for the resolver; the other failure texts (TCP, TLS, reject, no address);
  `drive_connection` stays connected for a minute while the server answers every ping (fails without
  `on_pong`). Kept and passing: `run_connection_times_out_when_the_server_never_answers_the_tls_handshake` (300 ms
  deadline, "TLS handshake") and `drive_connection_disconnects_when_tcp_pings_go_unanswered`, which now asserts
  `ping::MAX_IN_FLIGHT_PINGS`.
- WP-L04 (`voice`, 3; `jitter`, 3; `alloc_count`, 1): the receive path and the send path allocate nothing per
  packet or tick (fail on the pin-move code with the counts above); the talk-spurt edge cost and zero inside a
  spurt; a rendered frame's buffer is handed out again (same pointer); late, removed and recycled buffers return
  and the spare list is bounded; a duplicate frame does not inflate the count (fails without the fix); the harness
  counts only the closure's allocations.

Not covered: the Mumble-handshake and TCP-connect timeouts end to end (no cheap way to stall a local handshake
behind the trust-store check, which reads the user's real store; the stage mapping is unit-tested and librumble
tests the stages themselves on a paused clock), DNS failures end to end (no resolver in the sandbox), a
multi-address host, and an identity key rustls rejects.

## Live verification

Not done in this session (no live server reachable from the sandbox). To check live:

- Connect to a normal server, anonymously and with an identity: connects, voice both ways, the registered user is
  recognized.
- `nc -l <port>` (accepts TCP, never speaks TLS): "timed out (TLS handshake, no answer within 30 s)" after 30 s;
  Cancel during the wait disconnects at once.
- A host name that does not resolve: "Could not resolve <host>: …".
- Pull the network cable while connected: "Server is not responding to TCP pings." after about 20-25 s; suspend
  the laptop for a few seconds while connected to a healthy server and resume: the connection stays up.
- Talk with several people for a while and listen for dropouts (the jitter buffer now recycles its buffers).
