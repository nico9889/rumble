# Pinned to match the toolchain that resolved the committed Cargo.lock —
# workspace.package.rust-version (1.85) is rumble's own MSRV, but several
# transitive dependencies need a newer rustc to build the locked versions.
# STEP 5.9: bumped 1.93.1 -> 1.95.0 for the `gpui`/`gpui-component` git migration — `gpui`'s own
# `rust-toolchain.toml` pins exactly `1.95.0`, and its `git` HEAD uses `std::hint::cold_path`
# (stabilized only as of that version; 1.93.1 rejected it as an unstable-feature error).
# Dependency refresh: bumped 1.95.0 -> 1.100.1 for the move to GPUI Kit 0.12 / `gpui-pre` 0.3.15 (Zed
# snapshot a36d485, whose `rust-toolchain.toml` pins 1.100.0): `gpui-pre-macros` uses
# `str::trim_prefix`/`trim_suffix`, which 1.97 still rejects as unstable (`trim_prefix_suffix`).
FROM rust:1.100.1-slim-bookworm

# Linux build dependencies for gpui (same set documented by zed-industries/zed
# for building gpui/Zed on Linux), plus cpal's ALSA headers for later STEPs.
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    cmake \
    git \
    curl \
    ca-certificates \
    libasound2-dev \
    libfontconfig-dev \
    libwayland-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    libx11-dev \
    libxcb1-dev \
    libssl-dev \
    libvulkan1 \
    mesa-vulkan-drivers \
    libgit2-dev \
    && rm -rf /var/lib/apt/lists/*

# Debian's /etc/profile resets PATH for login shells, discarding the
# rust image's ENV PATH — restore it via profile.d so `bash -lc` (used by
# `devcontainer exec`) still finds cargo/rustc.
RUN echo 'export PATH="/usr/local/cargo/bin:$PATH"' > /etc/profile.d/rust-path.sh

# STEP 5.9: unlike the 1.93.1 image this replaced, `rust:1.95.0-slim-bookworm` doesn't bundle clippy —
# `cargo clippy` fails with "'cargo-clippy' is not installed for the toolchain" without this.
RUN rustup component add clippy

ARG USER_UID=1000
ARG USER_GID=1000
RUN groupadd --gid "${USER_GID}" rumble \
    && useradd --uid "${USER_UID}" --gid "${USER_GID}" --create-home --shell /bin/bash rumble

USER rumble
WORKDIR /workspace/rumble
