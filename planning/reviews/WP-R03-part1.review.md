# WP-R03 part 1 — adversarial review (rev. 1 of the plan)

**Reviewer:** adversary, fresh context. **Plan reviewed:** `planning/WP-R03-librumble-review-alignment.md`, part 1,
rev. 1 (rumble `6e03ee0`, branch `claude/festive-fermat-82mikw`). The plan was not edited.

**Sources checked:**
- librumble `origin/main` = `27e057e`: `crates/mumble-client/src/{tls,connect,connect/dial,voice,ping,handshake,message}.rs`,
  `udp/legacy.rs`, `crates/mumble-proto/{build.rs,src/lib.rs}`, `porting/decisions/ADR-0058-review-fixes-wave-1.md`,
  `porting/reviews/2026-12-11-rust-review.md`; `c156822:crates/mumble-client/src/udp/legacy.rs` (the old `read_u64`).
- rumble `origin/main` = `8a25a6e`: `crates/rumble/src/net/{bridge,voice,trust_store,client_cert_tls}.rs`,
  `ui/{cert_trust,connection_status}.rs`, `audio/{jitter,mod}.rs`, `state/roster.rs`, `main.rs`,
  `crates/rumble/Cargo.toml`, `Cargo.lock`.
- Registry sources: `rustls 0.23.48` (`src/webpki/mod.rs`, `src/error.rs`), `rustls-native-certs 0.8.5`, `schannel
  0.1.30`, `rcgen 0.14.11`.
- Upstream `mumble-voip/mumble` blobless clone at `ca092bfa`, read with `git show`: `src/mumble/ServerHandler.cpp`,
  `src/mumble/MainWindow.cpp`, `src/SSL.cpp`, `src/SelfSignedCertificate.cpp`.

**Experiments (no build):**
- Lock simulation in a scratch worktree of rumble `origin/main` (removed afterwards): `rev` moved to `27e057e`, `cargo
  update -p mumble-client`. Result identical to §1.1: three `source` lines, `+aws-lc-rs` on `mumble-client`, `+zeroize`
  on `mumble-proto`, `heck`/`itertools` re-selected under `prost-build`/`prost-derive`, `getrandom 0.4.3` under
  `tempfile`; no package added or removed.
- `cargo tree --offline -i rustls-native-certs` for `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc` and
  `aarch64-apple-darwin`: nothing (not compiled today on any desktop target); with `--target all` it comes only from
  `gpui-pre-reqwest` under `gpui-kit-assets`. `openssl-probe` and `schannel` likewise not compiled today;
  `security-framework 3.7.0` is compiled on macOS through `keyring`. `webpki-roots` and `rustls-platform-verifier` are
  not in the lock. §1.7.6 is correct.

Prefixes: `rumble:` = `crates/rumble/src/` at `8a25a6e`; `librumble:` = `origin/main` at `27e057e`; `upstream:` =
`ca092bfa`; `rustls:` = `rustls-0.23.48/src/`.

Severity counts: **1 blocking, 4 major, 5 minor, 4 nits.**

The evidence sections are mostly accurate. The upstream rule in §1.7.2 is right: `QSslSocket` validates against the
system CAs (`upstream:src/SSL.cpp:146-151`) for `setPeerVerifyName(qhHostnames[...])`
(`upstream:src/mumble/ServerHandler.cpp:455`). `setSslErrors` is connected only to the socket's `sslErrors` signal
(`:485`). So the SHA-1 digest is compared only when validation failed (`:599-607`). A chain that validates is never
compared with the stored digest, and the stored digest is not touched. The hostname is checked: a name mismatch is one
of the `QSslError`s and leads to the digest comparison. The Windows re-validation (`:568-596`) drops only the
"unknown issuer" errors, so it never hides a name mismatch. librumble's verifier checks the pin first and then PKIX
(`librumble:…/tls.rs:541-565`). It refuses inside the handshake, and `connect_host` does not try the next address
after a TLS error (`librumble:…/connect/dial.rs:63-64`). `ConnectError::pin_mismatch` (`connect.rs:235-240`) and
`tls::pin_mismatch` (`tls.rs:504-512`) behave as the plan says. `pin_or_pkix_server_certificate` accepts empty pins and
returns rustls's builder error for empty roots (`tls.rs:615-645`). `pin_server_certificate` refuses empty pins with
`NoPins` (`tls.rs:605-612`). `from_str` refuses a bare digest with `MissingAlgorithm` (`tls.rs:358-370`), and
`from_digest` checks only the length (`tls.rs:305-315`). The lock and dependency claims are true.

The plan has three weaknesses:
- The recommended rule silently drops the protection rumble gives today to every pinned self-signed server (R3-01).
- The only test of the crash fix does not test it (R3-02).
- The security property that matters, that nothing is sent before consent, is not tested at rumble's level, and the
  new ordering makes the existing tests read the developer's real trust file (R3-03).

---

## Blocking

### R3-01 — D-2 (A) removes rumble's current TOFU protection from every pinned self-signed server, and the plan does not say so

**Claim (§1.7.7, §1.10, D-2):** with a stored pin, a different certificate that passes PKIX is accepted without a
prompt, "as upstream does". The risk is described as "a mis-issued certificate, or a TLS-inspection CA… Same exposure
as upstream and as every browser". D-2 (D) is dismissed because "every existing user has a pin for every server".

**Evidence:**
- **Today rumble prompts on any change of the leaf for a pinned host, whatever the chain.** The handshake runs with
  the accept-any verifier (`rumble:net/bridge.rs:762-776`). The digest of the leaf is then compared with the stored
  digest (`:794-805`, `rumble:net/trust_store.rs:128-131`), and every difference gives `CertificateUntrusted` (`:806-815`).
  No root store is consulted. Under D-2 (A), a server whose user accepted a self-signed certificate (most Murmur
  installations: `upstream:src/SelfSignedCertificate.cpp:127-130` generates one) is accepted silently as soon as anyone
  presents a publicly valid certificate for its name.
- The threat is broader than "mis-issued". Anyone who controls the name's DNS, or the path to the server's
  HTTP port, can get a DV certificate for that name from a public ACME CA. Examples: a hijacked registrar account, a
  lapsed domain, a compromised hosting provider, a resolver on a hostile network. TOFU pinning protects against exactly
  this attack, and today rumble blocks it with a "Certificate changed" prompt. A TLS-inspection CA in the OS store
  (corporate machines) also passes silently. The attacker then receives the password, which is sent right after TLS
  (`rumble:net/bridge.rs:828-832`), and the voice.
- "Every browser" is not the right baseline: browsers do not pin. The baseline for this change is rumble's current
  behaviour, which the plan does not state anywhere.
- The reason given for rejecting D-2 (D) holds only for **legacy** pins. After the update, a pin is written only from
  the prompt (`AcceptCertificateAndConnect`, `rumble:net/bridge.rs:601-614`), and under the new rule the prompt opens
  only for a certificate that **failed** PKIX. So every pin written after the update names an unverifiable certificate,
  and a strict pin for those pins costs public servers nothing.
- IP literals are no exception: `ServerName::try_from("1.2.3.4")` is an IP name (`librumble:…/connect/dial.rs:66`),
  and webpki checks IP SANs. Public CAs issue IP-address certificates (Let's Encrypt's short-lived profile), so an
  IP-literal host does not automatically fall back to the pin.

**Fix to the plan:**
1. In §1.7.7, §1.8 and §1.10 and in D-2, say plainly that today rumble prompts on any change for a pinned host. Say
   that (A) gives up that protection for every server whose pinned certificate is self-signed: a DNS hijack plus an
   ACME certificate, or a TLS-inspection CA, then connects silently and receives the password. Upstream has the same
   gap. rumble today does not.
2. Add an option and recommend it: **(E) strict pin for unverifiable certificates, "valid or pinned" for the rest.**
   - The trust store keeps one bit per entry: `strict` (the pinned certificate did not validate).
   - With a `strict` entry, rumble uses `pin_server_certificate` (any change gives "Certificate changed", as today).
     Otherwise it uses `pin_or_pkix_server_certificate`.
   - The bit is set by the prompt's Accept, which under the new rule only ever accepts an unverifiable certificate.
   - Legacy entries start without the bit and are classified at their next successful connection. After TLS, rumble
     runs a `rustls::client::WebPkiServerVerifier` built from the same roots on `tls::peer_certificates(&stream)`
     (leaf and intermediates) for the server name. This is public rustls API, so no librumble change is needed.
     - The pin matched and the chain does not validate: set `strict`.
     - The chain validates: delete the pin. This is D-2 (C), and it is correct here because the server provably no
       longer needs the pin.
   - When a `strict` host moves to a public certificate, the "Certificate changed" prompt can say "the new certificate
     is valid for `<host>`" by running the same verifier on `mismatch.presented_certificate()` (the leaf alone is
     enough for a leaf issued directly under a root; otherwise say nothing). Accept then deletes the pin instead of
     storing it.
   - The cost is one chain validation per connection and one bit per entry (see R3-07 for where to store it).
3. If the owner still chooses (A), add a test that makes the downgrade explicit (§1.7.8 test 5 already does), and add
   a `MISSING_FEATURES.md` or PLAN entry that records the accepted risk.

---

## Major

### R3-02 — The L1 regression test cannot fail: wrong first byte, too short, and the cited helper is not a legacy session

**Claim (§1.3):** `handle_incoming(&[0xF8; 1024], Transport::Tunnel, now)` on a legacy session returns
`MalformedTunnelPacket`. "At `c156822` this test aborts the test process (the fail-before)". The helper is "built as at
`net/voice.rs:2046`".

**Evidence:**
- The first byte of a legacy packet is the header: type = `(0xF8 >> 5) & 7` = 7. That is `UnknownLegacyType`
  (`librumble:crates/mumble-client/src/udp/legacy.rs:347-360`), returned by `parse_legacy_voice_header` before any
  varint is read (`:511-513`). `[0xF8; 1024]` never reaches `read_u64`, at either revision.
- Depth: the review measured that N = 1 000 bytes of `0xF8` returns `Err` and that only N = 100 000 overflows a 2 MiB
  stack (`librumble:porting/reviews/2026-12-11-rust-review.md:49-53`). A 1024-byte payload does not abort at
  `c156822` even with a correct header.
- At `27e057e` the tunnel refuses a payload above 1024 bytes before parsing anything (`librumble:…/voice.rs:1300`,
  T2). On rumble's tunnel path, T2 alone already prevents the crash, and T1 is reachable only within 1024 bytes, where
  it was never a crash. The UDP path was never exposed either: rumble's receive buffer is 2048 bytes
  (`rumble:net/bridge.rs:946`).
- `rumble:net/voice.rs:2046` builds a session from `pack_version_v2(1, 5, 735)`, which is the **protobuf** format, not
  legacy.

**Fix to the plan:**
- Test: a legacy session (server `Version` 1.4.x, so `WireFormat::Legacy`).
  `handle_incoming(&[0x80].iter().chain(&[0xF8; 100_000]).copied().collect::<Vec<_>>(), Transport::Tunnel, now)` returns
  `MalformedTunnelPacket`, and the jitter buffer has no speaker. Run it on a spawned thread with a 2 MiB stack
  (`std::thread::Builder::stack_size`), as the review did, so the fail-before is deterministic: at `c156822` it aborts,
  at `27e057e` T2 refuses it.
- Say what the test guards: the rumble path (T2 plus the routing). T1's own guard is librumble's
  (`legacy.rs:615-624`). Correct the helper citation.

### R3-03 — Moving the store read before the connect makes existing tests read and move the real user's trust file, and the plan has no rumble-level test of "nothing sent before consent"

**Claim (§1.7.3 step 1, §1.7.8):** `TrustStore::open()` and the root store are read before the TCP connect. The tests
are in-process TLS over `duplex` with `tls::connect_with_config`.

**Evidence:**
- `run_connection_with_deadline` opens `TrustStore::open()`, the per-user file (`rumble:net/trust_store.rs:100-107`,
  `:156-158`). Today the open happens after TLS, so the two existing tests that call it,
  `run_connection_times_out_when_the_server_never_answers_the_tls_handshake` and
  `run_connection_reports_a_refused_tcp_connect` (`rumble:net/bridge.rs:1744-1790`), never reach it. With step 1 they
  do. Each test run then reads the developer's or CI's real `trusted_certs.toml`, **moves a damaged one aside**
  (`trust_store.rs:177-185`), and fails with the store message instead of the expected TCP text. The root store would
  likewise be the test machine's.
- Every test in §1.7.8 stops at `tls::connect_with_config`. None goes through `run_connection_with_deadline`, which is
  where the regressions would be: choosing the branch, mapping the refusal, never calling `Connection::establish` after
  a refusal, and accept, store, reconnect. §1.7.8 test 2 asserts "the server side read no Mumble bytes" only for
  librumble's verifier.

**Fix to the plan:**
- Give `run_connection_with_deadline` a `TrustInputs { store: TrustStoreLocation, roots: Option<Arc<RootCertStore>> }`
  (or two parameters). `run_connection` passes the real path and the process roots; tests pass `TrustStore::at(temp)`
  and a test CA. The existing tests get a temp store.
- Add tests through the real path, against a `tokio::net::TcpListener` on `127.0.0.1` with a `TlsAcceptor`. The leaf
  is generated by `rcgen` with an IP SAN `127.0.0.1`. `rcgen 0.14.11` is already a normal dependency with `aws_lc_rs`
  (`Cargo.toml:47`), and `CertificateParams::signed_by`/`Issuer` exist; `tokio-rustls` is a dev-dependency (`:162`).
  The tests:
  1. A self-signed leaf gives `CertificateUntrusted`, and after the TLS alert the server reads EOF, with no `Version`.
  2. `AcceptCertificateAndConnect` stores the pin, and the next attempt reaches `Version`/`Authenticate`.
  3. A damaged store gives the store message, and the listener sees **no** `accept()`.
  4. A leaf signed by the test CA connects with no prompt.
  5. With D-2 (E): a `strict` host presenting a CA-signed leaf prompts.
- Test 6 must expect `NotValidForNameContext` (see R3-06).

### R3-04 — D-5 caps the streams but not the event flood, and misses upstream's simpler rule: no voice from unknown sessions

**Claim (§1.4, D-5 (A)):** cap the jitter streams at `DEFAULT_MAX_DECODERS` and evict the least recently heard one,
pushing a "stopped talking" change.

**Evidence:**
- Every new stream pushes `(session, true)` (`rumble:audio/jitter.rs:288-293`), and under (A) every eviction adds a
  `(session, false)`. Both are sent as `NetEvent::TalkingChanged` (`rumble:net/bridge.rs:1168-1170`) over an
  **unbounded** channel (`:352`) to the UI thread, which applies them to sessions it may not know
  (`rumble:state/roster.rs:303-307`). A server that invents senders produces two UI events per packet, and the
  queue grows as fast as the UI falls behind. The cap moves the unbounded growth from the stream map to the channel.
- Upstream does not play voice from a session it has no user for: `ClientUser::get(senderSession)`, and nothing is
  queued when it is null (`upstream:src/mumble/ServerHandler.cpp:315-322`).
  `drive_connection` already sees every `UserState`/`UserRemove`. It calls `forget_sender` on remove
  (`rumble:net/bridge.rs:1189`).
- Allocation claim: "a steady stream at the cap allocates nothing" is true only for a fixed set of senders. A new
  stream allocates its first `BTreeMap` node and its `VecDeque` (`jitter.rs:118-131`). A remove followed by an insert
  at a fixed `HashMap` length can rehash. librumble reserves `2 × cap + 2` for exactly this
  (`librumble:…/voice.rs:654-662`).

**Fix to the plan:** recommend a new **D-5 (C)**:
- Keep a `HashSet<u32>` of sessions announced by `UserState` and not removed, in `drive_connection`.
  `handle_voice_incoming` decodes as now (librumble's decoder table is capped anyway) but pushes to the jitter buffer
  only for a known session; it recycles the buffer otherwise. That is upstream's rule, and it bounds the streams and
  the talking events by the roster.
- Keep the stream cap of (A) as defence in depth. Read it from `session.max_decoders()`, not the constant, so that
  D-4 (B) keeps the two equal. Reserve `2 × cap + 2` in the map.
- Tests:
  - voice from an unannounced session creates no stream and no event;
  - N+1 known senders leave N streams;
  - the allocation test covers a fixed set of senders at the cap, as written; churn is not claimed allocation-free.

### R3-05 — The `CertificateError` mapping names variants rustls 0.23.48 does not produce for the common cases

**Claim (§1.7.3, "The dialog"):** `Expired` → "it has expired", `NotValidYet`, `NotValidForName`/`NotValidForNameContext`,
`Revoked`, `BadSignature`, anything else → the error's `Display`.

**Evidence:** `rustls:webpki/mod.rs:59-140` maps webpki's errors as follows:
- `CertExpired` → `ExpiredContext { time, not_after }`;
- `CertNotValidYet` → `NotValidYetContext`;
- a name mismatch → `NotValidForNameContext`;
- a missing `serverAuth` EKU → `InvalidPurpose`/`InvalidPurposeContext`;
- everything unlisted, including `CaUsedAsEndEntity`, → `CertificateError::Other(OtherError(webpki::Error))`.

Plain `Expired` comes only from `InvalidCertValidity`. A self-signed certificate made with the usual `openssl req
-x509` has `CA:TRUE`, so it may report the webpki error rather than `UnknownIssuer`. Murmur's own certificates are
`CA:FALSE` with `serverAuth` (`upstream:src/SelfSignedCertificate.cpp:127-130`), so they give `UnknownIssuer` as
expected. As planned, an expired public certificate would show rustls's technical `Display` in a security prompt.

**Fix to the plan:**
- Match `Expired | ExpiredContext { .. }`, `NotValidYet | NotValidYetContext { .. }`,
  `NotValidForName | NotValidForNameContext { .. }` (show `expected` when present), and
  `InvalidPurpose | InvalidPurposeContext { .. }` ("it is not meant for servers").
- Any other error gets a fixed sentence, "it could not be verified", with the technical `Display` in the details
  accordion, not in the headline line.
- Add §1.7.8 tests: an expired leaf (`rcgen` `not_after` in the past, signed by the test CA) gives the "expired"
  sentence; a `CA:TRUE` self-signed leaf gives a sentence, not a `Debug` string.

---

## Minor

### R3-06 — The no-roots fallback presents the client certificate to an unverified server, and two fail-closed cases are unspecified

**Claim (§1.7.3 step 3):** with no roots and no pin, use the accept-any config, then call `peer_pin` after TLS and send
`CertificateUntrusted`. This is "the only post-handshake check left".

**Evidence:**
- No silent path. The branch is taken only when no pin is stored, so it always prompts. It returns before
  `Connection::establish`, as `rumble:net/bridge.rs:805-816` does today, and the password is not sent.
- The handshake does complete. With an identity, the client certificate goes to whoever answered: the accept-any
  config is `client_config_with_client_auth` (`rumble:net/client_cert_tls.rs:23-27`). It is not a secret, but it
  identifies the user across servers. §1.7.3 says a refusal happens "before the client certificate is presented",
  which is true only for the verifier branches.
- Unspecified: what happens when `peer_pin` returns `None` (today: `unwrap_or_default` then a mismatch, fail closed,
  `:792-794`), and when `pin_or_pkix_server_certificate` returns `Err` with roots present. Neither may fall back to
  accept-any.
- The first-use text "could not be verified" is not accurate in this branch, because nothing was verified (no roots).

**Fix to the plan:** remove the branch.
- With no roots and no pin, install `pin_server_certificate(config, vec![sentinel])`, where `sentinel =
  CertificatePin::from_digest(PinAlgorithm::Sha256, &[0; 32])` (no certificate has that digest). Every server is then
  refused inside the handshake with a `CertificatePinMismatch` that carries the presented leaf. There is one code
  path, the refusal comes before the client certificate, and no `peer_pin` is needed.
- Take `previous_pin` from the pins read in step 1 (already in hand), never from `mismatch.expected()`, which would
  contain the sentinel.
- Record a librumble follow-up: a verifier that refuses everything and reports the presented certificate, so that
  rumble does not need the sentinel.
- Specify that a builder `Err` with roots present is a connection failure ("certificate verification could not be
  set up"), never accept-any.
- In the no-roots case the reason line says "this computer has no trusted certificate authorities configured".

### R3-07 — D-3 (B): its benefit is nil today, its downgrade cost is understated, and it collides with R3-01's marker

**Claim (§1.7.5, D-3):** write `sha256:<hex>`; "an older rumble… moves the file aside and asks once per server (fail
safe)"; crypto agility.

**Evidence:**
- An older rumble parses `BTreeMap<String, String>` and refuses any value that is not 64 hex digits
  (`rumble:net/trust_store.rs:170-176`, `:192-201`). It moves the **whole** file aside and shows "was damaged…
  compare each fingerprint carefully" (`:70-75`).
- After the downgrade every pin is gone, and the pins stay gone after a re-upgrade, because nothing restores the
  backup. Every server then prompts again. That resets TOFU for all of them at once, and trains users to click
  Accept.
- Crypto agility needs only the **reader** to accept the prefix. The legacy reader rule stays forever under (B)
  anyway. While rumble writes only SHA-256, writing the prefix buys nothing.
- With R3-01 (E), any extra field in `trusted_certs.toml` (a table per entry) would also make an older rumble move the
  file aside.

**Fix to the plan:**
- Recommend **D-3 (A)**: keep writing 64 lower-case hex digits, and read both forms. Write the prefixed form only when
  an algorithm other than SHA-256 is introduced.
- Store the `strict` bit of R3-01 in a separate file (for example `trusted_certs.strict.toml`, a list of `host:port`).
  An older rumble ignores it and keeps strict pinning anyway, since it pins everything.
- Change §1.8's downgrade line accordingly.

### R3-08 — D-7: the wipe is skipped on early paths; a `Zeroizing` guard is simpler

**Claim (§1.6):** `outcome.crypt_setup.zeroize()` right after `VoicePath::start`, and `crypt_setup.zeroize()` after
`apply_crypt_setup_update`.

**Evidence:**
- In the `Message::CryptSetup` arm (`rumble:net/bridge.rs:1216-1229`), the copy is not wiped in three cases: when
  `voice_path` is `None`, on the `break Some(…)` when the reply fails to send (`:1221-1223`), and if the arm is later
  edited. "After `VoicePath::start`" must also cover its `Err` arm (`:917-924`) and the case `voice_setup == None`.
- Which copies are rumble's: `VoicePath::start` only borrows (`rumble:net/voice.rs:593`). `HandshakeOutcome` is `Clone`
  (`librumble:…/handshake.rs:184`), but rumble does not clone it. `Message`'s `Debug` is hand-written
  (`librumble:…/message.rs:72`). Not reachable from rumble:
  - a second `CryptSetup` during the handshake overwrites the first one unwiped (`librumble:…/handshake.rs:329`);
  - the frame and rustls buffers (ADR-0058 R-1).
- "Goes on the wire anyway" for the IV reply is inaccurate: the reply travels inside TLS. The conclusion still holds,
  because an OCB2 nonce is not secret.

**Fix to the plan:**
- In the arm, write `Message::CryptSetup(crypt_setup) => { let crypt_setup = Zeroizing::new(crypt_setup); … }`, which
  wipes on every exit.
- In `drive_connection`, write `let crypt_setup = Zeroizing::new(outcome.crypt_setup.take());` and pass it, or
  zeroize unconditionally after the whole `match voice_setup`. `zeroize 1.9.2` is already a direct dependency with
  one copy in the lock, and `Option<Z: Zeroize>` implements `Zeroize`.
- List the two librumble residuals, with the handshake overwrite as a librumble follow-up.

### R3-09 — Root store: environment overrides, partial loads, and the real Windows build cost

**Claim (§1.7.6, D-1 (A)):** OS store via `rustls-native-certs`, skip unparsable certificates, log errors, `None` when
empty. The new compiles are `schannel` (Windows) and `openssl-probe` (Linux).

**Evidence:**
- `load_native_certs` uses `SSL_CERT_FILE`/`SSL_CERT_DIR` **instead of** the OS store on every OS, Windows and macOS
  included, whenever either is set (`rustls-native-certs-0.8.5/src/lib.rs:118-127`). Tools such as Git for Windows and
  conda shells set them.
- A partial load (`CertificateResult { certs, errors }`, `:130-135`) yields `Some(partial)`. That fails safe: a
  public server whose root is missing reaches the prompt. But the user then pins a public server. Under R3-01 (E),
  the next connection with full roots reclassifies the entry; under (A), it stays pinned. The `OnceLock` keeps a
  failed or partial load until restart.
- Build cost: `schannel 0.1.30` turns on `Win32_Security_Cryptography`, `Win32_Security_Authentication_Identity` and
  `Win32_System_SystemInformation` of `windows-sys 0.61.2`. None of the three is enabled in rumble's Windows graph today
  (`cargo tree -e features`). Feature unification therefore rebuilds `windows-sys 0.61.2` and every crate that depends
  on it (arboard, async-io, …) once on Windows. That is a one-time rebuild; the disk growth is negligible. On macOS,
  `rustls-native-certs` asks for `security-framework` with its default features. If `keyring`'s store asks for
  fewer, the same one-time rebuild happens there.

**Fix to the plan:**
- Log which source was used (environment or OS) and the counts (`certs`, `errors`, and the invalid ones from
  `add_parsable_certificates`).
- State that a partial store is used as is, and what that means for pins (above).
- Replace "newly compiled… `schannel`" with the feature-unification note.

### R3-10 — D-9 (B) is right, but STEP 9.9 should land the pin and the corrected L1 test before the new code

**Claim (§1.2, D-9 (B)):** STEP 9.9 is the pin, L1, L5 (D-4, D-5), L11 and D-7, "so the crash fix ships first".

**Evidence:** the crash fix is the pin alone (T1 and T2, see R3-02), and the pin needs no rumble code: §1.1's lock diff
is verified, and nothing rumble calls changed signature. D-5 is new logic in the audio path (R3-04 changes its
design), and D-7 touches `drive_connection`. Neither is needed for the fix. 9.9 does not depend on 9.10: `sha2` and
`subtle` stay until 9.10.

**Fix to the plan:** order STEP 9.9's tasks as follows, so that a disagreement on D-5 cannot hold back the crash fix:
1. the pin, the lock check and the R3-02 test, in their own commit and PR if needed;
2. L11 and D-7;
3. D-5.

---

## Nits

### R3-11 — The `PingStats` test is tautological

`PingStats::from` (`librumble:…/ping.rs:200-205`) is field for field what `VoicePath::ping_stats` does today
(`rumble:net/voice.rs:1084-1090`). "`ping_stats` equals `PingStats::from(crypt_state())`" compares the function with
itself after the change. Drop it, or replace it with a rumble-level resync scenario whose `lost` would have wrapped at
`c156822`.

### R3-12 — D-6 (A) says "no automatic reconnect, as upstream"

§1.5 says correctly that upstream reconnects on a timer. D-6 (A) contradicts it. Also count the prompt flow: a first
use costs two connections (the refused one and the accepted retry), which matters for the "five attempts" estimate.

### R3-13 — The legacy reader rule

Today's `decode_hex` uses `u8::from_str_radix`, which accepts a leading `+` (`"+f"` → 15;
`rumble:net/trust_store.rs:197-198`). Only a hand-edited file could contain one. Write the rule as "64 ASCII hex
digits, either case" and test upper case, so that the edge is decided rather than inherited.

### R3-14 — Citations and an unmentioned upstream detail

- §1.3: `net/voice.rs:2046` is a protobuf session (see R3-02).
- §1.7.2: upstream also adds the user's own client certificate to the CA list (`upstream:src/mumble/ServerHandler.cpp:458-465`),
  so a server presenting a certificate signed by it validates. rumble rightly does not copy this; say so under
  deviations.
- §1.1: verified as written. `tempfile`'s `getrandom` re-selection affects every `tempfile` user in the graph, not
  only the git packages' build graph (harmless).

---

## Decisions: should the recommendation change?

| Decision | Plan | Review | Why |
| --- | --- | --- | --- |
| D-1 | (A) OS store | **keep (A)**, with R3-09's logging and note | Matches upstream (`SSL.cpp:146-151`). No new package in the lock. Fails safe on empty or partial stores. |
| D-2 | (A) pin or PKIX, keep stale pin | **change to new (E)** (R3-01) | (A) silently removes today's protection for every pinned self-signed server. (E) keeps it for those servers, and public servers still never prompt. Legacy pins are classified automatically. |
| D-3 | (B) write `sha256:` | **change to (A)**, plus a separate file for the strict bit | No benefit while rumble writes only SHA-256. (B) wipes every pin on a downgrade and does not restore them (R3-07). |
| D-4 | (A) default 256 | keep | Correct. The eviction semantics are as stated (`voice.rs:697-731`): LRU by packet stamp, eviction before construction, room reserved. |
| D-5 | (A) cap streams | **change to new (C)**: known sessions only, plus the cap | The cap does not bound the `TalkingChanged` flood over an unbounded channel. Upstream drops voice from unknown sessions (R3-04). |
| D-6 | (A) no budget | keep | Fix the text (R3-12). |
| D-7 | (A) wipe now | keep, with `Zeroizing` guards | The early exits skip the planned calls (R3-08). |
| D-8 | (A) new first-use text | keep | Add the no-roots wording (R3-06). |
| D-9 | (B) two STEPs | keep, and reorder 9.9 | The pin alone is the crash fix. Land it first (R3-10). |

## Checks that hold

- §1.1 lock diff, "no package added or removed", and the API compatibility (`ConnectStage::Budget` is a new variant
  of a `#[non_exhaustive]` enum; rumble's `describe_connect_error` has a wildcard, `rumble:net/bridge.rs:698-713`).
- Behaviour changes from the pin alone (§1.1): the 1024-byte tunnel limit (`librumble:…/voice.rs:1300`), the
  `0xF8` loop, LRU eviction at 256, OCB2 tag always checked.
- §1.5: `connect_host_with` semantics and the `Budget` error (`librumble:…/connect/dial.rs:94-155, 183-189`).
- §1.7.1: today's flow, with every rumble citation checked.
- §1.7.3: the verifier order, refusal before any Mumble message, no further address after a TLS error, and
  `CertificatePin: Clone + PartialEq + Eq + Hash + Debug` (text form, `tls.rs:288-345`).
- §1.7.4: `sha2` and `subtle` are used only by `trust_store.rs` (`:30-38`), so removing them from
  `Cargo.toml:152-157` is safe.
- §1.7.5: stored values are 64 lower-case hex digits of the SHA-256 of the leaf DER (`trust_store.rs:35-38, 188-190`).
  `CertificatePin::of(leaf, Sha256)` hashes the same bytes (`tls.rs:296-298`, `aws_lc_rs` SHA-256), so every legacy
  value keeps matching.
- §1.7.6: `rustls-native-certs` is not compiled on any desktop target today. `rcgen` is a normal dependency with
  `aws_lc_rs`, and its 0.14 API (`signed_by`, `Issuer`) is enough for a test CA. `tokio-rustls` is a dev-dependency.
- Upstream: "valid or pinned" is upstream's rule; a pinned host with a different valid certificate is accepted
  silently and the stored digest is left as it was; the hostname is checked (`setPeerVerifyName`).

---

## Response of the plan's author (rev. 2, 2026-12-12)

All 14 findings are accepted; one is accepted with a different mechanism (R3-01). The plan is now "Draft rev. 2,
awaiting owner decisions"; its §1.12 maps every finding to the change.

- **R3-01 — accepted, mechanism simplified.** §1.7.1 now states that rumble asks on every change of a pinned server
  today, and D-2 (A) says what it gives up. New D-2 (E) is recommended: pinned servers are pinned strictly
  (`pin_server_certificate`), unpinned ones use "valid" only, and a pin whose certificate validates after a successful
  connection is removed (classification with `WebPkiServerVerifier` on `peer_certificates`, step 4). Not taken: the
  per-entry `strict` flag and its separate file. By the review's own argument every pin written after the update names
  an unverifiable certificate, so every stored pin is strict by construction; treating legacy pins as strict until
  classified also closes the window the flag would leave open (an unclassified legacy entry under
  `pin_or_pkix_server_certificate` would accept a public certificate silently at the first connection after the
  update). The "new certificate is valid" hint and `RemovePin` on Accept are adopted, with a warning sentence in the
  prompt (§1.10). The downgrade test (former test 5) is now test 5 for (E); the accepted-risk note is in §1.10.
- **R3-02 — accepted.** Payload `0x80` (legacy Opus header) plus 100 000 × `0xF8` on a 1.4.x session, on a 2 MiB
  thread; the test is said to guard T2 and the routing; the helper citation is corrected.
- **R3-03 — accepted.** `TrustInputs` with `TrustStoreLocation` and the roots; temporary stores for the existing tests;
  tests 1-10 run through `run_connection_with_deadline` against a real `127.0.0.1` listener.
- **R3-04 — accepted.** D-5 (C) recommended: known sessions kept in `VoicePath` (from the replayed `user_states`,
  `UserState`, `UserRemove`), new `IncomingOutcome::UnknownSender`; the cap of (A) as defence in depth, read from
  `max_decoders()`, `2 × cap + 2` reserved; churn no longer claimed allocation-free.
- **R3-05 — accepted.** The reason table matches rustls 0.23.48's variants; unmatched errors get a fixed sentence with
  the technical text in the details; expired and `CA:TRUE` tests added.
- **R3-06 — accepted.** The accept-any branch is gone (sentinel pin); `previous_pin` comes from the pins read before
  connecting; a verifier builder error is a connection failure; the no-roots reason has its own sentence; the
  refuse-all verifier is listed as a librumble follow-up.
- **R3-07 — accepted.** D-3 (A) recommended. No second file is needed, since R3-01 is answered without a flag; the
  file format does not change and a downgrade keeps every pin.
- **R3-08 — accepted.** `Zeroizing` guards in `drive_connection` and in the `CryptSetup` arm; librumble residuals
  listed; the IV-reply wording corrected.
- **R3-09 — accepted.** Source and counts logged; environment overrides and partial stores described; the `windows-sys`
  feature-unification rebuild replaces the "newly compiled" wording.
- **R3-10 — accepted.** STEP 9.9 lands the pin and the L1 test first, in their own commit; D-5 last.
- **R3-11 — accepted.** The `PingStats` test is dropped (no rumble-level resync scenario: the counter rule is
  librumble's and tested there by T8).
- **R3-12 — accepted.** D-6 (A) wording fixed; the two connections of a prompted first use are counted.
- **R3-13 — accepted.** "Exactly 64 ASCII hex digits, either case"; upper case and `+` tested.
- **R3-14 — accepted.** Citations fixed; upstream's own-certificate-as-CA is a listed deviation; `tempfile` note added.

Recommendations after rev. 2: D-1 (A), D-2 (E), D-3 (A), D-4 (A), D-5 (C), D-6 (A), D-7 (A), D-8 (A), D-9 (B).
