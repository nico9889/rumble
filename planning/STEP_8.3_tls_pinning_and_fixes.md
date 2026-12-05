# STEP 8.3 — Fixes from the architectural review (TLS pinning, roster cleanup, secret hygiene, voice path allocations)

Status: **done** (implementation + automated tests + `/simplify`; interactive live verification of the
new certificate trust window still to be done by the user — see "Live verification" at the bottom).

Opened by a complete architectural review of `rumble`+`librumble` (not by a round of live use),
with a dedicated `/grill-me` session for the only point with open design choices (TLS pinning) —
investigation in the code (rumble, `librumble`, and the original Qt client as a read-only reference) before
every question, as for STEP 8.1/8.2.

## 1. TLS certificate pinning/TOFU (the most serious finding of the review)

No pinning existed: `librumble/crates/mumble-client/src/tls.rs`'s `AcceptAnyServerCert` and its
independent reimplementation in `rumble/crates/rumble/src/net/client_cert_tls.rs` unconditionally accept
any server certificate, a full MITM being possible on every connection.
**Verified against the original Qt client before deciding on the fix**: `ServerHandler::setSslErrors`
(`ServerHandler.cpp:550-593`) compares the certificate's SHA-1 digest with the one saved for
host:port (`Database::getDigest`/`setDigest`); if it does not match, it does not resolve anything directly — it lets
the connection drop, and `MainWindow::serverDisconnected` (`MainWindow.cpp:3709-3761`) then shows a
`QMessageBox` that distinguishes "never seen before" from "⚠️ different from the saved one", with the option to
accept (persisting the new digest) or reject; if accepted, it reconnects (`on_Reconnect_timeout`),
it does not resume the suspended handshake. This discovery by itself resolved the underlying architectural question
of the `/grill-me` session: **fail-fast + reconnect after acceptance**, not a handshake suspended
waiting — the original itself works that way.

Decisions from the `/grill-me` session (in dependency order):
- **Storage**: new dedicated `net::trust_store::TrustStore`, a simple file (not Keychain — a digest
  is not a secret), not a field on `servers::Favorite` (an anonymous/unsaved connection must be able to
  do TOFU anyway, like the original). Key `"host:port"` **literal, case-sensitive, not
  normalized** — explicit choice by the user ("make it stricter if it is safer"): doing less to a
  string that can come from external input (a shared `mumble://` link) is doing less that could go
  wrong, and avoids Unicode case-folding bugs.
- **Algorithm**: **SHA-256** (not SHA-1 like the original) + `subtle::ConstantTimeEq` — an
  intentional deviation, no wire/file compatibility cost since this digest never leaves the local
  machine nor interacts with the original client's SQLite file.
- **UI**: **dedicated window** (`ui::cert_trust`), not the `AlertDialog` overlay used for Kick/Ban/Remove
  favorite elsewhere — found by reading the vendored `gpui-component` source that `Dialog::render` has
  a fixed non-responsive width, clipped to the host window's bounds, and `RumbleWindow` has
  no imposed minimum size: a narrow window could cut off the Accept/Reject buttons for
  a security decision. A separate window has its own size, immune to the problem.
  A collapsible "Certificate details" accordion (open by default: no) that reuses the already-direct `x509-parser`
  dependency for Subject/Issuer/validity/serial/SAN — leaf certificate only, no chain
  browser (the pinning decision, both here and in the original, only looks at the leaf).
  Default/Escape/window close = Reject, mirroring `setDefaultButton`/`setEscapeButton` set to "No".

**Mechanism**: `net::bridge::run_connection` checks the digest right after the TLS handshake (via
`mumble_client::tls::peer_certificates` — it works for **both** TLS paths, anonymous and with
identity, since they produce the same `TlsStream` type, so a second accessor in
`client_cert_tls.rs` is not needed), before proceeding to the Mumble handshake. On mismatch, it emits
`NetEvent::CertificateUntrusted` (which also carries the raw DER bytes of the leaf certificate, not just the
digest, so the UI can do the parsing) and aborts without touching the Mumble handshake. New
`NetCommand::AcceptCertificateAndConnect` persists the digest then reconnects — `ConnectParams`/
`identity::ClientCertificate` gained `PartialEq` so the retry parameters can travel
inside the event as plain data (avoiding a dedicated channel/oneshot mechanism, which would have been
the only alternative and a new concurrency pattern for this one feature).

## 2. Other mechanical fixes (no grilling session needed)

- **`ConnectParams`/`NetCommand`**: derived `Debug` exposed `password: Option<String>` in the clear,
  inconsistent with `identity`, which already redacts its own key — now a hand-written `Debug`, redacting
  `password` the same way as `identity::ClientCertificate`.
- **`zeroize`**: `CryptOcb2` (`mumble-crypto`), the nonce/history buffers of `VoiceCryptState`
  (`mumble-client`), and `Identity`/`ClientCertificate::key_der` (`rumble`) relied on plain `Drop`
  (memory freed, not zeroed) despite containing key material. `CryptOcb2` solved by
  enabling the `"zeroize"` feature already offered by `aes` (no new code — the round-key schedule
  zeroes itself); `VoiceCryptState` and `Identity`/`ClientCertificate` with a targeted `#[derive(zeroize::
  ZeroizeOnDrop)]` (non-sensitive fields with `#[zeroize(skip)]`). **One-off exception,
  explicitly approved by the user**, to the rule "librumble is not modified" for the two files
  `mumble-crypto`/`mumble-client` touched — not a general policy change, it requires new
  approval for future cases (see the note in the `librumble` project memory).
- **`state::roster::apply_channel_remove`**: did not clean up orphaned children nor users with `channel_id`
  pointing at the removed channel. **Verified against the original before deciding on the fix** (not just
  "reassign to the parent" as initially hypothesized in the review): `UserModel::removeChannel(c,
  onlyIfUnoccupied=true)` (`UserModel.cpp:1510-1550`) refuses the removal if a user exists anywhere
  in the subtree (treated as a protocol violation by the caller, which disconnects), and if it accepts
  it cascades the removal to all the (empty) child channels of the subtree. `apply_channel_remove` now
  returns `bool`: it refuses (touching nothing) if a user is still in the subtree, otherwise
  it removes the whole subtree in one go — `main.rs` disconnects on refusal, an exact mirror of the
  original's reaction instead of silently patching the state.
- **`push_channel_rows`**: recursed one call-stack level per channel depth, with no limit —
  rewritten iteratively (explicit stack), same output order as the recursive version. New test with
  20,000 levels of depth as proof.
- **Reusable scratch buffers in the voice path**: `decode_opus_payload`/`encode_audio_frame`
  (`librumble`) allocated a worst-case-sized buffer (`MAX_OPUS_FRAME_SAMPLES`/
  `MAX_OPUS_PACKET_BYTES`) and zeroed it entirely on every packet, even though a real frame is
  typically much shorter — now they reuse a per-session scratch field, zeroing only the first
  time. **Reduced scope compared to the original finding** after verifying that `VoiceCryptState::
  encrypt`/`decrypt` (unlike the Opus buffers) already allocate exactly the right size —
  the only real saving there would require returning a borrow instead of an owned `Vec`, which
  runs into a real borrow-checker constraint (`decode_packet` needs `&mut self` again
  right after for `self.decoders`). Presented the tradeoff to the user (a complete fix riskier on
  hot-path crypto code, for a marginal gain — a modern allocator handles repeated alloc/dealloc
  of the same size well) — the user chose the more contained version.

## `/simplify` (post-implementation)

4 review agents in parallel (reuse/simplification/efficiency/altitude) on the diff scoped to this
STEP. Found and applied 3 real fixes (two converging independently on two different agents):
`host`/`port` duplicated as separate fields next to `ConnectParams`/`retry`, which already carry them
(removed, read from `retry.host`/`retry.port`); `TrustStore` queried twice for the same
host:port on the mismatch path (`matches()` then `digest_for()`) — unified into a single
`TrustStore::check()`; superfluous clones in the window-opening closure of `ui::cert_trust` (both
closures are `FnOnce`, verified against `gpui`'s real signature — the extra clone of `retry`
also copied private key bytes, ironic given the zeroize effort in the same diff). Skipped two
non-blocking suggestions (factoring the certificate check block in `run_connection` into a dedicated
function; a shared convention for `ZeroizeOnDrop` among the three structs that use it) — style/design
choices, not mechanical fixes.

## Test coverage

437 tests in total in `rumble` (up from 432), 98 in `librumble` (`mumble-client`+`mumble-crypto`, unchanged in
count but with `zeroize` and the scratch buffers covered by the existing tests). New tests: `TrustStore`
(deterministic digest, unknown host:port does not match, accept-then-match, key case-sensitivity,
persistence across reopenings); `apply_channel_remove` (cascade on an empty subtree, refusal on an
occupied subtree even with the user in a descendant channel, not just the directly named one);
`push_channel_rows` at 20,000 levels of depth. Clippy clean (the same pre-existing, unrelated
`CodeBlock` warning, unchanged from every previous STEP).

## Live verification

Build/test/clippy clean in the devcontainer. **Not verified interactively in this session** — the
display forwarded from the devcontainer is the user's real desktop session, not an isolated test display,
and there is no screenshot/input tool available in this session to drive it blindly;
explicitly asked the user, who chose to test it themselves on the freshly built binary
(`target/debug/rumble` + `run-with-certificate.sh` updated). To be confirmed live:
- The "Untrusted certificate"/"Certificate changed" window appears on the first connect to a host:port
  never seen before, with Accept/Reject and the expandable "Certificate details" accordion.
- Accept persists and the next connection to the same server no longer asks for confirmation.
- Reject leaves the app disconnected without a crash.
- A second attempt with the same host:port but a different certificate (hard to simulate without a
  second server/proxy) shows the "changed" variant with both digests.
