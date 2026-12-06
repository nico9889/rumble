> Moved from the `near` repository (`docs/plans/WP-R02-rumble-tunnel-and-udp.md` at `b6a213c`) on 2026-12-05: plans and decisions live in the repository they are about. ADR numbers are kept as stable names. Part 2 was rewritten on 2026-12-06 to consume librumble WP-L05.

# WP-R02 — rumble: plaintext tunnel voice and the official client's UDP policy

**Status:**
- **Part 1 (plaintext tunnel voice): done** in STEP 9.3 (`f97c420`, `c24056c`; `STEP_9.3_dependency_refresh.md`
  "Tunnel voice"; `PLAN.md` STEP 9.3).
- **Part 2 (transport policy, Force TCP, per-server memory, icon): done** in STEP 9.7 (`c62a02c`, `56e5752`,
  `fdedfa1`; `STEP_9.7_transport_policy.md`; `PLAN.md` STEP 9.7). The owner accepted R-D1..R-D6 as recommended
  (2026-12-06) on plan rev. 2; both prerequisites (STEP 9.6, librumble WP-L05 at `c156822`) had merged. Deviations from §2.4-§2.6
  are listed in the STEP log, §6.
- **R-D2 amended on 2026-12-06 (owner decision), implemented in STEP 9.8:** option (B) replaces (A). See R-D2 in §2.7.

**Target repository:** `rumble`. Base: `origin/main` `409895e` (STEP 9.6 merged, pinning librumble `6132f2e`).
**Origin:** ADR-0014 D16 and D11, ADR-0015, `librumble/porting/plans/WP-L05-udp-transport-policy.md` (and ADR-0052
once written), `MISSING_FEATURES.md` "Force TCP mode".

---

## Part 1 — Plaintext tunnel voice (done)

rumble used to send the OCB2-encrypted UDP packet through the TCP `UDPTunnel`, and decrypted incoming tunnel payloads,
counting every failure towards its resync policy. Upstream and Murmur send and read tunnelled voice as plaintext
(`mumble@08ac9b7:src/mumble/ServerHandler.cpp:333-353, 674-684`; `src/murmur/Server.cpp:1180-1183, 1780-1800`), so
rumble's voice was lost whenever UDP was unavailable.

Fixed in STEP 9.3 with librumble's `encode_tunnel_audio_frame_into`, `decode_tunnel_packet[_raw]` and
`MAX_UDP_PACKET_SIZE` (ADR-0015 D-L1, D-L9, D-L10): `VoicePath::encode_tunnel_frame`, `IncomingOutcome::
MalformedTunnelPacket` (never counted towards resync), two tests. The pin move to WP-L02's last commit (`188f1da`) was
part of the same STEP.

---

## Part 2 — Consume librumble WP-L05: the transport policy

Citations `net/…`, `state/…`, `ui/…`, `main.rs` are `crates/rumble/src/` at `409895e`.

### 2.1 Prerequisites and order

1. **STEP 9.6: merged** (`409895e`, `planning/STEP_9.6_librumble_alignment.md`). It moved the pin to librumble
   `6132f2e` and put WP-L03's `KeepAlive` into `drive_connection` (`net/bridge.rs:954`), but kept rumble's own
   `UdpPolicy`, its 1 s `udp_ping_timer` arm (`:966-967, 1122-1135`) and `ResyncPolicy` unchanged. The loop's arm order
   is voice pump → UDP ping timer → `next_event` → keep-alive (STEP 9.6 §2); part 2 removes the second arm. 9.6 also
   added `VoicePath::forget_sender` (`net/voice.rs:762`, jitter stream and decoder of a user who left), which this
   part does not touch.
2. **librumble WP-L05 merged.** Part 2 then moves the pin to WP-L05's last commit; read `librumble/porting/WP-L05.md`
   first (rumble CLAUDE.md). The local-checkout `[patch]` of CLAUDE.md is used while both are in flight.
3. The details below follow the WP-L05 plan rev. 2 with its recommended options (D-1 B: upstream's counters, counted
   per pong, gated on pings sent; D-2 A: resync rule included; D-6 A: Force TCP applies at once; D-10 A: a tunnelled
   ping while voice is on the tunnel). If the owner decides otherwise there, this part is revised before it starts.

### 2.2 Owner decisions already taken (2026-12-06)

| Id | Decision |
| --- | --- |
| O-1 | Align to the official client: start on UDP, fall back to the tunnel when UDP stops working, **keep sending UDP pings on the tunnel** so voice returns to UDP when UDP works again. |
| O-2 | A **Force TCP** setting (upstream's "TCP compatibility mode"): voice only through the tunnel and **no UDP pings**. |
| O-3 | **"UDP broken" remembered per server**, persisted by rumble in its settings; the library only gives the state and the hint. |
| O-4 | An **icon with a tooltip** for the state (UDP / TCP fallback / TCP forced), **not in the status bar**; placement decided in R-D1. |
| O-5 | **Automated tests only** (sans-IO and paused-clock tests); no live firewall test. |

Note for the owner (details in WP-L05 "Finding on O-1"): since upstream PR #7302 (v1.5.939, master) the official
client stops UDP pings after a fallback too, so it never returns to UDP within a connection and keeps a remembered
server on TCP for good. O-1 deliberately keeps the earlier behaviour for the fallback and #7302's behaviour for Force
TCP.

### 2.3 What changes for users

| Aspect | rumble today (`409895e`) | After part 2 |
| --- | --- | --- |
| Start of a connection | voice on the tunnel until a UDP pong confirms UDP | voice on UDP at once, unless the server is marked as UDP-broken or Force TCP is on |
| UDP pings | own 1 s timer while unconfirmed, 5 s confirmed | one with every TCP keep-alive ping (5 s), on UDP and on the fallback; none under Force TCP |
| Fallback | 10 s without a UDP pong | a direction with no good datagram counted for more than 20 s **and** 4 UDP pings (the server's count from its TCP `Ping`, or ours), checked at each TCP pong: at the 20 s tick's pong on a blocked network, 20-30 s after a break mid-connection; a stall or suspend of the computer is not a loss |
| Return to UDP | the first UDP pong | at least 4 good datagrams each way since the fallback (≈ 15-20 s) |
| Memory | none | marked when a direction never worked in the connection (upstream's condition), cleared on a return; a break after UDP had worked is not remembered; the next connection to a marked server starts on the tunnel and probes |
| Incoming voice on the fallback | a silent user may keep receiving on the dead UDP path | under WP-L05 D-10 (A), a small tunnelled ping every 5 s moves Murmur's downstream to TCP too |
| Force TCP | none | Settings toggle, applied at once to the running connection (with a tunnelled ping at once) |
| Legacy (< 1.5) server | voice refused notice | unchanged: no ping can be encoded, so no fallback and no mark |
| Resync request | every 5th decrypt failure, at most every 5 s | after more than 5 s without a datagram that decrypts, at most every 5 s (upstream); too-short datagrams ignored |
| Display | a chat line on loss only | roster icon + tooltip (R-D1, R-D2); chat lines on fallback and return with upstream's wording (R-D6) |

### 2.4 Design

**Network thread (`net/voice.rs`, `net/bridge.rs`).**
- Remove `UdpPolicy`, `UDP_PING_INTERVAL_*`, `UDP_CONFIRM_TIMEOUT` (`net/voice.rs:349-405`), `ResyncPolicy`,
  `RESYNC_*` (`:410-455`), the `udp_ping_timer` arm and its state (`net/bridge.rs:966-967, 1122-1135`),
  `IncomingOutcome::Ping { udp_confirmed_changed }`'s policy part, and the `Transport`-tagged ping confirmation
  (`Transport` itself stays as long as it tags UDP vs tunnel receive).
- `VoicePath` owns a `mumble_client::transport::TransportPolicy` (created in `VoicePath::start`, `net/bridge.rs:869`,
  with the connection's `TransportMode` and the remembered hint) and a `mumble_client::voice::ResyncRule`.
- Keep-alive arm (`Tick::Ping`): per `policy.ping_plan()`, first the tunnelled ping (`encode_tunnel_ping_into` +
  `send_udp_tunnel`, D-10), then the UDP ping (as `send_udp_ping` does today) followed by `policy.on_udp_ping_sent(now)`
  if it was encoded (whatever the socket's answer), then the TCP ping.
- TCP event arm: `policy.observe(&message, path.crypt_state(), now)` for every message; a `Some(change)` becomes a
  `NetEvent` (below), and after a `FellBack` the tunnelled ping is sent at once (D-10).
- Voice pump: per frame `match policy.route()` → UDP (`encode_audio_frame_into` + `socket.send`) or tunnel
  (`encode_tunnel_frame` + `send_udp_tunnel`), replacing `if path.udp.confirmed()`.
- UDP receive: `Err(VoiceSessionError::Decrypt(DecryptError::Rejected))` → `resync.on_decrypt_failure(now)` (send
  `build_resync_request()` when it says so); `Decrypt(TooShort)` → nothing; anything else → `resync.on_decrypted(now)`.
  Tunnel payloads never touch the rule (unchanged since part 1).
- Legacy server: `encode_ping_into` fails with `LegacySendingNotSupported`, so `on_udp_ping_sent` is never called and
  the policy never falls back; the existing "legacy voice refused" notice (`net/bridge.rs:892-893, 1472-1495`) stays.
- The UDP socket is bound under Force TCP too (upstream binds it regardless), so switching Force TCP off during the
  connection works at once, and voice Murmur still sends over UDP is read until the tunnelled ping has moved it.
- **Clock (R5-07).** rumble's net and audio code stay on `std::time::Instant` (`net/bridge.rs:2`, `net/voice.rs:19`;
  `drain_capture`, VAD, jitter buffer, `Mixer::render`). Only the calls into `TransportPolicy` and `ResyncRule` pass
  `tokio::time::Instant::now()`, so the bridge tests can drive them on the paused clock.

**Commands and events (domain types at the boundary, CLAUDE.md; R5-08, R5-09).**
- `ConnectParams` is **not** changed: it is retry data built in `ui/server_list.rs:143`, `ui/connection_status.rs:232`
  and tests. Instead `NetworkBridge` holds the transport inputs like it holds `self_audio` (`net/bridge.rs:293, 358,
  364`, review M9): a `Cell<bool>` `force_tcp` and an `RefCell<BTreeSet<String>>` copy of the marked servers, both
  set from the settings by `main.rs` at start and on every change.
- `NetCommand::Connect` and `NetCommand::AcceptCertificateAndConnect` gain `transport: TransportStart { force_tcp:
  bool, udp_known_broken: bool }` beside `self_audio`, stamped by `NetworkBridge::connect` /
  `accept_certificate_and_connect` from those values when the command is sent (so a certificate retry reads the
  current set, not the one of the first attempt).
- `NetworkBridge::set_force_tcp(bool)` updates the `Cell` and dual-sends, as `set_voice_options` does (`:416`):
  `NetCommand::SetForceTcp(bool)` and `ConnectionCommand::SetForceTcp(bool)` to the running connection, which calls
  `policy.set_mode` and sends the tunnelled ping it returns.
- `NetEvent::UdpStateChanged { confirmed }` is replaced by `NetEvent::VoiceTransportChanged { server: String, state:
  VoiceTransportState, remember: Option<bool> }`. `server` is the R-D3 key of the connection that produced the event
  (`"host:port"` under R-D3 A), so an event from a connection being torn down while the user switches servers updates
  the right entry. rumble's own `VoiceTransportState { Udp { confirmed: bool }, Fallback(FallbackReason), Forced }`
  and `FallbackReason { RememberedBroken, CannotSend, CannotReceive, CannotSendOrReceive, Other }` are converted from
  librumble's types in `net/` (`FallbackCause` is `#[non_exhaustive]`, hence `Other`). Sent when the voice session
  starts, on every `TransportChange` (`remember` = `change.memory_update()`), on every `set_mode` and once when
  `udp_confirmed()` turns true. The exhaustive matches in `state/mod.rs:51`, `ui/connection_status.rs:85, 226` and
  `main.rs:780-788` are updated.

**UI thread.**
- `Settings` (`settings.toml`, `state/settings.rs`) gains `force_tcp: bool` (`#[serde(default)]`, false) and
  `udp_broken_servers: BTreeSet<String>` (`#[serde(default)]`, key per R-D3). `main.rs` applies `remember` to the
  event's `server`: insert on `Some(true)`, remove on `Some(false)`, nothing on `None`; then saves through
  `SettingsStore` (atomic 0600 write, STEP 9.4) and refreshes the bridge's copy. Unbounded, like upstream's table:
  one short entry per server that ever failed.
- Settings page (R-D4): a "Force TCP mode" switch with upstream's description ("Use only TCP to talk to the server.
  More overhead, and a lost packet causes a noticeable pause; use it only if UDP does not work."). Changing it saves
  the setting and calls `NetworkBridge::set_force_tcp` (R-D5).
- `state::Roster` (or the connection status) keeps the latest `VoiceTransportState`, cleared on disconnect.
- Roster icon (R-D1, R-D2) with a tooltip; the own user row's accessible name (`user_row_label`, F06/F08) gains the
  state in words, e.g. ", voice over TCP (fallback)". (Since the R-D2 amendment of 2026-12-06, STEP 9.8: only while
  voice goes through TCP.)
- Chat log (R-D6) on `FellBack`/`Recovered`, upstream's sentences: "UDP packets cannot be sent to the server.
  Switching to TCP mode." / "… cannot be received from the server …" / "… cannot be sent to or received from the
  server …" / "UDP packets can be sent to and received from the server. Switching back to UDP mode." No line for
  `RememberedBroken` at connect, and none under Force TCP (upstream shows none either).

**Tooltip texts (proposal, adjustable in review).** Icons are Lucide SVGs in `crates/rumble/assets/icons/rumble/`.

| State | Icon | Tooltip |
| --- | --- | --- |
| `Udp { confirmed: true }` | `radio` (muted colour) | "Voice over UDP." |
| `Udp { confirmed: false }` | `radio` (muted colour) | "Voice over UDP (checking the connection)." |
| `Fallback(RememberedBroken)` | `cable` (warning colour) | "Voice through TCP: UDP did not work with this server on an earlier connection. Checking UDP again in the background." |
| `Fallback(CannotSend / CannotReceive / CannotSendOrReceive)` | `cable` (warning colour) | "Voice through TCP: UDP packets cannot be sent to the server." (resp. received from / sent to or received from) "Checking UDP again in the background." |
| `Forced` | `cable` (normal colour) | "Voice through TCP: Force TCP mode is on (Settings › Network)." |

After Force TCP is switched off, the state shows the cause of the connection's last fallback, or `RememberedBroken`
only when the mark comes from an earlier connection (WP-L05 R5-10), so "on an earlier connection" stays true. Under
WP-L05 D-10 (C) the fallback tooltips add: "Others' voice may still arrive over UDP until you speak."

### 2.5 Tests (automated only, O-5)

The rules themselves are tested in librumble (WP-L05 §5). rumble tests its wiring. Bridge tests run on the paused
clock with a scripted server (duplex TCP, loopback UDP socket) that **answers each TCP ping 50 ms later**, so no
assertion sits on the 20 s boundary (R5-05); times are relative to `KeepAlive` creation.

| Test | Where | Proves |
| --- | --- | --- |
| `drive_connection_sends_a_udp_ping_with_every_tcp_ping` | `net/bridge.rs` | one UDP ping right before each TCP ping, every 5 s, none in between (the 1 s timer is gone) |
| `drive_connection_force_tcp_sends_no_udp_ping_and_tunnels_voice` | `net/bridge.rs` | with `force_tcp`, captured voice and one ping per tick arrive as `UDPTunnel` messages and the UDP socket receives nothing |
| `drive_connection_falls_back_when_the_server_counts_nothing` | `net/bridge.rs` | the server answers TCP pings with `good: 0` and drops UDP: `VoiceTransportChanged { server: "127.0.0.1:port", Fallback(CannotSendOrReceive), remember: Some(true) }` at 20.05 s; voice and one ping per tick then go through the tunnel; UDP pings continue |
| `drive_connection_returns_to_udp` | `net/bridge.rs` | the server counts and echoes from 60 s on: `remember: Some(false)` and UDP voice at the pong that shows 4 each way; tunnelled pings stop |
| `drive_connection_starts_on_the_tunnel_for_a_remembered_server` | `net/bridge.rs` | `udp_known_broken` → first voice frame tunnelled, `Fallback(RememberedBroken)` reported at voice start |
| `set_force_tcp_applies_to_the_running_connection` | `net/bridge.rs` | `ConnectionCommand::SetForceTcp(true)` sends one tunnelled ping at once, stops UDP pings and moves voice to the tunnel; `false` restarts the probe |
| `legacy_server_reports_no_fallback_and_marks_nothing` | `net/bridge.rs` | a legacy-format handshake: no UDP ping encoded, no `VoiceTransportChanged` with `remember` in 60 s, the legacy notice once (R5-06) |
| `udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` | `net/bridge.rs` or `net/voice.rs` | replaces the three `resync_policy_*` tests: corrupt datagrams for 4 s after a good one → no `CryptSetup`; at > 5 s → one; datagrams under 4 bytes and tunnel payloads never |
| `connect_stamps_the_current_transport_inputs` | `net/bridge.rs` | `connect` and `accept_certificate_and_connect` stamp `force_tcp` and `udp_known_broken` from the bridge's current values; a retry after a settings change sees the new set (R5-08) |
| `settings_default_without_the_new_fields` | `state/settings.rs` | an old `settings.toml` loads with `force_tcp = false` and an empty set; both round-trip |
| `remember_marks_and_unmarks_the_server` | `main.rs` handler or a small pure helper | `Some(true)` inserts the event's `server`, `Some(false)` removes it, `None` changes nothing; an event for another server than the current one updates that server's entry, not the current one (R5-09) |
| `transport_tooltip_texts` / `user_row_label_names_the_transport` | `ui/roster.rs` | every state and cause has its text; the own row's accessible name includes it; other rows do not |
| `connection_status_ignores_transport_events` | `ui/connection_status.rs` | the phase is unchanged (replaces the `UdpStateChanged` case at `:226`) |

Removed: `udp_policy_*` (3) and `resync_policy_*` (3) in `net/voice.rs`. The test count in `PLAN.md` is updated.

### 2.6 Tasks

One worktree from `origin/main` (`409895e` or later), one heavy `rumble` build at a time (`CARGO_BUILD_JOBS=2`,
≥ 15 GB free, shared `CARGO_TARGET_DIR` if one exists; worktree and `target/` removed when merged).

| # | Task | Files | Depends |
| --- | --- | --- | --- |
| R0 | Owner answers to §2.7 (and to WP-L05 §9); this part revised | this file | owner |
| R1 | Pin move to WP-L05's last commit, `cargo update -p mumble-client`; read `librumble/porting/WP-L05.md` | `crates/rumble/Cargo.toml`, `Cargo.lock` | WP-L05 merged |
| R2 | Network thread: `TransportPolicy` and `ResyncRule` in `VoicePath`, pings per `ping_plan` in the keep-alive arm, `on_udp_ping_sent`, route per frame, `observe`, `SetForceTcp`, `TransportStart` in the connect commands, `VoiceTransportChanged` with the server key and rumble's domain types; old policies and timer arm removed; exhaustive matches updated; bridge and voice tests of §2.5 | `net/voice.rs`, `net/bridge.rs`, `net/mod.rs`, `state/mod.rs`, `ui/connection_status.rs`, `main.rs` | R1 |
| R3 | Settings: `force_tcp`, `udp_broken_servers`, serde defaults; the bridge's copies set at start and on change; `remember` applied and saved | `state/settings.rs`, `main.rs`, `net/bridge.rs` | R2 |
| R4 | Settings page toggle (R-D4), live apply through `set_force_tcp` (R-D5) | `ui/settings.rs`, `net/bridge.rs` | R3 |
| R5 | Roster icon + tooltip (R-D1, R-D2), accessible name, chat lines (R-D6); two Lucide SVGs added | `ui/roster.rs`, `state/roster.rs`, `main.rs`, `crates/rumble/assets/icons/rumble/` | R2 |
| R6 | Docs: STEP log `planning/STEP_x_transport_policy.md`, `PLAN.md` entry, `MISSING_FEATURES.md` ("Force TCP mode" removed), this file's status | `planning/` | R2-R5 |

Gate for every task: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

### 2.7 Decisions for the owner

**R-D1 — Where the icon goes** (O-4: not in the status bar)
- (A) **Recommended (owner's leaning):** on the **own user row** in the roster, after the name and the mute/deafen
  icons. The transport is a property of this client's connection, and the own row is where the user already looks
  for "my state" (mute, deafen, talking ring); it moves with the user between channels.
- (B) Next to the **current channel** (the channel the own user is in). Visible even with a long user list, but the
  icon describes the connection, not the channel, and it jumps when the user moves.
- (C) Next to the **root channel** (the server row). Reads as "the connection to this server"; always at the top. But
  the root row stands for the server's channel tree, the own row is not near it in a long tree, and a root channel
  name the server chose sits beside a client-side icon.

**R-D2 — When the icon is shown**
- (A) **Recommended:** always while voice is available, in a muted colour for UDP, a warning colour for the fallback,
  the normal colour for Force TCP; the tooltip always answers "how is my voice sent?".
- (B) Only when voice is on TCP (fallback or forced): less clutter, but "no icon" is not discoverable as "UDP".

> **Amended on 2026-12-06 (owner decision, after STEP 9.7 shipped (A)): (B) is taken.** The icon is an extra and
> UDP is the normal case, so nothing is shown while voice goes over UDP. The cable icon appears only while voice goes
> through TCP: the automatic fallback (warning colour) and Force TCP (normal colour), with the tooltips of STEP 9.7.
> The own row's accessible name follows the icon: no ", voice over UDP" suffix, ", voice over TCP (fallback)" or
> ", voice over TCP (Force TCP)" as before. A pre-1.5 (legacy) server reports no transport at all, so it shows no icon
> either (before, it stayed on "Voice over UDP (checking the connection)."). Implemented in STEP 9.8
> (`STEP_9.8_remaining_ux.md` §1); the `radio` icon and the muted tone were removed.

**R-D3 — Key of the per-server memory** (O-3)
- (A) **Recommended:** `"host:port"` as typed, the key of rumble's TLS pin store (`net/trust_store.rs:12-17`) and of
  favorites. Known before connecting, so the bridge stamps one `bool` into the connect command; UDP reachability
  belongs to the network path to that address, which this key follows. The event carries it (R5-09).
- (B) The server certificate's SHA-256 digest that rumble already computes for pinning (`net/bridge.rs:764`). Closer
  to upstream, which keys by the SHA-1 of the server's **public key** (`ServerHandler.cpp:833`), and shared between
  host names of one server; but it is known only after TLS, so the connect command carries a snapshot of the whole
  set, and a renewed certificate forgets the mark (one 20 s probe).
- (C) The public-key digest exactly as upstream: needs the SubjectPublicKeyInfo out of the certificate (a new parse);
  survives renewals that keep the key.

**R-D4 — Where Force TCP lives in Settings**
- (A) **Recommended:** a new **Network** page with a "Connection" group holding "Force TCP mode", as upstream's
  Network settings; it also gives QoS (`MISSING_FEATURES.md`) a later home.
- (B) In the existing **Servers** page.
- (C) Per favorite (a server-specific switch). Upstream has one global switch; per-server failure is already handled
  by the memory.

**R-D5 — When a change of Force TCP applies**
- (A) **Recommended:** at once, to the running connection (upstream reads it per packet; WP-L05 `set_mode`), through
  the bridge's dual send (R5-08).
- (B) At the next connection, with a hint next to the switch.

**R-D6 — Chat notices on transitions**
- (A) **Recommended:** a system line on every automatic fallback and return, with upstream's sentences (upstream
  shows a message box for both); none for a remembered server at connect and none under Force TCP.
- (B) Only on fallback (today's behaviour, reworded).
- (C) None; the icon alone.

### 2.8 Non-goals

- Proxy support (upstream forces TCP with a proxy; rumble has none).
- UDP RTT/latency display (upstream's Server Information dialog): a later feature.
- Any rumble feature work beyond the items above.

### 2.9 Changes in rev. 2 (response to the review)

Review: `librumble/porting/plans/WP-L05-udp-transport-policy.review.md` (librumble `07f87e0`). R5-01..R5-04, R5-10,
R5-11, R5-13..R5-15 are answered in WP-L05 (its §10); this part follows them. The ones about this part:

| Point | Severity | Response | Where |
| --- | --- | --- | --- |
| R5-01, R5-06 | major, minor | **Accepted.** `on_udp_ping_sent` after each encoded UDP ping; a legacy server never falls back; test `legacy_server_reports_no_fallback_and_marks_nothing` | §2.3, §2.4, §2.5 |
| R5-03 | major | Follows WP-L05 D-10 (A): tunnelled ping per tick on the tunnel and at once on a fallback or on entering Force TCP; tests extended; tooltip addition under D-10 (C) | §2.3, §2.4, §2.5 |
| R5-04 | major | The mark follows `memory_update()` (upstream's condition); a mid-connection break is not remembered | §2.3, §2.4 |
| R5-05 | minor | **Accepted.** 50 ms reply delay; the fallback test expects 20.05 s; the table says "at the 20 s tick's pong" | §2.3, §2.5 |
| R5-07 | minor | **Accepted.** Only the policy and resync call sites use `tokio::time::Instant`; the voice and audio code stay on `std` | §2.4 |
| R5-08 | minor | **Accepted.** `ConnectParams` unchanged; `force_tcp` and the marked set held by `NetworkBridge` and stamped into `Connect`/`AcceptCertificateAndConnect` as `TransportStart`, like `self_audio`; `set_force_tcp` dual-sends | §2.4, §2.5, R2-R4 |
| R5-09 | minor | **Accepted.** `VoiceTransportChanged` carries `server` | §2.4, §2.5 |
| R5-10 | minor | Tooltip for `RememberedBroken` reworded; after Force TCP the earlier cause is kept | §2.4 |
| R5-12 | minor | **Accepted.** Base `409895e`, prerequisite 1 met, 9.6's timer arm and arm order named, `forget_sender` noted as unrelated, `state/mod.rs` and `ui/connection_status.rs` in R2, `settings.toml`, icon path, line numbers | header, §2.1, §2.4-§2.6 |
