# STEP 9.10 — Server certificate verification: public certificates validate, self-signed ones stay pinned — ✅ done

Done on 2026-12-12 on work branch `wip/step-9.10` (worktree `/home/user/wip/step-9.10`, from `origin/main` `e118cd7`,
which contains STEP 9.9). Source: `WP-R03-librumble-review-alignment.md` part 1, rev. 2, accepted by the owner on
2026-12-12: §1.7, §1.8, §1.9 tasks 6-13, §1.10, the owner decisions of §1.11 (D-1 (A), D-2 (E), D-3 today's format
only, D-8 (A)) and §1.12; review `reviews/WP-R03-part1.review.md`. librumble stays at `27e057e` (STEP 9.9); no
librumble change. With this STEP, WP-R03 part 1 is done.


## Commits

| Commit | Item |
| --- | --- |
| `ac06673` refactor(net): keep CertificatePin pins in the trust store | §1.7.4, §1.7.5, task 6 |
| `04692ac` feat(net): verify server certificates inside the TLS handshake | §1.7.3, §1.7.6, tasks 7-10 |
| `ffa7cd0` feat(ui): say why a server certificate could not be verified | §1.7.3 "The dialog", D-8, task 11 |
| `28206c2` test(net): check certificate verification against a real TLS listener | §1.7.8, task 12 |
| `6f8a307` docs(planning): STEP 9.10 log, PLAN.md entry, WP-R03 part 1 done | task 13 |
| `4fbdeff` fix(net): change the trust store only after a handshake proves the key | review of STEP 9.10, findings 1-3 (§10) |
| (this commit) docs: the review fixes in this log and in WP-R03 | review finding 4 |

Each code commit was checked with `cargo test -p rumble` on its own; the two intermediate ones still carried a
dead-code warning (an API used only by the next commit), so the clippy gate ran on the last one. The rustfmt pass on
the changed lines is in the test commit.


## 1. The rule (§1.7.3, D-2 (E))

| Server | Verifier (`client_cert_tls::server_trust_config`) | Result |
| --- | --- | --- |
| a pin is stored | `tls::pin_server_certificate(pins)` | only the pinned leaf; anything else asks "Certificate changed" |
| no pin, roots | `tls::pin_or_pkix_server_certificate([], roots)` | a chain valid for the host as typed connects silently; otherwise "Untrusted certificate" with the reason |
| no pin, no roots | `tls::pin_server_certificate([sentinel])`, sentinel = 32 zero bytes | every server asks, reason "no trusted certificate authorities configured" |

*Note 2026-12-12 (STEP 9.13):* the no-pin, no-roots row now calls librumble's `tls::refuse_server_certificate`
(F-R1-10g, librumble `498caa9`) instead of the sentinel pin, and `client_cert_tls::no_roots_sentinel` is removed. The
refusal reports the presented certificate with an empty `expected()` and no PKIX error; the reason and the absent
previous pin are the same as above.

Never accept-any: a verifier builder error (for example an empty `RootCertStore`) is the connection failure
"Certificate verification could not be set up: …". The refusal happens inside the TLS handshake, before the client
certificate and before any Mumble message, so no password is sent. Tested with an identity against a server that
offers client authentication and records a presented client certificate: refused, it records none; trusted, it does
(review finding 3).

**Classification (step 4).** After a successful TLS handshake with a pinned server (the key is proven), rustls's `WebPkiServerVerifier` (same
roots) runs on `tls::peer_certificates` (leaf and intermediates) for the host. If the chain validates, the pin is
removed if it is still the stored one (`info`: "the certificate of host:port now validates; its pin was removed"); a
failure to save, or a pin changed meanwhile, is a `warn` and the pin stays. No roots: skipped.

**`presented_is_valid`.** On the refusal of a pinned server, the same verifier runs on the refused leaf alone. That
leaf is **unproven**: rustls verifies the certificate before the handshake signature, so a refusal stops the handshake
before the server has shown that it holds the key; the leaf is only bytes the peer sent (a copy of anyone's public
certificate passes this check). So the prompt says the new certificate *appears* to be publicly valid and that this is
checked when connecting, and Accept changes nothing yet: it sends `TrustDecision::RemovePin { previous }` when
`presented_is_valid`, otherwise `StorePin { pin: presented_pin, previous }`.

**Accept never writes the store (review finding 1).** The decision travels with the next attempt and is applied in
memory: `StorePin` connects with only that pin (`pin_server_certificate`) and saves it after the TLS handshake has
completed; `RemovePin` connects with the old pin **or** a chain that validates
(`client_cert_tls::pins_or_valid_config`, `pin_or_pkix_server_certificate`), and the pin is removed only by the
classification below, after the handshake, when the proven chain validates. If the attempt fails (an impostor without
the key fails at the handshake signature), the old pin stays. **Compare-and-set (finding 2):** each decision carries
the pin the prompt showed as stored (`previous`); `TrustStore::set_pin_if` changes the store only if that pin is still
the stored one, both before connecting (a stale decision opens no connection: "The trusted certificate of host:port
changed while the certificate prompt was open, so nothing was saved. Connect again to review the certificate.") and
when writing. A public leaf with intermediates is `false` for `presented_is_valid`; its pin is stored after the
handshake and the classification removes it at once.

## 2. `net::trust_store` (§1.7.4, §1.7.5, D-3) — task 6

- API on `mumble_client::tls::CertificatePin`: `pins_for(host, port) -> Vec<CertificatePin>` (zero or one),
  `accept(host, port, &pin)`, new `remove(host, port)` (writes nothing when there was no pin).
- `TrustStoreLocation` (a struct: `per_user()`, and `at(path)` for tests) replaces `TrustStore::open()` and the
  test-only `TrustStore::at`; the bridge opens the store through it.
- **Format unchanged** (owner, D-3): a TOML table `"host:port"` → exactly 64 ASCII hex digits, written in lower case,
  read in either case (`CertificatePin::from_digest(PinAlgorithm::Sha256, ..)`). Anything else — a `+` sign, 63 digits,
  librumble's `sha256:` text form, `md5:…` — marks the file damaged and moves it aside, as before. `accept` refuses a
  pin that is not SHA-256 (`SaveFailed`, `InvalidInput`); none can be built today.
- Removed: `DIGEST_LEN`, `digest_of`, `check`, the constant-time comparison (the comparison is librumble's; a pin is a
  digest of public data), and the `sha2`/`subtle` direct dependencies (`Cargo.lock`: two edges of `rumble` removed, no
  package removed: both stay transitive). `format_digest` moved to `ui/cert_trust.rs` (display only).
- Module doc rewritten for the rule.

## 3. Root store (§1.7.6, D-1 (A)) — task 7 — `net/root_store.rs`

`rustls-native-certs = "0.8.5"` (in the lock already through a wasm-only `reqwest`; now compiled for the desktop;
no package added to the lock). `process_roots()` loads once per process with `spawn_blocking` into a
`OnceLock<Option<Arc<RootCertStore>>>`, the first time `run_connection` runs. One `info` line: certificates loaded,
found, refused by `add_parsable_certificates`, load errors, and the source ("the operating system's store", or
"SSL_CERT_FILE/SSL_CERT_DIR (they replace the operating system's store)" when either is set); each load error is a
`warn`. An empty store is `None`. A partial store is used as it is.

## 4. The connection (§1.7.3 steps 1-5) — tasks 8-10 — `net/bridge.rs`, `net/client_cert_tls.rs`

- `run_connection_with_deadline` takes `TrustInputs { store: TrustStoreLocation, roots }`; `run_connection` passes
  `per_user()` and `process_roots()`. Step 1 opens the store **before** the TCP connect (fail closed, review M4) and
  keeps the pins as `previous_pin`; step 2 builds the config (above); step 3 maps `ConnectError::pin_mismatch()` to
  `NetEvent::CertificateUntrusted`; step 4 is the classification; the post-handshake digest check is gone.
- `client_cert_tls::config_for` returns a `ClientConfig`; `server_trust_config(identity, pins, roots)` and
  `TlsConfigError { Identity, Verifier }` are new (the identity text is unchanged).
- `NetEvent::CertificateUntrusted { presented_cert_der, presented_pin, previous_pin, reason: Option<UntrustedReason>,
  presented_is_valid, retry }`; `NetCommand::AcceptCertificateAndConnect` and
  `NetworkBridge::accept_certificate_and_connect` carry `TrustDecision::{StorePin { pin, previous }, RemovePin {
  previous }}`; the `command_loop` arm passes it to the next attempt (`TrustInputs::pending`) and writes nothing (§1).
  A pin that cannot be saved after the handshake ends the attempt with the store's message, before any Mumble
  message.
- `UntrustedReason` (R3-05), mapped from `mismatch.pkix_error()`:

  | rustls `CertificateError` | `UntrustedReason` | Sentence ("Why it could not be verified: …") |
  | --- | --- | --- |
  | `UnknownIssuer` | `UnknownIssuer` | it is not signed by an authority this computer trusts (for example, it is self-signed) |
  | `Expired`, `ExpiredContext` | `Expired` | it has expired |
  | `NotValidYet`, `NotValidYetContext` | `NotValidYet` | it is not valid yet (check this computer's clock) |
  | `NotValidForNameContext { expected }`, `NotValidForName` (host typed) | `NotValidForName { name }` | it was issued for another name than `<name>` |
  | `InvalidPurpose`, `InvalidPurposeContext` | `NotForServers` | it is not meant for servers |
  | `Revoked` | `Revoked` | it has been revoked |
  | any other, e.g. `Other(CaUsedAsEndEntity)` | `Unverifiable { detail }` | it could not be verified (see the certificate details); `detail` is a "Verification error" row in the accordion |
  | none, pinned server | `None` | none: "Certificate changed" says it |
  | none, no roots (sentinel) | `NoTrustedAuthorities` | this computer has no trusted certificate authorities configured |

- `main.rs` builds a `ui::cert_trust::CertificatePrompt` from the event; `ui/connection_status.rs` follows the fields.

## 5. The prompt (§1.7.3 "The dialog", D-8 (A)) — task 11 — `ui/cert_trust.rs`

- First use: headline "Untrusted certificate", body "The server at {host}:{port} presented a certificate that could not
  be verified. Review it below before trusting it.", then the reason line.
- "Certificate changed" keeps its text; with `presented_is_valid` it adds, in medium weight: "The new certificate
  appears to be issued for {host} by an authority this computer trusts; this is checked when connecting. This is normal if the server's operator moved to a public
  certificate; it is also what someone who took over the server's name would present. Accept only if you expected the
  change."
- Fingerprints: `format_digest(pin.digest())` labelled by the algorithm ("SHA-256"), unchanged for the user.
- The texts are built by `PromptTexts::new` and `reason_sentence`, pure functions with unit tests (no view tests, as
  before). The window is 520 px high instead of 440 for the new lines.

## 6. Tests and gates — task 12

`cargo test -p rumble`: 598 → **628**, all green (623 at `28206c2`, 5 more with the review fixes). `cargo clippy -p rumble --all-targets -- -D warnings`: only the
pre-existing `enum_variant_names` on `chat/model.rs:87`. `cargo fmt --check` already fails on the base; the lines this
STEP added or changed were formatted with rustfmt (defaults, edition 2021) and no touched file has more rustfmt
differences than before (`net/bridge.rs` 279 → 265 hunks, `net/trust_store.rs` 21 → 10, `net/client_cert_tls.rs`
12 → 9, `ui/cert_trust.rs` 12 → 8, `main.rs` 65 → 65, `ui/connection_status.rs` 15 → 15, `net/root_store.rs` new, 0).

Through `run_connection_with_deadline` (`net::bridge::tests::certificates`), each against a `tokio-rustls` listener on
`127.0.0.1` that records "refused in TLS" or the first two Mumble message types, with a temporary store and an `rcgen`
test CA as the only root (§1.7.8; numbers are the plan's):

| Test | Proves |
| --- | --- |
| `a_self_signed_server_asks_first_and_connects_once_accepted` | 1, 2: `UnknownIssuer`, no previous pin, server refused in TLS; Accept writes nothing; the `StorePin` attempt reaches `Version`/`Authenticate` and stores the pin |
| `a_refused_server_never_gets_the_client_certificate_or_a_message` | 1 with an identity: refused before the client certificate (the server offers client authentication and records none) |
| `a_trusted_server_gets_the_client_certificate` | the same server records the identity when the pinned server is trusted, so the refusal test can fail |
| `accepting_a_copied_certificate_whose_key_the_server_lacks_changes_nothing` | finding 1: an impostor presents a CA-valid leaf and signs with another key (custom `ResolvesServerCert`); `presented_is_valid` is `true`, yet after `RemovePin` and after `StorePin` the attempt fails with "TLS handshake failed" and the original pin is still stored |
| `a_decision_from_a_stale_prompt_changes_nothing` | finding 2: three decisions whose `previous` is not the stored pin: the stale message, store unchanged, no `accept()` |
| `accepting_a_changed_certificate_replaces_the_pin_after_the_handshake` | `StorePin` with the old pin as `previous` replaces it after the handshake |
| `a_damaged_store_fails_before_connecting` | 3: the store message, no `accept()` on the listener |
| `a_publicly_valid_certificate_connects_without_asking` | 4: no prompt, nothing stored |
| `a_pinned_server_presenting_a_publicly_valid_certificate_asks_and_accept_removes_the_pin` | 5: strict, `previous_pin` set, `presented_is_valid`, no reason; the `RemovePin` attempt connects and the pin is removed after the handshake |
| `a_pinned_server_presenting_another_self_signed_certificate_asks_changed` | the plain "changed" path, `presented_is_valid == false` |
| `a_legacy_pin_of_a_publicly_valid_certificate_is_removed_after_connecting` | 6: classification |
| `a_pinned_server_with_the_same_certificate_connects_and_keeps_its_pin` | 7 |
| `without_roots_every_unpinned_server_asks_with_the_no_authorities_reason` | 8: sentinel; `previous_pin` is `None`, not the sentinel |
| `an_expired_or_ca_certificate_gets_a_reason_of_the_table` | 9: `Expired`; `CA:TRUE` self-signed → `Unverifiable` with `CaUsedAsEndEntity` in the detail |
| `a_certificate_for_another_name_says_so` | 10: `localhost` against an IP-only SAN → `NotValidForName { name: "localhost" }` |

Units: `certificate_errors_map_to_the_reasons_of_the_table` (every row, the `…Context` variants, the no-PKIX cases);
`server_trust_config_installs_one_refusing_verifier_per_case` (pinned: mismatch without PKIX error; no pin: with one;
no roots: the sentinel); `a_verifier_builder_error_is_an_error_not_a_fallback`;
`presents_the_identity_as_a_client_certificate` now runs with the pinned verifier installed; `trust_store`: legacy
file read and matching its certificate (fixed bytes and their known SHA-256), upper case read, `+f…`/63 digits/
`sha256:`/`md5:` corrupt with a backup, lower-case write, `remove` persists, absent `remove` writes nothing,
`set_pin_if` changes the store only when the expected pin is stored, plus the
adapted old tests; `root_store`: empty or unusable → `None`, counts; `ui::cert_trust`: the texts, the reason sentences,
the fingerprint format.

**Mutation checks:** the pinned case built with `pin_or_pkix_server_certificate` (the non-strict rule) fails tests 5
and "changed"; disabling the classification fails test 6; writing the decision to the store before connecting (the
code before the review fix) fails the copied-certificate test.

## 7. Deviations from the plan

- **`sha256:` is not read** (owner, D-3 as decided): the §1.7.8 unit list still says "`sha256:…` is read"; it is tested
  as `Corrupt` instead.
- **`reason: Option<UntrustedReason>`** instead of a reason type with a "none" row: `None` is the pinned case.
- **`UntrustedReason::Unverifiable`** says "it could not be verified (see the certificate details)": the plan's
  sentence plus a pointer to where the technical text is.
- **`ui::cert_trust::open(net_bridge, CertificatePrompt, cx)`**: the event's six fields travel in one struct (eight
  arguments would trip clippy's `too_many_arguments`).
- **`TrustStoreLocation` is a struct** (`per_user()`, `at()` under `cfg(test)`), not an enum: the test-only variant
  would be dead code in the binary.
- **Accept does not write the store** (review finding 1): the plan (§1.7.3, §1.7.8 test 2) had Accept store the pin,
  or remove it, before the retry. The refused leaf is unproven, so the decision is now applied in memory to the next
  attempt and saved only after its handshake (§1). Tests 2 and 5 pass the decision to `run_connection_with_deadline`
  as `TrustInputs::pending`; `command_loop` itself always uses the per-user store and is not driven by the tests.
- **`TrustDecision` carries the pin the prompt showed** and the store changes by compare-and-set (review finding 2).
- **The "publicly valid" paragraph says "appears to be … checked when connecting"** instead of "is issued for".
- **The roots are loaded before the connect deadline starts**, once per process (the first connection only).
- **Classification and `presented_is_valid`** use `UnixTime::now()` and pass no stapled OCSP response, so a revoked
  certificate is recognized there only by the handshake's own check (the server without a pin) — not by these two.

## 8. librumble register rows (task 13; for a librumble session to add to `porting/FOLLOW-UPS.md`, not edited here)

| Item | Source | Status |
| --- | --- | --- |
| A verifier that refuses every server certificate and reports the presented one in a `CertificatePinMismatch` (or `pin_server_certificate` with an explicit "refuse all" mode), so that a client without roots and pins needs no sentinel pin of 32 zero bytes (rumble `client_cert_tls::no_roots_sentinel`) | rumble WP-R03 §1.7.3 step 2, review R3-06; STEP 9.10 | open; closed 2026-12-12 by librumble `498caa9` (F-R1-10g), used since STEP 9.13 |
| A second `CryptSetup` during the handshake overwrites the first in `HandshakeOutcome` without wiping it (`handshake.rs:329`); the overwritten key copy is freed unzeroed (rumble wipes only the copies it owns, STEP 9.9 D-7) | rumble WP-R03 §1.6, R3-08; STEP 9.9 | open |

## 9. Needs a live check (owner)

- A self-signed Murmur (default install): first connection shows "Untrusted certificate" with "it is not signed by an
  authority this computer trusts (for example, it is self-signed)"; Accept connects; reconnecting does not ask.
- Same Murmur after regenerating its certificate: "Certificate changed", both fingerprints, no "publicly valid"
  paragraph; Accept connects.
- A server with a public certificate (e.g. Let's Encrypt) reached by its DNS name: no prompt at the first connection;
  `trusted_certs.toml` gains no entry. If it was pinned before the update: no prompt, and the entry disappears after
  the first connection (`info` line in the log).
- The same public server reached by its IP address (or another name): "Untrusted certificate" with "issued for another
  name than …".
- The log line of the root store at the first connection: on Linux, macOS and Windows, a non-zero count from "the
  operating system's store"; with `SSL_CERT_FILE` set, that source.
- The prompt's layout at 480 × 520 with the reason line and with the "publicly valid" paragraph (Accept/Reject
  visible, details accordion still opens).
- Windows: the first build after this STEP rebuilds `windows-sys` once (feature unification, §1.7.6).

## 10. Review of STEP 9.10 (2026-12-12) and the fixes

An independent review of `wip/step-9.10` found one major and three minor issues, fixed in `4fbdeff` and in this log:

1. **Major — the store changed on a certificate whose key was never proven.** rustls calls `verify_server_cert`
   before the handshake signature (`rustls-0.23.48/src/client/tls13.rs:1180-1215`, `tls12.rs:885/929`), so a refused
   leaf is only bytes the peer sent. An on-path attacker could present a copy of a publicly valid certificate for a
   pinned self-signed server's name with a garbage signature; the prompt said it was publicly valid, Accept removed
   the pin before the retry, the retry failed, and the attacker's own self-signed certificate later got the milder
   first-use prompt. `StorePin` had the same flaw (a pin the attacker cannot use: denial of service and confusion).
   Fix: §1 "Accept never writes the store".
2. **Minor — `RemovePin` removed whatever pin was stored at Accept time**, not the one the prompt showed. Fix:
   compare-and-set (§1).
3. **Minor — the test server did not offer client authentication**, so the refusal test could not fail. Fix: a
   recording client verifier and a success case (§6).
4. **Minor — this log** claimed what the test did not prove and described `presented_is_valid` as if the leaf were
   proven; WP-R03 §1.7.3 and §1.10 said the same. Fixed here and in the plan.

