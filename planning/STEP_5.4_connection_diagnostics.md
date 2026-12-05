# STEP 5.4 — Connection diagnostics: password, debug log, visible disconnection reason

Status: **done**.

Opened by two direct questions from the user ("is `RUMBLE_AUTO_CONNECT_PASSWORD` supported?", "is there a
variable for the debug log? connecting with a password does not seem to work"), which became a
real investigation with a real bug found and fixed.

## Diagnosis

`RUMBLE_AUTO_CONNECT_PASSWORD` **was already supported**: `main.rs` reads it and passes it all the way to
`handshake::Credentials.password`, sent in the `Authenticate.password` field of the wire protocol (a single
field covers both user password and server password — it is the server that decides which `RejectType`
to apply on rejection). No debug log existed, however: `rumble` did not initialize any `tracing`
subscriber, and `net::bridge.rs` did not have a single line of logging.

Investigating `librumble` (dedicated agent, isolated session) to understand what happens when the server
rejects the handshake: `Connection::from_stream` propagates `HandshakeError::Rejected(Reject)` — `Reject`
carries both a `type: Option<RejectType>` (with variants `WrongUserPw`/`WrongServerPw`/`InvalidUsername`/
etc.) and a textual `reason: Option<String>` — so the information **does** reach `rumble`. The
problem was two compounding bugs, not one:

1. `HandshakeError`'s `Display` uses `{reject:?}` (raw Rust Debug), producing something like
   `Reject { r#type: Some(WrongServerPw), reason: Some("Invalid server password") }` — technically
   correct but not a message for a user.
2. **Even that raw string never arrived anywhere**: `main.rs`'s
   `NetEvent::ServerDisconnected { .. }` discarded `reason` with a `{ .. }` pattern — the user heard
   only the disconnection sound, indistinguishable from any other reason for the connection ending.

Confirmed live (not just deduced from the code): with `RUST_LOG=rumble=debug` and a real anonymous
connection attempt to the real test server, the log showed
`Reject { r#type: Some(WrongServerPw), reason: Some("Invalid server password") }` — that test server
evidently now requires a server password to connect, which before this STEP had
no way of being communicated to the user.

## What was implemented

### `net::bridge::describe_handshake_error`
Ports the `switch` of `MainWindow::msgReject` (`mumble/src/mumble/Messages.cpp`) — `InvalidUsername`,
`UsernameInUse`, `WrongUserPw`, `WrongServerPw`, `AuthenticatorFail` have curated text; every other case
(a `RejectType` that the original itself does not special-case, or a non-`Rejected` `HandshakeError`) falls back to the
server's `reason` field or to the generic message, like the original's `default:` branch. Used in place of
`e.to_string()` at the point where `run_connection` handles the handshake failure. 5 new tests:
the three curated cases plus the two fallbacks (server reason present/absent).

### `main.rs`: `NetEvent::ServerDisconnected.reason` now reaches the chat
The `{ .. }` pattern that discarded `reason` became `{ reason }`, with `push_system_message(reason)` on the
chat log when present — the same treatment already given to `PermissionDenied` in the post-STEP-5 fix.
Without this, the curated string above would still have remained invisible: the bug was in *two* places, not one
only, and fixing only one of the two would not have been enough.

### Debug log via `RUST_LOG`
`tracing_subscriber::fmt()` initialized as the first line of `main()`, filter from `RUST_LOG`
(default `warn` if not set) — standard `tracing_subscriber::EnvFilter` syntax
(`RUST_LOG=rumble=debug` for the application crate only, `RUST_LOG=debug` to include dependencies).
`net::bridge.rs` gains a few `tracing::debug!`/`tracing::warn!` lines at the key points of the connection
lifecycle (start, TCP established, TLS established, handshake outcome, disconnection reason) —
not exhaustive instrumentation, only the steps useful to understand *where* a connection attempt
stops. Verified live (see above): the output appears exactly at the expected points.

## Test coverage

`cargo test --package rumble` (devcontainer): **135 tests**, all passing. New:
`net::bridge::tests::{wrong_server_password_produces_a_recognizable_message,
wrong_user_password_or_certificate_produces_a_recognizable_message,
username_in_use_produces_a_recognizable_message,
unrecognized_reject_type_falls_back_to_the_servers_own_reason,
unrecognized_reject_type_with_no_reason_falls_back_to_a_generic_message}`.

`cargo clippy --package rumble --all-targets`: a single warning, the same one already known — no new
warnings.

`cargo build --package rumble`: clean. Verified live in the devcontainer with `RUST_LOG=rumble=debug`
and a real anonymous connection attempt against the real test server — complete debug trace up to the
rejection `WARN`, with the same `RejectType` (`WrongServerPw`) covered by a dedicated unit test.

**Not verified live end-to-end**: not having a valid server password for the real test server at
hand, I could not observe the *curated* message ("Server connection rejected: Wrong
password.") physically appear in the chat log during a real run — coverage for this
piece stops at the unit test of `describe_handshake_error` plus the confirmation via debug log that the
real `RejectType` (`WrongServerPw`) corresponds exactly to the tested case, and at the simplicity of the
wiring in `main.rs` (identical, in structure, to the treatment already in production for
`PermissionDenied`).

## Open notes for the following steps

- No finding so far suggests that more work is needed on the password path itself — the problem
  was entirely one of visibility/diagnosis, not of transporting the data on the wire.
- The real test server now seems to require a server password for the anonymous verification connection
  used so far in the manual runs of previous STEPs — to keep in mind for the next live tests against that
  server (needs `RUMBLE_AUTO_CONNECT_PASSWORD`/`RUMBLE_PASSWORD` with the launch script).
