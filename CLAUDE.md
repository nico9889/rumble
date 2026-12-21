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

## Where the work is planned and decided

`rumble` depends only on `librumble` (protocol library); it does not depend on any project that uses
`librumble`, and none of them depends on `rumble`. `rumble`'s own plans, decisions and work logs live in
`planning/` (`PLAN.md`, `STEP_*.md`, `reviews/`, `MISSING_FEATURES.md`); `librumble`'s live in its
`porting/` directory (`STEP_*.md`, `WP-L*.md`) — read the latest `WP-L*.md` there before moving the
`mumble-client` pin.

A change that belongs at a lower layer (e.g. a connection timeout that other users of `librumble` need too)
goes into `librumble` first, as a work package recorded there; `rumble` aligns afterwards.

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

## User interface: symbols and texts (owner, 2026-12-12)

Design line: `gpui-component` (its components and its Lucide icon set; rumble vendors extra Lucide icons in
`crates/rumble/assets/icons/rumble/`, registered in `ui/assets.rs`). Audience: Mumble users on the desktop, UI text in
English.

- **No text characters as separators or decorations** in visible text: `·`, `•`, `›`, `»`, `→`, `|`, `—`, `✓`, `★`
  and the like, and no emoji in place of icons. Separate items with layout (spacing, rows, an icon per item, a tag or
  badge component); refer to a settings page in words ("in the Network settings"), not as a breadcrumb in a sentence.
  A list marker in rendered chat Markdown is content, not decoration.
- Where the graphical equivalent is not obvious with the components at hand, ask the owner instead of choosing.

## General Rust skills (BeautifulRust)

The `beautiful-rust` plugin ([BeautifulRust](https://github.com/morganlinton/BeautifulRust), MIT) adds general Rust
guidance, the same as in `near` (`near/CLAUDE.md`, "General Rust skills"). Its skills and tools are **project tools**
(owner, 2026-12-21): load the matching skill before the work in the "When" column, also for small changes, and pass this
on to sub-agents that write or review Rust.

| Skill | When | Use |
| --- | --- | --- |
| `beautiful-rust:rust-best-practices` | planning or writing Rust | Idiomatic types, APIs, errors, ownership, async and tests. |
| `beautiful-rust:rust-review` | reviewing Rust | A prioritized review where every finding cites its rule and gives a fix. |
| `beautiful-rust:rust-port` | carrying behaviour over from another implementation | Behaviour-preserving checks of a port; the plans and work logs of this repository replace the `PORTING.md` the skill writes. |

The plugin's MCP server, `beautiful-rust` in `.mcp.json`, has these read-only tools:

| Tool | When |
| --- | --- |
| `search_guidance` | Quoting or citing a Rust rule, in a plan or a review. |
| `explain_lint` | Deciding what to do about a rustc or clippy lint. |
| `get_crate_versions` | Before adding or upgrading a dependency: newest version, minimum Rust version, features. |
| `get_crate_dependencies` | Before adding a dependency: what it pulls in. Documented, but not yet offered by the server on 2026-12-21; use crates.io until it is. |

The server is hosted by the plugin's author and, unlike the plugin, is not pinned to a commit. Send it only search
phrases, lint names and public crate names, never code or details of this project. When it is not reachable, use the
skills and crates.io directly.

**Precedence.** This repository's rules win over the plugin's: this file, its plans and decisions (ADRs) and the rules
it adopts from other files, in that order. Where the plugin advises otherwise (for example `expect` with a reason, a
lint level, a new crate), follow this repository and name the conflict in the plan or the review. The plugin's clippy
configuration (`lints/` in its repository) is not part of the gate, and a crate it suggests is a dependency like any
other: the owner decides it.

**Installation.** `.claude/settings.json` declares the plugin's marketplace, pinned to one commit of its repository,
and enables the plugin. Claude Code applies it once the folder is trusted; install the plugin once per clone:

```bash
claude plugin install beautiful-rust@beautiful-rust --scope project
```

Claude Code asks once per clone to approve the server in `.mcp.json`. Cloud sessions on claude.ai take their plugins from
the account, not from this file, and reach the server only if their environment allows `mcp.beautifulrust.dev`. Moving the pin is a reviewed
change: read the plugin's diff between the two commits before committing the new `sha`.
