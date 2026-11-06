#!/usr/bin/env bash
# Launches rumble. Historically (STEP 5.3-7.7) this script's job was bypassing missing UI for manual
# testing — a real connect dialog and identity picker didn't exist yet, so connecting to a specific
# server with a specific persistent identity meant setting `RUMBLE_AUTO_CONNECT_*` env vars read by
# `auto_connect_params_from_env`/`auto_connect_identity_from_env` in `crates/rumble/src/main.rs`.
#
# STEP 8 replaces that whole shim with real UI, so those env vars (and the two functions above) are
# gone: connect via the "Server" menu > "Connect..." (`ui::server_list`) — add a favorite once (host/
# port/username/password/identity), it's saved and reusable on every later run, same as any real
# client. Manage identities via "Settings" menu > "Settings..." > "Identity" page.
#
# This script now just launches the binary with `RUST_LOG` passthrough — kept (not deleted) as the
# per-STEP deliverable location this project's convention expects, and because `VK_ICD_FILENAMES` below
# is still occasionally needed.
#
# RUST_LOG controls debug logging (STEP 5.4) — e.g. RUST_LOG=rumble=debug for just this app's own
# logging (connection lifecycle: TCP/TLS/handshake steps, disconnect reason), or RUST_LOG=debug to
# include dependencies too. Unset defaults to "warn".
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Uncomment if running inside the devcontainer on hardware where the real Vulkan driver isn't
# recognized yet (see .devcontainer/README.md's "GPU/audio" note):
# export VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json

exec "$SCRIPT_DIR/rumble" "$@"
