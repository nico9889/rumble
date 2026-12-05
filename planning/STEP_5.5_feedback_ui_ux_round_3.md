# STEP 5.5 — Third round of UI/UX feedback: 8 reports

Status: **done**.

Opened by a single list of 8 user reports on real screenshots, very heterogeneous in size and
nature (from padding details up to a new feature — text selection — and a real bug in the HTML
sanitizer). Before implementing, three dedicated investigations (separate agents, direct readings of the
vendored `gpui`/`gpui-component` source) confirmed the root causes of 3 of the problems
reported as "not working", instead of proceeding by trial and error.

## 1. Left padding of channels

The roster rows (`ui::roster::render_row`) already had `pl(indent)` for the hierarchy, but the
highlighted background of each row (`ListItem`'s `.bg(...)`) started literally at x=0 — `ListItem` applies
padding only to its own inner *text* (fixed `px_3`), not to the edges of its clickable area.
Fix: `.px_2()` on the `uniform_list` container in `RosterView::render`.

## 2. Channel icon: folder → group

`gpui-component::IconName` has no "people/group" icon at all (only `Folder`/`FolderClosed`/
`FolderOpen` — verified by scrolling the whole enum). Vendored `icons/rumble/users.svg` (Lucide,
same graphic family as the mic/volume icons already vendored in STEP 5.1), wired into `ui::assets`
and used in place of `IconName::Folder` in channel rows.

## 3. Missing image in a message (real bug, confirmed)

Diagnosis confirmed both by reading `chat::sanitize.rs` directly and with a dedicated investigation:
`collect_text_runs` (used for the content of an `<a>`) silently discards any nested
`<img>` — the comment in the code explicitly assumed that "no Mumble client nests
links/images/line breaks inside a link", a real but wrong assumption for bots that link their own
thumbnail to the source video (`<a href="https://...video"><img src="data:..."/></a>`). Qt (the
original client) instead keeps the image clickable inside the anchor — verified in `Log.cpp`:
`QTextDocument::setHtml` does not decompose an anchor's content, and the only post-processing that touches
links checks the scheme, not the presence of an image.

Fix: `Inline::Image` gains a field `link: Option<String>`; the `<a>` handler in `sanitize.rs` now detects
the case "link wrapping a single image" (`single_image_child`, tolerant of whitespace
around the tag) and produces `Inline::Image { link: Some(href), .. }` instead of degrading to a text-only link.
`ui::chat::render_image`: if the image carries a link, the click opens that link (same confirmation
dialog as a text link) instead of the zoom viewer — behavior equivalent to Qt, which
treats the clickable image exactly like the hyperlink that wraps it. The mixed
image+real-text case in the same `<a>` remains unhandled (fallback to the previous behavior,
image lost) — no real message observed requires that case. Bonus: the `;base64` check
in `decode_data_image` is now case-insensitive.

5 new tests in `chat::sanitize::tests`.

## 4. "Scroll to bottom" button: visibility + two-click bug

Dedicated investigation on `gpui::ScrollHandle`/`Interactivity::clamp_scroll_position` (`div.rs`, read
directly):
- **Visibility**: now hidden when the log is not scrollable or is already at the bottom, computed from
  `max_offset().height`/`offset().y` (`offset().y` becomes more negative when scrolling down;
  "at the bottom" is `offset().y ≈ -max_offset().height`).
- **Two-click bug (real, cause confirmed)**: `scroll_to_bottom()` only sets a one-shot flag,
  consumed at the *next* prepaint against the content height of *that* frame — if an image
  in the message is still being decoded (near-zero height that frame), the flag is consumed
  against a height shorter than the real one, landing above the true bottom; the button reappears until a
  frame with settled height receives a second click. Fix: `scroll_to_bottom_now()` writes
  directly a huge overscroll offset (`set_offset`) — `gpui`'s clamping always restores it
  to the exact bottom of the *current* frame, whatever height that frame turns out to have, instead of trusting
  a value computed once and discarded. `window.refresh()` replaced by `cx.notify()` (cheaper, and
  it was not the cause of the bug anyway).

## 5. Unreliable double click on the channel

Dedicated investigation on `gpui`'s Linux backends (`platform/linux/{wayland,x11}/client.rs`, read
directly): double click *is* implemented on both backends, but the ~400ms timer uses
`Instant::now()` computed when `gpui` processes the event (not the platform's
timestamp), while every mouse-down forces a full `window.refresh()` (`div.rs`) — under software
rendering (this devcontainer) a slow frame between the two clicks can make the window expire and reset
the platform's counter to 1, indistinguishable from a genuine single click from this app's side.
Fix: `RosterView` no longer trusts only `ClickEvent::click_count()` — it keeps its own last click
per channel (id + `Instant`) and considers a second click on the same channel within 400ms a double click,
regardless of what the platform says. Added `tracing::debug!` on the click and on
`NetworkBridge::move_to_channel` to diagnose live which case occurs.

**Note from the user during the investigation**: the problem might be a false positive if the test
user has no move permissions — a server rejection now produces a system message
in the chat anyway (fix STEP 5.4), so that scenario is already covered and distinguishable from a real click bug.

## 6. Message text selectable and copyable

The most demanding choice of the group: the user confirmed they want real selection by dragging
(not a simple "copy" button), after the dedicated investigation established that the only
`gpui-component` library facility with text selection (`text::TextView`) is not reusable — its selection machinery is
`pub(crate)`/`pub(super)` and does not support `<span style="color">`, already used by incoming messages
(adopting it would be a regression).

Implementation: new custom `gpui` element `SelectableTextRow` (replaces
`StyledText`/`InteractiveText` in every text row, including code block rows), with:
- Shared selection state (`SelectionState`, `Rc<RefCell<...>>`) among all rows of the log.
- Geometry algorithm (`point_in_text_selection`, which characters fall within the selection
  rectangle; `paint_selection_highlight`, the highlighted quads) ported — not directly reused, not
  reachable from outside — from `gpui-component::text::inline` (read from the vendored source),
  adapted to operate on a single text row instead of `TextView`'s document/AST.
- Click on links: behavior unchanged (same confirmation dialog), but it now also checks that there
  was no significant drag (3px threshold) before treating a mouse-up as a click.
- Copy: `Ctrl+C`/`Cmd+C` (dedicated keyboard context `"ChatLog"`, distinct from that of the compose `Input`)
  concatenates the selected text of each row in document order and writes it to the
  clipboard.
- Every clickable element of the message (link, image, sender name, channel badge) calls
  `cx.stop_propagation()` so as not to also start a selection on the same click.

13 new tests (`point_in_text_selection`, click-vs-drag threshold, per-row selection
bookkeeping). Not testable automatically: the real rendering/dragging (requires real `Window`/text
layout) — honestly declared as in previous STEPs.

## 7. Click on user/channel name in the header → selection in the tree

`ChatMessage` gains `sender_session: Option<u32>` (read from `TextMessage.actor`, already available) and
`channel_id: Option<u32>` (from `TextMessage.channel_id`) — previously not tracked at all. The sender
name in the message header becomes clickable when the session is known (selects the
user in the tree); channel-scoped messages show a small clickable "(channel name)" badge
(selects the channel) — a mirror of the behavior of the original's `clientid:`/`channelid:` links, but
wired directly (`rumble`'s header does not go through the sanitized HTML). `RosterView` gains
a public method `select(RowKind)`.

## 8. Server events (join/leave/move/kick/ban/rename/mute/deafen/…) in the log

The most extensive in terms of surface: `state::roster::Roster` already classified these events into a
`SoundEvent` (port of the same conditions of `MainWindow::msgUserState`/`msgUserRemove`,
`Messages.cpp`) — only the text was missing. New type `RosterEvent { sound, message }`;
`apply_user_state_with_sounds`/`apply_user_remove_with_sounds` become
`apply_user_state_with_events`/`apply_user_remove_with_events`, extending the same already
existing branches to also build the message (the same conditions that in the original emit both the sound
and the log, so a second pass over the decision tree would have been a duplicate). Complete coverage
with respect to `Messages.cpp`: connection/channel entry, channel move (self and third-party),
disconnection, kick, ban, rename, self-mute/deafen, mute/deafen/suppress applied by others, priority
speaker, listening to linked channels. `Recording` excluded (no recording feature in `rumble`).
`main.rs` forwards both the sound and the message (`push_system_message`) for every event.

32 existing sound-triage tests renamed/adapted (no logic changed, only the returned type);
15 new tests dedicated to the message text, one per main relation/category.

## Test coverage

`cargo test --package rumble` (devcontainer): **164 tests**, all passing (up from 140 at the start of the STEP).
`cargo clippy --package rumble --all-targets`: no new warnings (only the pre-existing
`enum_variant_names` on `Block::CodeBlock` remains). `cargo build --package rumble`: clean.

**Not verified live**: none of the 8 changes was observed visually in this
environment (no access to display/screenshots) — in particular the real rendering of selection
dragging (point 6), the behavior of the two clicks (points 4/5) and the look of the clickable badges
in the header (point 7) remain to be confirmed by the user with the attached build. The
business logic behind each one (selection geometry, thresholds, event→text classification, image
sanitization) is instead covered by tests and verified by reading the source of the libraries involved, not by
trial and error.

## Open notes for the following steps

- Case "link with image + real text in the same `<a>`" (point 3) not handled — no real message
  observed requires it; if it emerged, `single_image_child`/the `<a>` handler would need to be extended.
- The selection (point 6) does not yet support auto-scroll when dragging beyond the visible edge
  of the log — known limitation, acceptable for typical use.
- STEP 5.2's invisible icons problem remains without visual confirmation from the user — not touched in
  this STEP.
