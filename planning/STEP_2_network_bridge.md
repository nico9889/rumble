# STEP 2 — Network bridge

Status: **done**.

## What was implemented

- **`net` module** (`src/net/mod.rs` + `src/net/bridge.rs`): `NetworkBridge` owns a
  dedicated Tokio runtime (`tokio::runtime::Builder::new_current_thread()`) on a separate
  thread (`std::thread`), per the "Async runtime" constraint in `PLAN.md`. It communicates with
  the outside world via two `async_channel` channels (executor-agnostic, read by a gpui
  `cx.spawn` task in `main.rs`, not by Tokio):
  - `NetCommand` (inbound, not public beyond the module): `Connect(ConnectParams)`,
    `Disconnect`.
  - `NetEvent` (outbound, public): `ServerConnected`,
    `ServerDisconnected { reason: Option<String> }`.
  - `command_loop` processes one command at a time, with at most one active connection
    (`tokio::task::JoinHandle::abort()` on a new `Connect` or on `Disconnect`).
  - `run_connection`: TCP connect (`tokio::net::TcpStream`) → TLS
    (`mumble_client::tls::connect`, `rustls_pki_types::ServerName`) → handshake
    (`mumble_client::connection::Connection::from_stream`) — mirrors exactly
    `mumble-client`'s own `live_compat.rs` example.
  - `drive_connection`: generic over `S: AsyncRead + AsyncWrite + Unpin` (not only real
    TCP+TLS) — sends `ServerConnected`, then a `tokio::select!` loop between keepalive `Ping`
    (`ping::PING_INTERVAL`, 5s) and `Connection::next_event()`, until `Event::Closed`/error/
    abort, then sends `ServerDisconnected`. Decoded `Event::Message` messages are
    read (so as not to block the loop) but not yet forwarded elsewhere — STEP 4/5 will
    route them into channel/user/chat state.
  - `NetworkBridge::connect`/`disconnect`: minimal public API; `disconnect` is not yet
    called anywhere (no connection UI — arrives with STEP 8), marked
    `#[allow(dead_code)]` with an explicit comment.
- **`sound` module** (`src/sound/mod.rs`): `SoundEngine` via `rodio` (`DeviceSinkBuilder::
  open_default_sink()` + `Mixer`), output stream independent of the voice path (STEP 6b,
  not yet existing). `SoundEvent` enum with the two variants introduced by this STEP
  (`ServerConnected`, `ServerDisconnected`); `.ogg` assets embedded at compile time
  (`include_bytes!`) instead of being read from the filesystem at runtime, so as not to depend on the
  installation layout (packaging is STEP 10). `SoundEngine::new()` is fallible
  (no audio device available) and treated as non-fatal wherever it is used.
- **`state` module** (`src/state/mod.rs`): `ConnectionState` (`Disconnected` / `Connected` /
  `Error(String)`, PLAN.md STEP 2: "basic connected/disconnected/error application state"),
  with `apply(&NetEvent)` that folds a network event into the next state.
- **`main.rs`**: final wiring — spawn of `NetworkBridge`, best-effort opening of
  `SoundEngine`, window opening (`RumbleWindow` now carries `ConnectionState`), a
  `cx.spawn` task that reads `net_events` for the whole life of the app, updates `ConnectionState`
  on the window's `Entity` (`cx.notify()`) and plays the corresponding sound. The
  network bridge is moved into the task's closure (`let _net_bridge = net_bridge;`)
  only to keep it alive as long as the task itself — not to use it there.
  - **Temporary addition for manual verification**: `auto_connect_params_from_env()` reads
    `RUMBLE_AUTO_CONNECT_{HOST,PORT,USERNAME,PASSWORD}` and, if `HOST` is present, calls
    `net_bridge.connect(...)` at startup — there is no connection dialog yet (STEP 8),
    so it is the only way to exercise `ConnectParams`/`connect()` against a real server
    before then, following the same scheme already used by `mumble-client`'s
    `live_compat.rs`. Superseded (but not necessarily removed) by STEP 8.

## Added dependencies (explicit sign-off requested and obtained before modifying `Cargo.toml`)

```toml
[dependencies]
tokio = { version = "1.53", features = ["rt", "net", "time", "macros"] }
async-channel = "2"
rodio = "0.22"
rustls-pki-types = "1.15"

[dev-dependencies]
tokio = { version = "1.53", features = ["io-util"] }
```

- `tokio`: already transitive via `mumble-client`, here promoted to a direct dependency. `macros` had
  initially been put only in `[dev-dependencies]` (for `#[tokio::test]`) but turned out to be
  needed in the binary itself as well — `tokio::select!` (used in `drive_connection`)
  requires the `macros` feature independently of `#[tokio::main]`/`#[tokio::test]`; this
  was not obvious from the documentation consulted before the sign-off, discovered from a real
  compile error (`could not find select in tokio`). Fixed by moving `macros` into
  `[dependencies]` — the same feature already approved, just in the wrong table.
- `rustls-pki-types` instead of the whole `rustls`: `mumble_client::tls::connect` requires
  a `rustls::pki_types::ServerName<'static>`, but that module is
  `pub use pki_types::*` — i.e. literally the `rustls-pki-types` crate — so
  depending directly on the latter gives the same type without dragging in the whole
  `rustls` (already present only transitively via `mumble-client`'s `rustls` feature).

## Deviations from the plan

- **Environmental discovery**: the devcontainer GPU/ALSA constraint, documented in STEP 1 as
  relevant from STEP 6b (`cpal`) onwards, already applies from this STEP — `rodio` depends on
  `cpal`→`alsa-sys`, which requires `libasound2-dev` at build time (not just at runtime).
  It is missing on the host (`pkg-config` does not find `alsa`); build/test/run verified in the
  devcontainer, which already includes it (no change to the `Dockerfile` needed). No
  update to `PLAN.md` needed: the note "libraries required by `gpui`/`cpal` already
  installed" in STEP 1 already covered this case, only with different timing from
  the one originally assumed.
- **`main.rs` carries a temporary auto-connect hook via env var** (see above), not
  explicitly requested by `PLAN.md` for this STEP but necessary to verify the
  bridge against a real server before a connection dialog exists (STEP 8). Pattern
  borrowed directly from `mumble-client`'s `live_compat.rs` (same spirit: env-var
  gated, never hard-coded, no server-visible state changes).

## Test coverage

`cargo test` (in the devcontainer): 7 tests, all passing.

- **`state::tests`** (4 tests): `ConnectionState::apply` — initial state, transitions
  `ServerConnected`→`Connected`, `ServerDisconnected{None}`→`Disconnected`,
  `ServerDisconnected{Some}`→`Error`. Pure state machine, no I/O.
- **`sound::tests`** (1 test): every `SoundEvent` correctly decodes its own embedded `.ogg`
  asset (`rodio::Decoder::new`) — verifies the event→file mapping
  without touching a real audio device.
- **`net::bridge::tests`** (2 tests): `drive_connection` (not `run_connection`, which does the real
  TCP+TLS) tested via `tokio::io::duplex`, same scheme already used by `mumble-client`'s
  own `connection.rs`/`handshake.rs`: a fake "server" completes the handshake, then (a)
  closes cleanly → verifies `ServerConnected` then `ServerDisconnected{reason: None}`; (b)
  writes a frame with a known type (`Ping`) but an invalid protobuf payload → verifies
  `ServerConnected` then `ServerDisconnected{reason: Some(_)}`.

**Not tested automatically, verified manually instead** ("real I/O" category of
`PLAN.md`, explicitly exempt from unit tests):
- `run_connection`'s real TCP+TLS+handshake: verified with a manual run in the
  devcontainer against the real test server (credentials supplied at
  runtime, never in the repository; username `rumble-test` so as not to collide with other test
  clients) — handshake completed, `ServerConnected` observed, connection stayed alive
  (keepalive `Ping` included) for the observation window, terminated cleanly (no
  server-visible state change, consistent with the standing constraint on this server).
- `SoundEngine::new()`/`.play()` (real audio device via `cpal`/ALSA): verified that
  the app starts and stays alive even when the audio device is not available (no
  `/dev/snd` passed to the devcontainer in this session — ALSA errors only on stderr,
  no panic, `sound_engine = None` handled correctly).
- Real `gpui` window: restarted in the devcontainer with the Vulkan software fallback
  (`lavapipe`, same AMD GPU workaround documented in STEP 1), process alive past the
  observation window, did not crash.

`cargo clippy --workspace --all-targets -- -D warnings`: clean (clippy installed
transiently in the devcontainer for this verification, it is not in the `Dockerfile` — to be evaluated
whether to add it permanently in a future STEP if we want to automate it).

## Open notes for the following STEPs

- `Event::Message` decoded by `drive_connection` are currently discarded (only read
  to keep the loop alive). STEP 4 (channel tree/user list) and STEP 5 (log/chat) will have to
  extend `NetEvent` (or introduce a separate channel/type) to forward `ChannelState`/
  `UserState`/`TextMessage`/etc. to the application state.
  `HandshakeOutcome` (initial channel/user states, before `ServerSync`) is discarded in
  `run_connection` (`_outcome`) for the same reason — STEP 4 will have to consume it to populate
  the initial state of the channel tree.
- `command_loop`: a new `Connect` while a connection is already active aborts the
  old one without emitting a `ServerDisconnected` for it (see comment in the code) — not
  observable until a UI exists that allows reconnecting (STEP 8), to be revisited
  if STEP 8 wants an explicit event in that case too.
- The `auto_connect_params_from_env()` hook in `main.rs` is a temporary bridge towards STEP 8
  (server list & connection dialog), not meant to survive indefinitely.
- `rustls_pki_types::ServerName::try_from(String)` does not validate that the host is actually
  resolvable/reachable, only that it is a syntactically valid DNS name — network errors
  remain those of `TcpStream::connect`/`tls::connect`, already handled.
