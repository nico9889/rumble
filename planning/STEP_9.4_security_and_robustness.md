# STEP 9.4 — Security and robustness fixes from the December 2026 architecture review

Status: **done** (implementation + automated tests; live checks on real installs and against a real server
still to be done — see "Live verification" at the bottom).

Done on 2026-12-05 on work branch `wip/core-fixes`, in parallel with the UI fixes of the same review (another
branch, `ui/` files). This STEP covers the non-UI findings of
`planning/reviews/2026-12_architecture_code_review.md`: H4 (tracked as AR-06), M4, M5, M8, M9, L1, and two
trivial upstream items from `planning/reviews/2026-12_upstream_mumble_fixes.md` (#7252, #7342). Every finding
was re-located and checked in the code first (line numbers had moved since STEP 9.2/9.3); all of them held,
with the scope notes below.

## 1. AR-06 / H4 — secrets at rest: owner-only, atomic writes (`235d7c3`)

Identity private keys (`.p12`, empty password), saved server passwords (`settings.toml`,
`FavoritePassword::Plaintext`) and the pin store were written with `std::fs::write`, so the umask applied
(usually 0644) and directories were 0755. `set_permissions`/`PermissionsExt` appeared nowhere.

New module `secure_fs`, the one place that writes these files:

- `write_private`: temp file `.<name>.tmp-<pid>-<nanos>` in the same directory, created with mode 0600
  (`OpenOptionsExt::mode`, so the content is never readable by others, not even briefly), `fsync`, `rename`
  over the target, best-effort `fsync` of the directory. Missing parents are created 0700. A rewrite replaces
  the file, so an old 0644 `settings.toml` becomes 0600 on the next save.
- `restrict_dir`/`restrict_file`: tighten an existing directory/file. Used by `IdentityStore::open` for the
  identities directory and every `.p12`/`.cert` in it (identity files are written once, never rewritten), and
  by `config_file::write_pretty_toml` for rumble's own config directory.
- Pre-existing directories that rumble did not create are never chmod-ed (a test's parent can be `/tmp`).
- `back_up_unreadable`: moves a damaged file to `<name>.bck`, or `.bck.N` if a backup exists (used by §2).

All of it is `cfg(unix)`; on Windows the per-user profile ACL applies and no explicit ACL is set (deviation
from the review's "restricted ACL on Windows").

**Not changed (owner decision AR-06a, 2026-12-05):** the OS Keychain stays opt-in for identity keys and server
passwords (`Settings::use_keychain_for_identities`/`use_keychain_for_servers` stay `false`), as already decided in
STEP 7.7 (no unrequested migration; file portability). This answers the review's ADR-5; with §1 done, the default
file storage is owner-only.

## 2. M4 — damaged TLS pin store fails closed (`65a1e21`)

`trusted_certs.toml` that failed to parse was read as an empty store: a changed certificate then looked
"first time seen" (no MITM warning), and the next Accept overwrote every other pin. Now:

- `TrustStore::open() -> Result<_, TrustStoreError>`. A missing file is an empty store. A file that cannot be
  read is `Unreadable` and left in place. A file that does not parse, or holds a value that is not a 64-hex
  SHA-256 digest (a truncated value must not silently drop one pin), is `Corrupt`: it is moved to
  `trusted_certs.toml.bck[.N]` (never overwriting an earlier backup) and reported.
- `run_connection` opens the store before the certificate check; an error ends the attempt with
  `ServerDisconnected { reason }` (shown in the chat log). The message names the backup and says that every
  server will ask again, so fingerprints must be compared.
- `accept()` returns save failures. The accept/reconnect cycle used to repeat forever when nothing could be
  persisted (no config directory, write error); now the attempt ends with the reason instead.
- Writes go through `secure_fs` (atomic, 0600), which removes the truncation cause itself.

**Deviation / open owner decision (ADR-4):** the review asks to "fail closed for previously pinned hosts".
After a corrupt file is moved aside, rumble no longer knows which hosts were pinned, so only the attempt that
detects the damage fails; later attempts start from an empty store and prompt "first time seen". The user is
told explicitly once. The stricter alternative (refuse every connection until the user repairs or deletes the
file) needs a UI way out ("reset trust store"), so it is left for the owner to decide.

## 3. M5 — no key material to list identities (`81f491d`)

`IdentityStore::list()` loaded every identity in full: for Keychain-backed identities, one blocking Keychain
read (D-Bus, or an authorisation prompt on macOS) per identity on the gpui thread, every time Settings or the
favorite dialog opened, and at startup (`ensure_default_identity`).

`StoredIdentity` is now `{ path, label }` (label = file stem, the label `load()` already gave) and `list()`
builds it from the directory listing only, sorted by path. The key is read by `load()`, at connect time, for
the one identity presented. In steady state opening Settings makes no Keychain call. What remains:

- the self-healing `migrate_all` at Settings open reads secrets only for identities/favorites stored in the
  wrong format (normally none);
- explicit user actions (connect, edit favorite, delete) still call the Keychain on the gpui thread. They are
  lazy (one or two reads, when the user asks), but not off-thread: moving them to `cx.background_spawn` needs
  restructuring `ui::server_list`/`ui::settings`, left to the UI work.

Behaviour change: a damaged identity file now appears in the list and fails at connect time with the existing
"Unable to load the identity" error, instead of being hidden. UI change: `stored.identity.label` →
`stored.label` (three lines in `ui/settings.rs`, `ui/server_list.rs`).

## 4. M9 — a self-muted user's microphone could transmit after connecting (`60440d9`)

The voice path started unmuted; the persisted mute/deafen state reached it only after `ServerConnected`
crossed to the UI thread and `SetSelfMute` came back. In Continuous/Voice mode the first pump ticks sent live
audio plus up to 250 ms buffered in the capture ring while disconnected.

- New `net::SelfAudioState { mute, deaf }`, carried by `NetCommand::Connect` and
  `AcceptCertificateAndConnect`. `NetworkBridge` remembers the last state the UI set (`set_self_mute`/
  `set_self_deaf`, seeded from the persisted settings in `main.rs` with `seed_self_audio`) and stamps it into
  every connect.
- `drive_connection` applies it before the first tick: `VoicePath::set_self_mute(mute || deaf)` (deafened
  implies muted, as in the UI), playback starts deafened if needed, the `UserState` goes to the server right
  after `ServerSync` (before the roster burst), and the capture ring is emptied with
  `audio::capture::discard_buffered` (whole frames, so stereo stays L/R-aligned).

Deviation: the review says "pass the state in `ConnectParams`". It is in the connect command instead, next to
`ConnectParams`, so its builders (`ui::server_list`, the certificate-retry `retry` value) need no change and a
retry uses the state current at the retry, not the one of the first attempt. `drive_connection`'s voice options
and this state travel together as a private `LocalVoice` (clippy `too_many_arguments`).

`main.rs` still re-sends the mute/deafen state on `ServerConnected`; that is now a harmless duplicate
`UserState`. It was left in place because the UI work is changing that handler; remove it when merging.

## 5. M8 — redacted `Debug` for password-bearing types (`048593b`)

`servers::FavoritePassword` (`Plaintext(String)`) and `servers::ParsedFavoriteUrl` (`password: Option<String>`,
from `mumble://user:pass@host`) derived `Debug`, so `{:?}` on a `Favorite`, on the whole `state::Settings`, or on
a parsed link printed the password. Both now hand-write `Debug` (`<redacted>`); `Favorite` and `Settings` keep
their derived `Debug`, which is safe once the field type redacts. A grep of every `password`/`secret`/`token`/
`key_der` field found no other derived `Debug` (`ConnectParams`, `Identity`, `ClientCertificate` already
redact; `NewFavorite` has no `Debug`).

## 6. L1 — hot-path allocations in the voice pump (`1b7d1ae`)

`VoicePath::drain_capture` allocated on every 20 ms tick (a result `Vec`, a capture scratch `Vec`, and a
`split_off` per packet). It now fills an `OutgoingFrames` owned by `drive_connection` and reused across ticks
(per-packet buffers overwritten, not reallocated), keeps its capture scratch in `VoicePath`, and slices packets
off `packet_acc` with `drain(..)`.

**Not fixed here (belongs to librumble):** the UDP encode (`encode_audio_frame`: Opus payload `to_vec`,
protobuf encode, `encrypt` into a fresh `Vec`) and the receive path (`decrypt` into a fresh `Vec`, Opus decode
into a fresh PCM `Vec`, which the jitter buffer then takes by value) allocate inside `mumble-client`. They need
`encrypt_into`/`decrypt_into`/decode-into-buffer APIs, which should be a librumble work package (the bot
benefits too). `JitterBuffer` allocates only on talk-spurt edges (`take_talking_changes`, `finished`), which is
acceptable.

## 7. Upstream #7252 and #7342 — version at startup, endpoint on connection logs (`9e01483`)

- `main.rs` logs `rumble <version> starting on <os> (<arch>)`. The default filter becomes `warn,rumble=info`
  (still overridable with `RUST_LOG`), so this line and rumble's few existing info lines (audio device
  recovery, the legacy-server notice) show by default.
- `spawn_connection` runs each connection task in a `warn_span!("connection", server = host:port, peer)`;
  `run_connection` records `peer` (the address TCP actually reached) once connected. Every setup, voice and
  disconnect line of that connection carries both. The span is at `warn` level so its fields appear under the
  default filter.

## Skipped

Nothing from the assigned list. Out of scope by assignment: H1-H3, M1-M3, M6, M7, M10, L2-L11 (UI items are in
the parallel UI branch; H1, H2, M1, M2 were already fixed in STEP 9.2/9.3).

## Test coverage

| | Baseline | After |
|---|---|---|
| `cargo test` | 514 | 534 (+20) |
| `cargo clippy --all-targets` | 1 warning (`enum_variant_names`, `chat/model.rs:87`) | the same 1 warning |

Every commit was checked with `cargo check --all-targets`; the first one has a transient dead-code warning
(`secure_fs::back_up_unreadable`, used from the second commit on). `cargo fmt --check` is not enforced (it
already failed at baseline, see STEP 9.3).

New tests, by item:

- §1 (`secure_fs`, 6): atomic rewrite leaves no temp file; 0600 files in 0700 created directories; a 0644 file
  becomes 0600 when rewritten; pre-existing directories keep their mode, `restrict_dir` tightens;
  `restrict_file`; backups never overwrite each other. `identity::store` (2): saved, Keychain-backed and
  migrated identity files are 0600; `restrict_existing` tightens old identity files and the directory but not
  unrelated files. `state::settings` (1): `settings.toml` is 0600 in a 0700 directory. Unix-only tests are
  `#[cfg(unix)]`.
- §2 (`trust_store`, 4): a corrupt store is `Corrupt`, backed up with its content, and the reopened store is
  empty; a malformed digest marks the store corrupt; `accept` without a path is `SaveFailed`; the store file is
  0600.
- §3 (`identity::store`, 1): `list()` works against a Keychain that fails every read (proving it never asks)
  and returns the file-stem label; the existing store tests now compare keys through `load()`.
- §4 (`bridge`, 2; `capture`, 1): `drive_connection` with `deaf` sends `UserState { self_mute: true,
  self_deaf: true }` right after `ServerSync`; `NetworkBridge` remembers and seeds the state;
  `discard_buffered` drops whole frames only. The existing `self_mute_suppresses_transmission_even_in_
  continuous_mode` test covers the muted `VoicePath` itself.
- §5 (`servers`, 1; `state::settings`, 1): `Debug` of `Favorite`, `FavoritePassword`, `ParsedFavoriteUrl` and
  `Settings` never contains the password and shows `<redacted>`.
- §6 (`voice`, 1): three steady-state ticks reuse the same packet buffer and keep the capture scratch's
  capacity. The existing `drain_capture` tests run through a small adapter returning the old shape.

Honest gaps: no test drives `drive_connection` with real audio endpoints, so the capture-ring flush at voice
start is covered only through `discard_buffered`, and the "no frame on the first tick while muted" claim rests
on `set_self_mute` being applied before the loop (by reading). `run_connection`'s trust-store error path needs a
TLS server and is untested (the review's proposed local-rustls integration test is still open). The `connection`
span and the startup log line are not asserted by tests. Windows behaviour of `secure_fs` (rename over an existing
file) is not tested here.

## Open owner decisions

- Keychain as the default secret store (ADR-5) — unchanged, see §1.
- Damaged pin store: fail once and start empty (current) or refuse every connection until a "reset trust store"
  action (ADR-4) — see §2.
- Windows: rely on the profile ACL (current) or set an explicit owner-only ACL.
- Default log level `warn,rumble=info` (§7) — reversible in one line if the owner prefers `warn`.

## Follow-ups for others

- UI branch: remove the now-duplicate mute/deafen re-send in `main.rs`'s `ServerConnected` handler; consider
  moving the remaining connect/edit/delete Keychain calls to `cx.background_spawn` (§3).
- librumble: a work package for allocation-free voice encode/encrypt/decrypt/decode APIs (§6).

## Live verification

- Linux and macOS: after starting the new build on an install made by an older one, `ls -l` shows
  `identities/` 0700 with `*.p12`/`*.cert` 0600, the config directory 0700, and `settings.toml`/
  `trusted_certs.toml` 0600 after any setting change / certificate accept.
- Damage `trusted_certs.toml` by hand, connect: the chat log shows the trust-store message naming the `.bck`
  file; the next connect prompts "first time seen".
- With identities in the Keychain on macOS: opening Settings shows no Keychain prompt; connecting asks once.
- Self-mute (and separately self-deafen), Continuous mode, connect to a server with a second client listening:
  nothing is heard, the mute icon is shown from the start, and unmuting transmits normally.
- `RUST_LOG` unset: the startup line shows the version; a failing connect logs lines prefixed with
  `connection{server=host:port peer=ip:port}`.
- Windows: saving settings twice works (atomic rename over an existing file).
