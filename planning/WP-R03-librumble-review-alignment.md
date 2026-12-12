# WP-R03 — rumble: alignment to the 2026-12-11 librumble review

**Status:**
- **Part 1 (wave 1: pin move, the additive fixes, certificate verification through WP-L06): Accepted** (owner,
  2026-12-12), rev. 2 with the owner's changes to D-3 and D-4 (§1.11, "Owner decisions"). Rev. 1 (`6e03ee0`) was
  reviewed adversarially (`planning/reviews/WP-R03-part1.review.md`, `44789fa`); every finding is answered in §1.12.
  Delivered in two steps (D-9): **STEP 9.9 implemented** (2026-12-12, `STEP_9.9_librumble_wave1.md`: pin, L1 test,
  L11, D-7, D-5, D-4); **STEP 9.10 implemented** (2026-12-12, `STEP_9.10_certificate_verification.md`: §1.7,
  tasks 6-13). **Part 1 done.**
- **Part 2 (wave 2, API changes): implemented** as STEP 9.12 (2026-12-12, `STEP_9.12_librumble_wave2.md`): pin
  moved to librumble WP-L07 (`2f2587a`, PR Mello-Bot/librumble#15), on the owner's request relayed by the librumble
  review session. Written as a record of what was adopted, not as a plan reviewed beforehand (§2.6).
- **A1 (common server-state model): stub**, separate plan.

**Target repository:** `rumble`. Base: `origin/main` `8a25a6e`, pinning librumble `c156822` (WP-L05, default
features: `rustls`, `legacy-udp`).
**Origin:** librumble review `porting/reviews/2026-12-11-rust-review.md` (librumble PR #10); librumble PR #9 (OCB2 tag,
`2d8949f`); librumble WP-L06 (PR #11, merge `27e057e`): `porting/WP-L06.md`, plan
`porting/plans/WP-L06-review-fixes-wave-1.md` rev. 3 and its review, `porting/decisions/ADR-0058-review-fixes-wave-1.md`,
register `porting/FOLLOW-UPS.md`.

Citations `net/…`, `ui/…`, `audio/…`, `state/…`, `main.rs` are `crates/rumble/src/` at `8a25a6e`; `librumble:` is
librumble `origin/main` at `27e057e`; `upstream:` is `mumble-voip/mumble` at `ca092bf`; `rustls:` is
`rustls-0.23.48/src/`.

---

## Part 1 — Wave 1: move the pin, adopt the fixes and WP-L06

### 1.1 Target revision and lock impact

**Target:** librumble `main` at the WP-L06 merge, **`27e057e010adca3a7d57b58dcf231ca53e066175`** (`Merge pull request
#11: WP-L06, review fixes wave 1 (additive)`). It contains, since rumble's pin `c156822`: WP-L05's documentation tail
(`ac75709`), the BeautifulRust skills (PR #8), the review (PR #10), the OCB2 tag fix (PR #9, `2d8949f`) and WP-L06
(T1-T12 and the review corrections).

`crates/rumble/Cargo.toml:15`: `rev = "27e057e010adca3a7d57b58dcf231ca53e066175"`, then `cargo update -p
mumble-client`. Simulated in a scratch worktree (cargo 1.100.1, removed afterwards; the review repeated it with the
same result):

| Change in `Cargo.lock` | Lines |
| --- | --- |
| `mumble-client`, `mumble-crypto`, `mumble-proto`: `source` to the new rev | 3 |
| `mumble-client` gains the edge `aws-lc-rs` (ADR-0058 D-3; the package is already compiled as rustls's provider) | +1 |
| `mumble-proto` gains the edge `zeroize` (ADR-0058 D-10; already in the lock) | +1 |
| `prost-build` re-selects `heck 0.5.0`/`itertools 0.13.0`, `prost-derive` `itertools 0.13.0`; `tempfile` re-selects `getrandom 0.4.3` (for every `tempfile` user in the graph, not only the git packages' build) | 5 |

979 packages before and after: **no package added or removed**, all re-selected versions were already in the lock.
The certificate part (§1.7) changes rumble's own manifest: `rustls-native-certs` added (D-1 (A); already in the lock,
§1.7.6), `sha2` and `subtle` removed as direct dependencies (both stay in the lock transitively). Under the
recommended options, part 1 adds no package to the lock.

**Compatibility of the API:** WP-L06 changes no existing public signature (ADR-0058, "Consequences"). The only
signature change since `c156822` is `CryptOcb2::decrypt` (PR #9, `fix(mumble-crypto)!`), which rumble does not call.
`ConnectStage::Budget` is a new variant of a `#[non_exhaustive]` enum and `describe_connect_error` has a wildcard
(`net/bridge.rs:698-713`). `CryptSetupUpdate` gains `Drop` (T4): a match that moves fields out of it would stop
compiling; rumble only matches unit-like variants by reference (`net/bridge.rs:1218-1226`). WP-L06 T11 ran `cargo
check -p rumble --all-targets` and `cargo test -p rumble net::` (97 passed) against rumble at `c156822`, `ac75709` and
the WP head; the review session reports the same against the final state. STEP 9.9 re-runs both at `27e057e`.

**Behaviour changed by the pin alone** (no rumble code involved):
- a tunnelled voice payload above `MAX_UDP_PACKET_SIZE` (1024 bytes) is refused before any parsing (T2,
  `librumble:…/voice.rs:1300`): rumble reports it as `IncomingOutcome::MalformedTunnelPacket` (`net/voice.rs:1060`);
- more than eight nested `0xF8` varint markers are an error instead of recursion (L1, T1);
- `late`/`lost` follow upstream's update rule (L11, T8);
- the 257th concurrent sender evicts the least recently heard sender's Opus decoder (L5, T3, §1.4);
- OCB2 always authenticates the tag (PR #9); rumble's path always passed 3 tag bytes (review finding 2, "not
  affected").

### 1.2 Prerequisites and order

1. Read `librumble/porting/WP-L06.md` before moving the pin (rumble `CLAUDE.md`). Done for this plan.
2. The local-checkout `[patch]` of `CLAUDE.md` is not needed: everything consumed is on librumble `main`.
3. Order (D-9 (B), recommended): **STEP 9.9** (§1.3-§1.6) and **STEP 9.10** (§1.7). STEP 9.9's tasks are ordered so
   that the crash fix, which is the pin alone, lands first and cannot be held back by a discussion of the new code:
   (1) the pin, the lock check and the L1 test, in their own commit (their own PR if needed); (2) L11 and D-7;
   (3) D-5. STEP 9.9 does not depend on 9.10 (`sha2` and `subtle` stay until 9.10). Each STEP gets its log and its
   `PLAN.md` entry.
4. Part 2 starts only after librumble's breaking release; it does not block part 1.

### 1.3 L1 — legacy varint stack overflow (taken with the pin)

**The path:** `Message::UdpTunnel` (`net/bridge.rs:1233`) → `handle_voice_incoming` (`:1561`) →
`VoicePath::handle_incoming` (`net/voice.rs:1042-1067`) → `VoiceSession::decode_tunnel_packet_into` (`:1045`) → on a
pre-1.5 session (or a server that claims to be one) the legacy decoder → `VarintReader::read_u64`. At `c156822` the
reader recursed once per `0xF8` marker; the review measured that about 100 000 markers overflow a 2 MiB stack
(`librumble:porting/reviews/2026-12-11-rust-review.md:49-53`), while 1 000 return an error.

**What fixes it for rumble:** at `27e057e` two changes. T2 refuses a tunnelled payload above 1024 bytes before any
parsing, so on rumble's tunnel path the crash is already impossible; T1 decodes the markers in a loop (upstream's rule,
up to 8, a ninth is `UnexpectedEof`) and is the guard of the library itself (`librumble:…/udp/legacy.rs:615-624`).
rumble's UDP path was never exposed: its receive buffer is 2048 bytes (`net/bridge.rs:946`).

**rumble changes:** none in code. **Test** (new, `net/voice.rs` tests), guarding rumble's routing plus T2: a
`VoicePath` whose session is built from a server `Version` 1.4.x (so `WireFormat::Legacy`; the helper at
`net/voice.rs:2046` uses 1.5.735 and is protobuf, so the test builds its own) receives, through
`handle_incoming(.., Transport::Tunnel, now)`, the payload `0x80` (a legacy header of type 4, Opus, so the parser
reaches the varints) followed by 100 000 bytes `0xF8`. Expected: `MalformedTunnelPacket` and no speaker in the jitter
buffer. The test runs its body on a thread spawned with `std::thread::Builder::stack_size(2 * 1024 * 1024)`, so the
fail-before is deterministic: at `c156822` it aborts the test process, at `27e057e` T2 refuses it.

### 1.4 L5 — bounded Opus decoders; rumble's voice from unknown sessions

**What librumble does now** (`librumble:crates/mumble-client/src/voice.rs:616-662, 697-749, 1230-1256`):
`VoiceSession` keeps at most `max_decoders()` per-sender decoders, `DEFAULT_MAX_DECODERS` = 256. A packet from a new
sender when the table is full drops the decoder of the sender heard least recently (eviction by packet stamp, before
the new decoder is built); that sender's next packet builds a fresh decoder. Memory: about 18 KB per mono decoder
(libopus, estimate; F-R1-5b), so at most about 5-7 MB. Room for `2 × cap + 2` entries is reserved when the cap is set,
so a new sender at the cap allocates nothing in Rust. A server that changes the sender id on every packet costs CPU
(one libopus state per packet), not memory.

**Beyond the cap, for the user:** nothing visible in a normal server. More than 256 people speaking within the same
moment does not happen in practice; if it did, an evicted speaker loses only the packet-loss concealment continuity
of their decoder (at worst a short click on their next frame). No error, no log line.

**The value (D-4, owner: (C) 64):** rumble calls `set_max_decoders(64)` on every new `VoiceSession`. Alternating
speakers never rebuild a decoder: one is dropped only when a new sender arrives while 64 are held, so churn needs more
than 64 distinct speakers taking turns, and a rebuilt decoder costs what upstream pays on every talk spurt (upstream
destroys a speaker's `AudioOutputSpeech`, and its Opus decoder, when the speaker's buffer runs dry:
`upstream:src/mumble/AudioOutput.cpp:451-452, 869-871`, `AudioOutputSpeech.cpp:84, 158`).
`forget_sender` on `UserRemove` (`net/bridge.rs:1189`, `net/voice.rs:757-762`) stays: session ids are reused, and the
cap does not replace that rule.

**rumble's own per-sender state (D-5, recommended (C)).** The jitter buffer creates one `SpeakerStream` per
`sender_session` (`audio/jitter.rs:287-296`) and pushes a `(session, true)` talking change for each new one; a stream
ends only after the 400 ms spurt timeout (`audio/mod.rs:51`, `audio/jitter.rs:315`). Each change becomes a
`NetEvent::TalkingChanged` (`net/bridge.rs:1168-1170`) on an **unbounded** channel (`:352`) to the UI thread, which
applies it to sessions it may not know (`state/roster.rs:303-307`). So a server that invents senders grows both the
stream map and the event queue. Upstream plays no voice from a session it has no user for
(`upstream:src/mumble/ServerHandler.cpp:315-322`: `ClientUser::get(senderSession)`, nothing queued when null).

Design of (C):
- `VoicePath` keeps `known_sessions: HashSet<u32>`: filled after `VoicePath::start` from `outcome.user_states`
  (`net/bridge.rs:998` replays them), extended on `Message::UserState` (`:1180`), shrunk in `forget_sender` (the
  `UserRemove` arm). The set is bounded by the roster, which the server controls anyway (wave 2, L6).
- `handle_incoming` decodes as now (librumble's decoder table is capped) but pushes to the jitter buffer only for a
  known `sender_session`; for an unknown one it recycles the PCM buffer and returns a new
  `IncomingOutcome::UnknownSender { sender_session }` (logged at `debug` in `handle_voice_incoming`). No stream, no
  talking change.
- As defence in depth, the jitter buffer caps its streams at `session.max_decoders()` (read from the session, not the
  constant, so the two stay equal under D-4 (B)), evicting the stream heard least recently; the eviction pushes
  `(session, false)` so a talking ring cannot stick. The map reserves `2 × cap + 2` entries, as librumble's table.

Tests: voice from a session never announced creates no stream and no talking change; a session announced by
`UserState` plays; after `UserRemove` it no longer plays; N+1 known senders leave N streams and the evicted one's
change is `false`; the allocation test covers a fixed set of senders at the cap. Churn (a new sender replacing an
evicted one) is **not** claimed allocation-free: a new `SpeakerStream` allocates its queue (`audio/jitter.rs:118-131`).

### 1.5 L9 — connection budget hook

**What librumble offers:** `connect::connect_host_with(host, port, config, timeouts, acquire)`
(`librumble:crates/mumble-client/src/connect/dial.rs:94-155`): `acquire(address)` is awaited before each resolved
address and yields the `on_tcp_connected` hook of that attempt; the wait ends at `timeouts.deadline` with
`ConnectError::TimedOut { stage: ConnectStage::Budget, overall: true }`. `connect_host` is `connect_host_with` with a
no-op. Purpose: Murmur bans an address that opens more than 10 connections within 120 s (its defaults).

**How rumble connects:** one `connect_host` per user action (Connect, or Accept in the certificate prompt;
`net/bridge.rs:778`), at most one TCP connection per resolved address (typically one or two: IPv6 and IPv4). rumble
has no automatic reconnect. Upstream has no budget, and it does reconnect automatically on a timer after a disconnect.
A first use of a server that prompts costs two connections (the refused one and the retry after Accept), the same as
today.

**Recommendation (D-6 (A)):** keep `connect_host`; no budget in this part. Against a dual-stack server, a user reaches
Murmur's limit only with more than five attempts within two minutes (fewer if each one prompts), and the ban is what
Murmur intends for that. When rumble gains an automatic reconnect (`MISSING_FEATURES.md`), that work package budgets
its attempts with `connect_host_with`. A `Budget` timeout already renders through `ConnectStage`'s `Display` ("waiting
for the connection budget").

### 1.6 L11 — late/lost counters and `PingStats`; key wiping

**L11:** `VoicePath::ping_stats` (`net/voice.rs:1084-1090`) becomes `PingStats::from(self.session.crypt_state())`
(`librumble:crates/mumble-client/src/ping.rs:200-205`, T8), the conversion both consumers share; the result is field
for field what rumble builds today, so the change is one of ownership, not of values. The values change in librumble:
`late`/`lost` no longer wrap to `u32::MAX` (a negative delta is subtracted only when the counter is strictly greater).
They feed only the TCP `Ping` (`net/bridge.rs:1307`), so the visible effect is in other users' "User information"
dialogs (upstream's statistics), which could show 4 294 967 295 lost packets for a rumble user. rumble has no
statistics view of its own. **No rumble test** (a test comparing `ping_stats` with `PingStats::from` would compare the
function with itself; the counter rule is tested in librumble, T8).

**Key wiping (F-R1-4, ADR-0058 D-9 and R-1; D-7, recommended (A)).** `CryptSetup` (prost) implements `Zeroize`
and `CryptSetupUpdate` zeroizes on drop; the consumers wipe the prost copies they own. rumble owns two (`VoicePath::
start` only borrows, `net/voice.rs:593`; rumble never clones `HandshakeOutcome`):
- `HandshakeOutcome::crypt_setup` in `drive_connection` (`net/bridge.rs:882-884`): `outcome` becomes `mut` and the
  copy is taken into a guard before the voice path starts, `let crypt_setup = Zeroizing::new(outcome.crypt_setup.take())`
  (`Option<CryptSetup>` implements `Zeroize`), and `VoicePath::start` reads it from there. The guard wipes on every
  exit: the `Err` arm (`:917-924`), `voice_setup == None`, and a later edit.
- the `Message::CryptSetup(crypt_setup)` arm (`:1216-1229`): `let crypt_setup = Zeroizing::new(crypt_setup);` as the
  arm's first line, which also covers `voice_path == None` and the `break` when the reply fails to send (`:1221-1223`).

`zeroize 1.9` is already a direct dependency of rumble. The reply of `build_decrypt_iv_reply` carries only this
client's encrypt nonce, which travels inside TLS and is not secret for OCB2: left alone. **Residuals outside rumble's
reach**, recorded as librumble follow-ups: a second `CryptSetup` during the handshake overwrites the first without
wiping (`librumble:…/handshake.rs:329`); the frame reader's and rustls's buffers (ADR-0058 R-1). No test (freed memory
is not observable), reviewed by reading as librumble T4.

### 1.7 L10 / WP-L06 — certificate verification

#### 1.7.1 Today (STEP 8.3): rumble asks on every first use and on every change

`run_connection_with_deadline` (`net/bridge.rs:739-866`) connects with librumble's accept-any verifier
(`tls::client_config()` or `client_cert_tls::config_for`, `:762-776`), and after TLS (`:788-816`) reads the leaf
(`tls::peer_certificates`), hashes it with `sha2` (`net/trust_store.rs:35`), opens `TrustStore`, compares in constant
time with the digest stored for the literal `"host:port"` (`:128-131`) and, on an unknown or different digest, sends
`NetEvent::CertificateUntrusted { presented_cert_der, presented_digest, previous_digest, retry }` (`:300-308`) and
returns before the Mumble handshake (no password sent). `main.rs:823-830` opens `ui::cert_trust`; Accept sends
`NetCommand::AcceptCertificateAndConnect { digest, .. }` (`:125`, `:392-396`), which stores the digest
(`TrustStore::accept`, `:139-149`) and reconnects (`command_loop`, `:601-616`).

So today: **every server asks once** (public certificate or not), and **any change of the leaf certificate of a
known server asks again** ("Certificate changed"), whatever authority signed the new one. No root store is consulted.
This is pure trust on first use, and it protects a known server against anyone who later presents another
certificate for its name.

#### 1.7.2 Upstream's rule

`upstream:src/mumble/ServerHandler.cpp:449-466, 485, 560-607` and `MainWindow.cpp:3708-3761`: the `QSslSocket`
validates the chain against the system's CA certificates (`upstream:src/SSL.cpp:146-151`) for
`setPeerVerifyName(host)` (`:455`). **Only if validation fails** (`setSslErrors`, connected to `sslErrors` only, `:485`)
is the SHA-1 of the leaf compared with `Database::getDigest(host, port)`; a match proceeds, otherwise the connection
fails and the dialog lists the SSL errors, "different from the stored one" when a digest is stored, "failed
verification" otherwise; Yes stores the digest and reconnects. A chain that validates never consults the stored
digest and never asks, and the stored digest is left as it was. A name mismatch is one of the SSL errors. On
Windows a failed chain is re-validated with the OS verifier (`:568-596`), which removes only "unknown issuer" errors.

**Deviations rumble keeps on purpose:** SHA-256 instead of SHA-1 (as today); and rumble does not add the user's own
client certificate to the CA list (`upstream:…/ServerHandler.cpp:458-465`), so a server certificate signed by the
user's own key is not "valid" for rumble. And, with D-2 (E) recommended, rumble keeps strict pinning for certificates
that do not validate, which upstream does not have (§1.7.7).

#### 1.7.3 Design

**Rule (with D-2 (E)):**
- **A server with a stored pin** is accepted only when its leaf matches the pin (`tls::pin_server_certificate`). Any
  other certificate, publicly valid or not, stops the handshake and opens "Certificate changed", as today.
- **A server without a stored pin** is accepted when its chain validates against the root store for the host name the
  user typed (`tls::pin_or_pkix_server_certificate` with no pins). Otherwise the handshake stops and "Untrusted
  certificate" opens; Accept stores the pin.
- **A pin whose certificate turns out to validate is removed** (classification, below): such a server no longer needs
  a pin, and from then on it is treated as a server without one, so its renewals never ask.

Every pin written after the update comes from Accept, and Accept is only reached by a certificate that failed
validation; so every stored pin names an unverifiable certificate, which is what makes "pins only" for pinned servers
cost nothing to public servers. Pins written before the update (legacy) may name public certificates; they are pins
like the others (strict) until the classification removes them, so there is no window in which a legacy pinned server
accepts another certificate silently.

**Verification inside the TLS verifier.** The pins are read before the TCP connect and installed in the config, so
the decision is taken during the TLS handshake (`PinnedServerCert::verify_server_cert`, `librumble:…/tls.rs:541-565`).
The handshake signature is still verified under the presented key (`a_pin_does_not_replace_the_proof_of_the_key`). On
refusal the handshake ends with a TLS alert before any Mumble message and before the client certificate is
presented, and `connect_host` does not try further addresses after a TLS error (`librumble:…/connect/dial.rs:63-64`).

**Inputs made explicit (R3-03).** `run_connection_with_deadline` takes a `TrustInputs { store: TrustStoreLocation,
roots: Option<Arc<RootCertStore>> }`: `run_connection` passes the real per-user path and the process roots (§1.7.6);
tests pass `TrustStore::at(temp)` and a test CA. The existing tests that reach the connect
(`run_connection_times_out_when_the_server_never_answers_the_tls_handshake`,
`run_connection_reports_a_refused_tcp_connect`, `net/bridge.rs:1744-1790`) get a temporary store, so no test ever
reads or moves the developer's real `trusted_certs.toml`.

**The steps of `run_connection_with_deadline`, new:**
1. Open the trust store (fail closed as today, review M4, but now **before** the TCP connect, so a damaged store no
   longer costs a server connection) and read `pins_for(host, port)`. Keep these pins: they are `previous_pin` on a
   refusal (never `mismatch.expected()`, which may hold the sentinel of step 2).
2. Build the config in `net/client_cert_tls.rs`: `config_for` returns a `ClientConfig` instead of
   `Arc<ClientConfig>` (`:23`); a new `fn server_trust_config(identity: Option<&ClientCertificate>, pins:
   Vec<CertificatePin>, roots: Option<Arc<RootCertStore>>) -> Result<ClientConfig, TlsConfigError>` installs
   exactly one verifier, never accept-any:
   - pins stored: `pin_server_certificate(config, pins)`;
   - no pins, roots present: `pin_or_pkix_server_certificate(config, vec![], roots)`;
   - no pins, no roots (§1.7.6): `pin_server_certificate(config, vec![sentinel])` with `sentinel =
     CertificatePin::from_digest(PinAlgorithm::Sha256, &[0; 32])`, a digest no certificate has. Every server is then
     refused inside the handshake with a `CertificatePinMismatch` carrying the presented leaf: one code path, refusal
     before the client certificate, no post-handshake check. Follow-up for librumble (register row to add there): a
     verifier that refuses everything and reports the presented certificate, so rumble needs no sentinel.
     *Note 2026-12-12 (STEP 9.13):* done; librumble F-R1-10g added `tls::refuse_server_certificate` (`498caa9`), which
     this branch now calls; `no_roots_sentinel` is removed. The refusal has an empty `expected()` and no PKIX error,
     so the reason ("no trusted certificate authorities") and `previous_pin` (`None`) are unchanged.
   - a builder error with roots present (`VerifierBuilderError`) is a connection failure with the text "Certificate
     verification could not be set up: …", never a fallback to accept-any.
3. `connect_host` (`net/bridge.rs:778`). On `Err(e)`: `if let Some(mismatch) = e.pin_mismatch()` → send
   `CertificateUntrusted` built from the refusal and the pins of step 1, and return; otherwise `failed(e)` as today.
4. On `Ok` with a stored pin: **classification**. Build a `rustls::client::WebPkiServerVerifier` from the same roots
   (public rustls API, no librumble change) and run it on `tls::peer_certificates(&stream)` (leaf and intermediates)
   for the server name. If the chain validates, remove the pin (`TrustStore::remove`) and log at `info` "the
   certificate of host:port now validates; its pin was removed". If it does not, nothing changes. A failure to save
   the removal is logged at `warn` and ignored (the pin stays; strict is the safe side). No roots: skipped. Cost: one
   chain validation per connection to a pinned server.
5. The Mumble handshake as today, without the digest check of `:788-816`.

**`CertificatePinMismatch` feeds the existing dialog.** `NetEvent::CertificateUntrusted` becomes:
`presented_cert_der: Vec<u8>` (`mismatch.presented_certificate()`), `presented_pin: CertificatePin`
(`mismatch.presented_pin(PinAlgorithm::Sha256)`), `previous_pin: Option<CertificatePin>` (from step 1),
`reason: UntrustedReason` (below), `presented_is_valid: bool` (below), `retry: ConnectParams`.
`NetCommand::AcceptCertificateAndConnect` and `NetworkBridge::accept_certificate_and_connect` carry
`decision: TrustDecision` with `StorePin(CertificatePin)` or `RemovePin` instead of `digest: [u8; 32]`.
`CertificatePin` is `Clone + PartialEq + Eq + Hash + Debug` (prints the text form; not secret), so `NetEvent`'s
derives hold.

**Why the certificate was refused (`UntrustedReason`, R3-05).** Mapped in `net/bridge.rs` from
`mismatch.pkix_error()` (`rustls::Error::InvalidCertificate(CertificateError)`), with the variants rustls 0.23.48
actually produces (`rustls:webpki/mod.rs:59-140`):

| Source | Sentence ("Why it could not be verified: …") |
| --- | --- |
| `UnknownIssuer` | "it is not signed by an authority this computer trusts (for example, it is self-signed)" |
| `Expired`, `ExpiredContext { .. }` | "it has expired" |
| `NotValidYet`, `NotValidYetContext { .. }` | "it is not valid yet (check this computer's clock)" |
| `NotValidForName`, `NotValidForNameContext { expected, .. }` | "it was issued for another name than `<expected>`" |
| `InvalidPurpose`, `InvalidPurposeContext { .. }` | "it is not meant for servers" |
| `Revoked` | "it has been revoked" |
| any other, including `Other(webpki::Error)` (for example `CaUsedAsEndEntity`) | "it could not be verified"; the technical `Display` goes in the details accordion |
| no `pkix_error`, pinned server (`pin_server_certificate`) | none: the headline "Certificate changed" says it |
| no roots (sentinel) | "this computer has no trusted certificate authorities configured" |

**`presented_is_valid` ("Certificate changed" toward a public certificate).** On a refusal of a pinned server, rumble
runs the same `WebPkiServerVerifier` on `mismatch.presented_certificate()` alone (the refusal carries only the leaf, so
this is true only for a leaf issued directly under a root; otherwise `false`). When `true`, the dialog adds: "The new
certificate is issued for `<host>` by an authority this computer trusts. This is normal if the server's operator moved
to a public certificate; it is also what someone who took over the server's name would present. Accept only if you
expected the change." and Accept sends `RemovePin` (the server no longer needs a pin) instead of `StorePin`. When
`false` and the new certificate is in fact public (intermediates missing from the leaf-only check), Accept stores its
pin, and step 4 removes it at the next connection: the outcome is the same one connection later.

**Amended by STEP 9.10's review (2026-12-12, `STEP_9.10_certificate_verification.md` §10).** The refused leaf is
**unproven**: rustls verifies the certificate before the handshake signature, so the refusal comes before the server
has shown that it holds the key, and anyone on the path can present a copy of a public certificate for the name. So
the dialog says the new certificate *appears* to be publicly valid and is checked when connecting, and Accept writes
nothing: the decision (`StorePin { pin, previous }` or `RemovePin { previous }`) is applied in memory to the next
attempt (`RemovePin`: the old pin or a validating chain), and the store changes only after that attempt's TLS
handshake has completed, by compare-and-set against the pin the prompt showed. A failed attempt leaves the old pin.

**The dialog (`ui/cert_trust.rs`).** Same window, same Accept/Reject posture (Escape and close are Reject), same
details accordion. Changes:
- the fingerprint rows format `pin.digest()` with `format_digest` (uppercase, colon-separated, moved from
  `trust_store.rs:42` into `ui/cert_trust.rs`), labelled by `pin.algorithm()` ("SHA-256"); unchanged for the user;
- the reason line of the table above, and the `presented_is_valid` paragraph;
- the first-use text (D-8): headline "Untrusted certificate", body "The server at {host}:{port} presented a
  certificate that could not be verified. Review it below before trusting it."; the "Certificate changed" variant
  keeps its text.

`main.rs:823-830` and `ui/connection_status.rs:75, 228-233` follow the field changes only.

#### 1.7.4 `trust_store` keeps the storage

`TrustStore` stays rumble's: same file (`trusted_certs.toml` in the per-user config directory), same literal
`"host:port"` key, same atomic owner-only write, same fail-closed errors. Its API moves to `CertificatePin`:
`pins_for(host, port) -> Vec<CertificatePin>` (zero or one; a `Vec` because the verifier takes several),
`accept(host, port, CertificatePin)` and the new `remove(host, port)`. Removed: `DIGEST_LEN`, `digest_of`, `check` and
the constant-time comparison (the comparison moves into librumble's verifier; a pin is the digest of public data, so
constant time buys nothing, as `CertificatePin::matches` documents). `sha2` and `subtle` leave
`crates/rumble/Cargo.toml:148-157` (used only by `trust_store.rs`). `TrustStoreLocation` (real path or test path)
replaces the `#[cfg(test)]`-only `TrustStore::at` as the way the bridge opens the store. The module doc is rewritten for
the rule of §1.7.3.

#### 1.7.5 Stored format: unchanged

**What is stored:** values are the SHA-256 of the leaf DER as **64 lower-case hex digits, no prefix, no colons**
(`trust_store.rs:188-190`); the uppercase colon-separated form is only the dialog's display. `CertificatePin::of(leaf,
Sha256)` hashes the same bytes, so **every stored value keeps matching; no value is recomputed.**

**Writing (D-3, recommended (A)):** rumble keeps writing 64 lower-case hex digits. While rumble writes only SHA-256,
a prefix adds nothing, and an older rumble would refuse a prefixed value and move the **whole** file aside, losing
every pin for good (nothing restores the backup) and asking again for every server. D-2 (E) needs no extra field per
entry (§1.7.3: every stored pin is strict), so the file format does not change at all: a downgrade keeps every pin,
and an older rumble simply prompts once for a public server whose pin the new version removed.

**Reading (owner, 2026-12-12):** **exactly 64 ASCII hex digits, either case** →
`CertificatePin::from_digest(PinAlgorithm::Sha256, bytes)`. Anything else marks the file damaged and moves it aside, as
today (fail closed, review M4). librumble's `sha256:` text form (`Display`/`FromStr` of `CertificatePin`) is not
used: rumble keeps its own format. The text form stays in librumble (librumble-bot uses it); the owner's concern was
the storage medium (SQL, file or other), which stays each client's choice.

#### 1.7.6 Root store

**What librumble offers:** nothing; the roots are the application's (`Arc<RootCertStore>`, ADR-0058 D-1 and
"Dependencies").

**What rumble's graph contains:** `rustls-native-certs 0.8.5` is in rumble's `Cargo.lock` only through
`gpui-kit-assets`' wasm-only `reqwest`, so it is compiled for no desktop target today. Its platform dependencies are
in the lock: `security-framework 3.7.0` (compiled on macOS through `keyring`), `schannel 0.1.30` (Windows) and
`openssl-probe 0.2.2` (Linux), the latter two not compiled today. `webpki-roots` and `rustls-platform-verifier` are not
in the lock.

**Recommended (D-1 (A)):** the operating system's store through `rustls-native-certs` (upstream uses the system's CA
certificates):
- Loaded once per process on the network runtime with `spawn_blocking` into a `OnceLock<Option<Arc<RootCertStore>>>`.
  A CA installed while rumble runs is seen after a restart; a failed or partial load is kept until restart too.
- `load_native_certs` reads `SSL_CERT_FILE`/`SSL_CERT_DIR` **instead of** the OS store, on every OS, when either is
  set (`rustls-native-certs-0.8.5/src/lib.rs:118-127`; Git for Windows and conda shells set them). One `info` line
  says which source was used and the counts: certificates loaded, load errors, certificates refused by
  `add_parsable_certificates`.
- An empty store is `None` (a Linux system without a CA bundle): pins only, every unpinned server prompts with the
  "no trusted certificate authorities" reason (§1.7.3 step 2).
- A partial store is used as it is. It fails safe: a public server whose root is missing reaches the prompt, and if the
  user accepts, its pin is removed by step 4 at the first connection with complete roots.

**Build cost:** no package is added to the lock. On Windows, `schannel` enables three features of `windows-sys 0.61.2`
(`Win32_Security_Cryptography`, `Win32_Security_Authentication_Identity`, `Win32_System_SystemInformation`) that
rumble's Windows graph does not enable today, so feature unification rebuilds `windows-sys` and its dependants once.
On macOS, `rustls-native-certs` asks for `security-framework`'s default features; if `keyring`'s store asks for fewer,
the same one-time rebuild happens there. Disk growth is negligible.

#### 1.7.7 When rumble asks about a certificate, compared with today

| Situation | Today | After (D-2 (E), recommended) | With D-2 (A) instead (upstream) |
| --- | --- | --- | --- |
| First connection, certificate valid for the name (public CA) | asks | **does not ask** | does not ask |
| First connection, self-signed, expired, wrong name, unknown CA | asks | asks, with the reason | asks, with the reason |
| Known server (pinned), same certificate | does not ask | does not ask | does not ask |
| Known self-signed server presents another self-signed or invalid certificate | asks "changed" | asks "changed" | asks "changed" |
| Known self-signed server presents a **publicly valid** certificate for its name (operator moved to a public CA, **or** someone who took over the name's DNS got one from a public CA, or a TLS-inspection CA in the OS store) | asks "changed" | **asks "changed"**, saying the new one is publicly valid; Accept removes the pin | **does not ask** (the password goes to whoever presented it) |
| Server pinned before the update whose pinned certificate is publicly valid | does not ask (until it changes) | does not ask; the pin is removed silently at the first connection | does not ask |
| Public server (no pin) renews its certificate | asks "changed" (it was pinned) | **does not ask** | does not ask |
| Public server (no pin) later presents a self-signed certificate | asks "changed" | asks "Untrusted certificate" (nothing was stored to compare) | asks "Untrusted certificate" |
| Public server with a pin from before the update renews before its first connection after the update | asks "changed" | asks "changed" once (new one publicly valid: Accept removes the pin) | does not ask |

The protection rumble gives today against "someone else presents a certificate for a server I already trust" is kept
for every server whose trusted certificate is self-signed (most Murmur installations: Murmur generates one,
`upstream:src/SelfSignedCertificate.cpp:127-130`). For a server with a public certificate, trust rests on the public
CAs, as in upstream and in browsers.

#### 1.7.8 Tests (certificates)

Certificates generated at test time with `rcgen` (a normal dependency with `aws_lc_rs`, `crates/rumble/Cargo.toml:47`;
`CertificateParams::signed_by` and `Issuer` in 0.14): a test CA; a leaf signed by it with the IP SAN `127.0.0.1`; an
expired leaf signed by it (`not_after` in the past); a self-signed `CA:FALSE`, `serverAuth` leaf (as Murmur's); a
self-signed `CA:TRUE` leaf (as `openssl req -x509`). No fixture files.

**Through the real path** (`run_connection_with_deadline` with `TrustInputs` of a temporary store and the test CA,
against a `tokio::net::TcpListener` on `127.0.0.1` with a `tokio_rustls::TlsAcceptor`; `tokio-rustls` is a
dev-dependency):
1. Self-signed leaf, no pin: `CertificateUntrusted` with reason `UnknownIssuer`; after the TLS alert the server reads
   EOF, with no `Version` and no client certificate.
2. `AcceptCertificateAndConnect` with `StorePin`: the pin is stored and the next attempt reaches `Version`/`Authenticate`.
3. A damaged store file: the store message, and the listener sees **no** `accept()`.
4. CA-signed leaf, no pin: connects with no prompt.
5. A pinned self-signed host presenting a CA-signed leaf: `CertificateUntrusted` with `previous_pin` set (strict, D-2
   (E)) and `presented_is_valid == true`; Accept with `RemovePin` removes the pin and the next attempt connects.
6. A legacy pin of a CA-signed leaf: connects, and afterwards the store has no entry for the host (classification).
7. A pinned self-signed host presenting the same leaf: connects; the pin stays.
8. No roots, no pin: `CertificateUntrusted` with the "no trusted certificate authorities" reason (sentinel path).
9. Expired CA-signed leaf: reason "it has expired"; `CA:TRUE` self-signed leaf: a sentence of the table, not a
   `Debug` string.
10. A CA-signed leaf reached under a name it does not carry (`localhost` against an IP-only SAN): reason from
    `NotValidForNameContext`.

**Units:** the `CertificateError` → `UntrustedReason` mapping for every row; `server_trust_config` picks the verifier
of each case and never accept-any, and a builder error is an error; a config with a client certificate still
presents it with the pinned verifier installed (extends `presents_the_identity_as_a_client_certificate`,
`net/client_cert_tls.rs:116`). `trust_store`: a legacy file is read and every pin matches the certificate it was made
from (fixed DER and its known SHA-256); upper-case 64-hex is read; `+f…` and 63 digits are `Corrupt` with a backup;
`sha256:…` is read; `md5:…` is `Corrupt`; `accept` writes 64 lower-case digits; `remove` persists. The existing tests
are adapted to `CertificatePin`. `ui/cert_trust.rs` has no view tests; the texts are checked by hand in the running
client against a self-signed Murmur (first use, Accept, reconnect without prompt, changed certificate).

### 1.8 What changes for users

- **When rumble asks about a certificate** (details in §1.7.7): a server whose certificate is valid for its name
  (public CA) no longer asks, neither the first time nor when the certificate is renewed. A server with a self-signed
  certificate asks exactly as today: once at first use and again whenever its certificate changes, including when the
  new one is publicly valid (then the prompt says so, and accepting stops pinning that server).
- **Servers pinned before the update**: nothing is asked again. A pinned server whose certificate turns out to be
  publicly valid loses its pin silently at the next connection and stops asking on renewals.
- **The prompt says why** the certificate could not be verified (unknown authority, expired, not valid yet, issued for
  another name, not meant for servers, no trusted authorities configured). The first-use prompt no longer says "for the
  first time".
- **A damaged trust file is reported before connecting**, not after the TCP connect (same message).
- **Downgrading** to an older rumble keeps every pin (the file format is unchanged); a server whose pin was removed asks
  once in the older version.
- Fixed with the pin, without UI: a server can no longer crash rumble with a crafted legacy tunnel packet (L1, T2);
  other users no longer see 4 294 967 295 lost or late packets in a rumble user's statistics (L11); memory stays bounded
  against a server that invents senders (L5), and voice from a session the server never announced is not played
  (D-5 (C), as upstream).

### 1.9 Tasks

STEP 9.9 (pin and wave-1 adoption), in this order:
1. Pin to `27e057e`, `cargo update -p mumble-client`, check the lock diff against §1.1; the L1 test of §1.3. Own commit
   (own PR if D-5 is still under discussion).
2. `ping_stats` through `From` (§1.6). 3. The two `Zeroizing` guards (D-7).
4. D-5: known sessions in `VoicePath`, `UnknownSender`, the stream cap, tests.
5. `cargo fmt --check`, `cargo clippy -p rumble --all-targets -D warnings`, `cargo test -p rumble`; STEP log, `PLAN.md`.

STEP 9.10 (certificates):
6. `trust_store`: `CertificatePin` API, `remove`, `TrustStoreLocation`, the reading rule (§1.7.5), tests; drop
   `sha2`/`subtle`.
7. Root store loader (D-1) with `rustls-native-certs`; the `info` line; `None` on an empty store.
8. `client_cert_tls::server_trust_config` (pins, PKIX, sentinel; builder error); `config_for` returns `ClientConfig`.
9. `run_connection_with_deadline`: `TrustInputs`, store before connect, refusal mapping, classification, the reason
   mapping and `presented_is_valid`; remove the post-handshake digest check; temporary stores in the existing tests.
10. `NetEvent`/`NetCommand`/`NetworkBridge` changes (`TrustDecision`); `command_loop`'s accept arm stores or removes;
    `main.rs`, `ui/connection_status.rs`.
11. `ui/cert_trust.rs`: pin display, reason line, `presented_is_valid` paragraph, first-use text.
12. Tests of §1.7.8; manual check against a self-signed Murmur and a server with a public certificate.
13. STEP log, `PLAN.md` entry; librumble register rows for the refuse-all verifier and the handshake `CryptSetup`
    overwrite (to be added in librumble's `porting/FOLLOW-UPS.md` by a librumble session).

### 1.10 Risks and non-goals

- **Public servers rely on the public CAs.** A server without a pin (public certificate) is accepted with any
  certificate that validates for its name: a mis-issued certificate, a certificate obtained by someone who took over
  the name's DNS, or a TLS-inspection CA in the OS store passes silently. Same as upstream and browsers. Under D-2 (E)
  this does not apply to servers whose trusted certificate is self-signed (they stay strictly pinned); under D-2 (A) it
  applies to every server, including those rumble protects today.
- **The "publicly valid" hint can encourage a wrong Accept.** Anyone on the path can present a copy of a public
  certificate for a self-signed server's name (from its web site or the CT logs) without holding its key, and the
  prompt then says it appears to be publicly valid; someone who took over the name's DNS can also get a real one. The
  text says that this is also what an attacker would present, and the headline stays "Certificate changed". Accepting a
  copy changes nothing (the next handshake fails and the pin stays, STEP 9.10 §10); accepting a real certificate of
  someone who took over the name trusts that party, as with any Accept.
- **Windows' root store is filled on demand**: a public server whose root Windows has not fetched yet fails PKIX and
  reaches the prompt (today's behaviour, not worse); if accepted, step 4 removes the pin once the root is present.
  Upstream re-validates with the OS verifier; the same here is D-1 (D).
- **Environment overrides** (`SSL_CERT_FILE`/`SSL_CERT_DIR`) replace the OS store; logged (§1.7.6).
- **Revocation**: only a stapled OCSP response is checked (webpki); no CRL or OCSP fetch, as upstream on Linux.
- **The name checked is the host as typed**, a DNS name or an IP literal (`ServerName::try_from`, webpki checks IP
  SANs; public CAs do issue IP certificates). A server reached by a name its certificate does not carry reaches the
  prompt, as in upstream (`setPeerVerifyName`).
- **One chain validation per connection to a pinned server** (classification): negligible.
- Non-goals: a "verified connection" indicator (upstream's green lock, `bStrong`), SPKI pins (F-R1-10b), several pins
  per server in the UI, a connection budget (D-6), the user's own certificate as a CA (§1.7.2).

### 1.11 Decisions for the owner

**Owner decisions (2026-12-12).** D-1 (A), D-2 (E), D-5 (C), D-6 (A), D-7 (A), D-8 (A), D-9 (B) as recommended.
D-3: today's format only, as (A), without reading librumble's `sha256:` form. The storage medium (file, SQL or other)
is each client's: rumble keeps its file, near its database. librumble's text form of a pin stays (owner, 2026-12-12:
the concern was the storage medium, not the text form). D-4: (C) 64;
the churn concern was checked (§1.4) and does not arise with alternating speakers.

**D-1 — Root store for the "valid" half of the rule**
- (A) **Recommended:** the operating system's certificate store, read with `rustls-native-certs` (in the lock already;
  newly compiled on Windows and Linux, with a one-time rebuild of `windows-sys` on Windows), once per process, with the
  source and counts logged; with an empty store, pins only. Matches upstream, follows the user's and the
  administrator's trust decisions and the operating system's updates.
- (B) The Mozilla root bundle compiled into rumble (`webpki-roots`, a new package): identical on every system and
  independent of its configuration, but ignores authorities the user or the organisation installed and the operating
  system's distrust decisions, and goes stale between rumble releases.
- (C) Both: the operating system's store, and the Mozilla bundle only when the system's store is empty (Linux without a
  CA bundle). One more package for a rare case.
- (D) The operating system's own verifier (`rustls-platform-verifier`: Windows' and macOS' chain building, fetching of
  missing roots, revocation), as upstream's Windows path. Needs a new librumble API that accepts a verifier instead of
  a `RootCertStore` (a WP-L work package) and new packages; a later step, not this part.

**D-2 — A server with a stored pin that presents a different certificate that is publicly valid**
- (A) Accept without asking and leave the stored pin as it is, as upstream does. Public servers that renew never ask;
  but every server whose trusted certificate is self-signed loses the protection rumble gives it today: someone who
  takes over its name and gets a public certificate is accepted silently and receives the password.
- (B) Accept without asking and replace the stored pin with the new certificate's. Same loss of protection as (A); the
  trust file is written on every renewal, and a stored pin no longer means "the user accepted this".
- (C) Accept without asking and delete the stored pin. Same loss of protection as (A); a later return to a self-signed
  certificate shows "Untrusted certificate" instead of "Certificate changed".
- (D) Pins only for every pinned server, "valid" only for servers without a pin, and nothing else. Keeps today's
  protection, but a server pinned before the update whose certificate is public keeps asking at every renewal, forever
  (Accept stores the new pin again).
- (E) **Recommended (new in rev. 2, from the review):** (D), plus automatic removal of pins that are no longer needed.
  Pinned servers are pinned strictly (any other certificate asks, as today). After a successful connection to a pinned
  server, rumble checks whether that certificate is publicly valid; if so, the pin is removed and the server is treated
  as public from then on (renewals never ask). When a pinned server presents a new, publicly valid certificate, the
  prompt says so and Accept removes the pin instead of storing a new one. Every pin written after the update names a
  certificate that is not publicly valid, so the strict rule costs public servers nothing. Cost: one extra chain check
  per connection to a pinned server. Differs from the review's proposal in one point: no per-entry "strict" flag and no
  second file, because every stored pin is strict by construction, and treating legacy pins as strict until checked
  leaves no window in which a pinned server is accepted with another certificate.

**D-3 — Format written to the trust file**
- (A) **Recommended (changed in rev. 2):** keep writing 64 lower-case hex digits without a prefix (today's format) and
  read both that and the `sha256:` form. No file change at all; a downgrade keeps every pin. The prefix is written only
  when an algorithm other than SHA-256 is introduced.
- (B) Read both, write `sha256:<hex>` (librumble's text form). The algorithm travels with the value, but while rumble
  writes only SHA-256 that buys nothing, and an older rumble moves the whole file aside: every pin is lost for good and
  every server asks again.
- (C) A new file with the new format, the old file read once and left in place for older versions. No downgrade
  effect, but two files to keep apart and a migration to test, for no present benefit.

**D-4 — Number of per-sender Opus decoders**
- (A) **Recommended:** librumble's default, 256 (about 5-7 MB at most); rumble sets nothing.
- (B) Follow the server's announced user limit (`ServerConfig.max_users`), clamped to a range such as 32 to 1024 and
  set when the `ServerConfig` message arrives. Tighter on small servers, but the value comes from the server that the
  cap protects against, so only the clamp bounds it.
- (C) A fixed lower value in rumble, such as 64: less memory against a hostile server, with a small risk of evictions
  in very large channels.

**D-5 — rumble's own per-sender jitter streams and talking events**
- (A) Cap the streams at the decoder cap, evicting the stream heard least recently and reporting that it stopped
  talking. Bounds the streams but not the talking events: a server that invents senders still sends two events per
  packet to the user interface over an unbounded channel.
- (B) Leave them bounded only by time (400 ms spurt timeout) and packet rate, as today.
- (C) **Recommended (new in rev. 2, from the review):** play voice only from sessions the server has announced (a user
  it sent and has not removed), as upstream does; voice from any other session is decoded and dropped, with no stream
  and no talking event. Plus the cap of (A) as a second line of defence, read from the session's decoder cap.

**D-6 — Connection budget**
- (A) **Recommended:** keep `connect_host`, no budget: one attempt per user action and no automatic reconnect in
  rumble (upstream has no budget and does reconnect on a timer). Revisit with an automatic reconnect.
- (B) A per-server budget with `connect_host_with` (for example at most 8 connections per 120 s per resolved address,
  below Murmur's default of 10), waiting for a slot up to the 30 s deadline and failing with "timed out (waiting for
  the connection budget …)".
- (C) No waiting, only a warning line in the chat when the user's attempts approach the limit.

**D-7 — Wiping the copies of the voice key that rumble owns**
- (A) **Recommended:** now, with `Zeroizing` guards on the handshake's copy and on each `CryptSetup` message, so the
  wipe happens on every exit path.
- (B) Wait for wave 2, where librumble gives the prost types a wiping `Drop` and rumble's code needs no change.

**D-8 — Text of the first-use prompt**
- (A) **Recommended:** "The server at {host}:{port} presented a certificate that could not be verified. Review it
  below before trusting it.", plus the reason line (with "this computer has no trusted certificate authorities
  configured" when there are no roots); the prompt now appears only for certificates that fail verification.
- (B) Keep "You're connecting to {host}:{port} for the first time…", adding only the reason line. Shorter change, but
  wrong for a server whose public certificate stopped validating (for example, expired).

**D-9 — Delivery**
- (A) One STEP with the pin move and the certificate work together.
- (B) **Recommended:** two STEPs: 9.9 with the pin move first (it alone is the crash fix), then L11, D-7 and D-5; 9.10
  certificate verification.

### 1.12 Changes in rev. 2 (response to the review `planning/reviews/WP-R03-part1.review.md`)

| Finding | Change |
| --- | --- |
| R3-01 (blocking) | §1.7.1 states today's behaviour (asks on every change); new D-2 (E) recommended, without a flag or second file (every stored pin is strict; legacy pins strict until classified); classification step 4, `presented_is_valid`, `RemovePin`; §1.7.7 comparison table; §1.8 and §1.10 rewritten; tests 5-7. |
| R3-02 | §1.3: payload `0x80` + 100 000 × `0xF8` on a 1.4.x session, 2 MiB stack thread; what the test guards (T2 + routing); helper citation corrected. |
| R3-03 | `TrustInputs`/`TrustStoreLocation`; existing tests get a temporary store; tests 1-10 through `run_connection_with_deadline` against a real listener, including "no `Version`" and "no `accept()`". |
| R3-04 | New D-5 (C) recommended: known sessions in `VoicePath`, `UnknownSender`; cap from `max_decoders()`, `2 × cap + 2` reserved; churn not claimed allocation-free. |
| R3-05 | `UntrustedReason` table with the `…Context` variants and `InvalidPurpose`; fixed sentence plus details for the rest; test 9. |
| R3-06 | Accept-any branch removed: sentinel pin; `previous_pin` from step 1; builder error is a failure; no-roots reason. Refuse-all verifier as a librumble follow-up. |
| R3-07 | D-3 (A) recommended; no extra field needed (R3-01 answered without a flag); downgrade line in §1.8. |
| R3-08 | `Zeroizing` guards in both places; librumble residuals listed; "on the wire" corrected. |
| R3-09 | Environment overrides, counts logged, partial store and its pins, `windows-sys` feature unification note. |
| R3-10 | §1.2 and §1.9: pin and L1 test first, own commit; then L11, D-7; D-5 last. |
| R3-11 | `PingStats` test dropped, with the reason. |
| R3-12 | D-6 (A) text fixed; prompt flow counted in §1.5. |
| R3-13 | Reading rule "exactly 64 ASCII hex digits, either case"; tests for upper case and `+`. |
| R3-14 | Citations corrected (§1.3); upstream's own-certificate-as-CA listed as a deliberate deviation (§1.7.2); `tempfile` note (§1.1). |

---

## Part 2 — Wave 2 (API changes, coordinated pin move): librumble WP-L07

Sources: librumble `main` at the WP-L07 merge **`2f2587aa7d37a824a027ae3706d8d847b0e3c4c0`** (`Merge pull request #15:
review fixes, wave 2 (WP-L07)`): `porting/MIGRATION-L07.md` §1 and §2.2 (rumble's table, written against rumble
`c882f78`), `porting/WP-L07-rumble-migration.diff` (a scratch migration of rumble that compiled and passed `net::`),
`porting/WP-L07.md`, `porting/decisions/ADR-0063-review-fixes-wave-2.md`, `porting/FOLLOW-UPS.md`. Base: rumble
`origin/main` `225e522` (STEP 9.10, 9.11 and the UI text fixes after `c882f78`).

### 2.1 Pin and lock

`crates/rumble/Cargo.toml:15`: `rev = "2f2587aa7d37a824a027ae3706d8d847b0e3c4c0"`. **Lock diff: the `source` lines of
`mumble-client`, `mumble-crypto` and `mumble-proto` move to the new rev (3 lines); no package added or removed, no
dependency edge changed** (WP-L07's only lock change is the removed edge `mumble-client` to `mumble-server`, a package
rumble's lock never had). `cargo update -p mumble-client` itself also re-selected `heck`/`itertools` for
`prost-build`/`prost-derive` and `getrandom` for `tempfile` among versions already in the lock (the reverse of STEP
9.9's re-selection); those edge moves are not needed by the new rev, so the lock keeps today's selections and only the
three `source` lines change. `cargo metadata --locked` and every gate below ran with `--locked`. Default features
(`rustls`, `legacy-udp`) unchanged; the removed `openssl`/`server` features were never used.

### 2.2 API migration (MIGRATION-L07 §2.2)

| Change | rumble | Decision |
| --- | --- | --- |
| L3 `Credentials` builder | `run_connection_with_deadline`: `Credentials::new(username)`, `with_password` when set; test helper `Credentials::new` | **`ConnectParams::password` becomes `Option<Zeroizing<String>>`** (the table's "can become"): the password resolved from the favourite moves into the buffer at once (`ui/server_list.rs`) and from there into `Credentials` without a plain copy; the retry copy in `NetEvent::CertificateUntrusted` is wiped too. The hand-written redacted `Debug` stays. Own commit. |
| typed `Reject` | `describe_handshake_error` matches `RejectKind`; the wildcard arm (non-exhaustive) keeps the server's reason, then the generic text | Texts unchanged. Tests keep building the `Reject` from the prost message (`Reject::from`), so they still check wire value to text; one new test builds `Reject::new(RejectKind::WrongServerPassword, ..)` |
| `HandshakeError::{LimitExceeded, MissingSession}` | fall into the existing non-`Reject` path: the library's `Display` in the chat log, as every other handshake failure | Tested (same new test) |
| L7 `#[non_exhaustive]` error enums | every match over a librumble error already had a wildcard that does something: `describe_connect_error` (`other.to_string()`), `describe_handshake_error`, `handle_incoming` (`Err(_)` → malformed packet); none swallows | no change needed |
| `SecretCryptSetup` (F-R1-4) | `VoicePath::start` and `apply_crypt_setup_update` take it; tests wrap prost values with `SecretCryptSetup::from`; the bridge fake reads the reply through `key()`/`client_nonce()`/`server_nonce()` | **STEP 9.9's two `Zeroizing` guards removed** (D-7): the value wipes itself on drop. Behaviour kept: the handshake copy is still `take()`n out of the outcome into a local that is dropped once the voice path is built (otherwise it would live in `outcome` for the whole connection); the `Message::CryptSetup` arm's value is dropped at the end of the arm as before |
| `HandshakeOutcome` non-exhaustive | four test literals → `default()` then assign | clippy's `field_reassign_with_default` does not fire across crates |
| L15 `codec::Channels` | `VoicePath::start` and a test helper map the ring's channel count through a new `opus_channels(count)` (2 → stereo, else mono, as the old `as u8` with the clamp); the test sites use `Channels::Mono`/`Stereo`; `preset()` without `Result` | `DecodeChannels` only appeared in a comment (updated) |
| `on_udp_ping_sent()` | `send_udp_ping(udp, timestamp)` loses its `now` parameter and the bridge its `ClockInstant::now()` argument | the migration diff renamed it `_now`; dropped as MIGRATION-L07 suggests |
| `ResyncRule::observe_datagram` | adopted in `handle_incoming` for UDP (tunnel: never counts) | same classification as rumble's hand-written match (decrypted good, `Rejected` failure, `TooShort`/`TooLong` neither), now librumble's shared rule, as L11's `PingStats::from` in part 1. Own commit; a mutant (rule bypassed) fails `udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds` |
| `ServerSync` needs a session | `drive_connection_reports_disconnect_with_a_reason_on_stream_error` sends `session: Some(1)` and expects session 1 | other fakes already sent one |
| L6 handshake limits | none: rumble uses `ConnectionOptions::default()`, so librumble's defaults (65 536 channels, 65 536 users, about 16 MiB) apply | no rumble setting |
| exact-read functions, `perform_handshake`, `ping::send_ping`, `UdpFallbackPolicy` | not used | — |

### 2.3 Behaviour

**No change visible to users from rumble's code.** Behaviour that comes with the pin alone (librumble):
- a server whose state before `ServerSync` passes the limits, or whose `ServerSync` has no session, fails the
  handshake; the chat log shows the library's text ("the server sent more state before ServerSync than allowed: …",
  "the server's ServerSync carried no session ID");
- a datagram above 1028 bytes is `Decrypt(TooLong)`, dropped undecrypted, and does not count for the resync rule;
- a malformed `CryptSetup` is a decode error instead of being repaired leniently;
- a second `CryptSetup` during the handshake replaces the first, which wipes itself (F-R1-4c, the residual of §1.6);
  librumble also wipes its read-path copies of a `CryptSetup` frame (F-R1-4b);
- `set_preset` keeps the configured bitrate, VBR and phase inversion: before, it kept the bitrate and reset VBR and
  phase inversion to libopus's defaults, which rumble never changes, so a preset switch in Settings encodes as before.

### 2.4 Follow-ups

- **Closed by WP-L07 and taken with the pin:** F-R1-4, F-R1-4b, F-R1-4c (the residuals of §1.6).
- **Left as is: F-R1-10g** (a refuse-all verifier replacing `client_cert_tls::no_roots_sentinel`) is still open in
  librumble's register at `2f2587a`; the sentinel stays. *Note 2026-12-12:* closed in librumble `498caa9`; STEP 9.13
  moved the pin there and removed the sentinel (`tls::refuse_server_certificate`).
- Still outside rumble's reach: F-L07-2 (copies of key material librumble cannot wipe, rustls's buffers), F-L07-1
  (decoded `Authenticate` keeps plain strings; rumble never decodes its own `Authenticate`).

### 2.5 Deviations from the migration diff

The diff applied cleanly to `225e522` (STEP 9.10/9.11 touched other parts of `net/bridge.rs`). Beyond it: the
`ConnectParams` password type, the removal of the `Zeroizing` guards, `send_udp_ping` without `now` (the diff kept
`_now`), `opus_channels` instead of two inline `if` expressions, `RejectKind` imported at the top of `bridge.rs`,
`observe_datagram`, the comment on `DecodeChannels`, the new test, and rustfmt on the lines it touched.

### 2.6 Process

Part 2 was not planned and reviewed ahead like part 1: the owner asked for the alignment directly, with librumble's
migration notes as the specification. Recorded afterwards in this section and in STEP 9.12.

## Later — stub

- **A1** a common server-state model in librumble that would replace much of `state/roster.rs`; rumble and the bot
  differ today on removing an occupied channel (rumble cascades, the bot reparents to the root). Separate plan.
