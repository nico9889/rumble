# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`rumble` is a cross-platform Mumble VoIP client (Windows/Linux/macOS) written in Rust, built on
[`librumble`](https://github.com/Mello-Bot/librumble) (a from-scratch Rust port of `libmumble`) via a
git dependency on `mumble-client`, pinned to an exact `rev` in `crates/rumble/Cargo.toml`. GUI: `gpui` + `gpui-component`. Audio I/O: `cpal`. It replaces the original Qt client's
"logic hardwired into the UI" design with protocol logic in `librumble` and application/business logic
and GUI in `rumble`.

Full architecture, design decisions, and per-STEP implementation history live in `planning/PLAN.md` and
`planning/STEP_*.md` — read `PLAN.md` at the start of any session before making design choices, it is the
authoritative, living record. This file only holds durable **code-style / Rust-idiom** guidance distilled
from real mistakes, so they aren't repeated in future STEPs — it does not duplicate architecture decisions
already in `PLAN.md`.

## Where the work is planned: read this before starting

`rumble` is one of four related repositories: `librumble` (protocol library), `librumble-bot` (bot layer on
librumble), `near` (the Mello backend, which uses librumble-bot) and `rumble` itself. Work that touches
`librumble`, `librumble-bot` or `rumble` is planned and decided **in the `near` repository**
(`https://github.com/Mello-Bot/near`), not here:

| Path in `near` | Content |
| --- | --- |
| `docs/PROGRESS.md` | Current state of every work package, open follow-ups. Read first. |
| `docs/plans/WP-L*.md`, `WP-B*.md`, `WP-R*.md` | Plans (and their reviews) for librumble, librumble-bot and rumble work packages. |
| `docs/decisions/NNNN-*.md` | ADRs, including dependency decisions (e.g. ADR-0011 crate baseline, ADR-0014, ADR-0015). |
| `docs/FOLLOW-UPS.md` | Open follow-ups, some of them on these libraries. |

Rules:

- **Before starting any work here, clone `near` next to this repository (read-only is enough) and check
  `docs/PROGRESS.md` and `docs/plans/` for a work package that already covers it.** `near`'s plans and
  decisions are the more recent ones and take priority, unless they are wrong; then raise it with the owner.
- A change that belongs at a lower layer (e.g. a connection timeout that both `rumble` and `librumble-bot`
  need) goes into `librumble` first, as a work package coordinated with the `near` sessions; the upper
  layers align afterwards, when the owner says so.
- `rumble/planning/` keeps this repository's own history (`PLAN.md`, `STEP_*.md`, `reviews/`); it does not
  replace `near`'s records for cross-repository work.

## Developing against a local librumble checkout

To change `librumble` and `rumble` side by side, clone both repositories into the same parent folder
(`librumble/` next to `rumble/`) and create an **uncommitted** `.cargo/config.toml` in `rumble/`:

```toml
[patch."https://github.com/Mello-Bot/librumble"]
mumble-client = { path = "../librumble/crates/mumble-client" }
```

The file is listed in `.gitignore` and must never be committed. Once a `librumble` change is pushed, bump
the `rev` of the `mumble-client` dependency in `crates/rumble/Cargo.toml` to the new commit and refresh
`Cargo.lock` (`cargo update -p mumble-client`). The devcontainer mounts the parent folder, so the same
patch path works inside it.

## Build disk space in cloud sessions

Cloud sessions have a small, fixed disk allowance, and Rust build output is large: one debug `target/` of
`rumble` (gpui, gpui-component, sonora, aws-lc) grows to 10-20 GB, `librumble`'s to 2-3 GB, `~/.cargo` to
about 2.5 GB. Several agents building in parallel worktrees can fill the disk. Learned on 2026-12-05:

- **Do not clean build caches routinely.** Deleting `target/debug/incremental` or running `cargo clean`
  after every build throws away the cache, and Rust rebuilds are slow. Clean only when free space on the
  disk drops below about 15 GB (check `df -h` before a long build), and then remove the largest, least
  useful target first (a finished worktree's, an old lock's).
- **Clean up what you created when the work ends:** `cargo clean` (or delete `target/`) in temporary
  worktrees, then `git worktree remove` them once their branch is merged.
- **One heavy `rumble` build at a time if possible.** Parallel agents that each need a full `rumble` build
  should limit jobs (`CARGO_BUILD_JOBS=2` on a 4-CPU machine) and, when they build the same `Cargo.lock`,
  consider one shared `CARGO_TARGET_DIR` instead of one `target/` per worktree.
- No release builds and no `cargo doc` unless the task needs them.
- The system libraries `gpui`/`cpal` need to link (see `.devcontainer/Dockerfile`) are not installed in a
  fresh cloud container; install them with `apt-get` before the first build.

## Code-style guidelines (from a full architectural review, 2026-07-29)

A cross-cutting review of `rumble` + `librumble` found the codebase already disciplined and idiomatic in
most respects (channel-over-`Arc<Mutex>` convention, `gpui::Global` used correctly instead of hand-rolled
singletons, no Qt signal/slot residue, clean typed-error boundaries on untrusted network input). The
handful of real findings are style/idiom lessons worth keeping in mind for new code — logic bugs and
architectural/UX decisions from that same review live in `planning/PLAN.md`'s STEP 8.3, not here.

- **Any type holding a secret (password, private key, token) must hand-write its `Debug` impl and redact
  the secret field — never `#[derive(Debug)]` on a struct with a plaintext `String`/`Vec<u8>` secret
  field.** Found: `identity::Identity`/`ClientCertificate` already redact their key material correctly,
  but `net::bridge::ConnectParams`/`NetCommand` derived `Debug` and left `password: Option<String>`
  unredacted right next to a properly-redacted `identity` field — an inconsistency within the same
  struct, not a deliberate choice. Grep for every struct carrying a password/token/private-key field
  before deriving `Debug` on it.
- **Buffers holding symmetric keys, nonces, or other cryptographic secret material should use
  `zeroize`/`Zeroizing`/`ZeroizeOnDrop`, as a direct dependency — not left to whatever transitive copy
  another dependency happens to pull in.** Found: `zeroize` was only ever transitively available (via
  `aws-lc-rs`), never a direct dependency of `mumble-crypto`/`mumble-client`, so OCB2 key schedules,
  voice-crypto nonces/replay-history, and identity private key bytes all relied on plain `Drop` (freed
  memory, not zeroed memory) despite the project's otherwise-careful crypto hygiene (constant-time tag
  comparison via `subtle` was already correct).
- **Any recursive or iterative walk over a tree/graph whose shape comes from an untrusted remote peer
  (e.g. the channel tree from a Mumble server) needs an explicit depth cap or must be rewritten as an
  iterative walk with its own stack — never assume the real protocol prevents pathological depth.**
  Found: `state::roster::push_channel_rows` recurses one level per channel depth with no cap; a
  malicious/buggy server sending a very deep channel chain (not even a cycle — plain depth) can stack-
  overflow the client. The cycle case itself was already handled correctly (root-only traversal makes a
  true cycle unreachable), which is *not* the same protection as a depth cap.
- **Removing an entity from a map that other entities reference by id (parent/owner/foreign-key-style)
  must also handle the entities that pointed to it — reparent, cascade-remove, or at minimum log the
  anomaly.** Never just `map.remove(&id)` and leave other entries holding a now-dangling id. Found:
  `state::roster::apply_channel_remove` removed the channel entry but left child channels' `parent` and
  users' `channel_id` pointing at nothing — no panic (lookups are `filter`s, not indexing), but silent,
  permanent dead state for the rest of the session.
- **In a real-time hot path (network packets arriving at tens per second, not just the audio callback
  itself), reuse a scratch buffer across calls instead of allocating a fresh `Vec`/`String` per packet —
  this discipline must extend to whatever feeds the audio callback, not stop at the callback's own
  boundary.** Found: the `cpal` audio callbacks themselves were already correctly allocation-free, but the
  network-thread code driving them (`decode_opus_payload`, `encode_audio_frame`, `VoiceCryptState::
  encrypt`/`decrypt`) allocated a fresh buffer on every single incoming/outgoing voice packet (50-100/s
  per active speaker) even though the owning objects (`VoiceSession`, `VoiceCryptState`) are already
  long-lived per-connection and could hold a reusable scratch buffer instead.
- **Convert an external/generated crate's types to this crate's own domain types at the module boundary,
  not several layers deeper.** Minor, but worth keeping in mind: `net::bridge::NetEvent` still carries raw
  `mumble_proto::tcp::*` types into the event enum consumed elsewhere in `rumble`, instead of converting
  right at the `librumble` boundary — narrow in practice (nothing in `ui/` ever touches it directly today)
  but the kind of thing that's cheap to get right early and only gets more annoying to fix the more call
  sites accumulate downstream.
