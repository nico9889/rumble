# STEP 9.7 — Voice transport policy, Force TCP and per-server UDP memory (WP-R02 part 2)

Status: **done** (implementation + automated tests, as owner decision O-5 asks; no live firewall test).

Done on 2026-12-06 on work branch `wip/wp-r02-2` (from `origin/main` `409895e`, STEP 9.6 merged). Plan:
`WP-R02-rumble-tunnel-and-udp.md` part 2 (rev. 2), tasks R0-R6. Library side: librumble main `c156822` (WP-L05,
`porting/WP-L05.md`, ADR-0052). The owner accepted every decision of plan §2.7 as recommended:

| Id | Decision |
| --- | --- |
| R-D1 | (A) the icon goes on the **own user row** of the roster, after the name and the mute/deafen icon |
| R-D2 | (A) shown **always while voice is available**: muted colour for UDP, warning colour for the fallback, normal colour for Force TCP; a tooltip in every state |
| R-D3 | (A) the per-server memory is keyed by **`host:port` as typed** |
| R-D4 | (A) a new Settings **"Network"** page with a **"Connection"** group holding the Force TCP switch |
| R-D5 | (A) a Force TCP change applies **at once** to the running connection |
| R-D6 | (A) a system chat line on **every automatic fallback and return**, upstream's sentences; none for a remembered server at connect, none under Force TCP |

Commits: `c62a02c` (pin move), `56e5752` (network thread, settings, memory, roster icon, chat lines, tests),
`fdedfa1` (Settings page), and this log.

## 1. Pin move (`c62a02c`, task R1)

`rev = "c1568222868fe0bec4d54435ce65cbb8b3f3b8e3"` and `cargo update -p mumble-client`: the lock re-points only
`mumble-client`, `mumble-crypto` and `mumble-proto` (7 lines). WP-L05 is additive; rumble compiled at the pin move
without a warning (rumble never named the deprecated `udp::UdpFallbackPolicy`).

## 2. Network thread (`net/voice.rs`, `net/bridge.rs`; task R2)

**Removed:** `UdpPolicy` with `UDP_PING_INTERVAL_UNCONFIRMED` (1 s), `UDP_PING_INTERVAL_CONFIRMED` (5 s) and
`UDP_CONFIRM_TIMEOUT` (10 s); `ResyncPolicy` with `RESYNC_FAILURE_THRESHOLD` (5) and `RESYNC_COOLDOWN`; the
`udp_ping_timer` arm of `drive_connection` with its own timestamp counter; `IncomingOutcome::Ping`'s
`udp_confirmed_changed`; `NetEvent::UdpStateChanged`. `Transport` stays (it tags a received packet as UDP or tunnel).

**`VoicePath`** owns `mumble_client::transport::TransportPolicy` (created in `VoicePath::start` with the
connection's mode and the server's remembered hint) and `mumble_client::voice::ResyncRule`, both on
`tokio::time::Instant` (WP-L05 D-4). New methods: `route`, `ping_plan`, `transport_state`, `on_tcp_pong(&Ping, now)`,
`set_force_tcp(bool, now) -> PingPlan`, `encode_tunnel_ping` (into the same scratch buffer as the frames);
`send_udp_ping(socket, timestamp, now)` sends nothing on a legacy (pre-1.5) session and otherwise calls
`on_udp_ping_sent` after the attempt, whatever the send result (librumble WP-L05 "Deviations": a legacy server never
reads the protobuf ping, so the policy must count none there and never falls back).

**`handle_incoming`** (now taking the tokio clock; the jitter buffer gets `now.into_std()`): a UDP datagram that
decrypts, whether or not it then parses, calls `resync.on_decrypted`; `Decrypt(Rejected)` calls
`on_decrypt_failure` and asks for a resync when the rule says so; `Decrypt(TooShort)` is a failure that never asks;
a datagram that decrypts but does not parse is the new `IncomingOutcome::MalformedUdpPacket`. Tunnel payloads never
touch the rule (unchanged since part 1). `apply_crypt_setup_update` no longer resets anything: the rule follows the
time since the last datagram that decrypted, which the first good datagram under the new key updates.

**`drive_connection`:**

- After the voice path starts (and the self-mute of review M9), one `NetEvent::VoiceTransportChanged` reports the
  starting state: `Udp { confirmed: false }`, `Fallback(RememberedBroken)` for a remembered server, or `Forced`.
  It comes after `ServerConnected` and before the roster burst.
- Keep-alive arm (`Tick::Ping`): the tunnelled ping first if `ping_plan().tunnel` (a fatal send error ends the
  connection, a locally refused one is logged), then the UDP ping if `ping_plan().udp`, then the TCP `Ping` with the
  crypt statistics. The UDP and tunnelled pings use the TCP ping's timestamp.
- `Message::Ping`: `keepalive.on_pong()` as before, then `path.on_tcp_pong(&ping, now)` (the server's `good`, absent =
  0, and our `crypt.good()`). On `FellBack` one tunnelled ping goes out at once (ADR-0052 D-10). Every transition,
  and every change of the shown state (e.g. UDP confirmed both ways), is reported.
- Voice pump: `if path.route() == VoiceRoute::Udp` → `encode_frame` + `socket.send`, else `encode_tunnel_frame` +
  `send_udp_tunnel` (unchanged otherwise, including the 1024-byte guard and the AR-03a legacy refusal).
- `ConnectionCommand::SetForceTcp(bool)` (new): `path.set_force_tcp`, the new state reported, and the tunnelled ping
  the returned plan asks for (on entering Force TCP). A no-op without a voice path.
- The UDP socket is bound under Force TCP too (as upstream), so switching Force TCP off works at once and voice the
  server still sends over UDP is read.
- The pump tick reads the time as `tokio::time::Instant::now().into_std()` (the same instant as `std` outside paused
  tests), so the jitter buffer sees one clock in the paused-clock tests.

**Domain types at the boundary (CLAUDE.md):** `net::VoiceTransportState { Udp { confirmed }, Fallback(FallbackReason),
Forced }`, `net::FallbackReason { RememberedBroken, CannotSend, CannotReceive, CannotSendOrReceive, Other }` (`Other`
for a cause a later librumble adds; `FallbackCause` is `#[non_exhaustive]`), `net::TransportTransition { FellBack {
remember }, Recovered }` with `memory_update()`, converted from librumble's types in `net/voice.rs`. The event is
`NetEvent::VoiceTransportChanged { server, state, transition }`.

## 3. Settings, connect and memory (task R3)

- `Settings` gains `force_tcp: bool` and `udp_broken_servers: BTreeSet<String>`, both defaulted by the existing
  container-level `#[serde(default)]`: an older `settings.toml` loads with Force TCP off and no remembered server.
  `SettingsStore::set_force_tcp`, `udp_known_broken(host, port)` and `apply_udp_memory(server, update)` (saves only
  when the set changed, through the atomic 0600 write of STEP 9.4).
- The key is `net::server_key(host, port)` = `"host:port"` as typed, the same shape as the TLS pin store's key
  (R-D3). `ConnectParams` gains `udp_known_broken: bool` (in its hand-written `Debug` too), filled by
  `ui::server_list` from the settings; the certificate-trust retry carries the value of the attempt it retries.
- `NetworkBridge` keeps the Force TCP setting in a `Cell`, seeded from the settings at startup (`seed_force_tcp`) and
  stamped into `NetCommand::Connect` / `AcceptCertificateAndConnect` like `SelfAudioState` (owner brief). The
  connect builds `LocalVoice { options, self_audio, transport: TransportStart { server, force_tcp,
  udp_known_broken } }`, which now goes through `spawn_connection` → `run_connection` → `drive_connection` in place
  of separate `self_audio` and `voice_options` arguments.
- `main.rs`, on `VoiceTransportChanged`: applies `transition.memory_update()` to `server` (mark on a fallback where a
  direction never worked, clear on a return, nothing otherwise), stores the state in `state::Roster::voice_transport`
  (cleared with the roster on connect and disconnect) and writes the chat line of §5.

## 4. Settings page (`fdedfa1`, tasks R4)

Settings › **Network** (new page between Shortcuts and Appearance, cable icon) › group **Connection** › switch
**"Force TCP mode"**, description: "Use only TCP to talk to the server. More overhead, and a lost packet causes a
noticeable pause; use it only if UDP does not work." Toggling it saves `force_tcp` and calls
`NetworkBridge::set_force_tcp`, which remembers it for the next connect and sends `ConnectionCommand::SetForceTcp`
to the running connection (R-D5).

## 5. Roster icon, accessible name, chat lines (task R5)

> **Superseded in part by STEP 9.8** (owner decision of 2026-12-06 amending R-D2): no icon and no accessible-name
> suffix while voice goes over UDP, and none on a pre-1.5 server; the `radio` icon and the UDP rows of the table
> below are gone. The TCP rows are unchanged. See `STEP_9.8_remaining_ux.md` §1.

- Two Lucide icons vendored as the others (`assets/icons/rumble/radio.svg`, `cable.svg`) and registered in
  `ui::assets` (constant, `load` arm, `list` entry).
- Own user row only, after the name and the mute/deafen icon: `radio` for UDP, `cable` for the tunnel, coloured by
  `ui::colors::transport_icon(TransportIconTone)`: the theme's `muted_foreground` (UDP), `warning` (fallback) or
  `foreground` (Force TCP), each moved to at least 3:1 (WCAG 1.4.11) against every roster row surface (sidebar,
  selected, accent, hovered, window background). The bundled-theme sweep (`every_bundled_theme_meets_the_minimums`)
  checks all three tones against all five surfaces in every bundled theme.
- Tooltip (gpui-component `Tooltip`):

  | State | Icon | Tooltip |
  | --- | --- | --- |
  | `Udp { confirmed: true }` | radio, muted | "Voice over UDP." |
  | `Udp { confirmed: false }` | radio, muted | "Voice over UDP (checking the connection)." |
  | `Fallback(RememberedBroken)` | cable, warning | "Voice through TCP: UDP did not work with this server last time. Checking UDP again in the background." |
  | `Fallback(CannotSend)` | cable, warning | "Voice through TCP: UDP packets cannot be sent to the server. Checking UDP again in the background." |
  | `Fallback(CannotReceive)` | cable, warning | "Voice through TCP: UDP packets cannot be received from the server. Checking UDP again in the background." |
  | `Fallback(CannotSendOrReceive)` | cable, warning | "Voice through TCP: UDP packets cannot be sent to or received from the server. Checking UDP again in the background." |
  | `Fallback(Other)` | cable, warning | "Voice through TCP: UDP does not work with this server. Checking UDP again in the background." |
  | `Forced` | cable, normal | "Voice through TCP: Force TCP mode is on (Settings › Network)." |

- The own row's accessible name (`user_row_label`) ends with ", voice over UDP", ", voice over TCP (fallback)" or
  ", voice over TCP (Force TCP)"; other rows are unchanged.
- Chat lines (R-D6, `ui::transport_chat_line`), only for automatic transitions: "UDP packets cannot be sent to the
  server. Switching to TCP mode." / "UDP packets cannot be received from the server. Switching to TCP mode." / "UDP
  packets cannot be sent to or received from the server. Switching to TCP mode." / "UDP packets can be sent to and
  received from the server. Switching back to UDP mode." (generic for an unknown cause: "UDP does not work with the
  server. Switching to TCP mode."). Nothing at connect (also on the tunnel for a remembered server) and nothing for a
  Force TCP change; under Force TCP the policy makes no transition. The old line "No confirmed UDP path to the
  server — voice is using a slower TCP fallback." is gone.

## 6. Deviations from the plan

- **Event shape:** `VoiceTransportChanged { server, state, transition: Option<TransportTransition> }` instead of
  `{ state, remember: Option<bool> }`: the chat lines need to tell a fallback from a return (a fallback with
  `remember: false` has no memory update), and the owner brief asked for the server key in the event.
  `TransportTransition::memory_update()` gives the plan's `remember`.
- **Force TCP is not a `ConnectParams` field** but stamped by `NetworkBridge` like `SelfAudioState` (owner brief);
  `udp_known_broken` is a `ConnectParams` field as planned.
- **Clock:** only the transport policy and the resync rule use `tokio::time::Instant` (`handle_incoming`, the
  keep-alive and pong call sites); capture, VAD and jitter buffer keep `std::time::Instant`. The plan said "the voice
  code"; converting the audio side brings nothing to the tests.
- **Resync reset on `CryptSetup` dropped** (the old `ResyncPolicy::reset`): `ResyncRule` has no reset and needs none.
- **`MalformedUdpPacket`** is new: a datagram that decrypts but does not parse counted as a decrypt failure before;
  it now counts as decrypted (only `Decrypt(Rejected)` counts, WP-L05 follow-ups).
- **Tests:** `udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` lives in `net/voice.rs` (the plan
  allowed either); `remember_marks_and_unmarks_the_server` tests the pure helper in `state/settings.rs`; two tests
  added beyond the plan (§7). `settings_default_without_the_new_fields` uses `settings.toml` (the plan said `.json`).
- **Gate:** `cargo fmt --check` was not run as a gate (the owner brief: fmt is not enforced and no crate-wide rustfmt;
  new code follows the files' style). `cargo clippy --all-targets` is clean apart from the pre-existing
  `enum_variant_names` on `chat/model.rs`.
- The intermediate commit `56e5752` builds with two dead-code warnings (`set_force_tcp` before its Settings caller in
  `fdedfa1`).

## 7. Tests (task R2-R5)

574 → **583** (`cargo test -p rumble`, all green; the bridge tests repeated six times without a failure).

| Test | Where | Proves |
| --- | --- | --- |
| `drive_connection_sends_a_udp_ping_with_every_tcp_ping` | `net/bridge.rs` | 12 TCP pings in 61 s, a UDP ping at the same instant as each, every 5 s, none in between; events `Udp { confirmed: false }` then `Udp { confirmed: true }` |
| `drive_connection_force_tcp_sends_no_udp_ping_and_tunnels_voice` | `net/bridge.rs` | under Force TCP the UDP socket receives nothing, speech arrives as `UDPTunnel` audio, a tunnelled ping per tick, one event `Forced` at 0 |
| `drive_connection_falls_back_when_the_server_counts_nothing` | `net/bridge.rs` | `FellBack { remember: true }` with `Fallback(CannotSendOrReceive)` at exactly 25 s; voice over UDP before, through the tunnel after; tunnelled pings at 25, 30, …, 45 s; one UDP ping per tick continues |
| `drive_connection_returns_to_udp` | `net/bridge.rs` | UDP works from 60 s: `Recovered` (memory `Some(false)`) between 75 and 80 s, then voice over UDP and no more tunnelled pings |
| `drive_connection_starts_on_the_tunnel_for_a_remembered_server` | `net/bridge.rs` | `Fallback(RememberedBroken)` at 0 without a transition, speech tunnelled, UDP probed, and voice returns since UDP works |
| `set_force_tcp_applies_to_the_running_connection` | `net/bridge.rs` | `SetForceTcp(true)` at 31 s: `Forced` and a tunnelled ping at 31 s, none on UDP until 41 s, speech tunnelled; `false` at 41 s: `Udp { confirmed: false }`, four UDP pings by 61 s, speech on UDP; no transition |
| `drive_connection_sends_no_udp_ping_on_a_legacy_session` (extra) | `net/bridge.rs` | a 1.4 server with UDP dead: no datagram at all, no tunnelled ping, no fallback in 61 s |
| `the_bridge_remembers_force_tcp_for_the_next_connect` (extra) | `net/bridge.rs` | seed/set keep the stamp; `local_voice` builds the key `host:port` and the hint |
| `udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` | `net/voice.rs` | no request within 4 s of a good datagram; one at 5.1 s, then not again for 5 s; a too-short datagram and a tunnel payload never ask |
| `settings_default_without_the_new_fields` | `state/settings.rs` | an older file loads with `force_tcp = false` and an empty set; both round-trip; the key includes the port |
| `remember_marks_and_unmarks_the_server` | `state/settings.rs` | `Some(true)` inserts, `Some(false)` removes, `None` changes nothing; only real changes are reported |
| `transport_tooltip_texts`, `user_row_label_names_the_transport`, `transport_chat_lines_follow_the_transitions_only` | `ui/roster.rs` | every state and cause has its text, icon and tone; the own row's accessible name names the transport, other rows do not; chat lines only on transitions |
| `connection_status_ignores_transport_events` | `ui/connection_status.rs` | the phase is unchanged (replaces the `UdpStateChanged` case) |

Changed: `drive_connection_replies_to_an_unexpected_crypt_setup_shape_over_tcp` and
`connection_command_update_voice_options_does_not_disrupt_a_live_voice_path` expect the starting
`VoiceTransportChanged`; `the_send_path_allocates_nothing_per_packet` also measures `encode_tunnel_ping` (0
allocations); the two receive-path allocation tests pass the tokio clock and still measure 0 per packet in steady
state. Removed: `udp_policy_*` (3) and `resync_policy_*` (3).

The bridge tests use a scripted server: the duplex TCP stream of the existing tests plus a non-blocking std UDP
socket on loopback, drained at every server wake-up (each TCP frame and a 10 ms poll), so a datagram is recorded at
the virtual instant it was sent. The server decrypts with its own `VoiceCryptState`, counts and echoes UDP pings only
while `udp_works(t)`, and answers TCP pings with its count in `good`. Speech is 100 ms of a sine pushed into a capture
ring under `TransmitMode::Continuous`.

## 8. What changes for the user

- Connecting starts voice on UDP at once (before: on the tunnel until a UDP pong). On a network that blocks UDP, voice
  is lost until the fallback about 25 s after connecting (upstream's cost, ADR-0052 R-3); the server is then
  remembered and the next connection starts on TCP and returns to UDP by itself if UDP works again.
- The own roster row shows the radio icon (muted) while voice goes over UDP and the cable icon (warning colour) on the
  fallback or (normal colour) under Force TCP, with the tooltips of §5.
- Chat lines on a fallback and a return (§5).
- Settings › Network › Connection › "Force TCP mode".

## 9. Residuals

- **Pre-1.5 servers:** no UDP ping is sent, so the icon stays "Voice over UDP (checking the connection)." for the
  whole connection, although outgoing voice is refused there (AR-03a notice) and the server tunnels its voice to us.
  Cosmetic; a later change could hide the icon when outgoing voice is refused. **Fixed in STEP 9.8:** a legacy
  session reports no transport, so no icon is shown.
- **Non-Murmur servers** may treat the tunnelled ping differently (ADR-0052 R-1); unverified.
- A server that never reports `good` falls back after 20 s and is remembered (ADR-0052 R-2, as upstream).
- The memory is unbounded (one short entry per server that ever failed, as upstream's table) and has no UI to clear
  it; a successful return clears an entry.
- No live test against a real Murmur behind a UDP-blocking firewall (O-5: automated tests only). Suggested manual
  check: block UDP to the server, connect, wait ~25 s for the chat line and the cable icon, reconnect (cable icon at
  once, "last time" tooltip), unblock, wait ~20 s for the return line.
