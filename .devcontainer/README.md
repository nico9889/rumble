# Devcontainer for `rumble`

A reproducible build environment for `rumble`, designed for **Podman**
(rootless) so that the development libraries
(`libxkbcommon-devel`, `libwayland-dev`, etc. — see
`STEP_1_scaffolding_and_first_window.md`) do not need to be installed on the host system.

## Why it mounts the parent folder

`crates/rumble/Cargo.toml` depends on `librumble` through a git dependency pinned to a `rev`
(`https://github.com/Mello-Bot/librumble`). For side-by-side development with a local checkout of `librumble`
(a **sibling** Git repository of `rumble/`, not a submodule of it), `workspaceMount` mounts the entire
parent folder of `rumble/` on `/workspace`, with `workspaceFolder` pointing at `/workspace/rumble`, so
the `../librumble` path resolves exactly as on the host.

To use the local checkout, create in `rumble/` an **unversioned** `.cargo/config.toml` file
(already in `.gitignore`):

```toml
[patch."https://github.com/Mello-Bot/librumble"]
mumble-client = { path = "../librumble/crates/mumble-client" }
```

Without this file Cargo downloads `librumble` from the `rev` given in `crates/rumble/Cargo.toml`.

## Command-line usage (without VS Code)

```sh
# from the rumble/ folder
devcontainer up --docker-path podman --workspace-folder .
devcontainer exec --docker-path podman --workspace-folder . -- cargo build
devcontainer exec --docker-path podman --workspace-folder . -- cargo test
devcontainer exec --docker-path podman --workspace-folder . -- cargo run
```

If the CLI is missing: `npx --yes @devcontainers/cli up --docker-path podman
--workspace-folder .` (no global installation required).

In VS Code / an editor with Dev Containers support, set
`dev.containers.dockerPath` to `podman` (or the equivalent for the editor in use)
because the `devcontainer.json` file does not specify an engine — it is agnostic
by spec, the choice of Podman is external to the file.

## GPU/audio: optional passthrough

The container mounts `$XDG_RUNTIME_DIR` (Wayland socket, PipeWire/Pulse) and
passes `/dev/dri` with `--device=/dev/dri`, so `cargo run` can open a
real window and produce audio using the host's graphical session — no
virtual X/Wayland server is needed.

**Noteworthy GPU note**: on very recent AMD hardware, Debian bookworm's Mesa
may not yet recognize the chip (`ERROR_INITIALIZATION_FAILED`,
log `amdgpu: unknown (family_id, chip_external_rev)`). If that happens, use the
software fallback (slower, but working — useful only to verify that the app
starts, not for performance tests):

```sh
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json cargo run
```

If the problem persists, update the `Dockerfile` base image to a
distro with a more recent Mesa.

## UID/GID and `--userns=keep-id`

The image creates a `rumble` user with UID/GID passed as build args
(default 1000). `--userns=keep-id` (a Podman flag, not supported by Docker)
maps the container's UID onto the host's, so files created inside
the container (e.g. `Cargo.lock`, `target/`) remain owned by the host
user rather than by root — if your host user does not have UID/GID 1000,
override the build args in `devcontainer.json`.

## Separate target dir for manual comparisons

If you build both on the host and in the container in the same checkout, use
different `CARGO_TARGET_DIR`s (e.g. `/tmp/container-target` in the container) so as not to
mix artifacts compiled with different toolchains/glibc.
