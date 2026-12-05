# STEP 5.6 — Fourth round of UI/UX feedback (3 reports, via `/grill-me`)

Status: **done** (2 of 3 implemented; the third remains an open investigation with diagnostics ready).

Opened by 3 reports after STEP 5.5, discussed in a `/grill-me` session before implementing —
every ambiguous point confirmed with the user before writing code, not assumed.

## 1. Images and emoji still invisible

The user provided the real HTML message received (bot "Now playing", `<img
src="data:image/webp;base64,...">` **not** inside a link — different from the STEP 5.5 case — plus the
🎵 emoji in a `<b>`). Before speculating, direct verification: a temporary test in `chat::sanitize` ran
that exact string through `sanitize()` — it **decodes perfectly**: `Inline::Image`
with `mime: Webp`, 966 bytes, 64×64, and the emoji survives intact in the `TextRun`. Also confirmed outside
`rumble` (Pillow decodes the same WebP without problems). The sanitizer is not the cause.

Asked the user (via `/grill-me`) whether the roster's SVG icons (mic/volume/channel group) are
visible: **yes**, only raster images and color emoji are not. This isolates the problem to
`gpui`'s bitmap composition pipeline (different path from the SVG one — verified by reading
`platform.rs`: `ImageFormat::Svg` goes through `svg_renderer.render_pixmap`, the other formats through
`image::load_from_memory_with_format` + RGBA→BGRA conversion), not to a logic bug in `rumble`.
Without access to a display in this environment, it is not possible to go further by reading only the code.

**Decided with the user**: add diagnostics and test live, instead of continuing to speculate.
`ui::chat::render_image` now logs (`tracing::debug!`) mime/bytes/dimensions/computed height for each
rendered image — if that line appears with correct data but the image remains invisible, the
problem is confirmed on the `gpui`/GPU side and not the data side. `scripts/run-with-certificate.sh` also documents
`gpui`'s own automatic error log (`log::error!("Failed to load asset")`, already
routed into `tracing`) to look for in the same run.

**Not resolved in this STEP** — remains an open note pending a live run with
`RUST_LOG=rumble=debug` and its output.

## 2. Auto-scroll on message arrival

Before implementing, clarified with the user what exactly they meant by "scroll the log by the height
of the message": not an unconditional scroll (which would have yanked the view away from someone reading history higher
up, contradicting the explicit choice of STEP 5.2), but the standard chat behavior —
stay anchored to the bottom if you are already there, otherwise no change.

`ChatView` gains `is_scrolled_to_bottom()` (factored out of the calculation already used for the visibility of the
"scroll to bottom" button) and two new public methods, `push_incoming`/`push_system_message`, which
wrap the namesakes of `ChatLog` with the "was I already at the bottom?" check before and a `scroll_to_bottom_now()`
after, if so. `main.rs` now calls these instead of `log_mut().push_*` directly — applied
uniformly to incoming user messages **and** to system messages (join/leave/kick/errors/...), not only
to the former, for consistency (otherwise a system event arriving while at the bottom would have left the
user "one row behind" in a way inconsistent with a normal message).

## 3. "Subtle" server messages

Confirmed the scope with the user: it applies to **all** system messages (roster events, permission
denied, connection errors — everything that goes through `push_system_message`), not only the roster
events introduced in STEP 5.5.

`render_message` now detects a system message (`sender_name.is_none()`) and delegates to a new
function `render_system_message`: a single inline row — "HH:MM Server: text" — dimmed color
(`colors.muted_fg`) on timestamp, label and text, no bubble. The dimmed color is applied
explicitly on the style passed to `render_document` (not left to the inheritance of the container's
`.text_color()`, which does not touch `TextRun`s already built with their own color).

## Test coverage

`cargo test --package rumble`: **164 tests**, all passing (no new testable non-UI logic in
this round — the three changes are all in the `Render`/gpui rendering path, not testable in
isolation, consistent with the project convention). `cargo clippy --package rumble --all-targets`:
no new warnings. `cargo build --package rumble`: clean.

## Open notes for the following steps

- Point 1 (invisible images/emoji) remains open — a live run with `RUST_LOG=rumble=debug`
  and its output is needed to continue the investigation. If the "rendering chat image" log appears with
  correct data but the image remains invisible, the next step is probably to look for known issues in
  the `gpui` repository (bitmap/texture on this GPU/driver combination) rather than continuing to
  search in `rumble`'s code.
- This is now the third bitmap/text rendering problem not visually confirmed in this project
  (invisible icons from STEP 5.2, now images+emoji) — if the pattern repeats, a dedicated
  structural investigation is worthwhile instead of treating them case by case.

## Post-hoc cleanup (`/simplify`, after STEP 5.6b) — round 1, only the STEP 5.6/5.6b diff

First cleanup pass (not a correctness one), initial scope limited to the STEP 5.6/5.6b diff — 4
independent review agents (reuse, simplification, efficiency, altitude) on `chat/sanitize.rs`,
`main.rs`, `ui/chat.rs`. The `ServerConfig` plumbing of STEP 5.7 (`net/bridge.rs`, `state/mod.rs`) is
explicitly excluded — not yet started. **Scope corrected in round 2 below**: the user
clarified that "verify all steps" means all the code generated so far, not only the latest
diff — see that section for the pass over all of `crates/rumble/src`.

**Applied**:
- `ChatView::push_incoming`/`push_system_message` (introduced in this STEP) duplicated the same
  pattern "check `is_scrolled_to_bottom()`, delegate, then `scroll_to_bottom_now()` if so" — extracted into
  a single private `follow_bottom(&mut self, f: impl FnOnce(&mut ChatLog) -> T) -> T`, the two
  public methods are now one-liners.
- `main.rs`: the `preview` field of `tracing::debug!("incoming text message", ...)` (truncation to 500
  characters of the incoming text) was built with a `let` before the macro, so it allocated on every
  incoming message even with `rumble=debug` disabled — moved as an inline expression of the
  argument (`preview = %...`), where `tracing`'s lazy gate skips it when the level is off.
- `ChatView::log_mut()` (mutable, bypassed the "stay at the bottom" check just introduced) replaced by
  read-only `log()` — the only real caller (`main.rs`'s test) only reads `.messages.len()`,
  no loss of coverage.

**Flagged but not applied** (out of scope for a cleanup — it would change behavior or require
work well beyond this STEP, not `/simplify` tasks):
- The "retry with trailing `/` removed" fallback in `decode_data_image` (STEP 5.6b) fixes the symptom for
  `<img>` `src`, not the cause (html5ever absorbing the self-closing slash into an unquoted
  attribute) — the same cause could reappear on `<a>`'s `href`, without a structural fix in the HTML
  parsing layer. Note for any future occurrence of the same symptom elsewhere.
- `render_message` uses `message.sender_name.is_none()` as a proxy for "is a system message": a
  real user message whose author is not yet resolved in the roster (e.g. before the initial sync
  completes) would have `sender_name: None` in the same way and would be rendered as a "Server:" system
  row. A deeper fix (an explicit field/variant on `ChatMessage`) touches the constructor in
  `state/chat.rs` and its tests — not contained in a cleanup limited to this STEP's diff.
  **Round 2 update**: the same flag re-emerged independently from 3 reviews over all the
  code (not just the diff), a signal strong enough to justify the fix — see round 2
  below, now resolved with an explicit `ChatMessage::is_system` field.
- The diagnostic `tracing::debug!("rendering chat image", ...)` in `render_image` (STEP 5.6, point 1
  above) re-emits the same identical data on every redraw of `ChatView::render`, not only when
  an image arrives/decodes for the first time — left unchanged because it is exactly the
  temporary diagnostic awaiting the live `RUST_LOG=rumble=debug` run mentioned above as an
  open note: touching it now would risk interfering with that verification still to be done.

**Verification**: `cargo build`/`cargo test`/`cargo clippy --all-targets` run in the devcontainer
(`alsa-sys` requires system libraries absent on the host) — 166 tests, all passing, no new
clippy warnings (the only one present, `enum_variant_names` on `chat::model::Block::CodeBlock`, pre-exists and
is outside this diff).

## Post-hoc cleanup (`/simplify`, after STEP 5.6b) — round 2, all the code up to STEP 5.6b

At the user's explicit request ("verify all steps means verify all the code
generated so far"), same 4-lens pass but over all of `crates/rumble/src` (26 files, ~6900 lines,
STEP 1→5.6b), not just the latest diff. STEP 5.7 (`ServerConfig`) remains excluded as in round 1, even
though a stub arm already exists in `net/bridge.rs`/`state/mod.rs`/`main.rs`.

**Applied**:
- `ImageMime ↔ image::ImageFormat/gpui::ImageFormat` table duplicated **4 times** (`chat/sanitize.rs`,
  `ui/chat.rs`, `ui/image_viewer.rs`, `ui/roster.rs::decode_avatar` — the latter bypassed
  `ImageMime` entirely, going straight to `gpui::ImageFormat`) — flagged independently by 3 of the 4 reviews.
  Consolidated in two places: `ImageMime::from_image_format` (in `chat::model`, stays gpui-agnostic by
  design — see the module doc) and `ui::gpui_image_format` (new, in `ui/mod.rs`, the only place with
  a `gpui` dependency for this conversion).
- "Name from roster" resolution duplicated in `main.rs`/`ui/chat.rs`/`ui/roster.rs`, each with its own
  `.get(&id).map(|x| x.name.clone())` and a different fallback — `Roster` already had private `user_name`/`channel_name`
  (with placeholders like "someone", meant for the sound-triage system messages) but no
  fallback-free primitive to reuse elsewhere. Added public `Roster::user_display_name`/`channel_display_name`
  (`Option<&str>`, no fallback), with `user_name`/`channel_name` now built on top of these;
  the three external call sites now use them instead of re-implementing the lookup.
- `chat/sanitize.rs`: the tag→style map (`b`/`i`/`s`/`code`/`span`) was written twice, in
  `visit_inline` and `collect_text_runs` — extracted into `style_for_tag`, shared by both.
- `main.rs`: almost identical tail (~10 lines: extend `sounds_to_play`, then `push_system_message` for
  each event) duplicated between `NetEvent::UserState`/`NetEvent::UserRemove` — extracted into
  `apply_roster_events`.
- `chat/markdown.rs`: bold/italic/strikethrough/inline-code were 4 copy-pasted blocks "try the
  regex, wrap in a tag, advance the cursor" — extracted into `try_wrap`.
- `state/roster.rs`: `channel_order`/`user_order`, comparators passed to `sort_by`, recomputed
  `.to_lowercase()` on every comparison instead of once per element — converted into key functions
  (`channel_order_key`/`user_order_key`) used with `sort_by_cached_key`, which calls the key only once
  per element.
- `identity/store.rs`/`identity/mumble_compat.rs`: `TestDir` (test temp dir, removed on drop) was
  defined identically in both files — extracted into `identity::test_support` (new
  `#[cfg(test)]` module), parameterized on the directory name prefix.
- `ui/chat.rs`: `ChatView::render` cloned the entire `Roster` (all channels **and all users**,
  avatars included) on every render just for the "(channel name)" badge in a message header —
  replaced with a lightweight snapshot of only `channel_id → name` (`BTreeMap<u32, String>`), the only thing
  that `render_message` actually reads from that parameter.
- `state/roster.rs`: `User::texture` was `Vec<u8>` — every `Roster::clone()` (including the one that
  `RosterView::render` does on every frame to populate `uniform_list`, which really needs the full
  user data, avatar included) deep-copied the avatar bytes of every online user. Changed
  to `Arc<[u8]>` (same choice already made for `chat::model::Image::bytes`) — a `Roster::clone()` now
  increments a refcount instead of re-copying the bytes.
- `render_message` used `sender_name.is_none()` as a proxy for "is a system message" (see the note
  in round 1 above) — flagged independently by all 3 reviews that checked it (implicit
  reuse excluded), a signal strong enough to justify the fix even though it touches
  `state/chat.rs`. Added `ChatMessage::is_system: bool`, explicit, set to `true` only by
  `push_system_message`; `render_message` now checks that instead of `sender_name.is_none()` — a
  real message whose author is not yet known to the roster now renders correctly as a normal
  message, no longer as a "Server:" row.

**Flagged but not applied** (would require a caching/generalization architecture beyond the scope
of a cleanup, or is too speculative to act on without an observed real case):
- `ui/chat.rs::gpui_image_source`/`ui/roster.rs::decode_avatar` re-decode/re-wrap every image
  into a new `Arc<gpui::Image>` on every render, not only when the image arrives — would require a
  cache (e.g. the decoded `gpui::Image` stored next to the raw bytes) to avoid the repeated work; not
  contained in a cleanup.
- The hypothesis that the same html5ever bug as STEP 5.6b (self-closing slash absorbed into an unquoted
  attribute) might reappear on `style="color:...''` of an unquoted `<span>` is plausible but not
  observed in a real message — no action until a concrete case shows up.
- Minor duplication, only in tests: handshake boilerplate repeated in the `#[tokio::test]`s of
  `net/bridge.rs`, window/roster setup repeated in the `#[gpui::test]`s of `ui/chat.rs`, almost identical
  mute/deafen builders in `ui/roster.rs`, almost identical sound/message formatting blocks
  in `state/roster.rs`'s sound-triage (different verb, same shape "You were X by {actor}" / "You X
  {name}" / "{name} X by {actor}") — flagged by the agents but left: the gain is marginal and in
  at least one case (sound-triage) the risk of accidentally altering a message text already covered by
  exact tests is not worth the readability benefit.

**Verification**: same cycle as round 1 (devcontainer, `alsa-sys` absent on the host) after each group of
changes — 166 tests, all passing, no new clippy warnings (same single pre-existing one,
`enum_variant_names`).
