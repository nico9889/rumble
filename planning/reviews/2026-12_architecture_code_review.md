# Architecture and code-quality review: librumble + rumble

Date: 2026-12-05. Scope: `/home/user/librumble` at `3f63448` (HEAD) and `/home/user/rumble` at HEAD, which pins
`mumble-client` to librumble `67c1594`, 20 commits behind librumble HEAD. Read-only review, using the
`engineering:architecture`, `code-review`, `tech-debt` and `testing-strategy` skills. I read every finding in
the code. Finding H1 is also reproduced with a standalone harness that compiles rumble's own `audio/jitter.rs`.
Labels: **Confirmed** = a bug shown by reading the code or by running it; **Risk** = a plausible failure
that was not reproduced; **Style** = maintainability only.

---

## 1. Executive summary

- The layering is sound: protocol in librumble, app logic and GUI in rumble, a dedicated Tokio thread bridged to
  gpui by channels. librumble is the stronger codebase: careful framing limits, cancel-safe I/O, constant-time
  OCB2 checks, redacted `Debug`.
- Most of the 2026-07-29 review fixes are present (the pinning trust store, iterative roster walks, the channel
  remove cascade, the redacted `ConnectParams`, `zeroize`). Two of its rules are still broken: hot-path
  allocations and `Debug` on secret-bearing types.
- **4 High findings, all Confirmed:**
  - (H1) Any peer on a server can crash every rumble listener with one voice packet that has a far-future
    `frame_number`. The jitter buffer allocates the "gap" as silence. Reproduced: +200k frames used 190 MB;
    larger values abort the process.
  - (H2) TCP-tunnel voice is broken both ways. rumble sends OCB2-encrypted bytes and tries to decrypt the
    plaintext the server tunnels back (tracked as WP-R02, still unfixed). Users behind UDP-blocking networks
    get no voice, and the first ~1 s after connecting is lost.
  - (H3) There is no outgoing voice on pre-1.5 (legacy-format) servers, which are still very common. It fails
    silently and logs a warning 50 times per second.
  - (H4) Private keys and server passwords are stored in plaintext by default, in files with default umask
    permissions.
- Main structural risks: one `select!` task does everything (TCP, UDP, DSP, ticks). There are no timeouts or
  dead-peer detection. Several resources fed by untrusted input are unbounded (chat history, images, decoders).
  Blocking Keychain I/O runs on the UI thread.
- Debt is mostly **documentation-shaped**. About 33% of production lines are comments, much of it STEP/bugfix
  history that is already going stale (`bridge.rs:1045`). There are 2000+ line files mixing concerns, no CI in
  either repo, and no fuzzing or property tests for the untrusted-input decoders.

---

## 2. Architecture assessment

### 2.1 What is sound (keep)

| Area | Assessment |
|---|---|
| **Layering** | librumble owns the wire protocol (framing, TLS, handshake, OCB2, Opus, voice packet formats). rumble owns policy (UDP/tunnel choice, jitter buffering, DSP, trust decisions). `Connection` stays free of business logic (§10). The layering serves both consumers (rumble and the Near bot via librumble-bot). |
| **Typed error boundaries** | `SendError::is_fatal`, `LimitExceeded` (non-exhaustive), `HandshakeError`, `FrameLimit` with a configurable ceiling, the lenient decoder with a repair counter. These are good library API choices for a bot that faces hostile servers. |
| **Cancel safety** | `Connection::next_event` is documented and tested as cancel-safe (`connection.rs:23`, test `next_event_survives_select_cancellation_mid_frame`). This is what makes rumble's single `select!` loop correct. |
| **Crypto core** | OCB2 has the counter-cryptanalysis check and a constant-time tag check (`mumble-crypto/src/lib.rs:262,275`). Nonce restore on failure and replay history match upstream (`voice_crypto.rs:213-298`). Key material is `ZeroizeOnDrop`. |
| **tokio↔gpui bridge** | The constraint (gpui's executor cannot drive Tokio I/O) is real and well handled: one runtime thread, `async_channel` both ways, and one `cx.spawn` consumer loop (`main.rs:522`). Shared state is limited to lock-free `rtrb` rings and one `Arc<Mutex<VoiceEndpoints>>` used for device hot-swap. That mutex is never held across `.await` and never taken by the cpal callbacks. |
| **Real-time callbacks** | The cpal input and output callbacks (`audio/capture.rs:119`, `audio/playback.rs:35`) are allocation-free and lock-free. |
| **Trust model mechanics** | Fail-fast, then reconnect after the user accepts, with a SHA-256 pin per `host:port` (`net/trust_store.rs`). The pin is checked before the password or `Authenticate` is sent (`bridge.rs:646-662`). |

### 2.2 What to change

1. **Voice transport policy is wrong and lives in the wrong place.** rumble decides when to tunnel by "UDP
   confirmed by ping", and it tunnels encrypted bytes (H2). librumble at HEAD now has the correct primitives
   (`encode_tunnel_audio_frame_into`, `decode_tunnel_packet`) and documents how the server picks the return path
   (`connection.rs` docs for `send_udp_tunnel`). The policy should follow that, and the decision between
   real UDP and the tunnel should be `Transport`-aware all the way down (`VoicePath::handle_incoming` currently
   ignores `transport` when decoding, `net/voice.rs:862-863`).
2. **Split the connection task.** `drive_connection` runs TCP sends, UDP receive, the 20 ms audio pump (with
   NS/AGC/VAD/AEC DSP), pings and UI commands in one task (`bridge.rs:834-1213`). Any `.await` on a TCP write
   inside an arm (`bridge.rs:932`, all `send_raw` calls) stalls audio rendering. librumble already offers
   `Connection::into_split()`. Recommended shape: a reader task, a writer task fed by a bounded channel, and a
   voice/pump task. Optionally run DSP on a dedicated non-Tokio audio-processing thread.
3. **Move session state handling out of `main.rs`.** The `NetEvent` dispatch is a ~300-line closure in `main.rs`
   (`main.rs:522-760`) that mutates three entities. Extract a `state::session::SessionController` (pure, testable
   without gpui) and convert `mumble_proto` types to domain types at the bridge boundary. CLAUDE.md already flags
   the boundary point (`NetEvent::ChannelState(ChannelState)`, `bridge.rs:189-200`), and it is still unfixed.
4. **Bound every resource fed by untrusted input.** This means the jitter gap (H1), the chat scrollback (M6), decoded
   images and GIF frames (M6), the per-sender Opus decoders (L2) and the event channel. A single rule ("every
   collection keyed or sized by remote data has a cap") would have prevented H1, M6 and L2.
5. **Keep blocking I/O off the UI thread.** Keychain (D-Bus, macOS Keychain prompts) and identity file loads run
   synchronously in UI handlers (M5).
6. **Secrets at rest.** Use 0600 files, atomic writes, and consider the Keychain as the default (H4, M4).

### 2.3 ADRs worth writing

| # | Title | Rationale |
|---|---|---|
| ADR-1 | **Voice transport: UDP-first with send-side tunnel fallback, plaintext tunnel** | H2 shows the transport rules were never written down, so both repos drifted (librumble documented encrypted tunnel payloads until `4559765`). Record the upstream server behaviour (one tunnelled audio packet clears the server's UDP flag; only UDP *audio* sets it again), the client policy for when to tunnel, the expected latency, and which layer owns each decision. |
| ADR-2 | **Legacy (pre-1.5) server support for outgoing voice** | librumble deliberately does not send the legacy format (`porting/STEP_9.md:99-104`), and rumble claims parity with the Qt client. Decide explicitly between implementing legacy send and ping in librumble (which also benefits the bot) and declaring pre-1.5 servers unsupported with a visible notice. Today the gap is silent (H3). |
| ADR-3 | **Concurrency model of a live connection** | Choose between one `select!` task and split reader/writer/pump tasks, and decide whether DSP runs on the Tokio thread or a dedicated audio-processing thread. Record backpressure rules (bounded writer queue, drop policy for voice versus control), timeouts (connect, TLS, handshake, read-inactivity) and dead-peer detection (M2, M3). |
| ADR-4 | **Server certificate trust model** | The current TOFU prompt fires for every new server, including ones with a CA-valid certificate (the Qt client accepts those silently). Decide on CA-first then TOFU, the pin key normalisation, and what happens when the store is corrupt (today the store silently resets, M4). Also decide on presenting the client certificate before the pin check (TLS 1.3 sends it during the handshake, so the identity leaks to an unpinned peer). |
| ADR-5 | **Local secret storage** | Keychain on by default or opt-in, on-disk format (an empty-password PKCS#12 is plaintext), file modes, atomic writes, the Keychain threading model, and the `Debug`/zeroization contract for every secret-bearing type (H4, M5, M8). |
| ADR-6 | **Resource budgets for untrusted input** | Caps on scrollback messages, image bytes, decoded pixels and frames, jitter queue and gap, number of tracked speakers and decoders, and event-queue depth. Add a test per cap. |
| ADR-7 | **What belongs in code comments versus `planning/`** | About 33% of production lines are comments, much of it STEP and bugfix narrative that already contradicts the code (L10). Decide that comments state invariants and reasons, while history stays in `git log` and the STEP files. |

---

## 3. Findings

Severity applies to the shipped client or library. Effort: S < 1 day, M 1-3 days, L more than 3 days.

| ID | Sev | Status | Repo | Location | Finding | Recommendation | Effort |
|---|---|---|---|---|---|---|---|
| **H1** | **High** | Confirmed (reproduced) | rumble | `audio/jitter.rs:166-171` (`fill_residual`); `:113-131` (`push`) | **Remote memory exhaustion / crash.** A forward jump in a speaker's `frame_number` is turned into `gap_frames * 480` zero samples in one `extend`. `frame_number` is chosen by the sending client and relayed by the server, so any user who can talk in the channel can send `frame_number = previous + 2^32` and crash the process (OOM abort; `gap_frames as usize * 480` can also overflow). Only backward jumps are bounded (`RESTART_GAP_FRAMES`). Harness: one packet at +200,000 frames raised RSS to **190 MB** (2 MB baseline) and queued 33 minutes of silence for that speaker. | Treat a forward gap above `RESTART_GAP_FRAMES` (or above `drop_samples`) as a restart, as for backward jumps. Insert silence incrementally (at most `n - residual.len()` per call) instead of all at once. Add a property test that feeds arbitrary `(frame_number, len)` sequences and asserts bounded memory. | S |
| **H2** | **High** | Confirmed (by reading; tracked as WP-R02) | rumble (+pin) | `net/bridge.rs:930-937` (send), `net/voice.rs:862-863` (receive), `Cargo.toml:15` (pin `67c1594`) | **TCP-tunnel voice is broken in both directions.** Send: while UDP is unconfirmed, `encode_frame` output (OCB2-encrypted) goes into `send_udp_tunnel`, but the server parses tunnel payloads as plaintext and drops them. Receive: `handle_incoming` always calls `session.decode_packet` (decrypt), so every tunnelled packet from the server fails, counts as a decrypt failure and triggers resync requests. Effects: (a) no voice on UDP-blocked networks; (b) about the first second after connecting (before the first UDP ping reply) is lost; (c) a warning is logged for every tunnelled packet. The pinned rev also predates the 960-byte Opus cap, so high-bitrate stereo packets can exceed the server's 1024-byte limit. | Bump the pin to librumble HEAD. Use `encode_tunnel_audio_frame_into` for tunnel sends and `decode_tunnel_packet` for `Message::UdpTunnel`. Pass `Transport` into decoding. Change the policy to "send UDP; tunnel only after UDP is shown not to work", per the librumble `send_udp_tunnel` docs. Add a duplex test that tunnels a frame end to end. | M |
| **H3** | **High** | Confirmed (by reading) | librumble + rumble | librumble `voice.rs:503-505` (`LegacySendingNotSupported`); rumble `net/bridge.rs:911-916` | **No outgoing voice on pre-1.5 servers.** These include all Murmur 1.3/1.4 deployments, which are still widespread. `wire_format_for` classifies them as `Legacy`, and `encode_audio_frame` then fails for every frame. rumble logs `warn!("voice encode failed")` about 50 times per second and shows nothing in the UI. `encode_ping` does not check the format either, so UDP confirmation against such servers is doubtful (not verified). The Qt client supports these servers, so this is a parity gap with no user-visible signal. | Short term: detect `session.format() == Legacy` in `VoicePath::start` and emit `NetEvent::VoiceUnavailable` with a clear reason; rate-limit the warning. Long term: implement legacy Opus voice and ping encoding in librumble (ADR-2). The bot benefits too. | S (notice) / M (legacy send) |
| **H4** | **High** (shared or multi-user machines) / Medium (single-user) | Confirmed (by reading) | rumble | `identity/store.rs:166,177,306,322`, `identity/pkcs12.rs:13` (`EMPTY_PASSWORD`), `config_file.rs:37`, `state/settings.rs:85,96` (Keychain opt-in, default `false`) | **Secrets at rest are plaintext with default permissions.** By default, identity private keys go into empty-password PKCS#12 files and saved-server passwords into `settings.toml` (`FavoritePassword::Plaintext`). All are written with `std::fs::write`, so umask applies (usually 0644/0664, world-readable), in directories created with 0755. The pkcs12 module's own comment says confidentiality "rests on filesystem permissions", but those permissions are never set. `set_permissions` / `PermissionsExt` appear nowhere in the code. | Create the identities and config directories as 0700 and secret-bearing files as 0600 (Unix), with a restricted ACL on Windows. Write atomically (temp file, fsync, rename). Consider making the Keychain the default when a backend is reachable (ADR-5). | S-M |
| M1 | Medium | Confirmed (by reading) | rumble | `net/voice.rs:540-541` | The UDP socket is bound to `0.0.0.0` (IPv4 only) and resolves the host name again, separately from the TCP connection. An IPv6-only server gets no voice. With DNS round-robin, UDP may reach a different host than TCP. When `VoicePath::start` fails, the whole voice path is disabled, including the tunnel fallback that would have worked. | Use `tcp.peer_addr()` from `run_connection` for the UDP destination; bind to the matching address family (`[::]:0` or `0.0.0.0:0`). Keep a tunnel-only voice path when UDP setup fails. | S |
| M2 | Medium | Confirmed (by reading) | rumble | `net/bridge.rs:601, 627-630, 673`; the `drive_connection` loop | There are no timeouts on TCP connect, the TLS handshake or the Mumble handshake. A server that accepts TCP but never answers leaves the UI "connecting" until the user cancels. There is no read-inactivity or ping-reply check, so a half-open TCP connection is never detected (pings keep being written into the kernel buffer). | Wrap each setup stage in `tokio::time::timeout`. Track the last inbound TCP event or ping echo and disconnect after about 30 s of silence (upstream's server-side timeout). | S |
| M3 | Medium | Risk | rumble | `net/bridge.rs:834-1213` (single `select!`); `:932` and every `send_raw(..).await` inside arms | TCP writes are awaited inside `select!` arm bodies. A slow or blocked TCP peer (or a full send buffer while tunnelling voice) freezes the voice pump, UDP receive and playback refill together, which can starve playback for the whole stall. DSP (NS/AGC/VAD/AEC) also runs on this one current-thread runtime. | Use `Connection::into_split()` with a writer task behind a bounded queue, and drop voice frames rather than block. See ADR-3. | M |
| M4 | Medium | Confirmed (by reading) | rumble | `net/trust_store.rs:110-113` (`read` returns `None` on a parse error), `:97` (`save`), `config_file.rs:37` | **Pin store integrity.** A corrupt or truncated `trusted_certs.toml` (the write is not atomic) silently becomes an empty store. A changed certificate is then shown as "first time seen", not as "changed", which removes the MITM warning, and the next Accept overwrites the file and loses every other pin. If no config directory exists, `accept` persists nothing and the accept/reconnect cycle repeats forever. | Write atomically. On a parse error, rename the file to `.bck` (as `SettingsStore` does), show the user an error, and fail closed for previously pinned hosts. Keep accepted digests in memory for the session when persistence fails. | S |
| M5 | Medium | Confirmed (by reading) | rumble | `ui/server_list.rs:105` (`resolve_password` on click), `ui/settings.rs:148-176` (`migrate_all` plus `list()` on every Settings open), `identity/store.rs:185-200` | Blocking Keychain calls (D-Bus Secret Service, macOS Keychain, which may show an authorisation prompt) and file I/O run on the gpui main thread, so the UI freezes. `IdentityStore::list()` also loads **every private key** from the Keychain just to show labels in Settings: N secret reads, possible prompts, and secrets in memory for no reason. | Move store operations to `cx.background_spawn` and return results through the entity. Make `list()` read only the certificate files and fetch the key at connect time. | M |
| M6 | Medium | Confirmed (by reading) | rumble | `state/chat.rs:72` (`messages: Vec`, never trimmed), `ui/chat.rs:17` (non-virtualised `v_flex`), `chat/sanitize.rs:45-46` | Chat scrollback is unbounded, and every render lays out every message. Each accepted image may be up to 8 MB encoded and 4096×4096 (about 64 MB of RGBA decoded). Animated GIF frame counts are not limited. A long session, or one peer posting images (server limits allowing), grows memory and render time without bound. | Cap scrollback (e.g. 1000 messages, the Qt default is configurable) and virtualise with gpui `list`. Add a total decoded-pixel budget and a frame cap for animated images. | M |
| M7 | Medium | Confirmed (by reading) | rumble | `ui/roster.rs:290-291`; `state/roster.rs:652-695` | Every roster render clones the whole `Roster` (all users and channels with their strings) and flattens it in O(C·(C+U)): each node scans every channel and user. Renders happen on every `TalkingChanged` (several per second per speaker). This is fine on small servers and costly on large public ones (thousands of channels). | Build a `parent → children` and `channel → users` index once per roster mutation and cache `visible_rows` until the roster or filters change; avoid the clone (use `Rc`/`Entity` reads). | M |
| M8 | Medium | Confirmed (by reading); CLAUDE.md rule violation | rumble | `servers.rs:27,46` (`#[derive(Debug)]` on `FavoritePassword::Plaintext(String)` and `Favorite`), `state/settings.rs:31` (`Settings` derives `Debug` and contains `favorites`) | Plaintext passwords are printed by `{:?}` on `Favorite`/`Settings`. No current log call does this (grepped), but this is exactly the latent pattern CLAUDE.md forbids. | Write `Debug` by hand for `FavoritePassword` (redact) or wrap the secret in a `Secret<String>` newtype with a redacting `Debug` and zeroize. Add a `clippy.toml`/grep check in CI. | S |
| M9 | Medium | Confirmed race (by reading, not reproduced) | rumble | `net/voice.rs:582` (`self_mute: false` at start), `main.rs:541-546` (mute re-sent only after `ServerConnected` crosses to the UI and back), `audio/capture.rs:27` (250 ms ring, filled while disconnected) | **Mic audio can leak while the user is self-muted.** In Continuous (or VAD) mode, the first pump ticks after connecting run before `SetSelfMute(true)` arrives from the UI, and they drain a ring that may hold up to 250 ms of stale audio, which is then transmitted. The window grows with the size of the roster burst the UI must process first. | Pass the initial self-mute/deaf state in `ConnectParams` so `VoicePath::start` begins muted, and discard the capture ring's contents at voice start. | S |
| M10 | Medium | Risk / design | rumble + librumble | `bridge.rs:646-662`; librumble `tls.rs:35-45` (`AcceptAnyServerCert`) | TOFU prompts for every first connection, including servers with valid public-CA certificates, so users learn to click "Accept". The client certificate is presented during the TLS handshake before the pin check (privacy only: the certificate is public and the key never leaves the client). | ADR-4: validate against system roots first (e.g. `rustls-platform-verifier`) and prompt only on CA failure, as the Qt client does. | M |
| L1 | Low | Confirmed; CLAUDE.md hot-path rule partly unfixed | both | rumble `net/voice.rs:726-727,763` (`frames`, `scratch`, `split_off` per tick); librumble `voice_crypto.rs:200,280` (`vec!` per encrypt and decrypt), `voice.rs:511,722` (`to_vec`) | Each voice packet and pump tick still allocates 2-4 times. STEP 8.3 removed one copy each, not the allocation. | Keep scratch buffers inside `VoicePath`; add `encrypt_into`/`decrypt_into(&mut Vec)` APIs in librumble (useful to the bot as well). | M |
| L2 | Low | Confirmed (by reading) | rumble | `net/bridge.rs:1004-1008` | `UserRemove` drops the jitter stream but never calls `VoiceSession::forget_sender`. Opus decoders accumulate per `sender_session` with no cap, and a reused session id inherits the previous speaker's decoder state (WP-L01 follow-up). | Call `forget_sender` next to `remove_speaker`; ignore audio from sessions with no known `UserState`. | S |
| L3 | Low | Confirmed (by reading) | librumble | `mumble-crypto/src/lib.rs:268-279`, `:275` | Public `CryptOcb2::decrypt` hazards: an **empty tag skips authentication** (`Ok(())`), a tag longer than 16 bytes panics on the slice, and unauthenticated plaintext is written to `out` before the tag check. Not reachable through `VoiceCryptState` (it always passes 3 bytes), but this is a published library and a bot is a second consumer. | Reject `tag.is_empty() \|\| tag.len() > TAG_SIZE` with an error, and zero `out` on failure. Document that the minimum safe tag length is 3 bytes for the protocol. | S |
| L4 | Low | Confirmed (by reading) | rumble | `net/bridge.rs:525-530` | Pressing Disconnect after a connection has already ended on its own (the handle is finished but still `Some`) emits a second `ServerDisconnected`, so the UI resets and plays the sound twice. | Check `handle.is_finished()`, or clear `active` when the task reports its own end. | S |
| L5 | Low | Risk | rumble | `audio/capture.rs:125-127` | The stereo frame is pushed as two separate `push` calls. If exactly one slot is free, L and R lose their alignment permanently. This is safe today only because capacity and consumer reads happen to be even. | Push only when `producer.slots() >= 2` (or use `write_chunk`). | S |
| L6 | Low | Confirmed; CLAUDE.md item still unfixed | rumble | `net/bridge.rs:189-200` | `NetEvent` still carries `mumble_proto` types. | Convert at the bridge boundary as part of the SessionController extraction. | M |
| L7 | Low | Confirmed (by reading) | rumble | `servers.rs` `parse_mumble_url` | IPv6 literals (`mumble://[::1]:64738`) are rejected or mis-split by `rsplit_once(':')`, and brackets are never stripped before `ServerName::try_from`. | Parse with the `url` crate or handle brackets. | S |
| L8 | Low | Risk / UX | rumble | `main.rs:513-518`, `audio/mod.rs` | Capture is open for the whole app lifetime, even when disconnected (the OS microphone indicator stays on; this also feeds M9's stale buffer). | Open capture on connect or when loopback is enabled. | M |
| L9 | Low | Style / duplication | rumble | `net/client_cert_tls.rs` (192 lines) | Duplicates librumble's verifier and its client-auth config, which exist at HEAD as `tls::client_config_with_client_auth`. | Remove after the pin bump (H2). | S |
| L10 | Low | Style (stale docs) | rumble | `net/bridge.rs:1043-1047` (claims tunnel sending is "NOT possible this STEP", while `:932` does it); `Cargo.toml` (~60% comments) | Narrative comments drift away from the code. | ADR-7; prune STEP history from code. | M |
| L11 | Low | Style (known from STEP 8.3) | rumble | `net/voice.rs:847` | `frame_number +=` is not `wrapping_add`. Harmless at `u64`. | Fix when the file is next touched. | S |

---

## 4. Tech-debt register (prioritised)

Scoring follows `engineering:tech-debt`: Priority = (Impact + Risk) × (6 − Effort), each scored 1-5.

| # | Item | Type | Impact | Risk | Effort | Priority | Business justification |
|---|---|---|---|---|---|---|---|
| D1 | **Untrusted-input resource caps** (H1, M6, L2, and caps on the event queue) | Code/Arch | 4 | 5 | 2 | **36** | A remote crash is the most visible failure a public-server user can hit. |
| D2 | **librumble pin 20 commits behind; WP-R02 not done** (H2, L9) | Dependency | 4 | 5 | 2 | **36** | Voice fails on restrictive networks, and fixes already written upstream are unused. |
| D3 | **No CI in either repo** (and rumble tests cannot link headless without `libxkbcommon`, WP-L02) | Infra/Test | 4 | 4 | 2 | **32** | Regressions like stale behaviour docs or the tunnel bug reach `main` unnoticed. |
| D4 | **Secrets at rest and secret `Debug` hygiene** (H4, M8, M5) | Code/Security | 3 | 4 | 2 | **28** | A privacy and credential-exposure risk; partly a CLAUDE.md rule violation. |
| D5 | **Missing timeouts and dead-peer detection** (M2) | Code | 3 | 3 | 1 | **30** | "Stuck connecting" and silent half-open sessions are common support problems. |
| D6 | **Monolithic connection task** (M3) | Architecture | 3 | 3 | 3 | **18** | Audio glitches under TCP backpressure; blocks future per-concern tests. |
| D7 | **`main.rs` event-dispatch closure; proto types in `NetEvent`** (L6) | Architecture | 3 | 2 | 3 | **15** | The core session state machine is only testable through gpui. |
| D8 | **Large mixed-concern files**: `ui/chat.rs` (2258 lines; 1526 production), `ui/settings.rs` (1780; 1543 production), `net/bridge.rs` (2153; 1190 production plus 898 test lines), `net/voice.rs` (1700) | Code | 3 | 2 | 3 | **15** | Slower changes, harder review. Split `bridge.rs` into `command_loop`, `connect` (TCP/TLS/pin), `session` (drive loop) and `commands`. Split `settings.rs` into one module per page. Split `chat.rs` into `view`, `bubble`, `blocks` and `selection`. |
| D9 | **Comment density and narrative comments** (~33% of production lines in both repos; up to 49% in `net/voice.rs` and `state/settings.rs`) | Documentation | 2 | 2 | 3 | **12** | Stale comments mislead readers (L10). Long "Bugfix:/STEP N:" histories hide the actual invariants. |
| D10 | **Legacy-server voice gap** (H3) | Feature/Arch | 4 | 3 | 4 | **14** | Parity with the Qt client. The S-effort notice part should be done immediately (priority about 35). |
| D11 | **Roster/chat render scalability** (M6, M7) | Performance | 3 | 2 | 3 | **15** | Large servers and long sessions degrade. |
| D12 | **Hot-path allocations** (L1) | Performance | 2 | 1 | 3 | **9** | Not urgent at 50-100 packets/s, but it is a stated project rule. |
| D13 | **Manifest-only pinning of gpui/gpui-component** (lockfile is the only pin, documented in `Cargo.toml`) | Dependency | 2 | 2 | 2 | **16** | Accepted trade-off. Add `cargo update --dry-run` drift checks and `cargo-deny`/`cargo-audit` in CI (D3). |

**Phased remediation alongside feature work:**
- Phase 1 (with the next bugfix STEP): D1, D2, D5, the H3 notice, D4 permissions.
- Phase 2 (before STEP 10 packaging): D3, D6, D7, D11.
- Phase 3 (incrementally, whenever a file is touched): D8, D9, D12.

---

## 5. Test strategy gaps

**Current state.** rumble has about 475 tests and librumble about 249 (counted by `#[test]`-style attributes).
Unit coverage of pure logic is good: framing, crypto, the lenient decoder, sanitizer, Markdown, roster,
settings, migration, the jitter buffer and `drive_connection` over `tokio::io::duplex`. librumble also has
`examples/l02_check.rs` and `COMPAT_TESTING.md` for manual checks against a real Murmur.

| Gap | Why it matters | Proposed tests | Type |
|---|---|---|---|
| **No CI at all** (no `.github/` in either repo); rumble tests need `libxkbcommon`, so headless runs fail | Nothing guarantees that the tests run | GitHub Actions: librumble `fmt`/`clippy -D warnings`/`test` on Linux, macOS and Windows; rumble the same, using the devcontainer image or an `apt install libxkbcommon-dev libasound2-dev`. Add `cargo-deny`/`cargo-audit`. | Infra |
| **No property tests or fuzzing of untrusted decoders** | H1 is exactly the class that example-based tests miss | `proptest` on `JitterBuffer::push`/`render_into` (memory stays bounded, no panic, output length always `n`). `cargo-fuzz` targets for `message::read_message`, `udp::decode`, `udp::legacy`, `VoiceCryptState::decrypt`, `lenient::repair` and `chat::sanitize::sanitize` (already recommended in PLAN STEP 8.3, never done). | Property/Fuzz |
| **Tunnel path untested end to end** | H2 survived because no test checks that a tunnelled frame is decodable by the *server* | Duplex test: `drive_connection` with UDP unconfirmed sends `UdpTunnel`. A fake server decodes it with `decode_tunnel_packet_raw` (plaintext) and tunnels audio back, which must reach the jitter buffer. | Integration |
| **`run_connection` (TCP + TLS + pin + handshake) untested** | The trust-on-first-use flow is security-critical | A local rustls server with a self-signed certificate. Cases: unknown certificate gives `CertificateUntrusted` and no `Authenticate` is sent; an accepted digest connects; a changed certificate gives `previous_digest = Some`; a corrupt store file (after the M4 fix). | Integration |
| **Legacy-server behaviour** | H3 | Handshake with `Version` < 1.5: expect `VoiceUnavailable` (or working legacy send after ADR-2). | Integration |
| **Timeouts / half-open** | M2 | `tokio::time::pause()` tests: a server that never answers the TLS ClientHello or `ServerSync` must time out; silence after sync must disconnect. | Unit (time-mocked) |
| **Self-mute at connect** | M9 | `VoicePath::start` with muted state plus a pre-filled capture ring: zero frames emitted on the first tick. | Unit |
| **UI modules with zero tests**: `ui/server_list.rs`, `ui/roster_actions.rs`, `ui/roster.rs`, `ui/cert_trust.rs`; `migration.rs` only tested indirectly | Glue logic (connect parameters, which identity is used, trust accept/reject paths) | `gpui::TestAppContext` tests for connect-parameter assembly and the cert-trust accept/reject flows. Direct unit tests for `migration::run` (staging, commit and rollback ordering). | Component |
| **Secret hygiene regressions** | M8/H4 | A test asserting `format!("{:?}", favorite)` contains no password; file mode 0600 after save (Unix). | Unit |
| **Real-server compatibility** | Protocol drift | Run `l02_check`/`live_compat` against a containerised Murmur 1.4 *and* 1.5 nightly in CI (not on every PR). | E2E |

Coverage targets: 100% of untrusted-input decoders under fuzzing (at least 10 minutes per target nightly); every
resource cap gets a test; `net::bridge` connection setup covered by the TLS integration tests above. UI rendering
stays exempt, per PLAN.md's convention.

---

## 6. Proposed work plan (ordered)

1. **Hotfix H1** (S): bound forward gaps and make silence insertion incremental; add the proptest. One commit, ship immediately.
2. **WP-R02 / H2** (M): bump the librumble pin to HEAD; switch to `encode_tunnel_audio_frame_into` and
   `decode_tunnel_packet`; make decoding `Transport`-aware; change to a send-side fallback policy; call `forget_sender` (L2);
   remove `client_cert_tls.rs` (L9); fix the stale comment (L10). Write ADR-1 at the same time.
3. **H3 notice** (S): show `VoiceUnavailable` on legacy servers and rate-limit the encode warning. Write ADR-2 and decide on legacy send.
4. **Secrets** (S-M): 0700/0600 modes and atomic writes (H4, M4); redact `FavoritePassword` `Debug` (M8); fail-closed
   handling of a corrupt trust store. Write ADR-5.
5. **Connection robustness** (S): connect/TLS/handshake timeouts and an inactivity timeout (M2); initial mute state in
   `ConnectParams` and capture flush at start (M9); IPv6 and peer-address UDP (M1); duplicate disconnect (L4).
6. **CI** (S-M): workflows for both repos, `cargo-deny`, fuzz targets running nightly.
7. **UI-thread I/O** (M): move Keychain and identity operations to background tasks; `list()` without private keys (M5).
8. **Resource budgets** (M): scrollback cap plus virtualised list, image pixel/frame budgets (M6), roster index and cache (M7). Write ADR-6.
9. **Concurrency refactor** (M-L): split reader, writer and pump using `into_split`; optionally a DSP thread (M3, ADR-3).
   Extract `SessionController` from `main.rs` and use domain types in `NetEvent` (L6).
10. **Trust model** (M): CA-first verification with TOFU fallback (M10, ADR-4).
11. **Legacy voice send in librumble** (M-L), if ADR-2 chooses it; this also unblocks the bot on old servers.
12. **Ongoing**: file splits (D8), comment pruning per ADR-7 (D9), scratch-buffer APIs (L1).
