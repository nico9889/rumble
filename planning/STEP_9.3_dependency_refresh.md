# STEP 9.3 — Dependency refresh: librumble 188f1da, GPUI Kit 0.12, Rust 1.100, plaintext tunnel voice — ✅ done

Done on 2026-12-05 on work branch `wip/lib-bump`, merged into `claude/festive-fermat-82mikw` together with STEP 9.2.
The `mumble-client` pin finally moved to librumble `188f1da` (librumble PR #2: the WP-L01/WP-L02 merge `3f63448` plus
a semver-compatible dependency refresh and protox 0.10), not to `3f63448` as the log below says.

Owner decisions taken for this STEP (2026-12-05):

- **Rust 1.100 for rumble** (`rust-toolchain.toml` pins `1.100.1`, workspace `rust-version = "1.100"`), accepted
  because the other libraries build with it; the fallback would have been GPUI Kit 0.6.4 on Rust 1.97.
- **GPUI stack from crates.io with exact `=` pins** (GPUI Kit `gpui-component`/`gpui-kit-assets` 0.12.0,
  `gpui-pre`/`gpui-pre-platform` 0.3.15), replacing STEP 5.9's un-pinned `git` dependencies pinned only through
  `Cargo.lock`.
- The cpal 0.18 error model also reached STEP 9.2's `audio::recovery` during the merge: `is_fatal` now classifies
  `cpal::ErrorKind` (`Xrun`, `DeviceChanged` and `RealtimeDenied` are not fatal; everything else, including
  `BackendError`, asks for a reopen).

The rest of this file is the execution log of the dependency work.


## Headline items

- **rumble now needs Rust 1.100** (blocking for anyone on the default 1.97 toolchain here). The GPUI stack
  moved to GPUI Kit 0.12 / `gpui-pre` 0.3.15, and that Zed snapshot pins Rust 1.100.0: on 1.97,
  `gpui-pre-macros` fails with the unstable `trim_prefix_suffix` feature. Every `gpui-pre` snapshot since
  0.3.6 needs at least 1.98.1. I installed `1.100.1` with rustup **next to** the default toolchain (the
  default is still 1.97) and built rumble with `cargo +1.100.1`. The devcontainer moves from
  `rust:1.95.0-slim-bookworm` to `rust:1.100.1-slim-bookworm` (the image tag exists on Docker Hub).
  If you would rather stay on 1.97, the newest combination that works is gpui-component 0.6.4 with
  `gpui-pre =0.3.5` (Zed snapshot 6916400 pins 1.97.1). I did not test that combination.
- **Tunnel voice (WP-R02 item 1 / AR-02)** is done in two separate `fix(voice)` commits, `f97c420` and
  `c24056c`. They can be cherry-picked on their own. `UdpPolicy` and `ResyncPolicy` are unchanged.
- **The `net::bridge` run that WP-L02 deferred** passes: 23/23 `net::bridge` tests, and 475/475 in the
  whole suite at librumble `3f63448`.

## Test counts and clippy

| Repo | Baseline | After |
|---|---|---|
| librumble `cargo test --workspace` | 247 (233 + 11 + 3) | 247 |
| librumble `cargo clippy --workspace --all-targets` | 0 warnings | 0 warnings |
| rumble `cargo test` | 475 | 478 (+2 tunnel tests, +1 cpal legacy host-name test) |
| rumble `cargo clippy --all-targets` | 1 warning (`enum_variant_names`, `chat/model.rs:87`), so `-D warnings` fails | the same 1 warning, nothing new |

- The rumble baseline was not `-D warnings`-clean. The project's policy (PLAN.md) is "no new clippy
  warnings", and that holds.
- `cargo fmt --check` was already failing at baseline (for example in `audio/capture.rs`), so I did not
  enforce it.
- rumble's final run used `cargo +1.100.1`. It was also run against the bumped local librumble through
  an uncommitted `[patch]`: 478/478 passed, and the patch file was removed afterwards.

## librumble

| Dependency | Old | New | Notes |
|---|---|---|---|
| lockfile (semver) | — | 43 packages | Done with the MSRV-aware resolver (`CARGO_RESOLVER_INCOMPATIBLE_RUST_VERSIONS=fallback`), so the lock still builds on the declared rust-version 1.85. Includes prost/prost-build 0.14.4→0.14.6, rustls 0.23.46→0.23.48, rustls-webpki 0.103.16→0.103.17, zeroize 1.9.0→1.9.2, opusic-sys 0.7.7→0.7.9, tokio-macros, thiserror |
| aes | 0.9.1 | 0.9.2 | Held below 0.9.4 because 0.9.3+ needs Rust 1.89 (above the workspace MSRV of 1.85) |
| bytes (manifest floor) | 1.12.1 | 1.12.2 | Matches the lock |
| protox (build-dep) | 0.9.1 | 0.10.0 | Major bump. No build.rs change; drops the duplicate logos 0.15/beef/lazy_static subtree. Aligned with near's open follow-up |
| prost / prost-build | 0.14.x | 0.14.6 | Already the latest |
| tokio / tokio-rustls / opus / getrandom / subtle / zeroize | — | kept | Already the latest. opus 0.4.0 (opusic-sys) is already what ADR-0011 asks for |
| rustls 0.24 | — | not taken | Only `0.24.0-dev` pre-releases exist |

- No public API change in mumble-client, so librumble-bot is not affected.

## rumble

| Dependency | Old | New | Notes / API changes |
|---|---|---|---|
| mumble-client (git rev) | 67c1594 | 3f63448 | No code change needed to build. The 960-byte Opus cap (WP-L01/L02) now applies: at 40 ms/192 kb/s and 60 ms/>128 kb/s, frames that the server used to drop are now delivered at a lower effective bitrate |
| crates.io lockfile (semver) | — | 269 packages | rustls 0.23.48, bytes 1.12.2, rcgen 0.14.11, arboard 3.7.0, uuid 1.29.3, sha2 0.11.3, zeroize 1.9.2, rust-embed 8.14.0. A plain `cargo update` no longer resolved, because gpui-component-assets disappeared from the git HEAD |
| scraper + ego-tree | 0.20 / 0.6 | 0.29 / 0.11 | No code change |
| base64 | 0.22 | 0.23 | No code change |
| p12-keystore | 0.3.1 | 0.4.2 | No code change. Colliding aliases are now kept with `#2` suffixes instead of being overwritten |
| toml | 0.8 | 1 | No code change. Manifest comment updated |
| keyring (exact pin) | =4.1.5 | =4.2.0 | Only the init result is now cached and exposed (`Entry::store_status`); same stores. Comment updated |
| sonora / sonora-agc2 / sonora-simd (shared rev) | 70c6736 (0.1.0) | 6f6aaa8 (0.3.0 + 2 fixes) | No code change. Behaviour changes: the VAD now matches WebRTC (probabilities used to differ by up to 0.67), the HPF runs full-band, AGC2/AEC3 are allocation-free, and flush-to-zero applies during `process_*`. Comment updated |
| rodio + cpal (exact pin) | 0.22 / =0.17.3 | 0.23 / =0.18.2 | Bumped together (rodio 0.23 only moves to cpal 0.18). Fixed the unified `cpal::Error` and by-value `StreamConfig`. The host-name spelling changed (`Alsa`→`ALSA`, `Wasapi`→`WASAPI`), so `resolve_host` now matches case-insensitively and the dropdowns map a saved name to its current spelling (`canonical_host_name`) |
| rtrb (exact pin) | =0.3.4 | kept | rodio 0.23 still uses 0.3; 0.4 would only add a second copy |
| gpui / gpui_platform | zed git 1764c2f (lock-only pin) | `gpui-pre` / `gpui-pre-platform` =0.3.15 (crates.io) | See below |
| gpui-component / gpui-component-assets | longbridge git bc174a7 | `gpui-component` =0.12.0, `gpui-kit-assets` =0.12.0 (crates.io) | Upstream became GPUI Kit. I used the latest crates.io release rather than the git HEAD (77 unreleased commits): exact pins in the manifest replace STEP 5.9's lock-only pin. The manifest comment was rewritten |
| directories, x509-parser, image, rcgen, sha2, chrono, regex, tracing, serde, uuid, rand, arboard | — | kept major | Already the latest major (semver updates are in the lock) |

### GPUI API changes fixed

- `Root::render_dialog_layer` is gone. Root now mounts the dialog, sheet, notification and tooltip layers
  itself, through a plugin registered by `gpui_component::init`, so I removed the three manual mounts.
- Multi-line text moved from `InputState` to `TextareaState`/`Textarea`, with the same `auto_grow`
  ranges. This covers the chat compose box and the private/channel message dialogs.
- The chat handler now ignores `PressEnter { shift: true }`, because GPUI Kit now binds shift-enter
  itself.
- `RenderOptions` fields became private; the code now uses `layout()` and `is_disabled()`.
- I removed rumble's own `IntoElement` impl on `SelectableTextRow`, because gpui now provides one for
  every `Element`.
- Deprecations: `on_scroll_wheel` became `on_scroll`, and `AlertDialog::overlay_closable` was removed
  (it is a no-op now).

### Tunnel voice (WP-R02 item 1, ADR-0015 D-L1/D-L9/D-L10)

- `VoicePath::encode_tunnel_frame` uses `encode_tunnel_audio_frame_into` with a reused scratch
  `BytesMut`, and shares the `frame_number` sequence with UDP. `drive_connection` encodes each frame for
  the transport it picks.
- A tunnel send refused locally is dropped, as a lost datagram would be.
- Payloads above `MAX_UDP_PACKET_SIZE` are dropped with a warning.
- Incoming `Transport::Tunnel` payloads go through `decode_tunnel_packet`. A malformed one becomes
  `IncomingOutcome::MalformedTunnelPacket` and never feeds `ResyncPolicy`.
- Two tests cover this. `encode_tunnel_frame` reuses one scratch buffer to follow CLAUDE.md's
  no-per-packet-allocation rule; the plain UDP `encode_frame` still allocates a fresh buffer per frame.

## Alignment with near's records

- **protox 0.10.0:** aligned. It closes near's PROGRESS follow-up "librumble's protox 0.9.1 vs near's
  0.10.0". When mumble-bot's pin moves to this librumble, near's `scripts/check.sh:75`
  (`assert_pin protox 0.9.1`) must be dropped.
- **opus 0.4 / opusic-sys (ADR-0011):** already in place in librumble; nothing to adapt.
- **WP-R02 tunnel fix (D-L1/D-L9/D-L10):** done exactly as the stub says. The UDP/resync policy part is
  untouched.
- **librumble-bot:** no mumble-client public API change.
- **ADR-0011's exact-pin rule for single-maintainer crates (protox, opusic-sys):** applies to near's
  manifests. librumble keeps caret requirements; that is unchanged and worth a look.

## Lockfile changes for the coordinator's final librumble rev bump

When the librumble commits are pushed, bump `mumble-client`'s `rev` in `crates/rumble/Cargo.toml` and
run `cargo update -p mumble-client`. In rumble's `Cargo.lock` this:

- moves the source of mumble-client/-crypto/-proto to the new rev;
- moves protox 0.9.1→0.10.0 and protox-parse 0.9.0→0.10.0;
- removes beef 0.5.2 and logos/logos-codegen/logos-derive 0.15.1.

Verified with the local `[patch]`: 478/478 pass. The final pin is librumble `188f1da` (see the header).

## Needs a live check (not possible here)

- **Audio (cpal 0.18):**
  - devices open on ALSA/PipeWire-ALSA, WASAPI and CoreAudio;
  - xruns are now reported through the error callback on more backends (watch for log noise);
  - a saved `audio_backend = "Alsa"` still resolves.
- **VAD (sonora):** the default `vad_threshold` under Voice mode (the VAD's output changed), and AEC/NS
  sound quality at 48 kHz.
- **High-bitrate custom quality:** 40/60 ms frames now arrive capped by the 960-byte Opus limit.
- **Tunnel voice both ways** against Murmur with UDP blocked (the approved image, ADR-0014 D20).
- **Display (GPUI Kit 0.12):**
  - every dialog opens, including those in chat pop-outs and the audio wizard, which never mounted the
    dialog layer before;
  - Root now wraps every Root window in `window_border()` with the theme background, so check
    client-side-decorated Wayland windows: resize border, shadow, maximized title-bar buttons;
  - AlertDialogs no longer close on a backdrop click;
  - Enter, Shift+Enter and Ctrl+Enter in the chat box and the message dialogs;
  - image viewer zoom with mouse wheel and touchpad;
  - icons (Lucide set) and themes.
