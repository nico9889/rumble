# WP-R03 — rumble: alignment to the 2026-12-11 librumble review

**Status:**
- **Part 1 (wave 1: pin move, the additive fixes, certificate verification through WP-L06): planned, rev. 1
  (2026-12-12).** Waits for the owner's answers to D-1..D-9 (§1.11). Nothing is implemented.
- **Part 2 (wave 2, API changes): stub**, waits for librumble's breaking release.
- **A1 (common server-state model): stub**, separate plan.

**Target repository:** `rumble`. Base: `origin/main` `8a25a6e` (this stub merged), pinning librumble `c156822`
(WP-L05, default features: `rustls`, `legacy-udp`).
**Origin:** librumble review `porting/reviews/2026-12-11-rust-review.md` (librumble PR #10); librumble PR #9 (OCB2 tag,
`2d8949f`); librumble WP-L06 (PR #11, merge `27e057e`): `porting/WP-L06.md`, plan
`porting/plans/WP-L06-review-fixes-wave-1.md` rev. 3 and its review, `porting/decisions/ADR-0058-review-fixes-wave-1.md`,
register `porting/FOLLOW-UPS.md`.

Citations `net/…`, `ui/…`, `audio/…`, `main.rs` are `crates/rumble/src/` at `8a25a6e`; `librumble:` citations are
librumble `origin/main` at `27e057e`; `upstream:` citations are `mumble-voip/mumble` at `ca092bf`.

---

## Part 1 — Wave 1: move the pin, adopt the fixes and WP-L06

### 1.1 Target revision and lock impact

**Target:** librumble `main` at the WP-L06 merge, **`27e057e010adca3a7d57b58dcf231ca53e066175`** (`Merge pull request
#11: WP-L06, review fixes wave 1 (additive)`). It contains, since rumble's pin `c156822`: WP-L05's documentation tail
(`ac75709`), the BeautifulRust skills (PR #8), the review (PR #10), the OCB2 tag fix (PR #9, `2d8949f`) and WP-L06
(T1-T12 and the review corrections).

`crates/rumble/Cargo.toml:15`: `rev = "27e057e010adca3a7d57b58dcf231ca53e066175"`, then `cargo update -p
mumble-client`. Simulated in a scratch worktree (cargo 1.100.1, removed afterwards):

| Change in `Cargo.lock` | Lines |
| --- | --- |
| `mumble-client`, `mumble-crypto`, `mumble-proto`: `source` to the new rev | 3 |
| `mumble-client` gains the edge `aws-lc-rs` (ADR-0058 D-3; the package is already compiled as rustls's provider) | +1 |
| `mumble-proto` gains the edge `zeroize` (ADR-0058 D-10; already in the lock) | +1 |
| `prost-build` re-selects `heck 0.5.0`/`itertools 0.13.0`, `prost-derive` `itertools 0.13.0`, `tempfile` `getrandom 0.4.3` (all versions already in the lock; re-resolution of the git packages' build graph) | 5 |

979 packages before and after: **no package added or removed**. The certificate part (§1.7) changes rumble's own
manifest: `rustls-native-certs` added (D-1 (A); already in the lock, see §1.7.6), `sha2` and `subtle` removed as direct
dependencies (both stay in the lock transitively). Together: no new package in the lock for the whole of part 1 under the
recommended options.

**Compatibility of the API:** WP-L06 changes no existing public signature (ADR-0058, "Consequences"). The only
signature change since `c156822` is `CryptOcb2::decrypt` (PR #9, `fix(mumble-crypto)!`), which rumble does not call.
`CryptSetupUpdate` gains `Drop` (T4): a match that moves fields out of it would stop compiling; rumble only matches
unit-like variants by reference (`net/bridge.rs:1218-1226`). WP-L06 T11 ran `cargo check -p rumble --all-targets` and
`cargo test -p rumble net::` (97 passed) against rumble `5893ccd` at `c156822`, `ac75709` and the WP head; the
review session reports the same against the final state. The STEP re-runs both at `27e057e` on the current base.

**Behaviour changed by the pin alone** (no rumble code involved):
- a tunnelled voice payload above `MAX_UDP_PACKET_SIZE` (1024 bytes) is refused (T2): rumble reports it as
  `IncomingOutcome::MalformedTunnelPacket` (`net/voice.rs:1060`), as any other undecodable tunnel packet;
- more than eight nested `0xF8` varint markers are an error instead of a stack overflow (L1, T1);
- `late`/`lost` follow upstream's update rule (L11, T8);
- the 257th concurrent sender evicts the least recently heard sender's Opus decoder (L5, T3, §1.4);
- OCB2 always authenticates the tag (PR #9): a datagram with a short or tampered tag counts as a decryption failure
  (it already did through rumble's path, which always passes 3 tag bytes; review finding 2, "not affected").

### 1.2 Prerequisites and order

1. Read `librumble/porting/WP-L06.md` before moving the pin (rumble `CLAUDE.md`). Done for this plan.
2. The local-checkout `[patch]` of `CLAUDE.md` is not needed: everything consumed is on librumble `main`.
3. Order (D-9 (B), recommended): **STEP 9.9** pin move, L1/L5/L11 adoption and the key wiping (§1.3-§1.6), small and
   low-risk, so the crash fix (L1) ships first; **STEP 9.10** certificate verification (§1.7). Both are in this part
   and both are planned here; each gets its STEP log and its `PLAN.md` entry.
4. Part 2 starts only after librumble's breaking release; it does not block part 1.

### 1.3 L1 — legacy varint stack overflow (taken with the pin)

The path: `Message::UdpTunnel` (`net/bridge.rs:1233`) → `handle_voice_incoming` → `VoicePath::handle_incoming`
(`net/voice.rs:1042-1067`) → `VoiceSession::decode_tunnel_packet_into` (`:1045`) → on a pre-1.5 session (or a server
that claims to be one) librumble's legacy decoder → `VarintReader::read_u64`. With `legacy-udp` on (rumble's default
features), a payload of `0xF8` bytes recursed once per byte and aborted the process. librumble T1 decodes the markers
in a loop, upstream's rule (up to 8; a ninth is `UnexpectedEof`).

**rumble changes:** none in code. **Test** (new, `net/voice.rs` tests): on a legacy-format `VoicePath` (the helper
used by `drive_connection_sends_no_udp_ping_on_a_legacy_session`, `net/bridge.rs:3175`, or a legacy `VoiceSession`
built as at `net/voice.rs:2046`), `handle_incoming(&[0xF8; 1024], Transport::Tunnel, now)` returns
`MalformedTunnelPacket` and the jitter buffer is unchanged. At `c156822` this test aborts the test process (the
fail-before); it is a rumble-level regression guard for the one rumble path the review marked "affected".

### 1.4 L5 — bounded Opus decoders

**What librumble does now** (`librumble:crates/mumble-client/src/voice.rs:616-626, 737-749, 1230-1256`):
`VoiceSession` keeps at most `max_decoders()` per-sender decoders, `DEFAULT_MAX_DECODERS` = 256. A packet from a new
sender when the table is full drops the decoder of the sender heard least recently; that sender's next packet builds a
fresh decoder. Memory: about 18 KB per mono decoder (libopus, estimate; F-R1-5b), so at most about 5-7 MB. Room is
reserved when the cap is set, so a new sender at the cap allocates nothing in Rust. A server that changes the sender
id on every packet costs CPU (one libopus state per packet), not memory.

**Beyond the cap, for the user:** nothing visible in a normal server. A channel with more than 256 people speaking
within the same moment does not happen in practice; if it did, an evicted speaker loses only the packet-loss
concealment continuity of their decoder (at worst a short click on their next frame). No error, no log line.

**The value (D-4, recommended (A)):** keep the library default; rumble does not call `set_max_decoders`.
`forget_sender` on `UserRemove` (`net/bridge.rs:1189`, `net/voice.rs:757-762`) stays: session ids are reused, and the
cap does not replace that rule.

**rumble's own unbounded per-sender state (D-5, recommended (A)):** the jitter buffer creates one `SpeakerStream` per
`sender_session` (`audio/jitter.rs:287-296`) and pushes a talking change for each new one; a stream ends only after
the 400 ms spurt timeout (`audio/mod.rs:51`, `audio/jitter.rs:315`). Each stream's queue is bounded
(`JitterConfig::drop_samples`), but the number of streams is bounded only by the packet rate times 400 ms: the same
attack as L5, one layer up, in rumble (`rumble/CLAUDE.md`, "untrusted remote peer"). (A) caps the streams at the
same number as the decoders (`voice::DEFAULT_MAX_DECODERS`, read once into `JitterConfig`), evicting the stream heard
least recently (its buffers go back to `spare_pcm`, a "stopped talking" change is pushed so the roster's talking ring
does not stick). Tests: N+1 senders leave N streams and the evicted one's talking change is `false`; a steady stream
at the cap allocates nothing (the existing allocation test pattern of STEP 9.6).

### 1.5 L9 — connection budget hook

**What librumble offers:** `connect::connect_host_with(host, port, config, timeouts, acquire)`
(`librumble:crates/mumble-client/src/connect/dial.rs:94-155`): `acquire(address)` is awaited before each resolved
address and yields the `on_tcp_connected` hook of that attempt; the wait ends at `timeouts.deadline` with
`ConnectError::TimedOut { stage: ConnectStage::Budget, overall: true }`. `connect_host` is `connect_host_with` with a
no-op. The purpose: Murmur bans an address that opens more than 10 connections within 120 s (its defaults).

**How rumble connects:** one `connect_host` per user action (Connect, or Accept in the certificate prompt;
`net/bridge.rs:778`), at most one TCP connection per resolved address (typically one or two: IPv6 and IPv4), no
automatic reconnect. Upstream has no budget either (it reconnects on a timer after a disconnect, and the user can
click Connect at will).

**Recommendation (D-6 (A)):** keep `connect_host`; no budget in this part. A user would have to start more than five
attempts within two minutes against a dual-stack server to reach Murmur's limit, and the ban is what Murmur intends
for that. When rumble gains an automatic reconnect (`MISSING_FEATURES.md`), that work package budgets its attempts
with `connect_host_with`. `describe_connect_error` (`net/bridge.rs:699-715`) already renders a `Budget` timeout through
`ConnectStage`'s `Display` ("waiting for the connection budget"), so no code is needed for the variant today.

### 1.6 L11 — late/lost counters and `PingStats`; key wiping

**L11:** `VoicePath::ping_stats` (`net/voice.rs:1084-1090`) builds `PingStats` field by field from the crypt state.
It becomes `PingStats::from(self.session.crypt_state())` (`librumble:crates/mumble-client/src/ping.rs:200`, T8), the
one conversion both consumers share. The values change only where they were wrong: `late`/`lost` no longer wrap to
`u32::MAX` after a resync (upstream's rule: a negative delta is subtracted only when the counter is strictly greater).
They feed only the TCP `Ping` (`net/bridge.rs:1307`), so the visible effect is in other users' "User information"
dialogs (upstream's statistics), which showed 4 294 967 295 lost packets for a rumble user after a resync. rumble has
no statistics view of its own. Test: `ping_stats` equals `PingStats::from(crypt_state())` after a few decoded packets
(guards the wiring; the counter rule is librumble's, tested there).

**Key wiping (F-R1-4, ADR-0058 D-9 and R-1; D-7, recommended (A)):** `CryptSetup` (prost) implements `Zeroize` and
`CryptSetupUpdate` zeroizes on drop; the consumers wipe the prost copies they own. rumble owns two:
- `HandshakeOutcome::crypt_setup` in `drive_connection` (`net/bridge.rs:882-884`): `outcome` becomes `mut`, and right
  after `VoicePath::start` (`:917`), which copies the key into `VoiceSession`, `outcome.crypt_setup.zeroize()`
  (`Option<CryptSetup>`: zeroize the inner value);
- the `Message::CryptSetup(crypt_setup)` arm (`:1216-1229`): `crypt_setup.zeroize()` after `apply_crypt_setup_update`.

The reply of `build_decrypt_iv_reply` carries only this client's encrypt nonce, which goes on the wire anyway: left
alone. Test: none observable (a test cannot see freed memory); the change is reviewed by reading, as T4 in librumble.

### 1.7 L10 / WP-L06 — certificate verification

#### 1.7.1 Today (STEP 8.3)

`run_connection_with_deadline` (`net/bridge.rs:739-866`) connects with librumble's accept-any verifier
(`tls::client_config()` or `client_cert_tls::config_for`, `:762-776`), and after TLS (`:788-816`) reads the leaf
(`tls::peer_certificates`), hashes it with `sha2` (`net/trust_store.rs:35`), opens `TrustStore`, compares in constant
time with the digest stored for the literal `"host:port"` (`:128-131`) and, on an unknown or different digest, sends
`NetEvent::CertificateUntrusted { presented_cert_der, presented_digest, previous_digest, retry }` (`:300-308`) and
returns before the Mumble handshake (no password sent). `main.rs:823-830` opens `ui::cert_trust`; Accept sends
`NetCommand::AcceptCertificateAndConnect { digest, .. }` (`:125`, `:392-396`), which stores the digest
(`TrustStore::accept`, `:139-149`) and reconnects (`command_loop`, `:601-616`). Every server asks once, including
servers with a publicly valid certificate, and asks again on every renewal of any certificate.

#### 1.7.2 Upstream's rule

`upstream:src/mumble/ServerHandler.cpp:449-466, 560-607` and `MainWindow.cpp:3708-3761`: the `QSslSocket` validates
the chain against the CA certificates (the system's, `upstream:src/SSL.cpp:146-149`, `MumbleSSL::addSystemCA`) for
`setPeerVerifyName(host)`. **Only if validation fails** (`setSslErrors`) is the SHA-1 of the leaf compared with
`Database::getDigest(host, port)`; a match proceeds (`bStrong = false`), otherwise the connection fails and the dialog
lists the SSL errors, "different from the stored one" when a digest is stored, "failed verification" otherwise;
Yes stores the digest and reconnects. A chain that validates never consults the stored digest and never asks.
On Windows a failed chain is re-validated with the OS verifier (`WinVerifySslCert`, `:568-596`) before falling back.

#### 1.7.3 Design

**Rule ("valid, or pinned"):** a certificate whose chain validates against the root store for the host name the user
typed is accepted without asking; otherwise the certificate must match the pin stored for `"host:port"`; otherwise the
TLS handshake fails inside the verifier and the existing prompt opens. This is
`tls::pin_or_pkix_server_certificate(&mut config, pins, roots)` (`librumble:crates/mumble-client/src/tls.rs:614-645`).

**Verification inside the TLS verifier.** The pins are read before the TCP connect and installed in the config, so
the decision is taken during the TLS handshake (`PinnedServerCert::verify_server_cert`, `librumble:…/tls.rs:541-565`):
pin first, then PKIX (`WebPkiServerVerifier`: RFC 5280 path, RFC 6125 name, time, stapled OCSP). The handshake
signature is still verified under the presented key (`a_pin_does_not_replace_the_proof_of_the_key`). On refusal the
handshake ends with a TLS alert before any Mumble message and before the client certificate is presented, and
`connect_host` does not try further addresses after a TLS error.

**The steps of `run_connection_with_deadline`, new:**
1. Open `TrustStore` (fail closed as today, review M4, but now **before** the TCP connect, so a damaged store no
   longer costs a server connection) and read `pins_for(host, port)`.
2. Get the process root store (§1.7.6, D-1), loaded once.
3. Build the config (`net/client_cert_tls.rs`): `config_for` returns a `ClientConfig` instead of
   `Arc<ClientConfig>` (`:23`), and a new `fn server_trust_config(identity: Option<&ClientCertificate>, pins:
   Vec<CertificatePin>, roots: Option<Arc<RootCertStore>>) -> Result<ClientConfig, TlsConfigError>` installs:
   - roots present: `pin_or_pkix_server_certificate(config, pins, roots)` (pins may be empty);
   - no roots and a stored pin: `pin_server_certificate(config, pins)`;
   - no roots and no pin: the accept-any config, and after TLS the first-use check of today in a smaller form:
     `tls::peer_pin(&stream, PinAlgorithm::Sha256)` → `CertificateUntrusted` (the TOFU flow documented in
     `librumble:…/tls.rs:21-79`). This branch is the only post-handshake check left; it exists because
     `pin_or_pkix_server_certificate` refuses an empty root store and `pin_server_certificate` refuses no pins.
4. `connect_host` (`:778`). On `Err(e)`: `if let Some(mismatch) = e.pin_mismatch()` → send
   `CertificateUntrusted` built from the refusal (below) and return; otherwise `failed(e)` as today.
5. On `Ok`: the Mumble handshake as today, without the digest check of `:788-816`.

**`CertificatePinMismatch` feeds the existing dialog.** `NetEvent::CertificateUntrusted` becomes:
`presented_cert_der: Vec<u8>` (from `mismatch.presented_certificate()`), `presented_pin: CertificatePin`
(`mismatch.presented_pin(PinAlgorithm::Sha256)`), `previous_pin: Option<CertificatePin>` (the first of
`mismatch.expected()`; no second store read), `verification_error: Option<String>` (new: a sentence from
`mismatch.pkix_error()`, see below), `retry: ConnectParams`. `NetCommand::AcceptCertificateAndConnect` and
`NetworkBridge::accept_certificate_and_connect` carry `pin: CertificatePin` instead of `digest: [u8; 32]`.
`CertificatePin` is `Clone + PartialEq + Debug` (prints the text form; not secret), so `NetEvent`'s derives hold.

**The dialog (`ui/cert_trust.rs`).** Same window, same Accept/Reject posture (Escape and close are Reject), same
details accordion. Changes:
- the fingerprint rows format `pin.digest()` with `format_digest` (uppercase, colon-separated, moved from
  `trust_store.rs:42` into `ui/cert_trust.rs`), labelled by `pin.algorithm()` ("SHA-256"); unchanged for the user;
- a new line "Why it could not be verified: …" when `verification_error` is set, as upstream lists the SSL errors.
  The sentence comes from a small mapping of `rustls::CertificateError` in `net/bridge.rs` (`UnknownIssuer` →
  "it is not signed by an authority this computer trusts (for example, it is self-signed)", `Expired` → "it has
  expired", `NotValidYet`, `NotValidForName`/`NotValidForNameContext` → "it was issued for another name than
  `<host>`", `Revoked`, `BadSignature`, anything else → the error's `Display`);
- the first-use body no longer claims "for the first time" (a PKIX-valid server never reaches the dialog, so the
  dialog now means "could not be verified and not trusted yet"): headline "Untrusted certificate", body "The server
  at {host}:{port} presented a certificate that could not be verified. Review it below before trusting it."; the
  "Certificate changed" variant keeps its text.

`main.rs:823-830` and `ui/connection_status.rs:75, 228-233` follow the field rename only.

#### 1.7.4 `trust_store` keeps the storage

`TrustStore` stays rumble's: same file (`trusted_certs.toml` in the per-user config directory), same literal
`"host:port"` key, same atomic owner-only write, same fail-closed errors. Its API moves to `CertificatePin`:
`pins_for(host, port) -> Vec<CertificatePin>` (zero or one today; a `Vec` because the verifier takes several) and
`accept(host, port, CertificatePin)`. Removed: `DIGEST_LEN`, `digest_of`, `check` and the constant-time comparison
(the comparison moves into librumble's verifier; a pin is the digest of public data, so constant time buys nothing,
as `CertificatePin::matches` documents). `sha2` and `subtle` leave `crates/rumble/Cargo.toml:148-157` (no other use in
rumble; both stay in the lock through other packages). The module doc is rewritten for "valid, or pinned".

#### 1.7.5 Stored format: compatibility and migration

**What is stored today:** values are the SHA-256 of the leaf DER as **64 lower-case hex digits, no prefix, no
colons** (`trust_store.rs:188-190`); the uppercase colon-separated form is only the dialog's display
(`format_digest`). `CertificatePin::of(leaf, Sha256)` is the same hash over the same bytes, so **every stored value
keeps matching; no value is recomputed and no user is asked again.**

**Reading:** `CertificatePin::from_str` requires the `<algorithm>:` prefix and refuses a bare digest
(`librumble:…/tls.rs:349-357`), so a legacy value is read by rumble's own rule: exactly 64 hex digits →
`CertificatePin::from_digest(PinAlgorithm::Sha256, bytes)`; anything with a prefix → `from_str` (which also accepts
upper case and single `:` between bytes). Any other value, or an unknown algorithm, marks the file damaged and moves
it aside, as today (fail closed, review M4).

**Writing (D-3):** recommended (B), the text form `sha256:<lower-case hex>` (`CertificatePin`'s `Display`, ADR-0058
D-4), so the algorithm travels with the stored value. Since `accept` writes the whole map, the first accepted
certificate after the update rewrites every entry in the new form (no separate migration step, nothing written when
nothing is accepted). Consequence: an older rumble reading the rewritten file sees invalid digests and moves the file
aside, so after a downgrade every server asks once again (fail safe, never fail open). Tests: a legacy file is read
and every pin matches the certificate it was made from (fixed DER and its known SHA-256 hex); after `accept` the file
holds only `sha256:` values; a mixed file reads; a malformed value or `md5:…` still yields `Corrupt` with a backup.

#### 1.7.6 Root store

**What librumble offers:** nothing; the roots are the application's (`Arc<RootCertStore>`, ADR-0058 D-1 and
"Dependencies": "No root-certificate dependency is added").

**What rumble's graph already contains:** `rustls-native-certs 0.8.5` is in rumble's `Cargo.lock`, but only through
`gpui-kit-assets`' wasm-only `reqwest` (`[target.'cfg(target_family = "wasm")']`), so it is not compiled for the
desktop targets today. Its platform dependencies are in the lock: `security-framework 3.7.0` (already compiled on
macOS through `keyring`), `schannel 0.1.30` (Windows) and `openssl-probe 0.2.2` (Linux), the latter two not compiled
today. `webpki-roots` and `rustls-platform-verifier` are not in the lock.

**Recommended (D-1 (A)):** the operating system's store through `rustls-native-certs` (upstream uses the system's CA
certificates). Loaded once per process on the network runtime with `spawn_blocking` (the macOS and Windows stores can
take tens of milliseconds) into a `OnceLock<Option<Arc<RootCertStore>>>`; certificates that do not parse are skipped
(`add_parsable_certificates`) and the load errors are logged once at `warn`. An empty result (a Linux system without
a CA bundle) is `None`, so rumble falls back to pins only (§1.7.3 step 3) and behaves as today. A CA installed while
rumble runs is seen after a restart.

#### 1.7.7 A pinned host that now presents a different, PKIX-valid certificate

Every existing user has a pin for every server they ever used, so this is the common case after the update for a
public server that renews its certificate (for example every 60-90 days with an ACME CA). librumble's verifier
accepts "pin **or** PKIX": the certificate is accepted without a prompt. Upstream does the same (the stored digest is
not consulted when validation succeeds, and is left as it was). **Recommended (D-2 (A)):** the same; the stale pin
stays in the file and is used again only if the server goes back to a certificate that does not validate (then it is
"Certificate changed", with the old fingerprint shown). The other options are in §1.11.

The reverse case: a server with a PKIX-valid certificate (never pinned, since it never asked) that later presents a
self-signed one shows "Untrusted certificate", not "Certificate changed", because nothing was stored. Upstream
behaves the same; recording validated certificates is out of scope.

#### 1.7.8 Tests (certificates)

In-process TLS servers over `tokio::io::duplex` with `tls::connect_with_config` and certificates generated at test
time with `rcgen` (already a normal dependency, `crates/rumble/Cargo.toml:47`: a test CA, a leaf signed by it for
`rumble-test.invalid`, and a self-signed leaf), so no fixture files:
1. PKIX-valid leaf, roots = the test CA, no pin: the handshake completes.
2. Self-signed leaf, roots = the test CA, no pin: refused; `tls::pin_mismatch` gives a mismatch whose presented pin is
   `CertificatePin::of(leaf)`, `pkix_error` is `UnknownIssuer`, and the server side read no Mumble bytes.
3. Self-signed leaf, its pin stored: completes. 4. Same with another pin stored: refused, `expected()` is the stored
   pin (the "changed" case). 5. PKIX-valid leaf with a different pin stored: completes (D-2 (A)).
6. PKIX-valid leaf reached under another name: refused with `NotValidForName`, falls back to the pin.
7. A config with a client certificate (`config_for`) still presents it with the pinned verifier installed (extends
   `presents_the_identity_as_a_client_certificate`, `net/client_cert_tls.rs:116`).
8. No roots and no pin: the accept-any branch, `peer_pin` equals `CertificatePin::of(leaf)`.
9. The mapping from a mismatch to `NetEvent::CertificateUntrusted` (pure function): fields, `previous_pin`, the
   sentence for each mapped `CertificateError`.
10. `trust_store` tests of §1.7.5; the existing ones adapted to `CertificatePin`.
`ui/cert_trust.rs` has no view tests today; the text change is checked by hand in the running client against a
self-signed Murmur (first use, Accept, reconnect without prompt, certificate changed).

### 1.8 What changes for users

- **Servers with a publicly valid certificate no longer ask** to trust it, neither on first use nor after a renewal.
  Servers with a self-signed certificate behave as before.
- **The prompt says why** the certificate could not be verified (unknown authority, expired, wrong name, …).
- **The first-use prompt no longer says "for the first time"**; it says the certificate could not be verified.
- **A damaged trust file is reported before connecting**, not after the TCP connect (same message).
- **Nothing is asked again after the update**: stored fingerprints keep matching. After a downgrade to an older
  rumble (with D-3 (B)) every server asks once again.
- Fixed with the pin, without UI: a server can no longer crash rumble with a crafted legacy tunnel packet (L1);
  other users no longer see 4 294 967 295 lost or late packets in rumble users' statistics (L11); memory stays bounded
  against a server that invents senders (L5, and D-5 in rumble's jitter buffer).

### 1.9 Tasks

STEP 9.9 (pin and wave-1 adoption):
1. Pin to `27e057e`, `cargo update -p mumble-client`; check the lock diff matches §1.1.
2. L1 regression test (§1.3). 3. `ping_stats` through `From` and its test (§1.6).
4. Key wiping of the two `CryptSetup` copies (D-7). 5. Jitter stream cap and its tests (D-5).
6. `cargo fmt --check`, `cargo clippy -p rumble --all-targets -D warnings`, `cargo test -p rumble`; STEP log, `PLAN.md`
   entry.

STEP 9.10 (certificates):
7. `trust_store`: `CertificatePin` API, legacy read, new write (D-3), tests; drop `sha2`/`subtle`.
8. Root store loader (D-1) with `rustls-native-certs` in the manifest; log line; `None` on an empty store.
9. `client_cert_tls::server_trust_config` and the three branches; `config_for` returns `ClientConfig`.
10. `run_connection_with_deadline`: store before connect, refusal mapping, the accept-any branch with `peer_pin`;
    remove the post-handshake digest check; the `CertificateError` sentences.
11. `NetEvent`/`NetCommand`/`NetworkBridge` field changes; `main.rs`, `ui/connection_status.rs`.
12. `ui/cert_trust.rs`: pin display, reason line, first-use text.
13. Tests of §1.7.8; manual check against a self-signed Murmur and a server with a public certificate.
14. STEP log, `PLAN.md` entry, `MISSING_FEATURES.md` if a verified-connection indicator is wanted (§1.10).

### 1.10 Risks and non-goals

- **A publicly trusted but wrong certificate passes silently**, also for a pinned host (D-2 (A)): a mis-issued
  certificate, or a TLS-inspection CA installed in the OS store (corporate machines). Same exposure as upstream and as
  every browser; D-2 (D) would close it at the price of a prompt on every renewal.
- **Windows' root store is filled on demand**: a public server whose root Windows has not fetched yet fails PKIX and
  falls back to the pin prompt (today's behaviour, not worse). Upstream re-validates with the OS verifier; the same
  here needs `rustls-platform-verifier` and a librumble API that takes a verifier (D-1 (D)).
- **Revocation**: only a stapled OCSP response is checked (webpki); no CRL or OCSP fetch, as upstream on Linux.
- **The name checked is the host as typed**: a server reached by an address or alias its certificate does not name
  falls back to the pin (§1.7.8 test 6). Same as upstream (`setPeerVerifyName`).
- **The legacy-read rule** must not accept a 64-hex value of another algorithm: there is none (rumble has only ever
  written SHA-256).
- **Downgrade** after D-3 (B): the older rumble moves the trust file aside and asks once per server.
- Non-goals: a "verified connection" indicator (upstream's green lock, `bStrong`), SPKI pins (F-R1-10b), several
  pins per server in the UI, recording PKIX-validated certificates, a connection budget (D-6).

### 1.11 Decisions for the owner

**D-1 — Root store for the "valid" half of the rule**
- (A) **Recommended:** the operating system's certificate store, read with `rustls-native-certs` (in the lock
  already; newly compiled on Windows and Linux with `schannel` and `openssl-probe`), once per process; with an empty
  store, pins only. Matches upstream (system CA certificates), follows the user's and the administrator's trust
  decisions and the OS's updates.
- (B) The Mozilla root bundle compiled into rumble (`webpki-roots`, a new package): identical on every system and
  independent of the system's configuration, but ignores CAs the user or the organisation installed and the OS's
  distrust decisions, and goes stale between rumble releases.
- (C) Both: the operating system's store, and the Mozilla bundle only when the system's store is empty (Linux without a
  CA bundle). One more package for a rare case.
- (D) The operating system's own verifier (`rustls-platform-verifier`: Windows' and macOS' chain building, fetching of
  missing roots, revocation), as upstream's Windows path. Needs a new librumble API that accepts a verifier instead of
  a `RootCertStore` (a WP-L work package) and new packages; a later step, not this part.

**D-2 — A host with a stored pin that now presents a different certificate that validates**
- (A) **Recommended:** accept without asking and leave the stored pin as it is, as upstream does. Public servers that
  renew their certificates never ask again.
- (B) Accept without asking and replace the stored pin with the new certificate's (detected after TLS by comparing
  `peer_pin` with the stored pin), so the pin always names the last certificate seen. Keeps the file current, but
  writes the trust file on every renewal and the stored value no longer means "the user accepted this".
- (C) Accept without asking and delete the stored pin, since the server no longer needs it. A later fall back to a
  self-signed certificate then shows "Untrusted certificate" instead of "Certificate changed".
- (D) Ask as "Certificate changed" whenever a pin is stored (pins only for pinned hosts, the "valid" rule only for
  hosts without a pin): strictest, possible without librumble changes (`pin_server_certificate` when a pin exists),
  but every existing user has a pin for every server, so they would get none of the benefit and would be asked on
  every renewal of a public certificate.

**D-3 — Format written to the trust file**
- (A) Keep writing 64 lower-case hex digits without a prefix (today's format), and read them as SHA-256 pins. No file
  change at all, no downgrade effect; the algorithm stays implicit in the file.
- (B) **Recommended:** read both, write `sha256:<hex>` (librumble's text form, ADR-0058 D-4); the whole file takes
  the new form at the next accepted certificate. The algorithm travels with the value (crypto agility, RFC 7696); an
  older rumble would move the rewritten file aside and ask once per server.
- (C) A new file with the new format, and the old file read once and left in place for older versions. No downgrade
  effect, but two files to keep apart and a migration step to test.

**D-4 — Number of per-sender Opus decoders**
- (A) **Recommended:** librumble's default, 256 (about 5-7 MB at most); rumble sets nothing.
- (B) Follow the server's announced user limit (`ServerConfig.max_users`), clamped to a range such as 32 to 1024 and
  set when the `ServerConfig` message arrives. Tighter on small servers, but the value comes from the server that the
  cap protects against, so the clamp is what bounds it.
- (C) A fixed lower value in rumble, such as 64: less memory against a hostile server, with a small risk of
  evictions in very large channels.

**D-5 — rumble's own per-sender jitter streams**
- (A) **Recommended:** cap the jitter buffer's streams at the same number as the decoders, evicting the stream heard
  least recently (its "stopped talking" change is reported). Closes the same unbounded growth one layer up.
- (B) Leave them bounded only by time (400 ms spurt timeout) and packet rate, as today.

**D-6 — Connection budget**
- (A) **Recommended:** keep `connect_host`, no budget: one attempt per user action, no automatic reconnect, as
  upstream. Revisit with an automatic reconnect.
- (B) A per-server budget with `connect_host_with` (for example at most 8 connections per 120 s per resolved address,
  below Murmur's default of 10), waiting for a slot up to the 30 s deadline and failing with "timed out (waiting for
  the connection budget …)".
- (C) No waiting, only a warning line in the chat when the user's attempts approach the limit.

**D-7 — Wiping the copies of the voice key that rumble owns**
- (A) **Recommended:** now: zeroize `HandshakeOutcome::crypt_setup` after the voice path is built and each
  `CryptSetup` message after it is applied (additive API, F-R1-4's "consumers wipe the prost copies they own").
- (B) Wait for wave 2, where librumble gives the prost types a wiping `Drop` and rumble's code needs no change.

**D-8 — Text of the first-use prompt**
- (A) **Recommended:** "The server at {host}:{port} presented a certificate that could not be verified. Review it
  below before trusting it.", plus the reason line; the prompt now appears only for certificates that fail
  verification.
- (B) Keep "You're connecting to {host}:{port} for the first time…", adding only the reason line. Shorter change, but
  wrong for a server whose public certificate stopped validating (for example, expired).

**D-9 — Delivery**
- (A) One STEP with the pin move and the certificate work together.
- (B) **Recommended:** two STEPs: 9.9 pin move with L1, L5 (D-4, D-5), L11 and D-7 (small; ships the crash fix
  first); 9.10 certificate verification.

---

## Part 2 — Wave 2 (API changes, coordinated pin move) — stub

- **L3** `Credentials` with redacted, zeroized secrets (the struct literal in `net/bridge.rs` breaks).
- **L6** bound on the handshake state. **L7** `#[non_exhaustive]` error enums (exhaustive matches to update).
- **L15** `Channels` in `Encoder::new`.

## Later — stub

- **A1** a common server-state model in librumble that would replace much of `state/roster.rs`; rumble and the bot
  differ today on removing an occupied channel (rumble cascades, the bot reparents to the root). Separate plan.
