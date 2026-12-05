# STEP 1 — Scaffolding and first window

Status: **done**.

## What was implemented

- Cargo workspace `rumble/` separate from `librumble/`, with `crates/rumble`
  as its only member and a path dependency on
  `librumble/crates/mumble-client`.
- Local Git repository initialized (`git init`), first scaffold commit
  already present before this STEP.
- Sound assets: 34 `.ogg` files copied from Mumble's standard sound pack into
  `crates/rumble/assets/sounds/` (replacing the original Mumble set).
  `PluginMessage.ogg` remains unused for now (no plugin events to
  port, plugins are out of scope).
- GUI dependencies added to `crates/rumble/Cargo.toml`:
  - `gpui = "=0.2.2"`
  - `gpui-component = "=0.5.1"`
  - `gpui-component-assets = "=0.5.1"`
- `src/main.rs`: first working window (empty), 1024×768, title
  "rumble", via `Application::new().with_assets(Assets).run(...)` +
  `gpui_component::init(cx)`. Build and launch verified for real (see
  "Correction" below): `cargo build` produces the binary, execution stays
  alive under a real Wayland session until it is terminated, `cargo
  test` compiles and links the test target (0 tests present, expected).
- Base module layout created (stubs, one doc-comment each pointing to the
  STEP that will fill them in):
  - `src/net/mod.rs` → STEP 2 (Tokio bridge to `mumble-client`)
  - `src/audio/mod.rs` → STEP 6b (`cpal`, voice DSP)
  - `src/ui/mod.rs` → `gpui`/`gpui-component` widgets, isolated here
  - `src/state/mod.rs` → shared network/UI application state
  - `src/sound/mod.rs` → STEP 2 (`SoundEngine` via `rodio`)

## Deviations from the plan

- **Factual correction**: `PLAN.md` assumed `gpui`/`gpui-component`
  were available only as a Git dependency (pre-1.0, "pin a specific
  rev"). Direct verification (crates.io API + downloaded tarballs)
  confirmed that **both are published on crates.io**
  (`gpui 0.2.2`, `gpui-component 0.5.1`, the latter updated
  2026-02-05). Pinning is therefore done via an exact version in `Cargo.toml`
  instead of a Git rev — simpler and more reproducible. `PLAN.md` was updated
  accordingly ("Project constraints" section and summary table).
- Confirmed via downloaded source that the "simple" HTML renderer mentioned
  in the plan for the Log corresponds to `gpui_component::text::html()` (based on
  `markdown` 1.0 + `html5ever`, no `webview`/`wry` feature enabled by
  default — consistent with the project's "no WebView/JS" constraint).
- **Correction**: an initial verification of this STEP (based on `cargo
  check` + a `cargo run` truncated by a timeout of a few seconds) had
  wrongly concluded that the window had already been launched
  successfully. In reality `cargo check` does not invoke the linker and the truncated
  `cargo run` was still compiling, not running: the
  binary did not even exist on disk. Linking failed because of missing system
  libraries (`-lxkbcommon`, `-lxkbcommon-x11` — only the runtime
  `.so.0` files were present, not the `-devel` packages with the symlinks required by the
  linker). The user installed `libxkbcommon-devel` and
  `libxkbcommon-x11-devel` (Fedora 44) outside this session; with these
  present, `cargo build`/`cargo run`/`cargo test` link and work
  correctly, verified with a real launch of the binary (process alive
  past 2s, terminated explicitly, not by a crash).
- **Devcontainer added** (`.devcontainer/`, Dockerfile + devcontainer.json
  + README) to avoid having to replicate the manual installation of
  development libraries on every host machine: Debian bookworm image with
  Rust 1.93.1 (aligned with the toolchain that resolved `Cargo.lock`, not with
  `rust-version = "1.85"` — the declared MSRV of the `rumble` code alone) and
  all the Linux libraries required by `gpui` (same list documented by
  zed-industries/zed) + ALSA for `cpal` (STEP 6b). Designed for **Podman**
  (`--userns=keep-id` so as not to leave root-owned files on the host).
  It mounts the whole parent folder `mumble-voip/` (not just `rumble/`) because
  the path dependency on `librumble` lies outside the repository. Verified
  end-to-end inside the container: `cargo build`, `cargo test`, and a real
  window launch with Wayland/PipeWire passthrough (`$XDG_RUNTIME_DIR`)
  and GPU (`/dev/dri`) from the host — see `.devcontainer/README.md` for the
  Vulkan software workaround (`lavapipe`) on AMD GPUs too recent for
  bookworm's Mesa.

## Test coverage

No unit tests added in this STEP. Rationale (the "unit tests" convention
introduced in `PLAN.md` after this STEP, applied here
retroactively): the scaffold introduces no non-UI/non-hardware
logic to test — only workspace structure, dependencies and an
empty `gpui` window (`Render` with no content, no application state).
The `net`/`audio`/`state`/`sound` modules are stubs with no body. The first
testable logic will arrive with STEP 2 (connected/disconnected/error state
machine, event→audio file mapping in the `SoundEngine`).

## Open notes for the next STEP (STEP 2 — Network bridge)

- The `net` module must host a dedicated Tokio runtime (separate thread)
  that owns the `mumble-client` `Connection`, with async channels to the
  `gpui` executor (see "Project constraints" in `PLAN.md`).
- The `sound` module must introduce the `rodio`-based `SoundEngine`, on
  an output stream separate from the voice one, and wire up the first two
  events (`ServerConnected`, `ServerDisconnected`).
- No `gpui-component` feature has been exercised yet apart from
  `init(cx)`: the actual widgets (tree, HTML renderer, etc.) will arrive from
  STEPs 4/5 onwards.
