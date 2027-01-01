# rumble — implementation plan

`rumble` is a new cross-platform Mumble client (Windows, Linux, possibly
Mac), built on [`librumble`](../../librumble) (Rust port of
`libmumble`). It replaces the "logic hardwired into the UI" approach of the
original Qt client (`mumble/`) with a layered architecture: protocol in
`librumble`, application business logic and GUI in `rumble`.

This document came out of a `/grill-me` session (2026-07-25) and records the
decisions taken. It must be updated only if a decision is revisited in a
later grilling session — not silently during implementation.

## Project constraints

- **No plugins**: Mumble's plugin machinery (reading game memory for
  positional audio, overlay hooking) is not ported. It is too complex and
  platform-specific for a "high-performance" Rust client. Positional audio
  has a different mechanism since STEP 15: Mumble Link, a block of shared memory
  that games fill in themselves.
- **No in-game overlay**: remains permanently out of scope (requires heavy
  OS-specific hooks, DLL injection on Windows, compositor hooking on
  Linux). Replaced by the **Talking UI** (STEP 7, v1): a normal
  always-on-top window that shows only the current channel and the "who is
  talking" state — no OS hooks required.
- **GUI**: [`gpui`](https://github.com/zed-industries/zed/tree/main/crates/gpui)
  + [`gpui-component`](https://github.com/longbridge/gpui-component) as the
  widget library (tree, tabs, dock layout, and the "simple HTML" renderer
  used for the Log, exposed as `gpui_component::text::html()`). **Note
  (verified in STEP 1)**: both are published on crates.io (`gpui
  0.2.2`, `gpui-component 0.5.1`) — no git dependency needed; exact (`=`)
  pinned versions in `Cargo.toml` given the pre-1.0 phase. Isolate the use
  of `gpui-component` behind an internal `ui::` module to limit the blast
  radius of a possible future replacement.
- **Audio**: [`cpal`](https://github.com/RustAudio/cpal) for low-latency
  capture/playback on the voice path, with a custom mixer and AEC/NS/AGC via
  bindings to `webrtc-audio-processing`. Notification sounds (events, not
  voice) go through a separate path via `rodio` (see below).
- **Async runtime**: `librumble`/`mumble-client::Connection<S>` is bound to
  `tokio::io::{AsyncRead, AsyncWrite}` — it is not runtime-agnostic.
  `gpui` has its own executor, incompatible with Tokio I/O (which
  requires an active Tokio runtime to be polled). Solution: a dedicated
  Tokio runtime on separate threads, exclusively for network/voice, linked to
  the UI via async channels (`futures`/`async-channel`) read by a gpui
  `cx.spawn` task that updates the application-state `Entity`s.
- **Workspace**: `rumble/` is a **separate** Cargo workspace from
  `librumble/` (not a member of it), with `mumble-client` as a path dependency.
  This keeps `librumble` reusable as a clean library without weighing it down
  with the application's GUI/audio dependencies.
- **Repository**: `rumble/` is an independent local Git repository
  (`git init` run in STEP 1). **Every STEP must produce at least one
  commit.**
- **No changes to `mumble/`/`libmumble/`**: they remain read-only references
  for filling `libmumble` gaps/verifying behaviors to replicate — never
  modified (rule inherited from the `librumble` port).
- **Build environment**: `.devcontainer/` (added in STEP 1, uses Podman)
  provides a reproducible environment with all the system libraries
  required by `gpui`/`cpal` already installed, so that `-devel` packages
  don't have to be installed on the host system for every STEP. See
  `.devcontainer/README.md` for command-line usage
  (`devcontainer up/exec --docker-path podman`). Not mandatory — building
  directly on the host remains supported if the system libraries are already
  present — but it is the recommended way to verify build/tests
  reproducibly before every STEP commit.

## Conventions

- Every STEP that involves design choices **not already covered by this
  document** requires a dedicated `/grill-me` session before
  implementation. Purely mechanical STEPs/ones fully specified here
  can start without further grilling.
- On completing a STEP, generate
  `rumble/planning/STEP_N_<meaningful-title>.md` (same pattern as
  `librumble/porting/STEP_N.md`): what was done, deviations from the plan,
  open notes for the next STEP.
- At least one Git commit per STEP.
- **Unit tests, at least partial coverage per STEP**: every STEP must
  accompany with tests (`cargo test`) the non-UI/non-hardware logic it
  introduces. Typically testable areas: parsing/serialization,
  HTML sanitizer, Markdown engine, voice framing/crypto (`VoiceSession`),
  channel/user synchronization state machine, config/server-list
  persistence. Areas typically not testable in isolation — fine to leave
  them uncovered by unit tests: `Render`/`gpui-component` widget rendering,
  real `cpal` I/O, display/window interaction; if gpui state/`Entity` still
  needs testing, use `gpui::TestAppContext` (feature
  `test-support`) instead of opening a real window. The
  `STEP_N_<title>.md` summary must honestly state the coverage achieved:
  what is tested, what is not and why — "no non-UI logic introduced in
  this STEP" is as valid a justification as a list of written tests.
- **Debug build + launch script at the end of a STEP** (explicitly requested by the user from STEP 5.3
  onward): after clean build/test/clippy, leave an up-to-date `target/debug/rumble` and a copy of
  `scripts/run-with-certificate.sh` next to it (`target/debug/run-with-certificate.sh`) — that
  script is the source tracked in git, `target/` is not, so it must be re-copied at every STEP.
- **Language: English only** (decision taken explicitly by the user in a `/grill-me` session,
  2026-07-27): all UI-visible strings and all code comments must be written in
  English, without exceptions, from this point on — this also applies to strings/comments already
  existing in Italian in previous STEPs, to be converted when touched.
  Localization/i18n (multiple languages selectable at runtime) remains explicitly out of scope, deferred
  to a future, not yet numbered STEP. The `planning/*.md` files are written in English as well (all
  documentation is in English; changed on 2026-12-05 at the owner's request, superseding the earlier
  decision that kept them in Italian).
- **Missing parity features, discovered during a STEP** (decision taken in a `/grill-me` session
  for STEP 9, 2026-07-30): the project's stated goal is feature parity with the original Qt
  client, except for what this document explicitly excludes (plugins/overlay, global
  shortcuts in v1, etc.). If during the implementation of a STEP it turns out that the original has
  a feature related to the STEP's scope but not yet planned anywhere in this
  document, it must neither be implemented covertly nor simply ignored: it must be discussed with the user
  on the spot. If it is decided to postpone it, it must be recorded in `rumble/planning/MISSING_FEATURES.md`
  (including the reason for the deferral) instead of being lost — that file is the recovery point for planning them
  in a future STEP.

## UI/UX guidelines

Lasting decisions on how to use `gpui`/`gpui-component`, which emerged from investigating the library's vendored
source during STEP 5.1 (not assumed from external documentation) and valid for every
later STEP that touches the UI — not only for that specific step. The narrative detail of *how* these rules
were arrived at remains in `STEP_5.1_ui_polish_and_theme.md`; only the rules to
apply are kept here.

- **Colors**: never `rgb(0x...)`/literal hex for the app's chrome (backgrounds, borders, text of
  the app's own UI). Always the active theme's tokens via the `ActiveTheme` trait (`cx.theme().background`,
  `.foreground`, `.border`, `.muted`, `.accent`, `.sidebar`, etc. — the full list is
  `gpui_component::ThemeColor`). Free rendering functions (outside `Render::render`, without
  direct access to `cx`/`App`) receive the needed colors as a parameter (see `ui::chat::MessageColors`
  for the pattern) instead of hardcoding them. **Exception**: colors that come from the *content* of a
  message/data (e.g. `<span style="color">` in the chat) stay as they are — they are not app chrome.
- **Initialization**: `gpui_component::init(cx)` must be called before opening any window, and the
  top-level view of every window must be wrapped in `gpui_component::Root::new(view, window,
  cx)` — many widgets (`Input`, internal dialog/sheet/notification) assume the window root
  is a `Root` and panic otherwise (first seen with `Input` in STEP 5).
- **Light/dark theme**: `gpui_component::init` resolves the system mode only once, at startup.
  To follow it also when the user changes mode while the app is open, every top-level
  window must subscribe to `window.observe_window_appearance(|window, cx|
  Theme::sync_system_appearance(Some(window), cx))` and keep the `Subscription` alive (field
  `_subscriptions: Vec<Subscription>` on the view, pattern already in `RumbleWindow`/`ChatView`).
- **Extra themes**: `ThemeRegistry::watch_dir(path, cx, on_load)` is the only API for loading themes beyond
  the two defaults — it requires a real directory on disk (there is no way to register already
  parsed in-memory themes). The 22 built-in themes of the `gpui-component` repo (not included in the
  crates.io package) are already vendored in `crates/rumble/assets/themes/` and loaded in `main.rs`. A
  possible theme selector in the UI (STEP 9) reads `ThemeRegistry::global(cx).sorted_themes()` and applies the
  choice with `Theme::global_mut(cx).apply_config(&theme)`/`Theme::change(...)` — there is no need to reinvent
  the loading.
- **Decorated, resizable window**: `gpui_component::Root::render` *always* wraps the
  content in `window_border()`, which draws border/shadow/resize hitbox **only when
  `window.window_decorations()` is `Decorations::Client`** — with `Decorations::Server` (the default if
  `WindowOptions.window_decorations` stays `None`) nothing happens, and on environments without
  server-side decorations (observed in this project's development environment) the window appears
  completely flat, with no chrome and no way to resize it. Every top-level window that
  wants standard controls (min/max/close, drag, resize from the edges) must set
  `WindowOptions { titlebar: Some(TitleBar::title_bar_options()), window_decorations:
  Some(WindowDecorations::Client), .. }` and add `gpui_component::TitleBar::new()` as the first
  child of the view — nothing else is needed, `window_border()` activates by itself.
- **Resizable panels**: for a draggable boundary between two sections (e.g. roster/log), use
  `gpui_component::resizable::{h_resizable, resizable_panel}` instead of a fixed-width `div()` —
  it handles state/drag-handle/size constraints (`.size()`/`.size_range()` per panel) on its own.
- **Icons**: always prefer `gpui_component::IconName` (the set shipped in the library, e.g.
  `Folder`/`CircleUser`/window) when it covers the use case. Only when a suitable icon is missing (e.g.
  microphone/volume, absent from the set — verified by scanning the whole enum), vendor Lucide-style SVGs
  consistent with those already shipped (same `stroke="currentColor" stroke-width="2"` header) in
  `crates/rumble/assets/icons/rumble/`, served by `ui::assets::Assets` (a `gpui::AssetSource` that
  tries these custom paths first, then delegates to `gpui_component_assets::Assets`) — do not duplicate/fork
  the existing set, only extend it.
- **Distinguishable sections**: every panel/logical area of the UI (sidebar, toolbar, message area) must
  have an explicit visual boundary — `bg()`/`border_*_1().border_color()` with the dedicated theme tokens
  (`sidebar`/`sidebar_border`, `title_bar`/`title_bar_border`, etc.), do not leave two sections on the
  same flat background with no separation.
- **`v_flex`/columns stretch their children in width by default**: `gpui::Style::default()` has
  `align_items: None`, which behaves like `stretch` in CSS — an element with no explicit width,
  a direct child of a `v_flex` (column, cross axis = horizontal), is forced to the container's width
  (up to a possible `max_w`) instead of fitting its own content. For an element
  that must shrink to its content (e.g. a chat bubble) and then be left/right-aligned,
  wrap it in an `h_flex` (row — the default stretch only affects the cross axis, vertical in
  that case) with `justify_start()`/`justify_end()`, do not leave it as a direct child of the column.
- **`data:` URIs arriving from other Mumble clients are not "flat" base64**: `Log::imageToImg`
  of the original (`mumble/src/mumble/Log.cpp`) percent-encodes the payload and splits it every 72 characters
  with literal `\n` before embedding it. A decoder that only does `.trim()` + base64-decode fails on
  *any* real image (not just a specific format) — always percent-decode (via
  `percent-encoding`) and strip embedded spaces/newlines *before* base64-decoding; both
  operations are no-ops on an already flat URI, so they handle both the original's style
  and a plain base64 alike.
- **Dedicated widgets over hand-made primitives**: when `gpui-component` offers a widget for a
  specific use case (e.g. `avatar::Avatar` for a user image with icon/initials fallback),
  prefer it over hand-composing `img()`/`Icon` — less code, fallback behavior already correct.

## STEP — v1 (feature parity core)

### STEP 1 — Scaffolding — ✅ done (see `STEP_1_scaffolding_and_first_window.md`)
`rumble/` workspace (`Cargo.toml` workspace, `crates/rumble/`, `git init`),
dependencies `gpui = "=0.2.2"` / `gpui-component = "=0.5.1"` /
`gpui-component-assets = "=0.5.1"` pinned on crates.io, first working
window (empty, `Application::new().with_assets(Assets).run(...)`),
base module layout (`net`, `audio`, `ui`, `state`, `sound`, stubs for now).
`.ogg` assets copied into `crates/rumble/assets/sounds/` (34 files, from a
sound pack generated for Mumble with its standard sounds as the reference, softer on purpose; `PluginMessage.ogg` temporarily remains
unused, no plugin event to port). `scripts/generate_sounds.py` makes them.

### STEP 2 — Network bridge
Dedicated Tokio runtime hosting `Connection` (network + possibly voice),
async channels toward the gpui executor, base application state
(connected/disconnected/error). Introduces the `SoundEngine` (`rodio`, output
stream separate from the voice one) and wires the first events:
`ServerConnected`/`ServerDisconnected`.

### STEP 3 — Identity and certificates
Generation/storage/import of self-signed certificates, management of
multiple identities.

### STEP 4 — Channel tree & user list
Channel/user navigation UI from server sync, selection, moving between
channels. Wire sounds: `ChannelJoin(Connect)`, `ChannelLeave(Disconnect)`,
`SelfChannelJoin(Other)`, `UserJoin`, `UserLeave`, `UserRenamed`,
`SelfMute/Unmute/Deaf/Undeaf`, `OtherMutedOther`, `OtherSelfMute`,
`ChannelListeningAdd/Remove`, `UserKicked`, `YouKicked`, `YouMuted`,
`YouMutedOther`, `PermissionDenied`, `Warning`, `Information`,
`CriticalError`, `DebugInfo` (as the corresponding event becomes
available).

### STEP 5 — Log / text chat
- **HTML sanitization on receive**: same subset as the original
  client — bold/italic/color, links with a scheme allowlist (`mumble,
  http, https, gemini, ftp, clientid, channelid, spotify, steam, irc, gg,
  mailto, xmpp, skype`), images only as `data:` URIs within size limits.
  Explicit sanitizer, tested in Rust, independent of the renderer
  (`gpui-component` only receives already-validated markup).
- **Input**: two modes like the original, **no content sniffing** —
  Enter → custom Markdown engine (bold/italic/strikethrough/link/code/
  header/blockquote, port of the behavior of `Markdown.cpp`); Ctrl+Enter
  → literal HTML-escaped plain text. **Intentional deviation
  from the original**: any sequence of one or more newlines becomes a
  single `<br/>` (the original requires an empty line, i.e. two Enters, to
  get a line break — counter-intuitive behavior, not reproduced),
  preserving literal newlines in code blocks.
- **Images in the log**: never overflow — maximum width equal to the chat
  box, text wrap if it doesn't fit on one line. Clicking an image opens
  a viewer in a separate window, with chrome, at full screen size,
  with zoom and pan (deviation/fix compared to the original client, which leaves
  overflow with scrolling and message reflow).
- Sending/receiving messages, scrollback. Wire `TextMessage`,
  `PrivateTextMessage` sounds.

### STEP 5.1 — Visual/UX cleanup — ✅ done (see `STEP_5.1_ui_polish_and_theme.md`)
Intermediate step not originally planned, opened at the user's request before STEP 6 to
fix the usability of the interface produced by STEPs 1-5 (no structural layout changes).
The lasting rules that came out of it are in "UI/UX guidelines" above, to be applied to every
later STEP that touches the UI — there is no need to come back to this summary to learn them, only for the narrative
detail of how/why they were discovered. Open notes left for later STEPs: theme selector in the
UI (STEP 9), decorations/resize of the `image_viewer` window, expand/collapse of channels in the tree still
not wired.

### STEP 5.2 — Visual/UX cleanup, round 2 — ✅ done (see `STEP_5.2_ui_polish_round_2.md`)
Second intermediate step, opened after real visual verification of STEP 5.1: fix of a real bug in the decoding
of `data:` images (the original's percent-encoding/line-wrap not handled — not specific to `webp`,
any real image was affected), right/left alignment of own/others' bubbles instead of
wasting the container, timestamp pinned to the bubble edge, scroll-to-bottom button + auto-scroll
on send, deterministic username color (intentional deviation, no such algorithm exists in
the original client — verified), confirmation dialog on external links (can be disabled for the session),
mute/deaf state as an icon instead of text in the roster, user avatar (`UserState.texture`) via the
`avatar::Avatar` widget. **High-priority open note**: the window/roster icons were still invisible
in the screenshot that opened this step; the investigation (asset loading, SVG→alpha pipeline, `rust-embed`
`debug-embed` feature, `target/` contamination from a previous build on the host) did not
isolate a definitive, verifiable cause in this environment (no access to real screenshots/pixels) —
it requires visual confirmation from the user after the clean rebuild already performed in this step.

### STEP 5.3 — Shift+Enter, auto-grow compose box, launch script — ✅ done (see `STEP_5.3_shift_enter_and_launch_script.md`)
Third quick round: Shift+Enter inserts a newline instead of sending (new `InsertNewline` action with
`"shift-enter"` binding in the `"Input"` context — previously there was no binding for that
combination, which ended up behaving like plain Enter); compose box in
`auto_grow(1, 5)` mode (grows up to 5 lines then scrolls) in place of the old fixed 2-line
`multi_line(true)`; `scripts/run-with-certificate.sh` script to launch the app with a persistent-certificate
identity (via `IdentityStore`) instead of an anonymous one. **Real bug found and fixed while verifying
live**: the initial attempt to reuse the identity by label always failed (silently generating
a new identity on every run) because `IdentityStore::load` rebuilds the label from the file name, not
from the PKCS#12 alias — see the open note below.

**Process convention added at the user's explicit request**: at the end of every STEP,
leave the debug build (`target/debug/rumble`) plus a copy of the launch script
(`target/debug/run-with-certificate.sh`, copied from `scripts/`) in the build folder.

### STEP 5.4 — Connection diagnostics: password, debug log, visible disconnect reason — ✅ done (see `STEP_5.4_connection_diagnostics.md`)
Opened by two direct questions ("is `RUMBLE_AUTO_CONNECT_PASSWORD` supported?" — yes, already wired up to
`Authenticate.password`; "is there a debug log? the password doesn't seem to work" — no, no
`tracing` subscriber existed). **Real bug found, in two compounding places**: `HandshakeError::Rejected`
already carries `RejectType`/`reason` from the server, but (1) its `Display` used `{reject:?}` (raw Rust
Debug, not a user message) and (2) even that string was discarded entirely by `main.rs`
(`NetEvent::ServerDisconnected { .. }`) — a failed connection attempt was invisible, only a
disconnect sound indistinguishable from any other reason. Confirmed live (not assumed):
with `RUST_LOG=rumble=debug`, a real anonymous attempt against the real test server returns
`Reject { r#type: Some(WrongServerPw), ... }` — that server now requires a server password.

Fix: `net::bridge::describe_handshake_error` (ports the switch of `MainWindow::msgReject`,
`Messages.cpp`) replaces the raw Debug with curated text; `main.rs` now passes `reason` to the chat
(`push_system_message`, same treatment as `PermissionDenied`); `tracing_subscriber` initialized
as the first line of `main()`, filter from `RUST_LOG` (default `warn`), with a few `tracing::debug!`/
`warn!` lines in the connection lifecycle in `net::bridge.rs`. `scripts/run-with-certificate.sh`
gains `RUMBLE_PASSWORD`.

### STEP 5.5 — Third round of UI/UX feedback (8 reports) — ✅ done (see `STEP_5.5_feedback_ui_ux_round_3.md`)
List of 8 reports based on real screenshots, preceded by three dedicated investigations into `gpui`/
`gpui-component` (vendored source, read directly) to confirm the causes instead of proceeding
by trial and error. Roster padding + channel icon (folder → group, `IconName` has no suitable icon).
**Real bug confirmed**: an image wrapped in an `<a href>` (a bot linking its own thumbnail)
was discarded by the sanitizer (`collect_text_runs` did not handle an `<img>` nested in a link) —
Qt instead keeps it clickable; `Inline::Image` now carries an optional `link: Option<String>`.
**Real bug confirmed**: the "scroll to bottom" button required two clicks because `gpui`'s one-shot flag
was consumed against the current frame's height, which could be shorter than the real one if
an image was still decoding — it now writes an overscroll that `gpui`'s clamping always corrects
at the right frame. **Cause isolated** (not just hypothesized) for the unreliable double-click on channels: `gpui`'s
double-click timer on Linux uses real time at processing time, not the platform's
timestamp, and is sensitive to slow frames under software rendering — `RosterView` now keeps its
own independent timer. Real text selection/copy via dragging (explicit user choice
over a simpler "copy" button), new custom `gpui` element with geometry ported
from `gpui-component::text::inline` (not directly reusable — private scope, no support for
`<span style="color">`). Clicking a name/channel in a message header selects it in the tree.
Server events (join/leave/move/kick/ban/rename/mute/deafen/priority-speaker/…) now shown as
system messages in the chat, extending the sound classification already existing in `state::roster` with the
corresponding text from `Messages.cpp`. 164 tests total (up from 140), no new clippy warnings.

### STEP 5.6 — Fourth round of UI/UX feedback (3 reports, via `/grill-me`) — ✅ done (2/3, see `STEP_5.6_feedback_ui_ux_round_4.md`)
First explicit `/grill-me` session of the project: every ambiguous point clarified with the user before
writing code. **Images/emoji still invisible**: direct verification (temporary test) confirms that
the real HTML message provided by the user decodes perfectly in the sanitizer (WebP 64×64, 966
bytes, also confirmed outside `rumble` with Pillow) — not a parser bug. The roster's SVG icons
are instead confirmed visible by the user, isolating the problem to `gpui`'s *bitmap* compositing
pipeline (a different path from the SVG one), not solvable by reading only the code without a
display. Diagnostics added (`tracing::debug!` in `render_image`) and left as an open note
pending a live run with `RUST_LOG=rumble=debug`. **Auto-scroll on arrival**: standard chat behavior
confirmed with the user (stays pinned to the bottom only if already there, never if reading history)
— `ChatView` gains `push_incoming`/`push_system_message` which wrap
`ChatLog`'s with this check, used uniformly for user and system messages. **Subtle server
messages**: scope confirmed (all system messages, not just roster events) — new
`render_system_message`, inline "HH:MM Server: text" row with no bubble. 164 tests (no new testable
non-UI logic in this round), no new clippy warnings.

**Post-hoc cleanup (`/simplify`, after STEP 5.6b, before starting STEP 6)**: two rounds, the second at
the user's explicit request to cover all the code up to this point (not just the last
diff) — deduplicated the `ImageMime`/`gpui::ImageFormat` table (4 copies), the roster name resolution,
the sanitizer's tag→style map, `push_incoming`/`push_system_message`, the roster
sort comparators (now `sort_by_cached_key`); `User::texture` changed to `Arc<[u8]>` and the channel badge
of `ChatView::render` no longer clones the whole `Roster`; `ChatMessage` gains an explicit `is_system` field
in place of the `sender_name.is_none()` proxy. See this STEP's summary for the
full detail and for what was flagged but left unchanged.

### STEP 5.7 — Expose `ServerConfig` on the `rumble` side (`allow_html`, etc.) — ✅ done (minimal scope, see `STEP_5.6b_image_and_emoji_root_cause.md`)
Emerged while diagnosing the "invisible images/emoji" point of STEP 5.6: the original client
sends an image pasted into the chat only if the server allows it (`Global::bAllowHTML`, set by the
`ServerConfig` message — `mumble/src/mumble/CustomElements.cpp`'s `sendImagesFromMimeData`); if the
server forbids it, the *sender* silently refuses locally ("This server does not allow sending
images.") and sends nothing — invisible to any recipient, `rumble` included. `librumble` does not
decode `ServerConfig` at all today (deliberate: `mumble-client/src/message.rs`'s `Message` enum
only decodes what has been needed so far, the rest goes into `Message::Other` — see the module comment), so
`rumble` has no way of knowing whether a server allows it or not.

`librumble` side (assigned to the user, in parallel): add `Message::ServerConfig` in
`message.rs` (decoding branch next to `TextMessage`/`PermissionDenied`, proto already generated from
`librumble/proto/MumbleTCP.proto:595`).

**This STEP (`rumble` side, once the above has landed)**:
- `net::bridge.rs`: `drive_connection` forwards `Message::ServerConfig` as a new `NetEvent` (or similar).
- At least `allow_html` reaches the application state — enough for the ongoing diagnosis (confirms or
  rules out the `bAllowHTML` hypothesis for the never-visible images) and for a future UX decision (e.g.
  disabling or warning in the compose box when the server doesn't allow HTML/images, mirroring the
  original client's behavior).
- It is not necessarily required to model all the fields (`message_length`, `max_users`, etc.) in this
  STEP — only enough for the diagnosis; the other fields remain an open note for when it will
  actually be needed to apply them (e.g. truncating outgoing messages to `message_length`).

`librumble` decoded the entire message catalog (not just `ServerConfig` — see
`STEP_5.6b_image_and_emoji_root_cause.md`). Done on the `rumble` side: `net::bridge.rs` forwards
`Message::ServerConfig` as `NetEvent::ServerConfig`, with `tracing::debug!` on `allow_html` at the
point of receipt; all the other new message types (`UdpTunnel`, `BanList`, `Acl`, `QueryUsers`,
`ContextAction(Modify)`, `UserList`, `VoiceTarget`, `PermissionQuery`, `CodecVersion`, `UserStats`,
`RequestBlob`, `SuggestConfig`, `PluginDataTransmission`) remain ignored for now, no consumer.
The `bAllowHTML` hypothesis for the invisible images was ruled out anyway, directly (the message
with the image turns out to have arrived in full — see below, the real cause was in the parsing, not in the sending).

### STEP 5.6b — Invisible images/emoji: real cause found — ✅ done (see `STEP_5.6b_image_and_emoji_root_cause.md`)
Direct follow-up to STEP 5.6, unblocked by a real `debug.log` provided by the user (captured with the
`incoming text message` line added in STEP 5.6). **Image**: real cause confirmed — the bot
sends `<img src=data:...>` without quotes; `html5ever` (standards-compliant, unlike the
much more permissive Qt) absorbs the self-closing slash (`/>`) into the value of the unquoted
attribute, adding a spurious character to the base64 payload and breaking its alignment — decoding
failed silently. Fix in `decode_data_image`: retries with trailing `/` removed only as a
fallback (never unconditionally — a valid payload can legitimately end in `/`), with 2
regression tests. **Emoji**: real cause isolated but **not solvable in `rumble`** — an
explicit, commented workaround in `gpui` itself (`platform/linux/text_system.rs:424-427`, `// HACK: Prevent
crash caused by variation selectors`) silently discards any glyph that resolves to id 3 in
a font recognized as "NotoColorEmoji", collateral damage on real emoji glyphs on this system —
an upstream limit of `gpui` (pinned at `=0.2.2`), not a `rumble` bug. 166 tests total (up from 164),
no new clippy warnings.

### STEP 5.8 — Image viewer: chrome, singleton, save/copy — ✅ done (see `STEP_5.8_image_viewer_chrome_singleton_and_clipboard.md`)
`/grill-me` session on three real bugs of the STEP 5 viewer (it wasn't truly fullscreen, no
decorations/close/minimize, multiple dialogs on repeated clicks), widened with a visual reference
(Telegram) into a complete rework. **Real fullscreen** (`WindowBounds::Fullscreen`, via
`Window::toggle_fullscreen`) — a first attempt with a borderless `Windowed` window sized to the display
was corrected after live verification: Wayland does not allow a client to position its own
window at absolute coordinates (an `xdg_shell` limit, not a `gpui` one), so the window never
actually covered the screen; the assumption "real fullscreen breaks minimization" that had motivated
that choice turned out to be unfounded once the code was read (`minimize`/`toggle_fullscreen` are
independent `xdg_toplevel` requests). Decorations disabled, background
`WindowBackgroundAppearance::Transparent` (80% black backdrop), close/fullscreen/
minimize buttons drawn by us that call `Window::minimize_window`/`toggle_fullscreen`/`remove_window`
directly (verified callable from inside the window). Single recyclable viewer via
`Global<ImageViewerState>` (`WindowHandle` is `Copy`, not a reference — no violation of Rust
principles, `.update()` fails cleanly on an already-closed window). New context menu
(`gpui_component::menu::ContextMenuExt`, never used before) on an image in the chat and in the viewer, factored
into a single `ui::image_actions` module: "Save image" via the native XDG portal (`prompt_for_new_path`,
Pictures folder by default, name `image.<ext>`), "Copy image" via the new `arboard` dependency
(`gpui`'s clipboard never writes a real image mime on Linux — verified both at the published `0.2.2`
and at `git` HEAD of `zed-industries/zed`, see STEP 5.9). Zoom with trackpad pinch gesture
**not supported**, verified upstream: `gpui` binds no multi-touch gesture
protocol (neither `wp_pointer_gestures` on Wayland nor `NSEvent.magnification` on macOS, searched in the
entire source), on any backend — not solvable on the `rumble` side. Two-finger scroll zoom
(a gesture different from pinch) remains the one already handled by `on_scroll_wheel` since STEP 5.

**Post-live-verification fixes, second round** (same STEP): (1) the window always stayed as large as
the screen, the "Maximize" button only changed the transparency — cause: real fullscreen (the first fix,
above) locks resize/drag exclusively, which is not what a still-"normal" window needs; switched to
`WindowBounds::Maximized` (`Window::zoom_window`/`is_maximized`, a real
`xdg_toplevel::set_maximized`), the same mechanism as Qt viewers like Telegram — it remains an ordinary
top-level window, resizable, only visually fullscreen. The restore (non-maximized) size is now deliberately smaller than the
display (75%), not identical as in the bug — otherwise maximized/restored were indistinguishable. (2) zoom (wheel/two-finger
scroll) made the image grow from a fixed top-left corner instead of from its own center,
visibly shifting the center toward the bottom right — `zoom_around_center` (new, tested) recomputes
`pan` to keep the image's center still while the zoom changes.

**Post-live-verification fixes, third round**: (1) the image stayed shifted toward the top
left when maximized — the same asynchronous race already isolated for fullscreen (`Window::zoom()` is
confirmed by the compositor asynchronously anyway), the `centered: bool` flag could compute the
centering only once against not-yet-updated dimensions. Model changed: `pan` is no longer a
cached absolute position but an offset from the viewport center (`pan_delta`), recomputed from scratch on
every `render()` (`compute_pan`, replaces both `centered_pan` and `zoom_around_center`) — immune by
construction to any timing, and keeps the image's center still during zoom for free. (2)
the non-maximized window could be neither resized nor moved — the active zones that
`window_decorations: Client` hands over to the app were missing. Reused `gpui_component::window_border()` (the
same mechanism `Root` already gives the main window) as a direct wrapper in `ImageViewer`'s `render()`,
without switching to `Root` (it would break the `WindowHandle<ImageViewer>` recycling); the dark
background calls `Window::start_window_move()` on mouse-down (same mechanism as
`gpui_component::TitleBar`), while a drag on the image remains panning via
`cx.stop_propagation()`.

**Post-live-verification fix, fourth round — regression**: making *the whole* background draggable
(third round) broke clicking the minimize/maximize/close buttons, which were
positioned on top of it — `start_window_move()` captures the pointer for the compositor's interactive
handling, which therefore no longer delivered the mouse-up to the button. Draggable area restricted to a
top strip ([`TOP_BAR_HEIGHT`], slightly taller than the buttons), placed alongside the button row
via flexbox instead of two separate `absolute()` elements — so the two zones can never overlap
geometrically, instead of relying on stacking order.

**Post-live-verification fix, fifth round**: the buttons were still not clickable,
but only when maximized (they worked when restored). Real cause, different from the hypothesized one:
`window_border()` computes the resize zones by reading `Window::window_bounds().get_bounds()` — which for
`WindowBounds::Maximized` is **documented** (and verified in the source,
`platform.rs`'s `WindowBounds::get_bounds`) to always return the *restore* size, never the
real fullscreen one. When maximized that size (75% of the display, the same choice made in the
second round) is smaller than the real one, so clicks near the *real* screen edges —
exactly where the top-right buttons are — were mistaken for a resize attempt.
Fix: `window_border()` wraps the content only when the window is **not** maximized
(`window.is_maximized()`) — resizing by dragging the edges makes no sense when maximized anyway
(on every operating system you must restore first), so skipping the wrapper in that state
costs nothing. 174 tests total (unchanged in both of the last two fixes, no new pure logic
to test), no new clippy warnings.

**Side note, not a `rumble` bug**: when the viewer is closed, the log shows
`ERROR : window not found` (empty target). Verified in `gpui`'s source (`gpui_util-0.2.2/src/
util.rs`): it is `ResultExt::log_err()` (level `Error`, target inferred from the source file path
by looking for `"crates/"` — absent in the package downloaded from crates.io, hence the empty target) called
by the internal `on_request_frame` callback of `Window::new` (`window.rs:1017-1052`) when a frame already
requested by the compositor arrives while the window is being removed — a harmless race, handled
correctly by `gpui` itself (no crash, no state loss), just logged more loudly than
it deserves. Not preventable from `rumble` (it is internal to `Window::new`'s closures, not
exposed as a `Result` to the caller); captured in our output only because `tracing-subscriber`
0.3 enables the bridge to the `log` crate by default (`tracing-log`, already in the lockfile).

### STEP 5.9 — Migration to `git` versions of `gpui`/`gpui-component` — ✅ done, see
`STEP_5.9_gpui_git.md`. Promoted from "planned, non-blocking" to done right after STEP 6b (instead
of before 6c as originally planned only as a time limit) — the conditions had
changed (6b finished, 6c is DSP-heavy and is best done on an updated `gpui` base) and the user
confirmed the intent with a dedicated grilling session before proceeding. `gpui`/`gpui-component`/
`gpui-component-assets` are now on `git` (no `rev =` — practically impossible, see below — the real pin
is left to the committed `Cargo.lock`); new direct dependency `gpui_platform` (needed for
`gpui_platform::application()`, the replacement for `gpui::Application::new()`, removed upstream).
**Course of the migration, non-linear** (honest summary, details in `STEP_5.9_gpui_git.md`): an API
research phase (read-only, vendored source vs. `git` HEAD) before touching `Cargo.toml`, as
agreed — it found only a few real breakages (`InputEvent::PressEnter` gains a `shift` field,
`Dialog::confirm()` removed, `Entity::update` no longer fallible on strong handles, `ScrollHandle::
max_offset()` from `Size` to `Point`, `.focus()` gains a `cx` argument) against a surprisingly
stable API overall. The unexpected part was entirely at the *dependency* level, not in the
application code: an explicit `rev =` pin turned out to be impossible (a Cargo `[patch]` limit — it cannot
replace a git source with another source referring to the same URL — combined with the fact that
`gpui-component` references `gpui`/`gpui-component-assets` internally without `rev`, so Cargo
cannot unify an explicit pin of ours with that floating reference); devcontainer toolchain
to be raised `1.93.1` → `1.95.0` (`gpui`'s `git` HEAD uses `std::hint::cold_path`,
stabilized only there — exactly matching what `gpui`'s own `rust-toolchain.toml`
requires); `clippy` missing in the `1.95.0` image (explicitly added to the `Dockerfile`); a
runtime panic on first launch (`gpui_platform`'s `default = []` enables no Linux backend — nobody else
in the dependency graph does it for it, since `gpui`'s reference to `gpui_platform` with the
`wayland`/`x11` features is only a *dev-dependency* of `gpui` itself, which does not propagate downstream —
solved by explicitly requesting `features = ["wayland", "x11"]` on our direct dependency).
**Verified during the migration** (not just assumed): trackpad pinch-gesture zoom
(open note from STEP 5.8) **is now supported** — real bindings to `zwp_pointer_gesture_pinch_v1` on
Wayland and scale tracking on X11 in `gpui_linux`, plus the `magnifyWithEvent:` selector in
`gpui_macos` — a concrete gain from this migration, not just neutral; to be rewired in `rumble`
in a future STEP if the use case requires it (not done here, out of scope for a pure
dependency bump). Confirmed instead **still absent**: `write_to_clipboard` still does not offer a real image mime
on Linux (STEP 5.8 remains necessary), and the emoji workaround in `text_system.rs` does not appear
resolved (note already reported by the user, not re-verified here). Re-checked on 2026-12-12 against `gpui-pre` 0.3.15: emoji shape to Noto Color Emoji;
the earlier cause was most likely `gpui` 0.2.2 removing fonts without Latin glyphs from the font database (see the
update at the end of `STEP_5.6b_image_and_emoji_root_cause.md`); on Fedora 43+ the COLRv1 Noto is still not drawn, and the owner chose to wait for upstream zed-industries/zed#66365 rather than bundle a font or patch `gpui-pre`, re-check on each `gpui-pre` bump). Windows/macOS cross-platform
verification: source reading only (`gpui_windows`/`gpui_macos` both exist as complete backends
at the chosen commit), no automatic build/compile-check — not testable in this environment,
honestly stated. 214 tests total (unchanged, no new logic), clippy clean (apart from the
single pre-existing, untouched warning).

### STEP 6 — Voice
- **6a** (in `librumble`) — ✅ done, see `librumble/porting/STEP_9.md`: `voice::VoiceSession`,
  UDP packet framing + per-packet OCB2 crypto + Opus, transport-agnostic like `Connection`
  (it does not own the socket — `rumble` calls `encode_audio_frame`/`encode_ping`/`decode_packet`
  around its own `tokio::net::UdpSocket`). **Scope correction compared to the original
  draft**: the jitter buffer is *not* in `librumble` — it does not exist in `libmumble`/`PORTING.md`,
  in the original client it lives coupled to the playback device's clock
  (`mumble/src/mumble/AudioOutputSpeech.cpp`, Qt side) — so it remains a task for 6b, below.
- **6b** (in `rumble`) — ✅ done, see `STEP_6b_core_voice_path.md`. *Core* voice path,
  the goal was to actually hear each other — confirmed live against the real test server in both
  directions (the user heard another client through `rumble` and vice versa via PTT). Five
  phases (`net::voice::VoicePath` + UDP in `drive_connection` with a synthetic source; jitter buffer +
  mixer + real playback; microphone capture + push-to-talk; "is talking" indicator + PTT sounds +
  remaining `NetEvent`s; polish — deafen, `RUMBLE_PTT_KEY`), one commit each. Approved
  dependencies: `cpal = "=0.17.3"` (as planned) plus `rtrb = "=0.3.4"` (lock-free SPSC ring for the
  realtime capture/playback boundary — promoted from transitive, no new crate in the build graph).
  No global binding for the PTT key: `gpui` 0.2.2 has no API for global shortcuts, and
  **confirmed live** that Wayland itself does not deliver keyboard events to a window without
  focus (a platform limit, not of `rumble`/`gpui`) — global shortcuts remain STEP 12.
  **Known accepted limits, both stated in the summary**: sending via UDPTunnel-over-TCP is not
  possible — `Connection::send_raw` requires `M: prost::Message` while the tunnel payload is
  raw bytes, and `Connection` does not expose `&mut S` (*receiving* via tunnel instead works
  for free, made visible via `NetEvent::UdpStateChanged`). And no resampler: a native 48 kHz
  config is requested from the device and it fails with a clear error (the sample rates actually
  supported) if it doesn't offer it. 214 tests total (up from 174), clippy clean.
- **6c** (in `rumble`) — code complete, see `STEP_6c_voice_dsp_aec_ns_agc.md`; **live verification
  of the AEC still pending** (requires real speakers + a second client, explicitly deferred by the user
  to a future session — everything else is verified live). DSP library
  **corrected compared to the original decision**: `webrtc-audio-processing` (tonarino's C++ bindings) was
  discarded after reading its source — no VAD (the claim in the README is outdated) and
  known-broken build on Windows (no MSVC branch in the `-sys` crate's `build.rs`, upstream issue
  open since 2023) — disqualifying given the cross-platform priority. Replaced with `sonora`/
  `sonora-agc2` (pure Rust, CI covers Linux/macOS/Windows), a `git` dependency pinned to an explicit
  `rev` (unlike the `gpui` case of STEP 5.9 — here the explicit pin really works, see
  the project memory). Real VAD (WebRTC's RNN-VAD via `sonora-agc2`) + transmission mode
  `RUMBLE_TRANSMIT_MODE` (`ptt`/`voice`/`continuous`); NS+AGC on the capture path, deliberately
  in two separate stages (not a single pipeline) — a real bug found live (AGC before the VAD
  caused pumping/false positives during silence, suggested and confirmed with the user) was
  fixed by applying the gain only to the frames actually transmitted; AEC on by default
  (`RUMBLE_AEC=off` to disable it). 231 tests, clippy clean.

### STEP 7 — Talking UI — ✅ done (see `STEP_7_talking_ui.md`)
Minimal singleton window, openable/disableable from a new "Settings" menu (the first
application menu entry ever added to `rumble` — `ui::app_menu`, with `gpui_component::menu::AppMenuBar` as
an in-window fallback since `gpui`'s native OS menu renders nothing on Linux): it shows only
the users of the current channel who are actually talking right now (decided with
the user, same "decluttering" as the original — not the channel's whole roster). On/off state
persisted for the first time in `rumble` (`state::SettingsStore`, TOML). `WindowKind` for the
window, two rounds: `PopUp` (first attempt, real always-on-top only on macOS/Windows per
source, no effect on Wayland) replaced with `Floating` after the user verified live
that it did not stay on top even of the main window — `Floating` uses `xdg_toplevel::set_parent`
(a *core* `xdg_shell` request, not a wlr extension) toward the focused window, confirmed
live that the Talking UI now stays above the main window. It does **not** stay above
windows of *other* applications on Wayland/Mutter: verified with `wayland-info` that the compositor does not
advertise `zwlr_layer_shell_v1` (the only extension that would give always-above stacking), and that the original
Qt has the exact same limit on the same session (confirmed by the user himself) — a permanent
platform limit, not a `rumble` shortfall, closed as an open problem that application code cannot chase.
Four real fixes after live verification: the `PopUp`→`Floating` change
just described, missing chrome/drag/close on the Talking UI (the same mistake already fixed in STEP
5.8 for `ui::image_viewer`), the label order in the main title bar, and a pre-existing bug (never
noticed before) where closing the main window did not terminate the app if any
secondary window (Talking UI or `ui::image_viewer`) was still open — fixed once in `main.rs`
(`cx.on_window_closed` + comparison against the main window's id), not window by window. 239
tests (up from 231), clippy clean.

### STEP 7.1 — Initial identity and audio channel setup, DSP knobs — inserted via `/grill-me`
Intermediate step not originally planned, opened during the opening grilling of STEP 8: the choice
of whether to already include an identity picker in the "add favorite" form revealed that neither identity
management (backend ready since STEP 3, never wired to a UI) nor audio device selection (original STEP 9)
exist yet, and that STEP 6c's temporary env vars (`RUMBLE_TRANSMIT_MODE`,
`RUMBLE_VAD_THRESHOLD`, `RUMBLE_AEC`, `RUMBLE_PTT_KEY`) remain the only way to configure the DSP
pipeline. STEP 8 stays on hold until this step is complete; it anticipates part of the original scope
of STEP 9 (audio device selection) — that part must not be repeated when STEP 9 is tackled.

- **Identity**: silent auto-generation of an identity on first launch if `IdentityStore::list()` is
  empty — an exact mirror of the original's silent `CertWizard::generateNewCert()` (`main.cpp`), not
  a forced wizard. New "Identity" page in the settings: create, select as active (persisted,
  used by default once STEP 8 has a real connection flow), import from the original
  client's backup (`identity::mumble_compat`, ready since STEP 3), delete.
- **Audio devices**: new `audio::AudioController` (replaces the `VoiceIo`+`VoiceEndpoints` tuple
  that `main.rs` kept until now) with `set_input_device`/`set_output_device` — reopens only the affected
  `cpal` stream and injects the new end of the `rtrb` ring into the `Arc<Mutex<VoiceEndpoints>>` already
  shared with the network thread (STEP 6b), which notices nothing. "Audio devices" page: two
  Input/Output dropdowns populated from `cpal`, with "System default", persisted as device-name strings.
  **Accepted and stated limit**: if the new output device has a different channel count from the
  previous one, the active connection's `Mixer` stays sized for the old one until it
  reconnects (gone since `WP-R24-stereo.md`; no hot recalculation of the channel count) — silent audio degradation, not a
  crash, the same category of accepted limit as STEP 6b's "no resampler".
- **DSP knobs**: "Voice" page — transmission (PTT/Voice-activation/Continuous radio + PTT key field
  + VAD threshold slider, replacing the env vars), echo cancellation on/off, noise
  suppression (Off/Low/Moderate/High/VeryHigh dropdown, never exposed so far — hardcoded High), automatic
  gain control on/off + maximum gain slider (never exposed so far). Applied **live**, not only from the
  next restart.
- **Live application, without `Arc<Mutex<VoiceOptions>>`**: `net::voice::VoiceOptions` remains a plain
  value (`Copy`), passed over a channel like the other already existing `ConnectionCommand`/`NetCommand`s
  instead of shared — `NetCommand::UpdateVoiceOptions` updates the local variable that
  `command_loop` uses for every new connection, `ConnectionCommand::UpdateVoiceOptions` reaches the
  active connection (if any) exactly as `SetPushToTalk` already does today, rebuilding `DspStage`/the
  `VoicePath` fields in place. The only `Arc<Mutex<_>>` of the voice path remains that of
  `VoiceEndpoints` (STEP 6b, really shared between the `cpal` thread and the network one with an
  unpredictable lifetime — the legitimate case for `Arc` in Rust) — untouched by this step.
- **UI**: new "Settings..." entry in the existing "Settings" menu (above the "Talking UI" toggle,
  unchanged), opens a singleton window (same recyclable `WindowHandle` pattern as
  `ui::image_viewer`) based on `gpui_component::setting::Settings` (page sidebar + search included,
  never used before in this project — designed precisely for this case).
- Persistence: extends the existing `state::settings::SettingsStore` (TOML, save-on-change), same pattern
  as STEP 7.

### STEP 7.2 — Conversion of Italian UI strings to English
- All the Italian strings remaining in `ui/` converted to English (page/group/field titles,
  button labels, error messages, tooltips, dialog text) in `settings.rs` (STEP 7.1),
  `talking_ui.rs` and `app_menu.rs` (STEP 7), `chat.rs` (external link confirmation dialog, STEP 5.2) — no
  behavior change, no tests added/removed (244 unchanged), only asserts already present on
  those strings to be updated if there were any (none found).
- Added optional name and email to identity generation, mirroring the original `CertWizard`
  (`SelfSignedCertificate.cpp`/`Cert.cpp`): `identity::generate_identity` now takes a second
  parameter `CertificateSubject { common_name, email }`, separate from `label` (which remains the
  bookkeeping name on the rumble side, never written into the certificate). Empty/absent Common Name falls back to
  `"Mumble User"` like the original; a non-empty email (after trim) ends up as an RFC822
  `subjectAltName` (`rcgen::SanType::Rfc822Name`), validated first with a dedicated function that replicates
  `(^$)|((.+)@(.+))` — a clear error (`IdentityError::InvalidEmail`) instead of an rcgen error
  opaque one. All call sites updated (`IdentityStore::generate`, the two uses in `main.rs`, the tests in
  `pkcs12.rs`/`client_cert_tls.rs`). The "Create new identity" button in `ui/settings.rs` now opens a
  dialog (`window.open_dialog`, same pattern as `chat.rs::handle_link_click`) with two optional `Input`s
  (Name/Email) before generating. Added `x509-parser` as a dev-dependency (already
  resolved transitively via `p12-keystore`, no new crate in the graph) to inspect CN/SAN
  in the tests. Tests: 8 new in `identity::generate` (default CN, explicit CN, SAN absent/present,
  invalid email rejected before rcgen) — 249 total, all green; clippy clean (only the
  pre-existing warning on `CodeBlock`).
- Added a second "Import from file..." button on the Identity page, next to "Import from
  Mumble backup" (which remains limited to the single path auto-detected by `find_official_backup()`):
  it opens `gpui`'s native file picker (`cx.prompt_for_paths`, the same XDG portal already used by
  `ui::image_actions` for saving — `PathPromptOptions` in this version of `gpui` has no
  extension filter, so it accepts any file; `identity::pkcs12::read` fails cleanly anyway
  on a non-PKCS12 file, accepted degradation). Mirrors the original's `CertWizard::on_qpbImportFile_clicked`
  (`mumble/src/mumble/Cert.cpp`): PKCS#12 only, no PEM path exists either there or in
  `rumble`. Reuses the already existing `identity::import_official_backup` (not specific to the
  auto-detected backup, only never called so far with an arbitrary path) trying the empty password first
  (same convention as the backup button), and only if it fails opens a password-request dialog
  (same `window.open_dialog` pattern as "Create new identity"/`chat.rs::handle_link_click`) to
  retry once. New auto-generated label `imported-<file name>` (pure function
  `default_label_for_path`, tested). No new non-UI logic apart from that function — the rest is
  UI wiring on top of functions already tested in `mumble_compat.rs`/`pkcs12.rs`. Tests: 3 new in
  `ui::settings` (default_label_for_path) — 252 total, all green; clippy clean (only the
  pre-existing warning on `CodeBlock`).
- Replaced the free-text "Push-to-talk key" field (`SettingField::input`, a hand-typed `String` —
  error-prone, no validation, no modifier support) with a real capture
  widget: new reusable module `ui::keystroke_capture` (`KeystrokeCapture`, an `Entity` with its own
  `FocusHandle`) — "Record" button -> focus + `App::intercept_keystrokes`, the first non-Escape key
  intercepted (with its current `Keystroke.modifiers`) becomes the captured combination, "Esc"
  cancels and restores the previous value; a permanent `on_focus_out` subscription (registered
  only once at creation, not per recording session) cancels the recording even if the
  focus moves elsewhere without pressing anything — otherwise the interception (which is global
  to the app, not scoped by focus) would stay attached forever and hijack every future key
  in any window. No multi-key/sequence recording (unlike Zed's
  `keystroke_input.rs`, used only as a technical reference, never vendored): a single
  key+modifiers, exactly what PTT needs. New on-disk representation:
  `state::KeyCombo { key: String, modifiers: gpui::Modifiers }` (dedicated module `state::key_combo`,
  not inside `settings.rs`, because the future Shortcuts page will hold more than one) — `gpui::Modifiers`
  reused as is (already `Serialize`/`Deserialize` with `#[serde(default)]` per field). `Settings::
  ptt_key` changes from `String` to `KeyCombo` (a pre-STEP-7.2 `settings.toml` with the old string format
  fails to parse and falls back to defaults, the same degradation that already exists for any
  corrupted file). `RumbleWindow::on_key_down`/`on_key_up` now compare via `KeyCombo::matches` (case-insensitive
  key + exact modifier equality) instead of just the key name — the no-modifier case (STEP 7.1 default,
  `"f8"`) behaves exactly as before. Known limit documented inline: if the combination has modifiers and the
  user releases the modifier before the main key, the key-up no longer matches and PTT may stay
  "stuck" until the key is pressed and released again — not solved (it would require a "PTT active"
  state that this window does not already keep), the no-modifier case doesn't suffer from it. What is pure was tested: `state::key_combo`
  (default, case-insensitive match, match rejects different/missing modifiers, TOML round-trip) and
  `ui::keystroke_capture::format_combo` (readable formatting, "Not set", fixed modifier order,
  single key uppercase, symbol keys unchanged, platform label per `platform`) — the actual
  recording (focus/intercept) is not tested, the same exemption declared for every other
  `gpui` widget in this project. Tests: 15 new (6 in `state::key_combo`, 6 in
  `ui::keystroke_capture`, 3 updated in `state::settings` for the new type plus 1 new for a
  combo with modifiers) — 264 total, all green; clippy clean (only the pre-existing warning on
  `CodeBlock`).
- Moved the push-to-talk capture field from the "Voice" page to a new dedicated "Shortcuts"
  page in the settings (`ui/settings.rs`), mirroring the structure of the original Mumble client
  (`MainWindow.cpp`/`GlobalShortcut.cpp`: `GlobalShortcutType::PushToTalk` is registered through the
  same general mechanism as every other bindable action, on a separate "Shortcuts" page —
  the "Audio" page there has no key-binding field). `rumble` does not yet have a
  general per-action shortcut framework (mute/deafen remain toolbar-only, not bindable) — the new
  page for now contains only the one binding that already exists, the `KeystrokeCapture` widget reused
  as is (no change to its API nor to `state::key_combo`/the matching in
  `RumbleWindow::on_key_down`/`on_key_up` of `main.rs`, verified by reading). New
  vendored icon `keyboard.svg` (Lucide style, no `IconName` variant covers the
  keyboard/shortcuts concept, verified on the full enum) in `crates/rumble/assets/icons/rumble/`.
  No new non-UI logic, only a page reorganization plus reuse of the widget already tested
  by the previous agent — 264 tests unchanged, all green; clippy clean (only the
  pre-existing warning on `CodeBlock`).
- Made the receive jitter buffer margin configurable, mirroring the original's `Settings::iJitterBufferSize`
  (slider 1-5 in 10ms units, `AudioOutput.ui:232-259`, which in the original only floors the
  *minimum* of Speex's adaptive jitter buffer — `AudioOutputSpeech.cpp:134-136`). `rumble`'s jitter buffer
  is a custom implementation (not Speex, `audio::jitter::JitterBuffer`): `JitterConfig` now has
  a constructor `new(target_samples)` (the `Default` remains `JITTER_TARGET_SAMPLES`, 40ms, unchanged)
  that sets only the *initial* target — the adaptation on underrun (`fill_residual`, already existing)
  stays identical, capped at `JITTER_MAX_TARGET_SAMPLES`. New field `VoiceOptions::
  jitter_buffer_margin_ms: u32` (default 40, range 10-50 like the original) — read only by
  `VoicePath::start` (new connection), deliberately ignored by `VoicePath::update_options`: unlike
  `dsp`/`vad` (zero-cost rebuild) the jitter buffer is long-lived per-connection state, no sensible
  "rebuild from scratch" mid-call — the same "applies from the next connection" precedent already
  accepted for the channel mismatch of `AudioController::
  set_output_device` (STEP 7.1). Persists inside the existing `Settings::voice_options` (no
  dedicated setter, same pattern as `aec_enabled`/`ns_level`/`agc_max_gain_db`: a single `set_voice_options`
  for all DSP fields). New `NumberInput` field "Jitter buffer margin (ms)" on the "Voice" page
  (`ui/settings.rs`, new group "Receive buffering", 10-50ms step 10), which persists and still sends
  the update to `net_bridge` like every other field (it reaches `update_options`, which silently ignores it
  on an already active connection — inline comment explaining it). Tests: 1 new in
  `audio::jitter` (custom initial target honored by `JitterConfig::new`), 2 updated in
  `state::settings` (default 40ms, persistence via `voice_options`) — 265 total, all green;
  clippy clean (only the pre-existing warning on `CodeBlock`).
- Exposed the three quality/latency presets of the original client (`AudioWizard::on_qrbQualityLow/Balanced/
  Ultra_clicked`, read-only, `AudioWizard.cpp:742-764`: Low 16000bps/60ms, Balanced 40000bps/20ms —
  the behavior hardcoded so far —, Ultra 72000bps/10ms) plus `Custom` (free bitrate/frame duration) and
  the "Allow low delay mode" checkbox (default on, `AudioInput.cpp:228-246`: moves the `Encoder` from
  Voip/Audio to RESTRICTED_LOWDELAY only above 64000bps). New `net::voice::QualityPreset`
  (`Serialize`/`Deserialize` like `TransmitMode`/`NsLevel`) and four fields on `VoiceOptions`
  (`quality_preset`, `custom_bitrate_bps`, `custom_frame_duration_ms`, `low_delay_mode`), persisted
  inside the existing `Settings::voice_options` without a dedicated setter (same pattern as
  `jitter_buffer_margin_ms`). Variable packetization on the send side: `VoicePath::drain_capture` no
  longer sends one packet for every `FRAME_SAMPLES` (20ms) chunk from `CaptureDrain`/`DspStage` (which
  remain unchanged, always at a fixed 20ms granularity — `suppress_noise`/`apply_gain` have a
  `debug_assert!` on that length) but accumulates the chunks already processed by DSP into a new
  buffer `VoicePath::packet_acc`, from which it extracts exact slices of `packet_samples` (the connection's
  packet duration): an integer multiple of the 20ms granularity for Low (three chunks -> one 60ms packet) or a
  divisor of it for Ultra (one chunk -> two 10ms packets) — the same generic mechanism for any
  Custom value valid for Opus (10/20/40/60ms; 30/50ms are not valid Opus frame sizes, normalized
  to the nearest by `normalize_frame_duration_ms`). The end-of-PTT terminator now pads up to
  the whole packet duration (no longer fixed at 20ms): both any <20ms tail of `capture_drain` and
  whatever remains in `packet_acc` are zeroed up to `packet_samples` and sent as a single terminator
  packet. `frame_number` now advances by `VoicePath::frame_number_step` (derived from the packet
  duration in tenths of a second) instead of the fixed constant `audio::FRAME_NUMBER_STEP`, which becomes
  `#[cfg(test)]` (no longer read by any production path). **Deviation from the brief declared, later
  partially resolved**: bitrate/preset should apply live like the other DSP knobs of
  STEP 7.1, but initially `mumble_client::voice::VoiceSession` (read-only,
  `librumble/crates/mumble-client/src/voice.rs`) owned its `Encoder` as a private field without
  any accessor — confirmed by reading the source, not an assumption. **Update**: at the
  explicit request (handoff to a dedicated agent on the `librumble` side, parallel work by the user), `librumble`
  added `VoiceSession::set_encoder_bitrate`/`set_encoder_preset` (two targeted pass-throughs to
  `Encoder::set_bitrate`/`set_preset`, not a raw accessor — consistent with the precedent already in that file
  for `VoiceCryptState`, never exposed raw). Verified (not just declared) independent of the OCB2
  crypto state: `crypt`/`encoder`/`decoders` are independent fields in `VoiceSession`, and a new test
  on the `librumble` side changes bitrate+preset mid-session confirming that the encryption IV remains intact
  and that a frame encoded after the change still decrypts/decodes — the original concern about the
  OCB2 nonce only concerned rebuilding *the entire session*, never the in-place mutation
  of the encoder. `VoicePath::update_options` now calls both new methods: bitrate/preset (and therefore
  the Voip/Audio/LowDelay choice) **apply live**, even mid-call. **Remains
  not applicable live, for a different reason not solvable from `librumble`**: `custom_frame_duration_ms`
  (packet duration/packetization) — it was never an `Encoder` limit, it only drives `VoicePath`'s own
  bookkeeping (`packet_samples`/`frame_number_step`, computed once in
  `start` and used to accumulate `packet_acc`); changing it mid-call requires `VoicePath` itself
  to be able to re-derive those values and re-slice what has already been accumulated at the old duration — a redesign
  of `VoicePath`, not a missing accessor. Declared practical effect: switching from Low to Ultra live
  changes bitrate/application-mode immediately but the packets stay at the previous duration (e.g. 60ms) until
  reconnection, not the 10ms that Ultra provides. New integration test
  (`update_options_hot_applies_bitrate_and_preset_without_breaking_encoding`, a real
  client→server round trip) proves that the encoder keeps working after the mid-session change, not just that the
  wiring compiles. New "Quality & latency" group on the
  "Voice" page (`ui/settings.rs`): preset dropdown, two `NumberInput`s for bitrate/frame duration (always visible,
  same "always show" precedent as the VAD threshold field — meaningful only under `Custom`, the other
  presets silently override them) and a switch for "Allow low delay mode". Tests: 10 new in
  `net::voice` (pure functions `effective_bitrate_and_frame_ms`/`resolved_preset` for the three fixed presets,
  `Custom`, 30/50ms normalization; bitrate/preset wiring on a real `Encoder` via `bitrate()`/
  `preset()` of `codec.rs`; Low/Ultra packetization in `drain_capture`, including the terminator
  padding; `frame_number_step` verified with a real `send_frame`; `update_options` verified
  not to touch packetization), 2 updated in `state::settings` — 275 total, all green;
  clippy clean (only the pre-existing warning on `CodeBlock`).

- Exposed the audio backend selection (the `cpal` "host"), cross-platform, without adding JACK
  (explicitly rejected by the project owner — superseded by PipeWire on modern Linux,
  already reached transparently by `cpal`'s existing ALSA host through the
  `pipewire-alsa`/`pulseaudio-alsa` compatibility plugins; no separate PipeWire/PulseAudio host exists in
  `cpal` 0.17.3 on Linux, only Alsa — no new dependency/feature added). `audio::device`
  gains `available_host_names()` (from `cpal::available_hosts()`) and `resolve_host(Option<&str>)`
  (`None` = default/only host, otherwise look up by name among the available hosts — a name not
  found is an explicit `AudioError::HostNotFound`, never a silent substitution, the same principle
  already applied to device lookup by name); all device enumeration/lookup functions
  (`list_input_device_names`, `list_output_device_names`, `input_device_by_name`,
  `output_device_by_name`, `default_input_device`, `default_output_device`) now take an
  explicit `&cpal::Host` instead of always calling `cpal::default_host()` — all call sites
  updated (`audio::AudioController`, `ui::settings`; `audio::capture`/`audio::playback` already took
  a concrete `cpal::Device`, no change there). `Settings::audio_backend: Option<String>`
  (same "`None` = default" pattern as `input_device`/`output_device`, STEP 7.1). `AudioController`
  gains `host_name` and `set_backend()` (new method: resolves the host, reopens *both* streams
  on the current device names — or the new host's default if absent — only after having resolved
  both devices successfully, so as not to leave one stream on the old host and the other on the
  new one in case of mid-way failure); `set_input_device`/`set_output_device` re-resolve the host from
  `host_name` on every call instead of keeping a cached copy (the same "no cached live handle"
  principle already chosen for `Arc<Mutex<VoiceEndpoints>>` vs. `VoiceOptions` in STEP 7.1). UI: new
  "Backend" dropdown on the "Audio Devices" page (`ui/settings.rs`), above Input/Output — changing it
  live-updates the device lists of both dropdowns (queried on the newly selected host) and applies live
  via `AudioController::set_backend` like the devices. Not hidden
  when `available_hosts()` has a single entry (Linux/Windows/macOS today): `gpui-component`'s dropdown widget
  is a button with a caret and popup menu, not a native `<select>` — verified in the vendored
  source (`crates/ui/src/setting/fields/dropdown.rs`) that it renders fine even with a single
  option, no "broken" case to avoid. Tested: `resolve_host`/`available_host_names` (the only part
  of this module that doesn't touch a real device — it only builds/enumerates `cpal::Host`), including the
  round-trip of every available host and the explicit rejection of a made-up name; the rest (opening a real
  stream on a host) remains untestable in this environment for the same reason already declared for
  every other `cpal` code in the project (no audio device in the devcontainer). 278 tests total (up from
  275), clippy clean (only the pre-existing warning on `CodeBlock`).
- Added the local loopback ("echo test"), mirroring `Settings::LoopMode::Local` +
  `dPacketLoss`/`dMaxPacketDelay` (`mumble/src/mumble/Audio.cpp`'s `LoopUser`): you hear your own
  microphone already passed through NS/AGC (the same signal that would otherwise be sent), with optional simulated
  packet loss/delay. **Deliberately independent of the connection** (new module
  `audio::loopback`, no dependency on `net::`): driven by its own timer inside
  `net::bridge::command_loop` (which runs for the whole life of the app, not only with an active connection) instead of
  inside `drive_connection`'s `voice_pump_timer` — the only way to make it work even without a
  server, as requested (Settings, or a future wizard). **Reuses `audio::jitter::JitterBuffer` instead of
  reimplementing reordering**: every DSP'd frame is held in a small delivery queue until its jittered
  "virtual arrival", then pushed into the jitter buffer under a fixed synthetic session — the same
  reordering/underrun/talk-spurt machinery that a real remote speaker already exercises. Pure, testable
  drop/delay decisions (`audio::loopback::decide::is_dropped`/`jittered_delay_ms`), producing the
  uniform sample via `rand` in production (new direct dependency, but already present transitively at
  `0.10.2` via `p12-keystore`/`rodio` — manifest-only promotion, no new crate in the build graph) and
  via a seeded LCG in tests (pattern already established in `audio::dsp`). **Real conflict handled**: the local loop
  and the voice of an active connection would share the same capture/playback ring (only one `rtrb`
  consumer/producer each) — mutually exclusive via new `ConnectionCommand::
  SetLoopbackEnabled`, which suspends both sending and receive-side rendering of `drive_connection` until the
  loopback is active (declared trade-off: no remote audio audible during an echo test, small
  transition window at the toggle — see the comment on that variant). `state::settings::Settings`
  gains `loopback_options` (persisted, same pattern as `voice_options` but with a dedicated setter). UI:
  new "Loopback test" group on the "Voice" page (switch + two percentage/ms `NumberInput`s, ranges
  identical to the original `qsPacketLoss`/`qsPacketDelay` sliders, disabled while the loop is off).
  **Note**: the VU-meter widget mentioned in the brief (`ui/vu_meter.rs`) does not exist yet in this
  repository — section without a live visual indicator, to be added when that widget lands. Tests: 8
  new in `audio::loopback` (pure loss/delay at 0%/100%/statistical rate over large N, delay never beyond the
  maximum, two integration tests on `LoopbackController::tick` with full/no loss), 2 in
  `state::settings` — 287 total (up from 278), clippy clean (only the pre-existing warning on `CodeBlock`).
- Added a forced audio setup wizard at first launch, mirroring `AudioWizard::exec()` in
  `main.cpp:844-849` (blocking, followed by an unconditional `audioWizardShown = true`, independent of the
  outcome). New module `ui::audio_wizard`: four minimal screens (Welcome, Devices, Test, Done),
  not a reopening of the Settings window — the Devices screen reuses the three dropdown helpers already
  existing in `ui::settings` (made `pub(crate)`) plus `AudioController::set_backend/set_input_device/
  set_output_device`; the Test screen reuses STEP 7.2's loopback ("echo test") path via
  `NetworkBridge::set_loopback_options`, enabled only for the duration of the screen and restored to the
  previously persisted value on any exit path (Back, Next, or window close). **No
  VU-meter**: the widget does not exist yet in this repository (open note explicitly left
  by the loopback agent) and building it would have required new cross-thread plumbing to report an
  audio level to the UI (the capture ring is exclusively owned by the network thread) — out of scope
  for a "thin wizard shell", the same limit already declared there. First-launch detection:
  `SettingsStore::had_existing_config()` (new, distinguishes "file read from disk" from "fell back to defaults
  because the file did not exist/was corrupted") — deliberately cruder than the original's `configVersion`
  (it doesn't distinguish "absent" from "corrupted"), but avoids restarting the wizard for a pre-STEP-7.2
  `settings.toml` that simply predates the new `audio_wizard_shown` field (same container-level
  `#[serde(default)]` pattern). `WindowKind::Dialog` window (not `Floating` like the
  Talking UI): verified in `gpui_linux`'s source that on Wayland it really blocks input to the parent
  window (`xdg_dialog_v1::set_modal` + `add_child(.., blocking=true)`) and on X11 it sets
  `WM_TRANSIENT_FOR`/`_NET_WM_WINDOW_TYPE_DIALOG` — the same parenting-on-focus race already accepted and
  documented for the Talking UI, not a new one. Tests: 5 new in `state::settings`
  (`had_existing_config` in all combinations file-absent/corrupted/pre-existing-without-the-field,
  persistence of `audio_wizard_shown`), 3 in `ui::audio_wizard` (pure transitions between the
  Welcome→Devices→Test→Done screens and vice versa) — 295 total (up from 287), clippy clean (only the
  pre-existing warning on `CodeBlock`). The real click-through of the screens was not tested with `gpui::TestAppContext`:
  evaluated but discarded, unlike the compose box of `ui::chat` the Next/Back/Finish buttons
  are `Button` (a composite `gpui-component` widget), which does not expose `.debug_selector()` like raw
  `div()`s — it would have required wrapping each button in an extra `div()` just for a throwaway test, not
  proportionate to this STEP's remaining scope.
- Added the VU-meter/VAD widget left pending by the two previous bullets (loopback and audio wizard),
  mirroring the original client's `AudioBar`s (`mumble/src/mumble/AudioStats.h/.cpp` + `AudioWizard.cpp`,
  read-only): two colored bars — raw mic level (blue/green/red below-threshold/normal/clipping,
  fixed thresholds declared as a simplification — `rumble` has no separate "min loudness" slider like
  the original) and VAD voice activity (red/yellow/green below/near/above the live VAD threshold, marker
  positioned on the current value of the "Voice activation threshold" slider on the same page),
  both with decaying peak-hold (mic, ~1s) via the new pure type `ui::vu_meter::PeakHold`. **New
  cross-thread plumbing**: no live state exposure from the network thread to the UI existed before
  this STEP — new module `audio::meter` (`LevelStats`, `AtomicU32`/`AtomicBool` atomics with `f32` bit
  patterns, not `Arc<Mutex<_>>`: motivated in the module doc, the same "channel for events,
  atomic for the latest value" principle already established for `VoiceOptions` but applied to the opposite case — a
  reader that always and only wants the most recent value without ever blocking the writer). Published by
  `net::voice::VoicePath::drain_capture`/`should_transmit` (post-NS pre-AGC mic level, always; VAD
  probability only under `TransmitMode::Voice`, explicitly reset to `None` — not to a stale value — as soon as
  switching to `Ptt`/`Continuous`, both in `start` and in `update_options`) and by
  `audio::loopback::LoopbackController` (same mic level, VAD always `None` — the loopback has no
  concept of VAD). `audio::AudioController` owns the `Arc<LevelStats>` (new accessor `level_stats()`,
  same pattern as `endpoints()`) and injects it into `NetworkBridge::spawn`, which normalizes it from `Option` to
  an always-present `Arc` (harmless fallback if there is no audio device) before passing it downstream.
  **Incidental refactor**: `drive_connection` exceeded clippy's 7-argument limit once
  `level_stats` was added — new `struct AudioHandles` (private to `net::bridge`) groups `endpoints`/`level_stats`
  (always passed together, same provenance) instead of suppressing the lint. UI: new reusable widget
  `ui::vu_meter::VuMeter` (an `Entity` with its own polling loop `cx.spawn` + `cx.background_executor().
  timer(20ms)` + `cx.notify()`, the same pattern already used by `gpui-component`'s `Progress` for its own
  animation — there was no "timer polling" precedent in this project, only folding of `NetEvent`
  events, so it is introduced now following that external precedent) built on
  `gpui_component::progress::Progress` for the animated fill, with color bands and markers (peak-hold,
  VAD threshold) as absolute `div()` overlays on top — there is no dedicated "meter" widget in
  `gpui-component` to reuse directly. A single instance per window (`Entity::clone` reused twice on the "Voice" page of
  Settings: near the VAD threshold in the "Transmission" group and again in the "Loopback test" group, a single shared
  poll loop), plus a second independent instance
  on the Test screen of `ui::audio_wizard` (separate window, closes the open note left there
  explicitly by the wizard agent). Tests: 11 new in `audio::meter` (`peak_amplitude` on
  silence/full-scale/sign/clamp, `LevelStats` mic/VAD round trip, `None` clearing the flag instead of
  leaving a readable value), 9 in `ui::vu_meter` (pure `mic_band`/`vad_band`, `PeakHold` with injected
  time — new peak restarts, monotonic decay, never below the live level) — 315 total (up from
  295), clippy clean (only the pre-existing warning on `CodeBlock`). Not tested (the same exemption as every
  other `Render`/`gpui` widget in this project): the actual rendering of `VuMeter`, the polling
  loop itself.
- **Follow-up fix to the previous bullet**: added to the wizard (Test screen, `ui::audio_wizard::
  render_test`) the transmit mode/VAD threshold adjustment that was missing — reported by the user comparing
  with the original `AudioWizard`'s "Trigger" page (threshold slider + live colored bar,
  `AudioWizard.cpp`), absent from `rumble`'s wizard even though it was already reachable from the "Voice" page
  of the real Settings (`ui::settings::transmit_mode_field`/`vad_threshold_field`) only *after* having
  closed the wizard. The very same `Settings::voice_options` (never a parallel local state): new
  "Mode" dropdown (`render_transmit_mode_field`, three options identical to `TRANSMIT_MODE_OPTIONS` of
  `ui::settings.rs` — duplicated here because that constant is private to that module, not importable) plus a
  numeric field "Voice activation threshold", shown only in "Voice activation" mode (unlike
  the "always show" precedent of `ui::settings.rs`: a first-launch wizard starts in Push-to-talk, a
  slider irrelevant before even choosing VAD would have read as noise, not guidance). The numeric field
  is hand-built (`InputState`/`NumberInput` from `gpui_component::input`, subscription to
  `InputEvent::Change` that validates/clamps/persists) following exactly the vendored technique of
  `gpui_component::setting::fields::number::NumberField` (source read directly) — this module does not
  use the `SettingField`/`SettingItem` framework, never used by `ui::audio_wizard` by explicit choice since
  the first bullet of this STEP. `update_voice_options` duplicated (private in `ui::settings.rs` too,
  the very same `SettingsStore`/`NetworkBridge::set_voice_options` calls — a single real setting, never a
  parallel copy). Local signature change to `dropdown_field` (now also passes `&mut Window` to
  `on_select`, the three call sites of the Devices screen updated with an unused `_window`): needed by the
  "Mode" dropdown to immediately realign the text shown by the threshold field when entering Voice
  mode (the resulting threshold is deterministic — always 0.5 when coming from Ptt/Continuous, since
  `TransmitMode` has no threshold slot outside the `Voice` variant — but the widget might still show
  a value typed in a previous session). No new plumbing toward `ui::vu_meter::VuMeter`: its
  VAD bar already reads `Settings::voice_options.transmit_mode` live from the same global
  `SettingsStore` (verified by reading the widget's source, not assumed), so the threshold marker
  follows the new field for free. Tests: 8 new in `ui::audio_wizard` (pure functions `transmit_mode_key`/
  `transmit_mode_from_key`/`clamp_vad_threshold`/`transmit_mode_options`, extracted into named functions
  precisely so they can be tested — the same logic in `ui::settings.rs` remains embedded in closures and
  untested there) — 323 total (up from 315), clippy clean (only the pre-existing warning on `CodeBlock`). Not
  tested, same exemption as always: the actual `InputState`/subscription wiring. **Open note**:
  the user also asked for a "Stereo Capture" setting in the wizard (with a warning if the input is mono and
  the channel-duplication fallback kicks in) — deferred because it depends on another agent's stereo capture
  still in progress in parallel on `audio::capture`/`audio::dsp`/`net::voice`/`state::settings`
  (out of scope for this fix, which only touches `ui::audio_wizard.rs` to avoid collisions).

### STEP 7.5 — Stereo audio capture
The original Mumble always sends mono (`opus_encoder_create(SAMPLE_RATE, 1, ...)` hardcoded at every call
site, `mumble/src/mumble/AudioInput.cpp`, read-only), but the protocol carries no channel field —
the count is implicit in the Opus bitstream (`MumbleUDP.proto`'s `Audio`, `docs/dev/network-protocol/
voice_data.md`). At the user's explicit request: Mono/Stereo selection in capture, with channel
duplication if the device has a single channel (plus a UI warning, never a silent refusal), NS/AGC/AEC
run **independently per channel** in Stereo (never bypassed, even with the CPU cost doubled on
that path). **Scope**: only capture -> DSP -> encode -> send; receive/decode/mix remained mono until `WP-R24-stereo.md`
(known and accepted limit of `librumble`, `voice.rs`'s `Decoder::new(1, ..)` hardcoded for every sender —
read-only, not touched).

- **`audio::capture`**: new `CaptureChannels` (Mono/Stereo, `Serialize`/`Deserialize`, default Mono).
  `ring_samples_for_frame` (pure function, tested) converts a native device frame (N interleaved
  channels) into the sample(s) actually pushed into the ring: Mono unchanged (average of all
  device channels, pre-STEP behavior); Stereo with a >=2-channel device takes the first two channels as
  L/R; Stereo with a 1-channel device duplicates that single channel into L=R. `build_input_stream_on` now
  also takes `CaptureChannels` and returns a `CaptureStreamInfo { channels, duplicated_from_mono }` —
  the ring capacity (`CAPTURE_RING_MS`-derived) scales by `channels`. `CaptureDrain` gains a
  `channels` field (`new(channels: usize)`, no longer `Default`) — `FRAME_SAMPLES` remains a
  *per-channel* (time-based) count unchanged, but a "frame" is now `FRAME_SAMPLES * channels` raw interleaved
  `i16`s (both in `next_frame` and in `flush_padded`).
- **`audio::dsp::MultiChannelDsp`** (new): one or two independent `DspStage`s (never a single
  multi-channel `AudioProcessing` — explicit user decision). `channels == 1` skips the
  de-interleave/re-interleave round entirely (byte-for-byte the same behavior as every STEP prior to this one).
  `process_render`/`set_delay_ms` forward the same mono far-end reference to *both* stages
  (the same physical room echo hits both mic channels identically) — `DspStage::
  process_render` called twice, cheap (no I/O). Tested: stereo frame length preservation, no panic at
  full scale, and — the proof that matters — left channel with stationary noise and right in true silence:
  the right stays exactly silent (no cross-talk) and the left converges as in the already tested mono case, proving
  truly independent stages.
- **`net::voice::VoicePath`**: new parameter `capture_channels: usize` to `start` (read once from
  `audio::VoiceEndpoints::capture_channels`, new field — never from `VoiceOptions`, it is a
  stream/device fact, not a per-connection knob). `Encoder::new(channels as u8, ..)` instead of a hardcoded
  `1`; `dsp: MultiChannelDsp`; `capture_drain: CaptureDrain::new(channels)`. **Decision
  on accounting**: `packet_samples`/`FRAME_SAMPLES` remain per-channel (time-based) counts, there is *no*
  need for a channel parameter scattered through STEP 7.3's packetization code — the only point that
  really changes is where a buffer becomes "how many raw interleaved `i16`s", i.e. `* self.channels` at
  two points of `drain_capture` (threshold/slice of `packet_acc`, terminator resize). The VAD (mono-only,
  `audio::vad::Vad`, not touched) downmixes the interleaved frame before analysis when
  `channels == 2` (new `audio::convert::downmix_interleaved_to_mono`, shared with `audio::loopback`
  below). **Not hot-appliable**: `capture_channels` is never in `VoiceOptions`, so
  `update_options` does not touch it by construction (the same "only at the next connection" precedent as
  `quality_preset`/jitter margin, but here even more direct: changing capture channels requires
  reopening the `cpal` stream anyway, not just the connection).
- **`audio::loopback::LoopbackController`**: shares the same physical capture ring as
  `VoicePath` — if it had not been made channel-aware, a Stereo capture would have silently corrupted
  the echo test (half of each L/R pair read as an independent mono sample). It now takes both
  `capture_channels` and `playback_channels` (renamed from the previous `channels`, which was actually
  only the playback one), uses `MultiChannelDsp`/`CaptureDrain` like `VoicePath`, and downmixes to mono
  **before** entering `jitter`/`mixer` (which remain mono-only by design, out of scope here).
- **Settings**: `Settings::capture_channels: CaptureChannels` (default Mono), new dedicated
  setter `set_capture_channels` — a "device/stream-level" category like `input_device`/
  `output_device`/`audio_backend`, not inside `voice_options`. `AudioController` gains
  `capture_channels`/`capture_duplicated_from_mono` (plain fields, **not** an atomic behind an `Arc` like
  `audio::meter::LevelStats`: unlike a VU level published by the network thread and read by the
  gpui thread, this fact is determined only once, synchronously, on the same gpui thread that
  already owns the entire `AudioController` — no thread boundary to protect, hence no need
  for the atomic) plus `set_capture_channels(...)` (reopens only the input stream, same pattern as
  `set_input_device`). UI: new "Capture channels" dropdown in the "Devices" group of the "Audio
  Devices" page (`ui::settings`), applied immediately; warning banner (`cx.theme().warning`, shown only
  when `capture_duplicated_from_mono()` is true) below the dropdown. **Not touched**: the "Stereo Capture"
  in the first-launch wizard (`ui::audio_wizard`, open note left there by another agent in parallel
  waiting precisely for this STEP) — the API it needed (`Settings::capture_channels`,
  `AudioController::set_capture_channels`) now exists, but wiring it into the wizard's UI remains out of scope
  here (this STEP's brief only mentioned `ui::settings`) and was deliberately left intact
  so as not to collide with that ongoing work.
- **Real correction found while writing the tests, not just assumed from the brief**: the brief (based on
  reading `audiopus-0.2.0`) claimed that a mono Opus decoder rejects with a clean error a payload
  that is really 2-channel. `librumble` actually depends on the `opus` crate (not `audiopus`, see
  `codec.rs`'s module doc), and verified live in this environment: decoding a
  genuinely stereo payload with a `Decoder::new(1, ..)` **does not produce an error** — it returns `Ok` with
  plausible but silently wrong samples. The known/accepted receive-side limit (out of scope,
  `librumble` read-only) is therefore **silent misdecoding, not a clean rejection** — corrected here
  after direct verification, not left as an assumption from the brief. The test that tried to prove it
  through that error was replaced by one that verifies the real UDP send round trip (no
  error/panic with a truly stereo buffer) plus a direct test that `Encoder::new(2, ..)` — exactly
  the values `VoicePath::start` computes — produces `.channels() == 2`.
- **Process note**: during this STEP, `ui::audio_wizard.rs` was observed transiently not
  compiling (changes not mine, from another agent running in parallel on the same repository,
  later resolved and committed autonomously as `1709f15`) — not touched by this STEP, no line of
  that file is part of the diff described here.
- Tests: 20 new (4 in `audio::convert` for `downmix_interleaved_to_mono`; 5 in `audio::capture` for
  `ring_samples_for_frame`/stereo `CaptureDrain`; 5 in `audio::dsp` for `MultiChannelDsp`; 5 in
  `net::voice` for stereo packetization, `update_options` not touching channels, 2-channel encoder,
  stereo UDP round trip; 1 in `audio::loopback` for the downmix before the mono mixer) — 343 total (335
  excluding the work that is not mine, already present/committed in parallel during this STEP, i.e. 315 +
  20), clippy clean (only the pre-existing warning on `CodeBlock`). Not tested, same exemption as
  always: real `cpal` device behavior (no audio device in the devcontainer), the real capture
  callback beyond its pure logic already isolated in `ring_samples_for_frame`.

### STEP 7.6 — Voice activation fixes

Four real bugs reported by the user on live VAD tests, both in the Settings window
(`ui::settings`) and in the audio setup wizard (`ui::audio_wizard`) — all four investigated by reading
the vendored source before writing code (root cause confirmed, not hypothesized), and tackled
together because the first one changes the data shape that the other three end up touching anyway.

- **Bug 1 (the deepest): the VAD threshold in Settings was "not editable"**. Real cause:
  `net::voice::TransmitMode::Voice(f32)` carried the threshold as the payload of its own variant — the only
  place where it lived. The setter of `ui::settings::vad_threshold_field` wrote the threshold only inside an
  `if let TransmitMode::Voice(_) = o.transmit_mode { .. }`: a silent no-op whenever the current
  mode was not already `Voice` — and `Ptt` is the app's default (`VoiceOptions::default()`), so
  a user trying to set the threshold before ever having switched to Voice activation saw every
  change discarded without error, without feedback: exactly "not editable". **Fix**: `TransmitMode`
  becomes a 3-variant enum with no payload (`Ptt`/`Voice`/`Continuous`, now also `Eq`); `VoiceOptions`
  gains an independent field `vad_threshold: f32` (default 0.5, identical to the old fallback),
  always present and always editable regardless of the current mode. All the points that
  matched on `TransmitMode::Voice(threshold)` were touched: `VoicePath::should_transmit`/`start`/
  `update_options` (now they read `options.vad_threshold`, with a new `VoicePath::vad_threshold` field
  kept aligned for the diagnostic trace), `ui::settings::transmit_mode_field` (the mode dropdown
  loses the whole "preserve the previous threshold" dance — with an independent field it is no longer needed),
  `ui::settings::vad_threshold_field` (now reads/writes unconditionally, no mode guard),
  `ui::audio_wizard` (same fix, plus `render_transmit_mode_field`/`transmit_mode_from_key` simplified:
  there is nothing mode-specific left to preserve in a Ptt→Voice round), `ui::vu_meter` (reading the
  threshold marker is now `voice_options.vad_threshold`, no longer the variant's payload). **Serialization
  shape, honestly declared as requested**: a pre-STEP-7.6 `settings.toml` with the old
  `Voice(f32)` shape no longer deserializes (unit variant vs. payload variant are incompatible
  TOML shapes) — the whole file fails to parse and the whole `Settings` falls back to `Settings::default()`,
  the same degradation already accepted for the `ptt_key: String → KeyCombo` migration of STEP 7.2.
- **Bug 2: the +/- buttons of the `SettingField::number_input` fields never touched the real value**.
  Confirmed by reading `InputState::on_number_input_step`/`step_value` in `gpui_component`'s vendored
  source (not assumed): `InputState`'s default is `number_step: Some(NumberStep::Fixed(1.0))`
  with `number_min`/`number_max` absent; when `number_step` is `Some` (always, in this case),
  `on_number_input_step` computes the new value *internally* and applies it via
  `replace_text_in_range_silent` — which changes only the displayed text and **never emits**
  `NumberInputEvent::Step`, the event to which the real (vendored) subscription of `NumberField` is
  attached in order to apply `NumberFieldOptions`'s real min/max/step and persist the value. Since
  `NumberField::render` builds its own `InputState` without ever calling `.step()/.min()/.max()`, the
  default always wins: every `SettingField::number_input` field in this project (VAD threshold, jitter
  buffer margin, maximum AGC gain, custom bitrate/frame duration, the two loopback settings)
  had +/- buttons that changed the displayed number but never touched the real `VoiceOptions`/
  `LoopbackOptions`. **Not patchable in the dependency** — fix on the `rumble` side: new helper
  `ui::settings::number_field` that hand-builds `InputState`/`NumberInput` with `.step()/.min()/
  .max()` set correctly (verified that `step_value` really clamps against `number_min`/
  `number_max` when present, and that `replace_text_in_range_silent`'s "silent" only suppresses the completion
  UI — never the emission of `InputEvent::Change`, verified by reading `replace_text_in_range`
  line by line) — a single `Change` subscription captures both typed changes and button ones.
  The same technique as the vendored `NumberField::render` (`window.use_keyed_state`, so as not to lose
  focus/cursor on every render), mirroring and correcting what `ui::audio_wizard` had already half-built
  for its own VAD threshold (only `.step(0.05).min(0.0).max(1.0)` was missing, added there). All
  seven numeric fields of `ui::settings` migrated; no new test for the widget itself (the same
  "`gpui` rendering not testable" exemption as always) — the real fix was configuration, not pure
  logic.
- **Bug 3: the VU-meter was embedded twice in the "Voice" page of Settings**, for no reason — the same
  `Entity<VuMeter>` (`Entity::clone`, a single shared poll loop) rendered both in the
  "Transmission" group (near the VAD threshold) and in `loopback_test_group`. Removed from the Loopback group,
  kept only near the threshold — that is where the meter's VAD marker makes sense.
- **Bug 4: the wizard's VU-meter never showed live VAD**, because `audio::loopback::
  LoopbackController` always called `level_stats.set_vad(None)` (by design, declared in its own STEP
  7.2: "the loopback has no concept of VAD"). But the wizard's Test screen has no real
  `net::voice::VoicePath` (no server connection exists at first launch) — the only live audio path there
  is precisely `LoopbackController`, so with VAD fixed at `None` the threshold slider just
  fixed (Bug 1) could never have live visual feedback while being adjusted. **Fix**:
  `LoopbackController` now builds/runs its own `audio::vad::Vad` (the same mono-downmix-before-
  analysis as `VoicePath::should_transmit` for stereo capture) and publishes the real probability via
  `level_stats.set_vad(Some(probability))`, but only when the configured transmit mode is
  `Voice` — explicitly `None` otherwise, the same "meaningful only under Voice mode" rule that
  `VoicePath` already follows. **Architectural boundary respected**: `audio::loopback` deliberately remains
  without any dependency on `net::` (declared in its own module doc) — it does not receive `net::voice::
  VoiceOptions`/`TransmitMode` directly, but a new type `audio::loopback::LoopbackDspOptions`
  (aec/ns/agc + a `voice_activation_enabled: bool`, not the threshold — never read by `LoopbackController`,
  which has no transmission decision to make, only a level to publish); `net::bridge`
  is the only point that translates from `VoiceOptions` (already there for other reasons) to the new type, at the two
  already existing call sites (`LoopbackController::new`/`update_dsp`, the latter renamed only in the signature's
  parameters, not in the name). Positive side effect: the signature of `LoopbackController::new` goes from
  7 scalar parameters to 4 (also avoiding a potential new clippy `too_many_arguments` warning).
- Tests: 1 new in `net::voice` (`vad_threshold` survives `update_options` regardless of the current
  mode — direct proof of the Bug 1 fix), 4 new in `audio::loopback` (VAD published only
  with voice activation active, explicitly absent otherwise, hot-apply via `update_dsp`, stereo downmix
  before VAD analysis — mirroring the test style already used in `net::voice` for the same
  logic), 2 tests removed and 1 added in `ui::audio_wizard` (the "Voice's payload is
  ignored"/"the previous threshold survives the round" logic no longer exists, since there is no longer a payload to
  preserve — replaced by a single round trip over all three options) — 347 total (up from 343),
  clippy clean (only the pre-existing warning on `CodeBlock`). Not tested, same exemption as always: the
  actual `number_field`/`NumberInput` widget (no click-simulation `TestAppContext` exists
  in this project, building one would be disproportionate for this fix — the same precedent already
  accepted for every other `gpui` widget in the project).

#### STEP 7.6 hotfix — two real bugs found by testing the binary live, not in the sandboxed devcontainer

**Process lesson**: neither of the following two bugs was detectable by `cargo build`/`test`/`clippy` — only
by actually running the binary on the user's real hardware. From now on every UI/rendering change must be
verified with a real run before declaring it complete, not just with the automated suite.

- **Crash at startup, not yet fully diagnosed**: `RefCell already mutably borrowed` inside
  `gpui_linux`'s Wayland backend (`is_subpixel_rendering_supported`'s `client.borrow()`, not `set_app_id`
  as initially misread — exact line rechecked on the pinned vendored source). Not
  reproducible in the sandboxed devcontainer even after several attempts (clean start, forced wizard,
  runs of up to 30s) — probably a race tied to real timing/compositor (known upstream precedent on the zed side:
  PR #35331 had to revert wlr-layer-shell for an identical reentrancy crash). More concrete
  hypothesis: a real `settings.toml` written by a pre-STEP-7.6 build no longer deserializes with the new
  shape of `TransmitMode::Voice` (see below), which silently resets `audio_wizard_shown` and
  re-enables the forced wizard at first launch — the same class of "opening a second window during
  startup" as the upstream precedent. **Indirectly mitigated** by the deserialization fix below
  (which prevents that specific spurious re-activation of the wizard), but not confirmed as the
  complete cause — still to be verified live.
- **Backward-compatible `TransmitMode`/`VoiceOptions` deserialization**: the Bug 1 fix above honestly declared
  that a pre-STEP-7.6 `settings.toml` would degrade to `Settings::default()` — acceptable
  in isolation, but a side effect not foreseen at the time: losing `audio_wizard_shown` together with the
  rest silently re-arms `main.rs`'s forced wizard at every subsequent launch (see above).
  **Fix**: `Deserialize` for `TransmitMode` is now hand-written instead of derived — it accepts both the
  current form (bare string) and the old newtype-variant form (`{ Voice = <threshold> }`), discarding the
  legacy threshold (which falls back to the default of the new independent field) but without making the whole
  `VoiceOptions` fail. `VoiceOptions::vad_threshold` also gains `#[serde(default = "default_vad_threshold")]`
  — needed separately, since that field does not exist at all (not just with a different shape) in a file
  written before it existed. 3 new tests in `net::voice` (legacy form, current form, the whole
  `VoiceOptions` survives with every other field intact) — 350 total, clippy clean.
- **`ui::settings` numeric fields empty on first render under the scroll**: `number_field` (Bug 2 fix
  above) built the `InputState` with `.default_value(...)`, whose text application is *deferred*
  (vendored `state.rs`: "will be set during `prepare_if_need` in `element.rs`") — harmless for a
  field already visible in the first frame (something else, e.g. the VU-meter poll, causes a follow-up repaint anyway
  that applies the pending update), but every field built by `window.use_keyed_state` further
  down the scrollable page is created only the first time it enters the viewport — with no guarantee
  of a second repaint to complete the deferred update. Tested live: empty box, permanent, no
  cursor. **Fix**: explicit `set_value(...)` right after construction instead of `.default_value(...)`
  — the same immediate path (`replace_text`) already used and verified by the "sync if changed
  externally" block of the same function.

#### /simplify pass over the whole day (dc48b06..HEAD + working tree)

4 parallel agents (reuse/simplification/efficiency/altitude) over today's whole diff. Strong convergence
on one theme: `ui::audio_wizard` duplicated several functions of `ui::settings` instead of importing them (the same
`pub(crate)` precedent already used for `device_setting_value`/`device_setting_from_value`/
`dropdown_options_with_default_label`, not extended to the rest). Applied:
- `update_voice_options`, `TRANSMIT_MODE_OPTIONS`/`transmit_mode_options`/`transmit_mode_key`/
  `transmit_mode_from_key`/`clamp_vad_threshold` promoted to `pub(crate)` in `ui::settings`, local copies in
  `ui::audio_wizard` eliminated (~120 net lines removed there); the related tests moved to `ui::settings::
  tests`, where the functions now really live.
- New `ui::settings::build_number_input_state` (`pub(crate)`) — extracts the eager materialization fix
  (`set_value` instead of `.default_value(...)`, see hotfix above) into a shared helper, used both
  by `number_field` and by the wizard's VAD threshold field, which had the same latent bug (not yet
  observed there only because the VU-meter poll loop always forces a follow-up repaint nearby).
- **Altitude, the most important fix**: `state::SettingsStore::had_existing_config` used
  `existing.is_some()` (parse success), not the file's existence — the real recurring cause behind the
  deserialization hotfix above: *any* future shape change of *any* field
  could have reset the whole `Settings` and silently re-armed the forced wizard. Now `file_existed` is
  read from `path.exists()`, independent of the parse — a pre-existing test (`had_existing_config_is_false_
  for_a_corrupt_file`) was inverted on purpose, it is not a regression.
- `audio::loopback::LoopbackController::tick`: removed a per-tick `Vec::new()` allocation (every 20ms)
  by reusing a new `frame_scratch` field (same precedent as `downmix_scratch`/`vad_mono_scratch`); the
  delivery of `pending` frames no longer allocates two `Vec`s per tick (`mem::take`+`partition` → in-place
  removal via `swap_remove`, safe because `JitterBuffer` is already indexed by `frame_number`, not by
  call order).
- `AudioController::{open, set_input_device, set_capture_channels, set_output_device, set_backend}`:
  extracted `resolve_input`/`resolve_output`, eliminating 6 copies of the "named device, or the
  host's default" block.
- Removed `AudioController::host_name()` (STEP 7.4, `#[allow(dead_code)]`) — unlike `input_device_
  name`/`output_device_name` (pre-existing, out of scope), it was never referenced even by a test.

**Deliberately skipped** (disproportionate cost/benefit or out of scope): the "1 or 2 channels" constraint
re-clamped at 3 points (`capture.rs`/`voice.rs`/`dsp.rs`) — truly solving it would require
propagating `CaptureChannels` in place of `usize` everywhere, touching dozens of test call sites to
remove 3 lines of defensive clamp; the double enumeration of `cpal::available_hosts()` in `resolve_host`/
`available_host_names` — it is a static compiled list, not a truly expensive query, the real cost is
elsewhere (device enumeration, not touched); caching the device lists in the Settings/Wizard page
(re-enumerated on every render) — it would require new window state for a real gain
only on a rarely opened page; `ui::vu_meter`'s `format!()` per tick (20ms) — negligible cost for
a string of 1-3 characters; the device error-handling boilerplate (`ui::settings` vs
`ui::audio_wizard::apply_device_result`) — sharing it would require making it generic over two different `Entity`
types, disproportionate for ~10 lines.

350 tests total (unchanged, only tests moved/inverted), clippy clean.

### STEP 7.7 — Identity private key in the system Keychain — inserted via `/grill-me`
Intermediate step not originally planned, opened at the user's explicit request before STEP 8:
today every identity is a `.p12` file (certificate + private key) with an empty password under the per-user
data directory (`identity::store::IdentityStore`, STEP 3) — the confidentiality of the key rests
entirely on filesystem permissions. Decisions taken in a dedicated grilling session (not yet
implemented, to be done in this STEP):

- **Scope**: only the **private key** moves to the system Keychain — the X.509 certificate is not
  sensitive material (it is presented in the clear to every server in the TLS handshake anyway) and stays,
  together with label/timestamp, in a small metadata index on the filesystem. This keeps the blob
  moved to the Keychain small (a few hundred bytes for ECDSA P-256 keys generated by `rumble`,
  still under the Windows limit even for RSA keys imported from the original client's backup) without
  having to wrap the whole PKCS#12.
- **Library**: [`keyring`](https://crates.io/crates/keyring), exact pin **v4.x** (recent architecture
  `keyring-core` + separate per-platform backend crates — macOS Keychain, Windows Credential
  Manager, Secret Service via D-Bus on Linux). Known risk, knowingly accepted: v4 is a recent
  refactoring (weekly releases, at least one version already withdrawn/yanked in the last
  month) — the more mature alternative was the monolithic v3.x (single crate, feature flags, majority
  of the ecosystem), discarded by the user's explicit choice despite the contrary recommendation in
  the grilling session.
- **Fallback without Keychain**: if the native backend is not reachable at runtime (no Secret
  Service daemon on Linux — potentially including this very headless devcontainer used for
  build/test — or any backend error), the private key silently falls back to the old
  file storage, with an explicit log. The app always remains usable.
- **Migration**: every legacy `.p12` found on disk is migrated automatically and safely on
  first access (`IdentityStore::list()`/`load()`) — it reads the file, moves the key into the Keychain,
  rewrites the metadata in the new format, and deletes the old `.p12` only after verifying that the
  Keychain entry can be read back. The same bulk mechanism is reused when the user flips the toggle below.
- **UI**: new explicit toggle "Use system Keychain" on the Identity page of Settings,
  **off by default** (opt-in — no unrequested mass migration at first launch after the update;
  whoever doesn't touch the toggle sees unchanged behavior). Turning it on/off with already existing identities
  immediately triggers the bulk migration (the same write-verify-then-delete mechanism as above) — the real state
  always matches the toggle's position, never a silent divergence.
- **Granularity**: one Keychain entry per identity (consistent with the current 1-file-per-identity model;
  not a single blob with all the keys) — accepted cost: possible repeated system prompts on
  macOS over time (one per identity on first read, not repeated after an "always allow").
- **Tests**: new internal trait (`SecretStore` or similar) with two implementations — real `keyring` in
  production, in-memory mock in tests — the same pattern already in use for `IdentityStore::at()`/`TestDir`.
  No loss of coverage on `IdentityStore`'s logic (migration, index, list/delete); the real
  backend remains structurally untestable in this environment (no guaranteed Secret Service daemon, no Windows/macOS),
  the same exemption already declared for other hardware-dependent code.
- **Residual accepted risks, non-blocking**: loss of the "copy the file elsewhere" portability for
  identities that choose the Keychain (mitigated by remaining opt-in and by the fact that file import/export
  remain available anyway); dependence on a still-young API (v4.x) — mitigated by the exact pin,
  the same philosophy already in use for `gpui`/`gpui-component` (STEP 1/5.9).

**Correction, second grilling session in the same STEP**: identified a problem independent of the
Keychain — the `directories::ProjectDirs` identifier used by `identity::store`/`state::settings`
was `("info.mumble", "rumble", "rumble")`, a domain (`mumble.info`) that does not belong to the owner
of this project (misappropriation, not just a stylistic choice: on macOS it literally becomes
the bundle identifier `info.mumble.rumble.rumble` — verified by reading the vendored source of
`directories`, which joins `qualifier.organization.application` without deduplicating;
Windows uses only `organization\application`, ignoring the qualifier; Linux ignores both qualifier and
organization, uses only `application`). Replaced with `("me", "nico9889", "rumble")` (domain
`nico9889.me`, owned by the user) — a clean split instead of a literal replica of the old
pattern: it produces `me.nico9889.rumble` on macOS (no double tail) and `nico9889\rumble` on Windows
(also cleaning up the pre-existing "rumble\rumble", not just the domain). Centralized in a new shared
constant `app_identity::PROJECT_DIRS_IDENTIFIER` (new module `crates/rumble/src/
app_identity.rs`), used by both existing call sites and already ready for the Keychain "service"
of this same STEP. **No migration**: development build, no real data under the old
identifier to preserve (explicitly decided by the user) — the old data simply remains
orphaned under the path resolved by the old identifier, never read again. 350 tests unchanged (no new
logic, only a constant change), clippy clean (only the pre-existing warning on `CodeBlock`).

**Implementation** (same STEP, third session): all the decisions above are now code.
`identity::secret_store` introduces the `SecretStore` trait (`set_secret`/`get_secret`/`delete_secret`,
`&self`) with two implementations — `KeyringSecretStore` (`keyring` v4.1.5 exact pin, `v1`-compatible
API: `keyring::Entry::new(service, id)`, `service` = `app_identity::
keychain_service_name()` = `"me.nico9889.rumble"`, the same constant as STEP 3/7.7's identifier) and,
in tests only, an in-memory `MockSecretStore` (plus a `poisoned()` variant to simulate an
unreachable Keychain). `identity::store::IdentityStore` distinguishes two on-disk formats only through the
extension — `.p12` (legacy, cert+key together) and `.cert` (new: certificate only, key in the
Keychain under an `id` = the filename's stem, the same already used as the file's name) — no
separate flag to track, an identity's format is its file. `save()` writes `.cert` when the
internal `use_keychain` flag (an `AtomicBool`, not a plain field: seeded/updated by `ui::settings`
via `set_use_keychain`/`migrate_all`) is active, with a silent fallback to `.p12` (`tracing::warn!` log)
if the write to the Keychain fails for any reason. `list()`/`load()` dispatch only
on the extension, independently of the flag. `migrate_all(use_keychain: bool)` is the only
entry point for the bulk migration: it scans the directory, migrates every identity in the requested direction
(write-verify-then-delete, both going `migrate_to_keychain` and returning `migrate_to_file`), skips
(with `tracing::warn!`, without aborting the whole scan) the identities whose migration fails, and
reports `Vec<MigratedIdentity>` (old path + new path) — necessary because a migration
always renames the file, and `state::settings::Settings::active_identity_path` references it by path.

**Minor deviation from the original design**: the "on first access (`list()`/
`load()`)" migration described above was moved entirely inside `migrate_all()`, called by
`ui::settings::SettingsWindow::new()` (with the toggle's persisted value) as well as on the flip of the
toggle itself — not inside `list()`/`load()` themselves. Reason: only `ui::settings` has access to `cx`/
`SettingsStore` to reconcile `active_identity_path` when a migration renames the
currently active file (`reconcile_active_identity_path`); doing it inside `IdentityStore::list()` would have
silently renamed files with no way to update that reference, a real correctness bug
not just a style choice. The practical effect ("self-healing" at every opening of the Identity page
when the toggle is already on) remains the same as described above.

**UI**: new "Storage" group at the top of the Settings → Identity page, with a single "Use
system Keychain" switch — it persists via `Settings::use_keychain_for_identities` (new field, default
`false`) and, in the same click, calls `migrate_all` and reconciles `active_identity_path`; the toggle
is persisted only if `migrate_all` does not fail at the scan level ("the toggle
always reflects the real state" consistency even in case of error).

**Tests**: 8 new tests in `identity::store::tests` (save/read/delete in Keychain mode,
fallback to file when the Keychain is "poisoned", bulk migration in both directions,
no-op when there is nothing to migrate, skip of a failed migration without touching the original) plus 1
in `state::settings::tests` (persistence of the new field). 358 tests total (350 + 8), all green;
clippy clean (the same single pre-existing warning on `CodeBlock`). Verified in the devcontainer
(`cargo build`/`test`/`clippy -p rumble --all-targets`).

**Post-implementation correction (same STEP, fourth session)**: two user requests after having
reviewed the implementation above. (1) `migrate_all` must not fail "silently" — if a single
identity in the bulk failed, it was simply skipped (logged with `tracing::warn!`) while the others
continued, and the toggle in the UI was persisted as successful anyway. (2) **the migration must be
atomic and reversible in case of failure** — reporting the error was not enough, the whole batch had to either
succeed entirely or touch nothing.

Implemented with a two-phase design (`stage` then `commit`/`rollback`), no longer a single pass
that migrates-and-deletes identity by identity:
1. **Stage**: for each identity to migrate, writes and verifies the *new* copy (Keychain entry + `.cert`,
   or combined `.p12`) but does not touch the original. A failure here cleans up only its own partial
   leftover (e.g. the Keychain entry just created) — the original of that same identity, and that of
   every other identity, remains intact.
2. **Commit or rollback, on the whole batch**: if *every* identity has been staged successfully, deletes
   every now-superseded original and only at that point updates the `use_keychain` flag — the migration
   is done. If even a single one fails, it undoes every stage already completed (deletes its newly
   written copy) and leaves `use_keychain` unchanged — no original was ever touched, so there
   is nothing to restore on that side.

`IdentityStore::migrate_all` now returns `MigrationOutcome { migrated: Vec<MigratedIdentity>, failures:
Vec<IdentityError> }` (before: bare `Vec<MigratedIdentity>`) — no more observable "partially succeeded"
state: either `failures` is empty and `migrated` contains everything, or `migrated` is empty and `failures` explains
why. `ui::settings`'s toggle handler now matches explicitly on `outcome.all_succeeded()`: on
failure it does not persist `Settings::use_keychain_for_identities` — since the switch always reads its own
value from `SettingsStore` at every render, simply "not persisting" is already the "unflip" requested
by the user, with no need to manually restore anything (`IdentityStore`'s internal flag was
never touched on failure, for the same reason). A new error message
(`migration_failure_message`) shows how many identities are involved and the detail of the first error.

**Tests**: 1 test renamed (`migrate_all_reports_a_failure_instead_of_hiding_it`, same assertion as
before but names updated to the new `MigrationOutcome` fields) + 1 new
(`migrate_all_rolls_back_every_identity_if_even_one_fails`, two identities in the same batch, only one
forced to fail via a new `MockSecretStore::failing_for` targeted by id — verifies that *both*
remain intact as `.p12`, not just the failed one). 359 tests total (358 + 1), all green; clippy
clean. Verified in the devcontainer.

### STEP 8 — Server list & favorites — ✅ done
List of saved servers (`crate::servers`), singleton "Server List" window (`ui::server_list`), add/edit
dialog with an identity dropdown. No Bonjour/zeroconf, no public server list, no ping — scope
deliberately reduced compared to the original `ConnectDialog` (which also has those). Design decided in a dedicated
`/grill-me` session, first verifying the behavior of the original
(`ConnectDialog`/`ConnectDialogEdit`/`Database::{get,set}Favorites` in `mumble/src/mumble/`).

- **Data model**: `servers::Favorite { id: String (UUID v4), name, host, port, username, password:
  FavoritePassword, url: Option<String>, identity_path: Option<PathBuf> }`. `id` is stable across
  rename/edit (not derived from name/host like the original) — key both for the Keychain and for a
  future "last connected favorite". `url` kept for parity with the original (`FavoriteServer::qsUrl`)
  even though in this STEP it is only populated from parsing a pasted link, never from a dedicated
  form field. `identity_path` is a rumble-only addition: the original has no concept of identity per
  single server (it chooses it globally).
- **Password**: `FavoritePassword { None, Plaintext(String), Keychain }` — the same "the format is
  marked on the data itself" trick as `identity::store`'s `.p12`/`.cert` extension, here as a field instead of
  a file extension (a favorite has no file of its own). Behind its own toggle
  (`Settings::use_keychain_for_servers`), independent of `use_keychain_for_identities` — a favorite
  can have its password in the Keychain while identities remain on file, or vice versa. Explicit
  deviation from the original, which always saves in plaintext in SQLite.
- **Generalized migration**: the atomic stage/commit-or-rollback logic of STEP 7.7
  (`identity::IdentityStore::migrate_all`) was promoted to a shared generic driver
  (`crate::migration::run`, `MigrationOutcome<T, E>`), used both by `IdentityStore::migrate_all` (no
  observable behavior change, verified by the same 26 tests) and by
  `servers::FavoritesStore::migrate_all` — the same "migrate the whole batch, or nothing" principle applied
  to favorites' passwords. `crate::secret_store` (already from STEP 7.7) was promoted in the same way
  from a private module of `identity::` to a top-level module, shared by the two stores.
- **List storage**: `Vec<Favorite>` is a field of `state::Settings` (same TOML file, same
  save-on-change pattern as every other field) — not a dedicated file/store like `IdentityStore`, because a
  favorite is a small structured record, not raw cryptographic material. `FavoritesStore`
  (`crate::servers`) owns only the Keychain backend + the current toggle, never the list itself; its
  methods (`save`/`remove`/`resolve_password`/`migrate_all`) take and return plain `Favorite`s,
  leaving it to the caller (`ui::server_list`) to read/write `SettingsStore`.
- **UI**: new singleton "Server List" window (`ui::server_list`, same `WindowHandle<Root>`-
  in-a-`Global` pattern as `ui::settings`), opened from the new top-level menu entry "Server" > "Connect..."
  (mirroring the position of the original's `menuServer` menu, before "Settings"). List sorted
  alphabetically by name (display only, no persisted order), rows with
  Connect/Edit/Remove (Remove with a confirmation dialog, `window.open_alert_dialog`). Add/edit dialog
  (`FavoriteForm`, a `Render` entity of its own like `KeystrokeCapture`/`VuMeter` — not a simple closure,
  it needs its own state for the fields and the identity picker) with automatic clipboard check for a
  `mumble://` link on opening (mirroring `ConnectDialogEdit::updateFromClipboard`, notice with
  Fill/Discard buttons) — dedicated parser `servers::parse_mumble_url` (no `url` dependency, `percent-encoding`
  already available). Identity picker as a list of selectable buttons (no standalone dropdown widget
  existed outside the `gpui_component::setting` framework), not a real drop-down menu.
  The window closes by itself on successful connection (`ui::server_list::close_if_open`, called from
  `main.rs` on `NetEvent::ServerConnected`) — mirroring `ConnectDialog::accept()`.
- **"Server" menu and toolbar**: new top-level menu in `ui::app_menu` (before "Settings", mirroring the
  original's position), entries "Connect..."/"Disconnect" — only these two, the rest of the original
  `menuServer` menu (Information/Search/Access Tokens/Registered Users/Ban List) remains out of
  scope for the future administration STEPs. "Disconnect" icon also added to the
  mute/deafen toolbar of `ui::roster` (explicit user request), separated by a vertical divider with
  padding (`ui::toolbar_divider`, extracted as a reusable component — `gpui-component`'s `Divider` does not
  exist in this project's pinned git revision, verified by reading the vendored source).
  Vendored icon `log-out.svg` (Feather style, consistent with the mic/volume ones already present).
- **Network wiring**: `NetworkBridge::connect`/`disconnect` (existing since STEP 2, never called by any UI
  until now) wired directly to the Connect/Disconnect buttons. The temporary
  `RUMBLE_AUTO_CONNECT_*` env vars (STEP 2-6b) and the functions that read them were removed entirely — the
  real flow replaces them, no double path to maintain. `scripts/run-with-certificate.sh`
  rewritten accordingly (no longer needed to bypass the missing UI).
- **Missing identity at connect time**: if the saved path no longer resolves (identity deleted in the
  meantime), visible error and connection blocked — no silent fallback to anonymous, the same
  no-silent-degradation philosophy as STEP 7.7.
- Test coverage: 377 total (359 pre-existing + 18 new: 11 in `servers::tests` for `FavoritesStore`
  including the same cross-favorite atomicity case as `identity::store`, 6 for `parse_mumble_url`, 1
  for the persistence of `favorites`/`use_keychain_for_servers` in `state::settings`), all green; clippy
  clean apart from the pre-existing unrelated warning on `CodeBlock`. Live UI verification: the executable was
  started successfully in the devcontainer (Vulkan software fallback) and directly on the host, without
  panics, but without being able to visually confirm the rendering of window/menu/dialog for lack of
  screenshot tools in this session — to be verified manually before considering the STEP
  definitively closed.

**Post-review fixes (STEP 8, same live-testing session with the user):**
- **Keychain toggle moved**: it lived inside `ui::server_list` (the window used to choose which
  server to connect to), moved to the "Servers" page of `ui::settings` — the same placement as every
  other storage toggle (`use_keychain_for_identities` in "Identity"), consistency with that precedent
  instead of an exception. `SettingsWindow` gains `favorites_store`/`favorites`/`servers_error` with the
  same "on first open" self-heal already used for identities; `ServerListWindow` just reads
  the persisted toggle (no more migration of its own).
- **"Add Favorite" did not respond to the click — real cause found only after the user's live test**: first
  fix attempt (synchronous clipboard read in `FavoriteForm::new`, potentially blocking for up to 4s —
  see `gpui_linux::linux::wayland::clipboard::Clipboard::read`'s `PIPE_READ_TIMEOUT`) was a real
  problem but **not the cause of this bug** — the user rebuilt and tested, the form still did not
  open, and the same held for "Create new identity" in Settings (a completely different dialog, STEP 7.1's code).
  Real cause, found by reading the source/tests of the vendored `gpui-component`:
  **`Root::render` does not mount the Dialog layer by itself** — confirmed by the comment in its own test
  fixture (`crates/ui/src/text/window_selection.rs`, `ModalScopeTestView`: "mounts the Dialog/Sheet layers
  (which `Root::render` does not mount itself)"). Every window wrapped in `Root::new(view, window, cx)`
  must itself embed `Root::render_dialog_layer(window, cx)` in its render tree, or
  every `window.open_dialog`/`open_alert_dialog` on that window does absolutely nothing visible
  — no panic, no log, the dialog simply never ends up in the tree that gpui draws. Bug
  present since `rumble`'s very first dialog (STEP 7.1's "Create new identity"), never caused by
  STEP 8 — simply no dialog had ever been clicked live before now. Fix: `.children(Root::
  render_dialog_layer(window, cx))` added to the render of every top-level window that opens dialogs/alerts:
  `RumbleWindow` (main.rs, chat link confirmation dialog), `SettingsWindow`, `ServerListWindow`. The asynchronous
  clipboard read fix remains (it was a real freeze risk anyway), but it was not the cause of
  this report.
- **Server List at startup**: it only opened from the "Server" > "Connect..." menu, now it also opens
  automatically right after the main window (after the audio wizard on first launch, same
  order), mirroring `mw->on_qaServerConnect_triggered(true)` called unconditionally in
  `main.cpp` after `mw->showRaiseWindow()` in the original — one click fewer to connect.
- **Dialog opens but is cut off by the window**: after the layer fix, the user confirmed via
  screenshot that the "Add favorite" dialog opens correctly but its content (`FavoriteForm`)
  exceeds the height of the "Server List" window — no scroll, no way to reach Identity/
  OK-Cancel buttons. Cause: `gpui_component::dialog::Dialog` sizes its own card based on the
  content (no `.max_h`/height cap on the widget itself, verified in the vendored source — only
  `.w`/`.max_w` exist), so with enough fields the card grows past the window's edge without
  resizing/scrolling the window having any effect (the dialog is an overlay anchored to the
  viewport, not a child of the scrollable content). Fix: `FavoriteForm::render` is now itself
  `.id(...).max_h(px(360.0)).overflow_y_scroll()` — it constrains its own height independently of the
  window, so that the internal scroll that `Dialog` already sets up for its children (`overflow_y_scrollbar()`,
  never activated before because nothing above was ever shorter than the content) actually kicks in. "Server
  List" window also widened by default (560×480 → 560×640) to make scrolling the exception, not the norm.
- **No visible "Save"/"Add" button (only Enter saved)**: same family of bug as the missing layer,
  found right after — `gpui_component::dialog::Dialog::render` shows a footer with buttons **only if**
  `.footer(...)` is explicitly called; `.button_props(...)`/`.on_ok(...)` alone wire *only* the
  keyboard shortcuts (Enter/Esc → `ConfirmDialog`/`CancelDialog` actions), no button ever ends up in the
  tree (verified in the source: the only point that adds buttons is `.when_some(self.footer, ...)`,
  `None` by default). `AlertDialog` (used by the "Remove favorite?" confirmation) builds its own
  internally through a non-exported `pub(crate)` method (`DialogButtonProps::render_ok`/
  `render_cancel`, invisible outside `gpui_component`) — which is why *that* dialog always
  had its buttons. Bug present in **all four** `window.open_dialog`s of the app, not just this one:
  "Add/Edit favorite" (`ui::server_list`), "Create new identity"/"Import from file" (`ui::settings`),
  external link opening confirmation (`ui::chat`, since STEP 5.2 — never noticed because that dialog only opens by
  clicking a link). Fix: new shared helper `ui::dialog_footer(ok_label, DialogOk)` (Cancel +
  primary button, `ui::DialogOk = Rc<dyn Fn(&mut Window, &mut App) -> bool>` shared between the
  keyboard shortcut and the click) used at all four points — each now shows "Add"/"Save"
  (favorites), "Create" (identity), "Import" (backup), "Open" (link).
- **Connection with a selected identity silently failed as anonymous**: the user could by now
  open/fill in/save the form, but on connecting the server rejected with `WrongUserPw` ("Wrong
  certificate or password for existing user") even though he had selected his own admin identity in the
  picker. The debug log (`RUST_LOG=rumble=debug`, provided by the user) showed the decisive line:
  `connecting to ... as "nico9889" anonymously` — no certificate was being sent at all. Cause:
  `open_favorite_dialog` read `entity.read(cx).identities`, a snapshot taken only once at the
  construction of `ServerListWindow` — and this window now opens automatically at startup (the fix
  just made in this same session), so that snapshot can stay frozen for the whole session:
  an identity created *after* startup (via Settings) never appeared in the picker of that same window
  left open, so it could never actually be selected however much the click seemed to
  work. Fix: `open_favorite_dialog` now re-reads the fresh identities directly from
  `IdentityStore::list()` every time the dialog opens, instead of trusting the cache; the
  `ServerListWindow::identities` field, now useless, was removed.
- **The error persisted even after the previous fix**: the user re-edited the favorite and re-selected
  the identity, but the connection still failed — at that point he asked whether the identity is tied to the
  server in the original client as well. Verified in the source (`ServerHandler.cpp:448-453`,
  `Settings.h:531`): **no** — the original uses a single global identity (`Settings::kpCertificate`,
  set only once by the `CertWizard`) for every connection, no concept of per-server identity.
  The per-favorite `identity_path` is a rumble-only addition (decided in STEP 8's grilling), but a favorite
  without an explicit choice always connected as anonymous instead of falling back to the active global
  identity as the original would — easy to miss (an identity created after the favorite, or
  simply forgetting the additional picker step), and it silently degraded a
  certificate-authenticated account to anonymous instead of reporting it. At the user's explicit request (via
  `AskUserQuestion`): `ServerListWindow::connect_to` now falls back to the active global identity
  (`Settings::active_identity_path`) when the favorite has none of its own assigned, **keeping**
  the possibility of an explicit per-favorite choice (as requested, not just a silent fallback) — and so that
  the identity actually in use does not remain opaque, the "None (anonymous)" button in the picker
  became dynamic: it shows "Use global identity (name)" or "Use global identity (none set — connects
  anonymously)" depending on what is actually set in Settings > Identity at that moment.
- Verification: 377 tests (unchanged), clippy clean (apart from the pre-existing `CodeBlock`). Executable started
  in the devcontainer with Vulkan software fallback: no panic at startup (including the new automatic
  `ui::server_list::open`). Real-click interaction confirmed by the user in person
  (not reproducible autonomously in this session: no working `xdotool`/`ydotool` in the
  devcontainer — the X11 socket is missing, `/dev/uinput` is not passed to the container; screenshot via `grim`
  failed because the user's compositor does not support `wlr-screencopy-unstable-v1`) — all three real
  causes (layer not mounted, form without height cap, footer without buttons) were diagnosed by
  reading the vendored source of `gpui-component`/`gpui`, then confirmed by the user's live test.

### STEP 8.1 — Roster/channel/log context menus — inserted via `/grill-me` — ✅ done (see `STEP_8.1_context_menus.md`)
Opened after a dedicated gap analysis (a line-by-line comparison of `mumble/src/mumble/MainWindow.cpp`'s `qmUser`/
`qmChannel`/`qmListener`/`qteLog` context menus against `rumble/crates/rumble/src/ui/*.rs`): `rumble` has
**no** context menu on the roster (user/channel rows) nor on the log — the only `ContextMenuExt` existing in
the whole crate is the one on images in the chat (STEP 5.8). Executed **before** STEP 9 (not yet started
at the time this step was opened) despite the decimal number — hence "STEP 8.1", not "9.5".

**Scope boundary with respect to STEP 11** ("Advanced server administration"): within this STEP only the actions
that require a single protobuf delta (pattern already established `ConnectionCommand` → `UserState`/`UserRemove`/
`TextMessage` → `Connection::send_raw`, verified identical to the existing `SetSelfMute`/`MoveToChannel` — no
new heavy protocol work) or only client-side state, without new complex dialogs. The rest (ACL
editor, channel structure management, Register, Friend list, Comment/Avatar, User Information, full ban
list) remains STEP 11, but **already appears in this STEP as a disabled menu entry** (stub, same
position as Qt, no tooltip/signal beyond the disabled state) — this avoids having to touch the menu
structure at every piece of the future STEP 11.

**User menu** (in scope): Join (go to the user's channel), Move Here (requires the `Move` permission),
Kick ("reason" dialog), **simplified** Ban (same dialog as Kick with a ban flag — not the full
`BanDialog` with IP/duration/existing ban lists, that remains STEP 11), server-side Mute/Deafen (admin), Priority
Speaker (toggle), Local Mute/Local Ignore/Local Ignore TTS (client-side), per-user local volume slider,
Local Nickname, 1:1 private message. **Disabled stubs** (STEP 11): View/Set/Reset Comment, Reset
Avatar, User Information, Register, Friend Add/Update/Remove. **Local Ignore TTS is also a stub**
even though TTS does not yet exist at all in `rumble` (STEP 14, not STEP 11) — at the user's explicit
request, unlike the other deferred entries that at least have a nearby target STEP.

**Channel menu** (in scope): Join (also from the menu, not just the double click already existing since STEP 5.5),
Toggle Channel Listening (only a checkmark entry in the menu — **no virtual "listener" node in the
tree** as in Qt, see open note below), Copy URL, message to an arbitrary channel ("tree"/
recursive option), Hide/Pin (client-side filter on the tree). **Disabled stubs** (STEP 11): Add sub-channel, ACL
editor, Remove channel, Link/Unlink/Unlink All.

**Log/chat menu**: new context menu with Copy + Select All (consistency with Qt's "standard menu", even though
selection via dragging + Ctrl/Cmd+C already exists since STEP 5.5) plus **Clear** (clears the log, executes
immediately without a confirmation dialog — an exact mirror of Qt, which does not ask for confirmation for this action).

**Permissions**: no local permission tracking in this STEP (`librumble` already decodes `PermissionQuery`
since STEP 5.7 but "no consumer" on the `rumble` side) — the real entries are **always visible/enabled**
(apart from obvious client-side disablings, e.g. Kick/Ban/Move on oneself), the server refuses and the error
arrives visibly in the chat with the same mechanism as `PermissionDenied` already wired up (STEP 4/5.5) —
"no-silent-degradation", a philosophy already consolidated in the project. Real permission tracking deferred,
probably to STEP 11 (where it would be needed anyway for the ACL editor).

**Per-user local state** (Local Mute/Local Ignore/Local Ignore TTS/Local Nickname): new field in
`state::Settings`, certificate-hash → `LocalUserPrefs { local_mute, local_ignore, local_ignore_tts,
nickname }` map, persisted in the same existing TOML (save-on-change, same pattern as `favorites` — not a
dedicated file/store like `IdentityStore`, there is no sensitive material here). User without a hash (anonymous):
state kept only for the session, never persisted, system message equivalent to Qt's `logChangeNotPermanent`.

**Real Local Mute** (really silences the audio, not just a visual preference — verified in `audio/mixer.rs`/
`audio/jitter.rs` that today the `Mixer` indiscriminately sums all speakers in the `JitterBuffer`,
indexed by `session_id`, no existing filter): new `ConnectionCommand::SetLocalMute { session,
muted }` updates a `HashSet<u32>` internal to `drive_connection` (the same thread that already owns the
`JitterBuffer` — **no new `Arc<Mutex<>>`**, consistent with the project's preference for channels/single-owner) consulted by `Mixer::render`/`JitterBuffer::render_into` to skip that speaker.

**Private/channel messages**: reuse the existing Markdown+HTML compose engine (STEP 5), not a plain
text input (Qt itself uses a rich-text editor in the `TextMessage` dialog, not plain text). They appear
**inline in the same main log** (no separate window/tab per conversation, mirroring Qt), with a
"To/From \<name\>" (private) / "To #\<channel\>" (+ "(Tree)" if recursive) prefix that is **clickable** with the
same `clientid:`/`channelid:` mechanism already existing (STEP 5.5) to select in the tree.

**Network**: every action of this STEP follows the `ConnectionCommand` pattern → build the protobuf delta →
`Connection::send_raw` — `UserState` for Move/Mute/Deafen/PrioritySpeaker/Channel-Listening, `UserRemove`
for Kick/Ban, `TextMessage` for private/channel messages. Verified that `UserRemove`/`BanList` are already
decoded on the `librumble` side (`message.rs`) — no protocol gap to fill upstream.

**Out of scope, explicit open notes for the future** (not to be lost):
- **The receive-side HTML sanitizer does not support `<ul>/<ol>/<li>`** — ✅ **done (2026-07-30, post-STEP-9)**:
  verified by reading `Log::validHtml` (`mumble/src/mumble/Log.cpp:642`) that the Qt client **has no
  tag-allowlist sanitizer at all** — it loads the HTML into a real `QTextDocument` (Qt's native
  Rich Text engine) and only checks the link scheme (`allowedSchemes()`) and the maximum rendered
  size; any tag of Qt's Rich Text subset (lists, tables, headers, etc.) passes through intact.
  `rumble`'s `chat::sanitize` instead had a hand-written allowlist that recognized only bold/italic/
  color/link/image — a `<ul>/<li>` arriving from a bot or another client was silently lost.
  Neither `Markdown.cpp` nor the original compose box (`RichTextEditor`, also verified) offers a way
  to *compose* a list, so the gap only concerned receiving/rendering, not sending — not
  implemented on the composer side. Noted at the user's explicit request during STEP 8.1 (off-topic
  with respect to that STEP's context menus), then actually requested and implemented after STEP 9:
  new `Block::List { ordered, items }` in `chat::model` (each `<li>` is flat inlines, no nested
  blocks, the same choice as `Block::Blockquote`), recognized by `chat::sanitize` only at the
  top level (same scoping as `h1`-`h6`/`blockquote`/`pre`), rendered in `ui::chat` with a marker
  (`•` or `N.`) per row. 6 new tests (`chat::model`, `chat::sanitize`).
- **"Listener" node in the tree** (representation of the channels currently being listened to, with its own context
  menu — dedicated volume slider + "stop listening"): Qt represents it as a separate virtual node in the
  tree; `rumble`'s tree model (`ui::roster`) has no similar concept today.
  Introducing it is work on the tree's data model, not just on the menu — deferred, this STEP only brings the
  toggle in the channel menu (checkmark, no dedicated node/slider).
- **Kick/Ban with the full `BanDialog`** (IP/duration/management of the existing ban list), **ACL editor**, **channel
  structure management** (add/remove/link/unlink), **Register**, **Friend list**, **Comment/Avatar** (view/set/
  reset), **User Information** — deferred to STEP 11, already present as disabled stubs in this STEP.

### STEP 8.2 — Bugfix round from real use after STEP 8.1 — inserted via `/grill-me` — ✅ done (see `STEP_8.2_bugfix_round.md`)
Opened by a list of 10 user reports after using the client live with STEP 8.1
completed, with a dedicated `/grill-me` session (investigation in the code before every question, as for
STEP 8.1). Two bugs turned out to be more serious than initially described (self-mute did not
really stop audio transmission; the "Ultra" preset failed because of a real libopus constraint, not a bug
in the wrapper). Full details in `STEP_8.2_bugfix_round.md`.

### STEP 8.3 — Fixes from architectural review (TLS pinning, roster cleanup, secrets hygiene, voice path allocations) — ✅ done (see `STEP_8.3_tls_pinning_and_fixes.md`)

Opened by a complete architectural review of `rumble`+`librumble` (not by a round of live use), explicitly
requested by the user. Most of the code turned out to be already idiomatic; this STEP collected and
fixed the few real findings. The most serious one — no server certificate pinning/TOFU, a full MITM
possible on every connection — required a dedicated `/grill-me` session (the only one with open design
choices): resolved with a new `net::trust_store::TrustStore` (SHA-256, literal `host:port` key,
not Keychain), a fail-fast + reconnect-after-acceptance mechanism (confirmed faithful to the original's
real behavior, not just a simplification on the rumble side), and a dedicated window `ui::cert_trust`
(not the `AlertDialog` overlay, which turned out to clip on a narrow host window). The other fixes
(channel-removal cascade with check of an occupied subtree, iterative channel-tree walk, redacted `Debug`
on `ConnectParams`, `zeroize` on key material, reusable scratch buffers in the Opus path)
did not require design choices. Full details, including the decisions of the `/grill-me` session and the
post-implementation `/simplify` round, in `STEP_8.3_tls_pinning_and_fixes.md`.

**Minor, optional findings — to be considered only incidentally, if those files happen to be touched for other
reasons, they do not justify a dedicated STEP**: missing duplicate counter in `JitterBuffer::push`
(`jitter.rs:133`, harmless today because OCB2 already rejects duplicates at the wire level); `net::voice.rs:847`'s
`frame_number += step` not `wrapping_add` (at `u64` it is not a real bug, just inconsistent with the `wrapping_*`
discipline used elsewhere); `tcp::read_frame` (`tcp.rs:141`) allocates a `Vec` per TCP frame (relevant only
for the `UDPTunnel` fallback). No `cargo-fuzz` target exists in either workspace: if one
is wanted in the future, the two most valuable remain `message::read_message` and `udp::decode` in `librumble`
(both decode untrusted raw bytes, and already turned out clean in a manual audit — a harness
would mainly serve against future regressions, not a known defect today).

### STEP 9 — Settings & config persistence — planned via `/grill-me` (2026-07-30) — ✅ done (see `STEP_9_settings_and_config_persistence.md`)

Audio device selection (done, STEP 7.1 + 7.2's backend selection) is not to be repeated here. Scope
defined in a dedicated grilling session after the closure of STEP 8.3, a single STEP with a
separate commit per area (not numbered sub-STEPs like 7.1-7.7: here the whole scope comes from the same session,
not from requests that emerged at different times).

**A. General, unified local shortcut framework** — entirely replaces STEP 7.2's single
PTT binding.
- New fixed-variant `ShortcutAction` enum, each with a `TriggerKind` (`Hold` or `Press`) decided
  by the code, not configurable by the user. It also absorbs the existing PTT — it does not remain a separate
  field, a single binding mechanism for every action.
- v1: `PushToTalk` (Hold, existing, migrated), `MuteSelf`, `DeafenSelf`, `ToggleTalkingUi`,
  `ServerDisconnect`, `OpenSettings` (Press), plus `CycleTransmitMode` (Press, cycles
  Ptt→Voice→Continuous). No direct `UsePushToTalk`/`UseContinuous`/`UseVAD` variants of the original
  — redundant with the mode dropdown already existing on the Voice page.
- Storage: `Settings::shortcuts: BTreeMap<ShortcutAction, KeyCombo>` (only the actions actually
  bound), replaces `Settings::ptt_key`. **No migration from the old `ptt_key`** (explicit
  user decision: the project is not yet released) — only `PushToTalk → f8` remains
  preset as today, the other actions start unbound, the same "no default" behavior
  as the original for `MuteSelf`/`DeafenSelf` (verified: `MainWindow.cpp:240-247` builds them with a
  trailing `0`).
- "Shortcuts" page: one `KeystrokeCapture` row per action (the widget was already designed for this
  reuse, see its doc comment in `ui::keystroke_capture`). Capturing a combination already assigned to
  another action opens a confirmation `AlertDialog` ("already used by X — reassign to Y?"); on confirming,
  the old binding is removed — a single owner per combination, never multiple dispatch on the
  same combo.
- **Total suppression while typing**: no shortcut (PTT included) fires while a text
  widget has keyboard focus (chat compose box, or an `Input` in an open dialog/Settings)
  — no exception for modifiers. Decision taken after verifying that
  `InputState::on_key_down` (`gpui-component`, pinned checkout `bc174a7`) never calls
  `stop_propagation`, so every key typed in chat would reach `RumbleWindow`'s listener anyway;
  and after verifying that a "does this key produce text?" validation at capture time
  cannot be proven complete for every layout/IME (in particular IME composition for
  CJK) by reading the source alone — so it must be solved structurally on the focus side, not per single key.

**B. UI preferences**
- Theme selector (the 22 built-in `gpui-component` themes, already loaded in `ThemeRegistry` since
  STEP 5.9 awaiting this STEP).
- Always on top: simple on/off (the original has 4 states tied to the "minimal view", which `rumble` does not
  have).
- Remember window size/position between restarts.
- Confirmation before quitting while connected to a server — simplified version of the original's 5-state
  "Quit behavior" (the other states depend on the tray icon, not yet present in `rumble`).
- **Explicitly non-goals** (not in `MISSING_FEATURES.md` — they are architectural choices already made, not
  gaps to recover): the original's Hybrid/Custom/Stacked/Classic layout modes (replaced by `gpui`'s fixed
  resizable panels, since STEP 4); the "Developer" menu (replaced by
  `RUST_LOG`/`tracing`); the channel hierarchy separator string and "show context menu in the
  menu bar" (Qt-specific cosmetic details, low value).

**C. Corrupted config robustness**
- `SettingsStore::open()`: if parsing `settings.toml` fails, the corrupted file is renamed
  to `settings.toml.bck` (overwriting any previous backup — no history accumulates),
  and it restarts from `Settings::default()`. **No selective recovery of "fundamental" fields
  (e.g. `active_identity_path`, `favorites`) in this STEP** — explicitly deferred at the user's
  request; it is not a parity gap with the original, it is only noted as open scope in the
  STEP's summary, not in `MISSING_FEATURES.md`.

**D. Per-OS config format/path**
- No open design questions: `directories::ProjectDirs` + TOML remain the choice, cross-platform
  by construction (already used by `Settings`/`IdentityStore`/`FavoritesStore`). It only remains to **verify
  live on Windows/macOS** when available (today verified only on Linux) — it does not block
  closing the STEP.

### STEP 9.1 — Text wrapping in chat bubbles, panel-relative width cap — ✅ done (see `STEP_9.1_chat_bubble_wrapping.md`)
Opened by a direct report with a screenshot: long lists/rows overflowed the bubble's edge
instead of wrapping. `/grill-me` session: general fix (not just lists), no extra work for
tokens without spaces (`gpui`'s `LineWrapper` already breaks mid-word), width cap made relative to the
panel (`max_w_1_2()`, up to 50%, not a fixed pixel value — changed mid-STEP at the user's explicit
request). **Two failed attempts before the correct one**: the first (`min_w_0()` applied everywhere
in the bubble→document→blocks→lists chain, following to the letter the pattern of `gpui-component`'s
`text/node.rs` for lists) introduced a real bug found by the user live — every bubble collapsed
to the minimum width regardless of the content, never exercised by the existing tests (none
verified a *real* layout size, only data structure). Bisected with a new automated test
that reads real bounds via `cx.debug_bounds` through the whole real window hierarchy (`RumbleWindow`
with `h_resizable` roster/chat, not an isolated `ChatView`) — cause isolated to `min_w_0()` also put on the
`h_flex` row, not just on the `flex_1()` column that actually requires it. 475 tests total (up from 473), clippy
clean. New reusable test infrastructure: `debug_selector` on `chat-bubble-{index}`/`chat-log`.

### STEP 9.2 — Upstream Mumble fix port — ✅ done (see `STEP_9.2_upstream_fix_port.md`)
Opened on 2026-12-05 from a triage of the upstream Mumble (`dedc8fbf..ca092bfa`, 2026-06-28 → 2026-12-04) and
libmumble history (`reviews/2026-12_upstream_mumble_fixes.md`) plus the architecture review
(`reviews/2026-12_architecture_code_review.md`). Ported: state keyed by recycled session/channel ids is forgotten
(#7402, #7517); audio device loss recovery and end of a speech burst when capture stops (#7134); certificate hash
frozen once known (#7541); plus our own bugs: bounded jitter-buffer silence on forward frame-number jumps (remote
crash), 30 s connect/TLS/handshake deadline and dead-server detection after 4 unanswered TCP pings, UDP voice in the
TCP peer's address family (IPv6), bracketed IPv6 hosts in `mumble://` links. 475 → 509 tests. The timeout logic is
expected to move down into librumble (work package WP-L03, planned in `librumble/porting/plans/`); rumble aligns then.

### STEP 9.3 — Dependency refresh, GPUI Kit 0.12, Rust 1.100, plaintext tunnel voice — ✅ done (see `STEP_9.3_dependency_refresh.md`)
`mumble-client` pin moved from `67c1594` to librumble `188f1da` (WP-L01 + WP-L02 + a dependency refresh). GPUI stack
moved to GPUI Kit 0.12 / `gpui-pre` 0.3.15 from crates.io with exact pins (owner decision, replacing STEP 5.9's
`git` dependencies); this requires **Rust 1.100** (owner decision; `rust-toolchain.toml`). cpal 0.18, rodio 0.23,
sonora `6f6aaa8`, keyring `=4.2.0` and a semver refresh of the rest. Tunnelled voice is sent and read as plaintext,
as upstream and Murmur do (item 1 of `WP-R02-rumble-tunnel-and-udp.md`; its UDP-policy item is still open).

### STEP 9.4 — Security and robustness fixes from the architecture review — ✅ done (see `STEP_9.4_security_and_robustness.md`)
From `reviews/2026-12_architecture_code_review.md` (2026-12-05): secrets, settings and the trust store written
owner-only (0600 files, 0700 directories) and atomically (`secure_fs`); a damaged TLS pin store fails closed with a
`.bck` copy instead of silently becoming empty; identities are listed without reading private keys (no Keychain
call when opening Settings); a connection starts in the user's self-mute/deafen state and drops audio captured
before it; redacting `Debug` for every type holding a saved password; no per-packet allocation in rumble's voice
pump; client version logged at startup and the peer endpoint on every connection log line (upstream #7252,
#7342). Owner decisions: the damaged pin store keeps the current behaviour (explicit error, then a fresh store);
the default log filter becomes `warn,rumble=info`. Allocations left inside librumble are WP-L04's subject.
514 → 534 tests.

### STEP 9.5 — UX and accessibility fixes from the UI/UX review — ✅ done (see `STEP_9.5_ux_and_accessibility.md`)
From `reviews/2026-12_ui_ux_review.md` (2026-12-05): unsent chat text is kept with a reason, and the placeholder
names the target channel; deleting an identity asks for confirmation; connection state in the window title, the
title bar (with Cancel) and the Server List; F1-F24 push-to-talk keys work while typing and the wizard names the
key; accessible names on icon-only buttons and pressed state on mute/deafen; keyboard navigation and collapse in
the roster with a transmit indicator; theme-derived colours that reach WCAG AA contrast (own and others' bubbles
distinct); a show-password toggle on password fields (owner request); "Server:" label dropped from client
notices; favorite form validation. Not done: screen-reader roles for chat log and VU meters (F07), shortcut Clear
(F27), roster empty state (F34). 534 → 563 tests after the merge with STEP 9.4.

### STEP 9.6 — Alignment to librumble WP-L03 and WP-L04 — ✅ done (see `STEP_9.6_librumble_alignment.md`)
`mumble-client` pin moved from `188f1da` to librumble `6132f2e` (main: WP-L03 connection timeouts and keep-alive,
WP-L04 allocation-free voice). Connecting now uses librumble's `connect_host` and `Connection::establish` under
`Timeouts::default().with_deadline(now + 30 s)` (STEP 9.2's 30 s promise kept, stage still named; the Mumble handshake
is bounded to 25 s after TLS); the keep-alive is `ping::KeepAlive` in a `biased;` `select!` (missed ticks delayed, not
burst); `client_cert_tls` is an adapter over `tls::client_config_with_client_auth`. Voice is encoded into a reused
buffer and decoded into PCM buffers the jitter buffer recycles: measured with a counting allocator, 0 allocations
per packet and per pump tick in steady state (1 at the pin move, 2-4 before WP-L04); 5 per talk spurt remain at its
edges (recorded, with a proposal). Fixed on the way: a duplicate `frame_number` inflated the jitter buffer's sample
count. STEP 9.2 §3 corrected (upstream's 30 s timer covers TCP and TLS). 563 → 574 tests.

### STEP 9.7 — Voice transport policy, Force TCP, per-server UDP memory (WP-R02 part 2) — ✅ done (see `STEP_9.7_transport_policy.md`)
`mumble-client` pin moved from `6132f2e` to librumble `c156822` (main, WP-L05). rumble's own `UdpPolicy` (tunnel
until a UDP pong, 1 s UDP ping timer, 10 s loss) and `ResyncPolicy` (every 5th decrypt failure) are replaced by
librumble's `transport::TransportPolicy` and `voice::ResyncRule` (ADR-0052): voice starts on UDP, the UDP ping goes
with each 5 s TCP keep-alive ping (none on a pre-1.5 server), a fallback to the tunnel after more than 20 s and 4 pings
without a counted datagram in one direction, a return after 4 each way, a tunnelled ping while on the tunnel, a resync
request only after more than 5 s without a datagram that decrypts. Owner decisions R-D1..R-D6 all as recommended: an
icon with tooltip on the own roster row (radio/UDP muted, cable/fallback warning, cable/Force TCP normal colour; the
row's accessible name names it); "UDP did not work" remembered per `host:port` in `settings.toml`; a new Settings
"Network" page with "Force TCP mode", applied at once; a chat line with upstream's sentences on every automatic
fallback and return. 574 → 583 tests. **R-D2 amended by the owner on 2026-12-06** (STEP 9.8): the icon is shown only
while voice goes through TCP (fallback or Force TCP), never over UDP nor on a pre-1.5 server; the accessible name
follows.

### STEP 9.8 — Remaining UX items: transport icon, screen-reader roles, shortcut Clear, roster empty state — ✅ done (see `STEP_9.8_remaining_ux.md`)
The owner's R-D2 amendment (WP-R02): the transport icon on the own roster row appears only while voice goes through
TCP (cable, warning colour on the automatic fallback, normal colour under Force TCP, tooltips unchanged); nothing over
UDP, and a pre-1.5 server reports no transport (the STEP 9.7 residual). The rest of the UI/UX review left by STEP
9.5: F07, the chat log is a `Log` and polite live region whose messages are `ListItem`s named "Alice, 12:03: text"
(own messages are not announced), and the VU bars are named ProgressIndicators ("Mic level", "Voice activity,
threshold 60%"); F27, a Clear button on every Shortcuts row and a new bindable action "Clear chat log" (unbound by
default); F34, the empty roster says "Not connected" with a "Connect…" button, or names the attempt while connecting.
GPUI has no `live` API, so it is written on the node through the synthetic-children hook as GPUI Kit's `LiveRegion`
does; the VU bars stay `ProgressIndicator` (the kit fixes the role). 583 → 590 tests.

### STEP 9.9 — librumble wave 1: pin move, L1 test, ping statistics, key wiping, announced senders, 64 decoders (WP-R03 part 1) — ✅ done (see `STEP_9.9_librumble_wave1.md`)
`mumble-client` pin moved from `c156822` to librumble `27e057e` (main, WP-L06 review fixes wave 1, additive); the lock
diff is exactly the one of WP-R03 §1.1 and rumble compiled unchanged. The crash fix comes with the pin: a regression
test sends a 1.4 session the tunnelled payload `0x80` plus 100 000 `0xF8` on a 2 MiB stack and expects a refusal (it
aborts the process at `c156822`). `ping_stats` uses librumble's `PingStats::from`, so `late`/`lost` no longer show
4 294 967 295 to other users. rumble's two copies of the voice key (the handshake's `CryptSetup`, each `CryptSetup`
message) are held in `Zeroizing` guards (D-7); `VoicePath::start` now takes the crypt setup and version instead of the
whole outcome. D-5 (C): voice plays only from sessions the server announced (handshake users, later `UserState`,
removed on `UserRemove`); other senders are decoded but dropped as `IncomingOutcome::UnknownSender`, with no stream and
no talking event, and the jitter buffer caps its streams at the session's decoder cap, evicting the least recently heard
speaker with a `false` talking change. D-4 (C, owner): `VOICE_MAX_DECODERS` = 64 on every `VoiceSession`. 590 → 598
tests. Certificate verification (WP-R03 §1.7) is STEP 9.10.

### STEP 9.10 — Server certificate verification: public certificates validate, self-signed ones stay pinned (WP-R03 part 1) — ✅ done (see `STEP_9.10_certificate_verification.md`)
WP-R03 §1.7, owner decisions D-1 (A), D-2 (E), D-3 (today's format only), D-8 (A). The server certificate is now
checked inside the TLS handshake by librumble's verifiers (`27e057e`), never by the accept-any one: a server with a
stored pin is accepted only with that certificate (strict, as before); a server without one is accepted when its
chain validates for the host name against the operating system's roots (`rustls-native-certs`, loaded once per
process, source and counts logged; empty store → every unpinned server asks); otherwise "Untrusted certificate" says
why (unknown authority, expired, other name, …). A pinned server whose certificate validates loses its pin after the
connection, so public servers stop asking on renewals; a pinned server presenting a new, publicly valid certificate
still asks "Certificate changed", says it appears to be valid, and Accept lets the next attempt connect with it. Accept
itself writes nothing: the store changes only after that attempt's TLS handshake has proven the server's key, and
only if the pin the prompt showed is still stored (review of STEP 9.10). The trust file keeps its format (64 hex digits,
read in either case; `sha256:` is not read) and is read before the TCP connect. `sha2`/`subtle` left the manifest.
598 → 628 tests, 15 of them through a real TLS listener with `rcgen` certificates.

### STEP 9.11 — Readable saved identities: certificate name, email, date and fingerprint (UX-36) — ✅ done (see `STEP_9.11_identity_labels.md`)
UX-36 (owner, 2026-12-12): Settings › Identity › "Saved identities" showed each identity by its file stem, so an
auto-generated identity and one imported from a Mumble backup looked alike. Each row now shows the certificate's
subject CN (file stem without one) with "(active)", then the email, "Added YYYY-MM-DD HH:MM" and "SHA-256 BA:4B:1F:9C" as separate items with an icon each (no text separator, owner 2026-12-12), then
the file stem, muted; the text column shrinks and wraps. The date is the file-name timestamp (when the identity was
generated or imported), not notBefore, which is 1975-01-01 for every certificate rumble generates. `IdentityStore::list`
reads each certificate once, never the Keychain (`.cert` file, or the password-less `.p12`); an unreadable file or a
`.p12` with a password falls back to the stem without a prompt; names are cut to 64 characters. The delete
confirmation and the favourite form's identity picker show "Name (BA:4B:1F:9C)". `StoredIdentity::label` became
`file_stem`. No new dependency (fingerprint via `mumble_client`'s `CertificatePin`). 628 → 639 tests.
Open: on 2026-12-12 the owner found `~/.config/rumble/` missing on their computer (settings and trusted_certs.toml gone, no `.bck`), and an imported identity missing from `~/.local/share/rumble/identities/`; no code path in rumble deletes them; cause unknown, to investigate if it recurs.

### STEP 9.12 — librumble wave 2: pin move to WP-L07, credentials builder, self-wiping CryptSetup, typed Reject, Channels (WP-R03 part 2) — ✅ done (see `STEP_9.12_librumble_wave2.md`)
`mumble-client` pin moved from `27e057e` to librumble `2f2587a` (WP-L07, the breaking review-fixes release); the lock
changes only the three librumble `source` lines. Migration per librumble's `MIGRATION-L07.md` §2.2 and its diff:
`Credentials::new(..).with_password(..)`, `RejectKind` in `describe_handshake_error` (texts unchanged), `SecretCryptSetup`
in `VoicePath::start`/`apply_crypt_setup_update` (STEP 9.9's `Zeroizing` guards removed, the type wipes itself; the
handshake copy is still dropped once the voice path is built), `codec::Channels` through `opus_channels`,
`send_udp_ping` without `now`, `HandshakeOutcome::default()` in tests, `ServerSync` with a session in the stream-error
test. `ConnectParams::password` is now `Option<Zeroizing<String>>`; UDP results go through librumble's
`ResyncRule::observe_datagram` (same values). No change visible to users from rumble's code; from the pin, a server
past the handshake limits or with a session-less `ServerSync` is refused with the library's text, oversize datagrams
are dropped undecrypted. F-R1-4/4b/4c closed by the pin; F-R1-10g still open, the no-roots sentinel stays. 639 → 640
tests.

### STEP 9.13 — librumble F-R1-10g: refuse-all verifier replaces the no-roots sentinel — ✅ done
`mumble-client` pin moved from `2f2587a` to librumble `498caa9` (PR Mello-Bot/librumble#17, additive); the lock changes
only the three librumble `source` lines. With no pin and no roots, `client_cert_tls::server_trust_config` now calls
`tls::refuse_server_certificate` instead of pinning 32 zero bytes, and `no_roots_sentinel` is removed. The prompt is
unchanged (reason "no trusted certificate authorities configured", no previous pin). 641 tests, unchanged.

### STEP 9.14 — gpui-pre 0.3.16, gpui-component 0.13.0 — ✅ done
`gpui-pre` 0.3.15 to 0.3.16 (zed@344bcda) with `gpui-component` and `gpui-kit-assets` 0.12.0 to 0.13.0, the release
that pins it. One API change matters: `App::open_window` now returns a `Task` and opens the window later, and dropping
the task cancels the opening (so `let _ = cx.open_window(..)` compiles and never shows the window).

- `main.rs`: everything that needs the main window waits for it in one task, then runs in the same order as before. A
  failure to open it is logged and quits (it was a panic).
- New `ui/single_window.rs`, `SingleWindow`: the handle and the pending task of the windows of which only one may be open
  (Settings, Server List, Talking UI, image viewer). A second request while opening opens no second window; a close
  request cancels the opening; for the image viewer the last image clicked wins. It must keep `open_window`'s own task: a
  task that awaits it is dropped too late to cancel it (found by the tests).
- The certificate prompt and the audio wizard detach the task and log a failure.
- 645 tests (4 new); started under Xvfb with an empty configuration: main window, audio wizard and Server List open.
- Emoji: 0.3.16 recognises colour fonts by their tables, not by the name `NotoColorEmoji`, but still has no COLRv1
  drawing and not yet zed-industries/gpui#417, so nothing changes on Fedora 43+ (see `STEP_5.6b_image_and_emoji_root_cause.md`).
- **Upstream moved:** Zed published `gpui` 0.3.0 on crates.io (2026-12-09), and `gpui-component` 1.0.0 and later build on it
  instead of `gpui-pre`. 0.13.0 is the last `gpui-component` on `gpui-pre` so far; the move to `gpui` 0.3 and
  `gpui-component` 1.x is an owner decision, not planned yet.

### STEP 10 — Cross-platform packaging
Windows/Linux/Mac build and packaging, icons, hardening for release
v1. The first part, a Flatpak for Linux (STEP 10.1), was planned in `WP-R17-flatpak.md` and is described in `STEP_10.1_flatpak.md`. The second, the
system tray (STEP 10.2), was planned in `WP-R18-tray-icon.md` and is described in `STEP_10.2_tray_icon.md`. A zip for Windows is built on
request only; what is open there is in `STEP_10.3_windows.md`.

### Parity with the official client — planned in waves, see `WP-R04-parity-waves.md`
Owner request of 2026-12-21: a few features at a time, one wave per STEP from 9.16 on, with an interface review as the
second wave. Accepted on 2026-12-21; wave 1 is done (`STEP_9.16_context_menus_by_permission.md`). Its waves replace item
11 below.

## STEP — post-v1 (priority order)

Each of these requires a dedicated `/grill-me` session before
starting, since the design is still entirely to be defined.

11. **Advanced server administration**: ACL editor, ban list, user
    registration, editing (not just reading). **Open design note** (from the post-STEP-8.1
    bugfix round): the user pointed out that having both "Link"
    and "Unlink" as separate entries in the channel context menu doesn't make
    much sense — verified that Qt does exactly the same (both
    always present, enabled only by the ACL permission, not by the real link
    state, `MainWindow.cpp:2701-2706`), so the current STEP 8.1
    remains faithful to the original with the two separate stubs. To be reevaluated here,
    when these entries become real, whether it is worth consolidating them
    (e.g. a single entry that changes text based on the state, or a
    submenu) instead of replicating Qt line by line.
12. **Global shortcuts**: **done** for Linux through the desktop portal (`STEP_12_global_shortcuts.md`, planned in
    `WP-R19-global-shortcuts.md`). Windows followed in STEP 10.3; macOS and X11 come with their packages.
13. **Audio recording** of conversations: **done** (`STEP_13_recording.md`, planned in `WP-R26-recording.md`).
14. **Text-to-Speech** for messages/events.
15. **Positional audio**, through Mumble Link and without plugins: **done** (`STEP_15_positional_audio.md`, planned in
    `WP-R27-positional-audio.md`).
16. **Choosing the visible part of an avatar** and 17. **a chat made of text, without bubbles**: **done**
    (`STEP_12.2_avatar_crop_and_text_chat.md`, planned in `WP-R20-avatar-crop.md` and `WP-R21-text-chat.md`). A theme for light and one for dark: `STEP_12.4_light_and_dark_themes.md`. A sound for who speaks while muted: `STEP_12.5_reminder_while_muted.md`.
18. **The "User" menu, exporting the chat and the header of narrow bubbles**: **done** (`STEP_12.3_user_menu.md`).
19. **The version in "About Rumble" and in the Settings window**: **done** (same log).
20. **Voice activation that lets fewer noises through**: planned in `WP-R22-voice-activation.md`, waits for the owner's decisions; review in
    `reviews/2026-12_audio_capture_review.md`.
21. **Dragging users and channels in the tree**: **done** (`WP-R23-dragging-in-the-tree.md`).
22. **Received voice in stereo**: **done** (`WP-R24-stereo.md`).
23. **Lost voice packets are filled in, sent packets are protected and have a constant size**: **done** (`WP-R25-lost-packets.md`).

The **in-game overlay remains permanently out of scope** (replaced by the
Talking UI, already in v1 — STEP 7).

## Recorded technical decisions (summary log of the grilling session)

| Area | Decision |
|---|---|
| Workspace | Separate `rumble/`, `librumble` as a path dependency |
| GUI | `gpui` + `gpui-component` (crates.io, exact pinned versions — see STEP 1; back on crates.io as GPUI Kit 0.12 / `gpui-pre` in STEP 9.3, after STEP 5.9's `git` period) |
| Toolchain | Rust 1.100 for rumble (`rust-toolchain.toml`, STEP 9.3), required by GPUI Kit 0.12 |
| Voice transport icon | Shown on the own roster row only while voice goes through TCP (automatic fallback or Force TCP), never over UDP or on a pre-1.5 server (owner decision 2026-12-06, amending WP-R02 R-D2; STEP 9.8) |
| Legacy servers | Servers older than Mumble 1.5 (legacy voice format) are **not supported** for outgoing voice, by design in librumble (`LegacySendingNotSupported`); rumble shows a one-time notice and keeps the TCP channel (chat, roster) working (owner decision, 2026-12-05) |
| System Keychain default | The system Keychain stays **opt-in** (off by default) for identity keys and server passwords, as decided in STEP 7.7; re-confirmed after the 2026-12 review (AR-06a), since STEP 9.4 already makes the file storage owner-only (0600/0700) (owner decision, 2026-12-05) |
| Log/rich-text | Custom-sanitized HTML subset, no WebView, no JS |
| Voice — assembly | `VoiceSession` in `librumble` (STEP 6a), I/O in `rumble` (STEP 6b) |
| Voice DSP | **Revised in STEP 6c**: `sonora`/`sonora-agc2` (pure Rust), no longer `webrtc-audio-processing` (no VAD, broken build on Windows — see STEP 6c) |
| Async runtime | Dedicated Tokio on separate threads + channels to the gpui executor |
| Markdown input | Port of `Markdown.cpp` behavior, Enter/Ctrl+Enter as in the original, no content sniffing |
| Newlines in chat | Fix: single newline → `<br/>` (intentional deviation, UX) |
| Images in chat | Constrained to the box width, no overflow; fullscreen zoom/pan viewer on click (fix compared to the original) |
| Notification sounds | `rodio`, stream separate from voice; replacement pack in `assets/sounds/`, wired incrementally STEP by STEP |
| Overlay | Permanently out of scope, replaced by Talking UI (v1) |
| Positional audio | Mumble Link only, off at first; own HRTF filters for headphones, no dependency; the Flatpak does not get `--device=shm`, the settings page shows the command (owner decisions, 2026-12-28; STEP 15) |
| Plugins | Permanently excluded |
| Git | Independent local repo, minimum one commit per STEP |
| Unit tests | At least partial coverage per STEP, honestly declared in the summary; UI/hardware areas exemptible |
