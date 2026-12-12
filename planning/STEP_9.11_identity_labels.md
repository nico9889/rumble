# STEP 9.11 — Readable saved identities: certificate name, email, date and fingerprint (UX-36) — ✅ done (needs a live check)

Done on 2026-12-12 on work branch `wip/ux-36` (worktree `wip/ux-36`, from `origin/main` `96e2f1a`). Source: the
owner's report of 2026-12-12 (UX-36): Settings › Identity › "Saved identities" listed each identity by its file stem
(`identity-1797081588360110581`), so an auto-generated identity and one imported from a Mumble backup could not be
told apart; the label chosen at import only went into the `.p12` friendly name. No `net/` change, no librumble change,
the `mumble-client` pin is unchanged, no new dependency.


## Commits

| Commit | Item |
| --- | --- |
| `2d9372a` feat(identity): show saved identities by certificate name, email, date and fingerprint (UX-36) | UX-36 |
| (this file) docs(planning): record STEP 9.11 | |


## 1. What a saved identity shows — `ui/settings.rs`

One row per identity, the buttons ("Use this identity", "Delete…") unchanged on the right:

```
(icon)  Alice  (active)
        (mail) alice@example.com   (calendar) Added 2026-12-12 14:19   (fingerprint) SHA-256 BA:4B:1F:9C
        identity-1797081588360110581
```

- **Line 1:** the certificate's subject Common Name (what Mumble shows as the registered user's name), in the normal
  text colour, followed by "(active)" in the success colour as before. Without a CN (or when the certificate cannot be
  read) the file stem is the name.
- **Line 2, small and muted:** what is known among the email (`subjectAltName` rfc822Name, else the subject's legacy
  `emailAddress`), "Added YYYY-MM-DD HH:MM" in the computer's time zone, and "SHA-256 " + the first 4 bytes of the
  certificate DER's SHA-256 digest, upper-case hex with colons. Each is its own item with a Lucide icon (mail,
  calendar, fingerprint), separated by spacing and wrapping as a group; no text separator (owner, 2026-12-12: no
  characters such as "·" used as separators). The line is left out when none is known.
- **Line 3, small and muted:** the file stem, so the file on disk can still be found.
- **Layout:** the text column is `flex_1` + `min_w_0` (and its parent too), the button group `flex_none`, so a long
  name or email wraps inside the row instead of pushing the buttons out (same fix as `ui/cert_trust.rs`).
- **One-line places** use `StoredIdentity::distinct_name`, "Alice (BA:4B:1F:9C)": the delete confirmation's title
  ("Delete identity “Alice (BA:4B:1F:9C)”?"), the favourite form's identity buttons and its "Use global identity
  (…)" entry (`ui/server_list.rs`). These were the only `label` uses of `StoredIdentity`.

## 2. Date: the file-name timestamp, not notBefore

The stem's number is nanoseconds since the Unix epoch, written by `IdentityStore::save` when an identity is generated
or imported, and kept by the Keychain migration (which changes only the extension). The certificate's notBefore was
not used: every certificate rumble generates has rcgen's default notBefore, 1975-01-01, so it would tell nothing
apart. The text says "Added", which is what the stem means for both kinds (an imported certificate may be older). A
file named otherwise (or a number beyond `i64`) shows no date. Formatted with `chrono` (`Local`, already a
dependency) as `YYYY-MM-DD HH:MM`.

## 3. Reading the certificate — `identity/summary.rs` (new), `identity/store.rs`, `identity/pkcs12.rs`

- `StoredIdentity` now has `file_stem` (was `label`), `summary: CertificateSummary` and `added`, filled once by
  `IdentityStore::list` / `generate` (so once per list reload: Settings open, after create/import/delete/migration, the
  favourite form's open), never per render.
- **No Keychain access:** a Keychain-backed identity's certificate is its `.cert` file (raw DER); a file-backed one's
  is read from the `.p12` with rumble's empty password (`pkcs12::read_certificate`). `p12_keystore` has no
  certificate-only reader, so for a `.p12` the key bag is decrypted in memory as by `load` (not copied out, dropped
  with the keystore); review M5's point (no Keychain round-trip or prompt per identity) holds.
- **Fallback without prompt:** an unreadable file, a file over 256 KiB, a `.p12` that needs another password, or bytes
  that are not X.509 give an empty summary; the row shows the stem (logged at debug level).
- **Untrusted input:** CN and email are cleaned of control characters, trimmed and cut to 64 characters (the last one
  "…"); x509 parsing never panics; the fingerprint is computed only for a certificate that parses.
- **Fingerprint:** `mumble_client::tls::CertificatePin::of(.., PinAlgorithm::Sha256)`, the digest the server trust
  store already uses, so no hashing crate was added. `x509-parser` was already a direct dependency
  (`mumble_compat::common_name_of`, now moved to `summary.rs` and shared).
- `secret_store::MockSecretStore` counts its operations (`MockSecretStore::counting`), and `IdentityStore::
  at_with_secrets` takes any secret store, so a test proves `list()` asks the Keychain nothing.

## 4. Tests

`cargo test -p rumble`: 628 → **639**, all green. `cargo clippy -p rumble --all-targets -- -D warnings`: only the
pre-existing `enum_variant_names` on `chat/model.rs:87`. `cargo fmt --check` still fails on `main`; the touched files
have no more rustfmt hunks than before (new code is rustfmt-clean).

| Test | Where | Proves |
| --- | --- | --- |
| `a_generated_identity_shows_its_name_email_and_fingerprint` | `identity/summary.rs` | CN, email and the 4-byte SHA-256 prefix of a `generate_identity` certificate with a `CertificateSubject` |
| `a_generated_identity_without_email_has_none` | `identity/summary.rs` | default CN "Mumble User", no email |
| `a_certificate_without_common_name_has_no_name_but_a_fingerprint` | `identity/summary.rs` | rcgen certificate with only O: no CN, fingerprint still shown |
| `bytes_that_are_not_a_certificate_give_an_empty_summary` | `identity/summary.rs` | garbage and empty input, no panic |
| `a_very_long_common_name_is_cut_and_control_characters_dropped` | `identity/summary.rs` | 500-character CN with a newline → 64 characters ending in "…" |
| `the_added_time_comes_from_the_file_stem` | `identity/summary.rs` | stem → time; other names, non-numbers, `i64` overflow, negatives → none |
| `read_certificate_returns_the_certificate_alone` | `identity/pkcs12.rs` | the `.p12` certificate; wrong password is an error |
| `list_shows_the_certificate_of_a_p12_identity` | `identity/store.rs` | file-backed identity listed with name, email, fingerprint, date |
| `list_shows_the_certificate_of_a_keychain_identity_without_asking_the_keychain` | `identity/store.rs` | `.cert` identity listed with its details; the counting mock's call count does not move |
| `list_falls_back_to_the_file_stem_when_the_certificate_cannot_be_read` | `identity/store.rs` | garbage `.p12`/`.cert`, a password-protected `.p12`, an oversized `.cert`: stem, empty summary |
| `the_identity_details_line_lists_email_added_time_and_fingerprint` | `ui/settings.rs` | the second line's order and separators, and its absence |

## 5. Deviations and limitations

- `StoredIdentity::label` was renamed `file_stem`, so no caller keeps showing the stem by accident.
- The startup check `ensure_default_identity` calls `list()` too, so each `.p12` is now decrypted once at startup
  (a few milliseconds each).
- The stem is shown as muted text rather than a tooltip (a tooltip needs a stateful element per row and is not
  reachable by keyboard).
- An identity imported before this STEP is dated by its import, not by the certificate's creation.

## 6. Needs a live check (no display here)

- Settings › Identity with an auto-generated identity and one imported from a Mumble backup: two different names (or
  the same name with different fingerprints), dates and stems; "(active)" on the right one.
- A long CN or email in a narrow Settings window: the text wraps, the buttons stay in the row.
- The delete confirmation's title and the favourite form's identity buttons show "Name (XX:XX:XX:XX)".
