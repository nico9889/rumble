> Moved from the `near` repository (`docs/plans/WP-R02-rumble-tunnel-and-udp.md` at `b6a213c`) on 2026-12-05: plans and decisions live in the repository they are about. ADR numbers are kept as stable names. Part 2 was rewritten on 2026-12-06 to consume librumble WP-L05.

# WP-R02 — rumble: plaintext tunnel voice and the official client's UDP policy

**Status:**
- **Part 1 (plaintext tunnel voice): done** in STEP 9.3 (`f97c420`, `c24056c`; `STEP_9.3_dependency_refresh.md`
  "Tunnel voice"; `PLAN.md` STEP 9.3).
- **Part 2 (transport policy, Force TCP, per-server memory, icon): done** in STEP 9.7 (`c62a02c`, `56e5752`,
  `fdedfa1`; `STEP_9.7_transport_policy.md`; `PLAN.md` STEP 9.7). The owner accepted R-D1..R-D6 as recommended
  (2026-12-06); both prerequisites (STEP 9.6, librumble WP-L05 at `c156822`) had merged. Deviations from §2.4-§2.6
  are listed in the STEP log, §6.

**Target repository:** `rumble`. Base: `origin/main` after STEP 9.6 has merged (today `32e10d7`, pinning librumble
`188f1da`).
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

### 2.1 Prerequisites and order

1. **STEP 9.6 merged.** STEP 9.6 (in progress on `wip/step-9.6`) moves the `mumble-client` pin to librumble
   `6132f2e`, rewrites `net/bridge.rs`'s connect path on WP-L03 (`connect_host`, `Connection::establish`, `KeepAlive`)
   and the voice send/receive on WP-L04's `_into` APIs. Part 2 edits the same `drive_connection` loop and voice code,
   so it starts from 9.6's merged result, never in parallel with it.
2. **librumble WP-L05 merged.** Part 2 then moves the pin to WP-L05's last commit; read `librumble/porting/WP-L05.md`
   first (rumble CLAUDE.md). The local-checkout `[patch]` of CLAUDE.md is used while both are in flight.
3. The details below follow the WP-L05 plan rev. 1 with its recommended options (D-1 B: upstream's signals measured
   since the last rise; D-2 A: resync rule included; D-6 A: Force TCP applies at once). If the owner decides otherwise
   there, this part is revised before it starts.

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

| Aspect | rumble today (`32e10d7`) | After part 2 |
| --- | --- | --- |
| Start of a connection | voice on the tunnel until a UDP pong confirms UDP | voice on UDP at once, unless the server is remembered as UDP-broken or Force TCP is on |
| UDP pings | own 1 s timer while unconfirmed, 5 s confirmed | one with every TCP keep-alive ping (5 s), on UDP and on the fallback; none under Force TCP |
| Fallback | 10 s without a UDP pong | 20 s without a good datagram counted in one direction (the server's count, from its TCP `Ping`, or ours), checked at each TCP pong: ≈ 20 s after connecting on a blocked network, 15-30 s after a break mid-connection |
| Return to UDP | the first UDP pong | more than 3 good datagrams each way since the fallback (≈ 15-20 s) |
| Memory | none | the fallback marks the server, the return unmarks it; the next connection to a marked server starts on the tunnel and probes |
| Force TCP | none | Settings toggle, applied at once to the running connection |
| Resync request | every 5th decrypt failure, at most every 5 s | after more than 5 s without a datagram that decrypts, at most every 5 s (upstream) |
| Display | a chat line on loss only | roster icon + tooltip (R-D1, R-D2); chat lines on fallback and return with upstream's wording (R-D6) |

### 2.4 Design

**Network thread (`net/voice.rs`, `net/bridge.rs`).**
- Remove `UdpPolicy`, `UDP_PING_INTERVAL_*`, `UDP_CONFIRM_TIMEOUT`, `ResyncPolicy`, `RESYNC_*`, the `udp_ping_timer`
  arm and its state, `IncomingOutcome::Ping { udp_confirmed_changed }`'s policy part, and the `Transport`-tagged ping
  confirmation (`Transport` itself stays as long as it tags UDP vs tunnel receive).
- `VoicePath` owns a `mumble_client::transport::TransportPolicy` (created when the voice session starts, with the
  connection's `TransportMode` and the remembered hint) and a `mumble_client::voice::ResyncRule`.
- Keep-alive arm (`Tick::Ping`, from STEP 9.6): if `policy.udp_ping_due()`, encode and send the UDP ping first (as
  `send_udp_ping` does today), then the TCP ping.
- TCP event arm: `policy.observe(&message, path.crypt_state(), now)` for every message; a `Some(change)` becomes a
  `NetEvent` (below).
- Voice pump: per frame `match policy.route()` → UDP (`encode_audio_frame_into` + `socket.send`) or tunnel
  (`encode_tunnel_frame` + `send_udp_tunnel`), replacing `if path.udp.confirmed()`.
- UDP receive: `Err(VoiceSessionError::Decrypt(_))` → `resync.on_decrypt_failure(now)` (send
  `build_resync_request()` when it says so); anything else → `resync.on_decrypted(now)`. Tunnel payloads never touch
  the rule (unchanged since part 1).
- The UDP socket is bound under Force TCP too (upstream binds it regardless), so switching Force TCP off during the
  connection works at once, and voice that Murmur still sends over UDP right after Force TCP is switched on is still
  read (Murmur moves a client to the tunnel only when it receives tunnelled voice from it).
- `Instant` in the voice code becomes `tokio::time::Instant` (WP-L05 D-4 A), so the bridge tests can run on the
  paused clock.

**Commands and events (domain types at the boundary, CLAUDE.md).**
- `ConnectParams` gains `force_tcp: bool` and `udp_known_broken: bool` (decided on the UI thread from the settings
  before connecting; under R-D3 B a snapshot of the marked keys instead). No secret: the hand-written `Debug` gets the
  two fields.
- `NetCommand::SetForceTcp(bool)` → forwarded to the running connection as `ConnectionCommand::SetForceTcp`, which
  calls `policy.set_mode`.
- `NetEvent::UdpStateChanged { confirmed }` is replaced by `NetEvent::VoiceTransportChanged { state:
  VoiceTransportState, remember: Option<bool> }`, with rumble's own `VoiceTransportState { Udp { confirmed: bool },
  Fallback(FallbackReason), Forced }` and `FallbackReason { RememberedBroken, CannotSend, CannotReceive,
  CannotSendOrReceive, Other }`, converted from librumble's types in `net/` (`FallbackCause` is `#[non_exhaustive]`,
  hence `Other`). Sent when the voice session starts, on every `TransportChange` (`remember: Some(...)`), on every
  `set_mode` and once when `udp_confirmed()` first turns true (for the tooltip). `remember` is `None` except on a
  `TransportChange`.

**UI thread.**
- `Settings` gains `force_tcp: bool` (`#[serde(default)]`, false) and `udp_broken_servers: BTreeSet<String>`
  (`#[serde(default)]`, key per R-D3). `main.rs` applies `remember` from `VoiceTransportChanged`: insert on `true`,
  remove on `false`, then saves through `SettingsStore` (atomic 0600 write, STEP 9.4). Unbounded, like upstream's
  table: one short entry per server that ever failed.
- Settings page (R-D4): a "Force TCP mode" switch with upstream's description ("Use only TCP to talk to the server.
  More overhead, and a lost packet causes a noticeable pause; use it only if UDP does not work."). Changing it saves the
  setting and sends `NetCommand::SetForceTcp` (R-D5).
- `state::Roster` (or the connection status) keeps the latest `VoiceTransportState`, cleared on disconnect.
- Roster icon (R-D1, R-D2) with a tooltip; the user row's accessible name (`user_row_label`, F06/F08) gains the state
  in words, e.g. ", voice over TCP (fallback)".
- Chat log (R-D6) on `FellBack`/`Recovered`, upstream's sentences: "UDP packets cannot be sent to the server.
  Switching to TCP mode." / "… cannot be received from the server …" / "… cannot be sent to or received from the
  server …" / "UDP packets can be sent to and received from the server. Switching back to UDP mode." No line for
  `RememberedBroken` at connect, and none under Force TCP (upstream shows none either).

**Tooltip texts (proposal, adjustable in review).**

| State | Icon (Lucide, in `assets/icons/rumble/`) | Tooltip |
| --- | --- | --- |
| `Udp { confirmed: true }` | `radio` (muted colour) | "Voice over UDP." |
| `Udp { confirmed: false }` | `radio` (muted colour) | "Voice over UDP (checking the connection)." |
| `Fallback(RememberedBroken)` | `cable` (warning colour) | "Voice through TCP: UDP did not work with this server last time. Checking UDP again in the background." |
| `Fallback(CannotSend / CannotReceive / CannotSendOrReceive)` | `cable` (warning colour) | "Voice through TCP: UDP packets cannot be sent to the server." (resp. received from / sent to or received from) "Checking UDP again in the background." |
| `Forced` | `cable` (normal colour) | "Voice through TCP: Force TCP mode is on (Settings › Network)." |

### 2.5 Tests (automated only, O-5)

The rules themselves are tested in librumble (WP-L05 §5). rumble tests its wiring:

| Test | Where | Proves |
| --- | --- | --- |
| `drive_connection_sends_a_udp_ping_with_every_tcp_ping` | `net/bridge.rs` (paused clock, duplex TCP, loopback UDP socket as the "server") | one UDP ping right before each TCP ping, every 5 s, none in between (the 1 s timer is gone) |
| `drive_connection_force_tcp_sends_no_udp_ping_and_tunnels_voice` | `net/bridge.rs` | with `force_tcp`, captured voice arrives as `UDPTunnel` messages and the UDP socket receives nothing |
| `drive_connection_falls_back_when_the_server_counts_nothing` | `net/bridge.rs` (paused) | the scripted server answers TCP pings with `good: 0` and drops UDP: `VoiceTransportChanged { Fallback(CannotSendOrReceive), remember: Some(true) }` at 25 s; voice then goes through the tunnel; UDP pings continue |
| `drive_connection_returns_to_udp` | `net/bridge.rs` (paused) | the server starts echoing and counting after 60 s: `remember: Some(false)` and UDP voice once both counts > 3 |
| `drive_connection_starts_on_the_tunnel_for_a_remembered_server` | `net/bridge.rs` | `udp_known_broken` → first voice frame tunnelled, `Fallback(RememberedBroken)` reported at voice start |
| `set_force_tcp_applies_to_the_running_connection` | `net/bridge.rs` | `ConnectionCommand::SetForceTcp(true)` stops UDP pings and moves voice to the tunnel at once; `false` restarts the probe |
| `udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` | `net/bridge.rs` or `net/voice.rs` | replaces the three `resync_policy_*` tests: corrupt datagrams for 4 s after a good one → no `CryptSetup`; at > 5 s → one; tunnel payloads never |
| `settings_default_without_the_new_fields` | `state/settings.rs` | an old `settings.json` loads with `force_tcp = false` and an empty set; both round-trip |
| `remember_marks_and_unmarks_the_server` | `main.rs` handler or a small pure helper | `Some(true)` inserts the key, `Some(false)` removes it, `None` changes nothing |
| `transport_tooltip_texts` / `user_row_label_names_the_transport` | `ui/roster.rs` | every state and cause has its text; the own row's accessible name includes it; other rows do not |
| `connection_status_ignores_transport_events` | `ui/connection_status.rs` | the phase is unchanged (replaces the `UdpStateChanged` case) |

Removed: `udp_policy_*` (3) and `resync_policy_*` (3) in `net/voice.rs`. The test count in `PLAN.md` is updated.

### 2.6 Tasks

One worktree from `origin/main` after STEP 9.6, one heavy `rumble` build at a time (`CARGO_BUILD_JOBS=2`, ≥ 15 GB free,
shared `CARGO_TARGET_DIR` if one exists; worktree and `target/` removed when merged).

| # | Task | Files | Depends |
| --- | --- | --- | --- |
| R0 | Owner answers to §2.7 (and to WP-L05 §9); this part revised | this file | owner |
| R1 | Pin move to WP-L05's last commit, `cargo update -p mumble-client`; read `librumble/porting/WP-L05.md` | `crates/rumble/Cargo.toml`, `Cargo.lock` | STEP 9.6, WP-L05 merged |
| R2 | Network thread: `TransportPolicy` and `ResyncRule` in `VoicePath`, UDP ping in the keep-alive arm, route per frame, `observe`, `SetForceTcp`, `VoiceTransportChanged` with rumble's domain types; old policies and timer removed; bridge and voice tests of §2.5 | `net/voice.rs`, `net/bridge.rs`, `net/mod.rs` | R1 |
| R3 | Settings: `force_tcp`, `udp_broken_servers`, serde defaults; `ConnectParams` filled from them; `remember` applied and saved | `state/settings.rs`, `main.rs`, `net/bridge.rs` | R2 |
| R4 | Settings page toggle (R-D4), live apply (R-D5) | `ui/settings.rs`, `net/bridge.rs` | R3 |
| R5 | Roster icon + tooltip (R-D1, R-D2), accessible name, chat lines (R-D6); two Lucide SVGs added | `ui/roster.rs`, `state/roster.rs`, `main.rs`, `assets/icons/rumble/` | R2 |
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

**R-D3 — Key of the per-server memory** (O-3)
- (A) **Recommended:** `"host:port"` as typed, the key of rumble's TLS pin store (`net/trust_store.rs`) and of
  favorites. Known before connecting, so the UI thread passes one `bool` in `ConnectParams`; UDP reachability belongs
  to the network path to that address, which this key follows.
- (B) The server certificate's SHA-256 digest that rumble already computes for pinning (`bridge.rs:764`). Closer to
  upstream, which keys by the SHA-1 of the server's **public key** (`ServerHandler.cpp:833`), and shared between
  host names of one server; but it is known only after TLS, so the connect command carries a snapshot of the whole set,
  and a renewed certificate forgets the mark (one 20 s probe).
- (C) The public-key digest exactly as upstream: needs the SubjectPublicKeyInfo out of the certificate (a new parse);
  survives renewals that keep the key.

**R-D4 — Where Force TCP lives in Settings**
- (A) **Recommended:** a new **Network** page with a "Connection" group holding "Force TCP mode", as upstream's
  Network settings; it also gives QoS (`MISSING_FEATURES.md`) a later home.
- (B) In the existing **Servers** page.
- (C) Per favorite (a server-specific switch). Upstream has one global switch; per-server failure is already handled
  by the memory.

**R-D5 — When a change of Force TCP applies**
- (A) **Recommended:** at once, to the running connection (upstream reads it per packet; WP-L05 `set_mode`).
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
