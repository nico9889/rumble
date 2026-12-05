# STEP 5 — Log / text chat

Status: **done**.

## Unexpected discovery that changed the design: `gpui-component::TextView::html()` is not usable

`PLAN.md` assumed it could pass sanitized HTML to `gpui_component::text::html()` for rendering
the log. Investigating the real implementation (`gpui-component 0.5.1`, `src/text/`) before
writing the sanitizer, three limitations emerged that make it unusable for this STEP:

1. **No `data:` URI support for `<img>`**: `gpui`'s `img()` pipeline resolves only
   `http(s)://`/local paths; a `src="data:..."` triggers an HTTP GET attempt that is bound to
   fail. Images, however, are explicitly required as `data:` URIs by `PLAN.md`.
2. **No click hook on images**: `TextView`'s HTML parser never sets
   `ImageNode.link`, so there is no way to open a viewer on click.
3. **No `<span style="color">` support**: only predefined marks (bold/italic/strike/code/link),
   no arbitrary inline styles.

Decided with autonomous analysis (no grilling needed: it is an internal implementation choice, not a
user-visible scope/UX decision — the same kind of judgment already used in STEP 4 to discard
`gpui-component`'s `Tree` widget) to render the sanitized AST directly with `gpui`'s
primitives (`StyledText`/`InteractiveText` for styled/clickable text, `img()` with
`gpui::Image::from_bytes` for in-memory images) instead of going through `TextView::html()`. This
resolves all three limitations without forking dependencies, and is in fact more faithful to the `PLAN.md` spec
(color supported, image click supported) than using the library as
is would have been.

Consequence for the sanitizer: the tag allowlist is not "whatever Qt rich-text supports" (like
the original, which relies on `QTextDocument::setHtml`) but explicit — `b`/`strong`, `i`/`em`,
`s`/`del`, `code`, `span[style=color]`, `a[href]`, `img[src]`, `br`, `h1`-`h6`, `blockquote`, `pre` —
chosen to coincide exactly with what the Markdown engine of this same STEP can produce,
plus `span`/`img` which only arrive from other clients. Tables/lists (which the original would
render anyway, being in Qt's HTML4 subset) are excluded: no client in the Mumble ecosystem
ever produces them (the original Markdown engine does not emit them), so no work was spent
supporting them.

## What was implemented

- **`chat::model`** (new module, `crates/rumble/src/chat/model.rs`): AST `Document`/`Block`
  (`Paragraph`/`Header`/`Blockquote`/`CodeBlock`)/`Inline` (`Text`/`Link`/`Image`/`Break`),
  agnostic to both HTML and `gpui` — both `sanitize` (receiving) and `markdown`/`compose`
  (composing, via intermediate HTML) produce this structure.
- **`chat::sanitize`**: port of `Log::validHtml` (`mumble/src/mumble/Log.cpp`) onto
  `Document` instead of a re-serialized HTML string. Uses `scraper`/`html5ever` for robust
  parsing of untrusted HTML (no hand-written regex parsing on network input). Link scheme
  allowlist identical to the original (`Log::allowedSchemes()`, including `rtmp`/`magnet` — missing
  in the first draft, found by re-reading the source). A link with a disallowed scheme loses *all*
  formatting (not just the href), not just the text: replicates the original behavior of resetting
  the entire flat per-character `QTextCharFormat` (discovered while writing the test — the first
  implementation kept the nested style, behavior different from the original). Images: only
  base64 `data:`, format *sniffed from the decoded bytes* (not from the declared MIME) via the `image`
  crate, cap 8 MiB / 4096px per side (the original instead limits the *aggregate* pixel area of the
  rendered document to 2048×2048 — not translatable 1:1 onto a widget tree not yet
  laid out; a per-image cap is the more useful limit here). 20 tests.
- **`chat::markdown`**: port of `Markdown::markdownToHTML` (`mumble/src/mumble/Markdown.cpp`) —
  single-pass scan with a cursor, constructs tried in priority order *anchored
  exactly at the current position* (same principle as `AnchorAtOffsetMatchOption` in the original,
  verified by reading the C++ source line by line for the exact regexes, not trusting an
  approximate summary from an earlier search that turned out to be wrong on one case — see
  below). **Intentional deviation recorded in `PLAN.md`**: a single newline becomes `<br/>`
  (the original requires an empty line/double enter). Newlines inside a code block remain
  literal (placeholder-shielded during the scan, restored at the end) — no conversion
  to `<br/>`, since `ui::chat` renders `Block::CodeBlock` as preformatted text, not HTML.
  13 tests.
- **`chat::compose`**: port of the "Ctrl+Enter" path (plain text) — HTML escape, every single
  newline already `<br/>` (no deviation here, the original does the same), every space `&nbsp;` to
  prevent the recipient's renderer from collapsing multiple spaces. 5 tests.
- **`net::bridge`**: `NetEvent::TextMessage` (previously ignored, now forwarded);
  `ConnectionCommand::SendTextMessage { channel_id, html }` +
  `NetworkBridge::send_text_message(channel_id, html)` — uses the dedicated method
  `Connection::send_text_message` already present in `mumble-client` (not a hand-built `send_raw`,
  unlike `MoveToChannel`/mute/deaf). Channel targeting only: STEP 5 has no UI for
  choosing a different recipient (no bullet in `PLAN.md` requires it), so no
  `ChatTarget` enum with never-constructed variants — removed from the initial draft.
- **`state::chat`**: `ChatLog`/`ChatMessage`/`MessageScope` — port of the
  `tree_id > channel_id > session` precedence and of the `PrivateTextMessage` sound choice only for pure
  private messages, from `MainWindow::msgTextMessage` (`mumble/src/mumble/Messages.cpp`). Not ported:
  `pSrc->bLocalIgnore` (no ignore list in rumble) and the whole TTS branch (STEP 14 of `PLAN.md`).
  `push_outgoing` records the local echo of sent messages (the server does not send it back to the sender).
  7 tests.
- **`sound`**: `SoundEvent::TextMessage`/`PrivateTextMessage`, assets already present since STEP 1
  (`assets/sounds/{TextMessage,PrivateTextMessage}.ogg`).
- **`ui::chat`** (new): `ChatView` — scrollback (`div().overflow_y_scroll()`, not virtualized:
  a message has too variable a height — short text vs. image — for `uniform_list`; to be
  revisited if a long session made virtualization necessary) + compose box
  (`gpui-component::input::Input`/`InputState`, `multi_line(true)`). Enter: subscribed to
  `InputEvent::PressEnter{secondary}` — plain Enter → `markdown_to_html`, Ctrl+Enter (`gpui`'s
  `"secondary-enter"` binding) → `plain_to_html`. `InputState` in multi-line mode
  always inserts a literal `\n` *before* emitting the event (no pre-insertion hook available):
  handled by stripping that single newline from the text before treating it as the message to send.
  AST rendering: text lines merged into `StyledText`/`InteractiveText` (click on links via
  range), images as a row of their own (never overflowing, max box width) with a click that opens
  `ui::image_viewer`.
- **`ui::image_viewer`** (new): separate window, zoom with the mouse wheel (`on_scroll_wheel`),
  pan by dragging with the left button (`on_mouse_down`/`on_mouse_move`/`on_mouse_up`) — an
  intentional fix compared to the original, which leaves images overflowing in the log with reflow of the
  surrounding text (see `PLAN.md`).
- **`main.rs`**: `RumbleWindow` now places `RosterView` (fixed width) and `ChatView` (flex 1) side by side.
  The display name for own messages is taken from the first `UserState` for one's own session
  with a populated `name`. **Discovered during the first real run**: `gpui-component` widgets
  (`Input`, at least) expect the window's root view to be a `gpui_component::Root` —
  otherwise a panic (`root.rs:268`, `Root::read`/`update` called internally by some
  overlay mechanism). `RumbleWindow` can no longer be the root entity: `Root::new(rumble_window,
  window, cx)` is, with `rumble_window` retrieved through an `Rc<RefCell<Option<Entity<...>>>>`
  populated synchronously inside the `open_window` callback.

## Known deviations/limitations, honestly declared

- **No Shift+Enter for a literal newline**: `InputState` does not distinguish Shift+Enter from a plain
  Enter with the default bindings (no dedicated "shift-enter" binding in
  `gpui-component`'s keyboard) — empirically verified not to be feasible without digging into
  `gpui`'s key dispatch logic, out of scope for this STEP. With the deviation already in
  `PLAN.md` (single newline → `<br/>`), the practical impact is limited anyway.
- **`clientid:`/`channelid:` links**: accepted by the sanitizer (in the allowlist, so as not to truncate
  messages from other clients), but the click is a no-op — the original handles them internally
  (selects user/channel), a feature tied to drag&drop *in composition* that no bullet of
  STEP 5 requires. Same for the more exotic external schemes (`spotify:`, `steam:`, `irc:`, `gg:`,
  `xmpp:`, `skype:`, `rtmp:`, `magnet:`) — click is a no-op instead of guessing an OS-handler
  behavior that cannot be verified here.
- **No private (1-to-1) messages from the interface**: the compose box always sends to the local user's
  current channel (`Roster::my_channel_id`). No bullet of `PLAN.md` STEP 5
  requires a target picker; receiving private messages works anyway (`MessageScope::
  Private`, dedicated sound and `[PM]` badge).
- **No scrollback virtualization** (see above) — correct but not optimized for very long
  sessions.

## Test coverage

`cargo test --package rumble` (in the devcontainer): **116 tests**, all passing (45 new in this
STEP: 20 `chat::sanitize`, 13 `chat::markdown`, 5 `chat::compose`, 7 `state::chat`; plus 2 new in
`state::roster` for `my_channel_id`).

- **Real bugs found while writing the tests** (not just confirmed afterwards): the first attempt at
  `chat::sanitize` iterated `Html::parse_fragment(...).tree.root().children()` assuming they were
  already the top-level nodes of the input — in reality `scraper`/`html5ever` always wrap the
  fragment in an implicit `<html>` (verified by printing the tree), so *every* test with
  header/blockquote/code block failed (content flattened, structure lost). Fixed by descending
  into `<html>`/`<body>` before iterating. A second bug: the link with a disallowed scheme kept the
  nested style (e.g. `<b>` inside `<a href="javascript:...">`) instead of clearing all
  formatting like the original — found by the dedicated test, not obvious from reading the
  C++ code alone.
- **Research summary that turned out to be imprecise, corrected by re-reading the source**: the
  illustrative example "`**bold *italic* text**` renders the inner `*italic*` as literal text inside
  a `<b>`" (from a preliminary search) does not match the real behavior of the regex
  `\*\*([^*]+)\*\*` (which excludes `*` from the captured content, so it **finds no match** for
  that input — the bold does not trigger at all). Re-read `Markdown.cpp` directly line by line for
  all the exact regexes before writing the port; the real behavior (tested in
  `nested_asterisks_inside_bold_dont_nest_but_still_parse_as_italic_spans`) is that the first orphan
  `*` is escaped individually and the rest of the text matches as two separate `<i>` spans.
  The code block trimming (leading newlines/trailing whitespace removed before emitting
  `<pre>`) was also missing from the first draft — found with the same line-by-line comparison.
- **Not tested automatically**: `ui::chat`/`ui::image_viewer` (real `gpui` rendering, mouse/keyboard
  I/O) — by construction, exempt from the `PLAN.md` convention. `state::chat`/
  `chat::sanitize`/`chat::markdown`/`chat::compose` cover all the non-UI logic of this STEP.

`cargo clippy --package rumble --all-targets`: a single stylistic warning
(`enum_variant_names` on `Block::CodeBlock`, name consistent with the other variants — left as is).

`cargo build --package rumble`: binary linked. Real run in the devcontainer (`VK_ICD_FILENAMES=...
lvp_icd.x86_64.json` for the Vulkan/AMD rough edge already documented): 10s without network (empty state,
verifying that `gpui_component::Root` fixes the startup panic), then 12s connected to the
real test server (dedicated username `rumble-step5-check`, anonymous, no messages sent so as not to
be intrusive on a shared server) — roster populated, no crash/panic in either
run (only the expected ALSA warnings, no sound card in the devcontainer).

## Open notes for the following STEPs

- Shift+Enter for a literal newline in composition (see "Deviations").
- Target picker for private/group messages (recipient other than the current channel).
- Scrollback virtualization if a long session made it necessary.
- `clientid:`/`channelid:` as internal navigation (select user/channel in the roster) instead of
  a no-op — requires the drag&drop-in-composition feature that generates them, not present.

## Post-STEP 5 fix: invisible `PermissionDenied` (real bug, later session)

The user reported "messages are received, but not sent" right after the completion of
this STEP. Diagnosis with the `diagnosing-bugs` skill, in order:

1. **Unit test** (`net::bridge::tests::connection_command_send_text_message_is_sent_as_a_text_message`,
   fake-server pattern already used for `MoveToChannel`): `ConnectionCommand::SendTextMessage` produces the
   correct `TextMessage` on the wire — green on the first run.
2. **Headless integration test** (`ui::chat::tests::pressing_enter_sends_the_composed_message`,
   `tests::full_window_pressing_enter_sends_the_composed_message` in `main.rs`): *real* `gpui` dispatch
   via `TestAppContext`/`VisualTestContext` (`simulate_click`/`simulate_input`/
   `simulate_keystrokes`, not calling the handler directly) through the full production layout
   (`RosterView` + `ChatView`, not `ChatView` in isolation) — this required discovering
   `StatefulInteractiveElement::debug_selector` (distinct from `.id(...)`, needed so that
   `VisualTestContext::debug_bounds` finds the element's real coordinates for a credible
   simulated click). Green as well, once an initial fixture error was resolved (a test UserState
   without `name` triggered the "ignore new session without a name" guard of
   `Roster::apply_user_state`, not an application bug — confirmed by reading a real capture
   of the handshake produced by the reference client `pymumble-typed`, which shows its own UserState in the initial
   burst **with** a name).
3. **Live verification**: with an access token and then a registered certificate (test identity
   `TestBot`, temporarily copied into a local unversioned folder, because the devcontainer
   mounts only the parent folder of the repositories) against a real Mumble 1.5 test server — real sending of a `TextMessage` with no errors/disconnection.

All three levels confirmed that the *sending path* is correct. The direct question
to the user ("what exactly happens?") isolated the real cause: **"the message appears in my
log but does not reach the others"** — i.e. the local echo (`ChatLog::push_outgoing`, optimistic, exactly
as in the original client) shows the message *regardless* of what the server replies. If the
server denies the send (typically `PermissionDenied` for lack of the `TextMessage` permission in that
channel — common on public hubs with restricted chat), rumble showed **nothing**: no
system message in the log, only a sound (`SoundEvent::PermissionDenied`, silent with no sound card,
as in the devcontainer). The original routes `PermissionDenied` into the same Log widget as the chat
messages (`MainWindow::msgPermissionDenied`, `mumble/src/mumble/Messages.cpp`) — rumble did not.

**Fix**: `state::chat::ChatLog::push_system_message` (new — message without a sender, italic,
`MessageScope::Unscoped`) + `state::chat::format_permission_denied` (port of the original `switch`,
the branches that require Channel/ACL lookup or user lookup by session id — `Permission`, `MissingCertificate`
— stay on the `default`/`reason` branch as the original does for every `DenyType` not handled
explicitly; `H9K`, an easter egg, not ported). `main.rs` calls both on
`NetEvent::PermissionDenied`, in addition to the already existing sound.

**Lesson**: client-side optimistic echo (faithful to the original) *always* requires a visible feedback
channel for the server-side rejection case — otherwise a failed send is indistinguishable
from a successful one. This holds in general for any future action with optimistic echo (STEP 9+ might
add others).
