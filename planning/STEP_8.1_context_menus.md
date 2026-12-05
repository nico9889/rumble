# STEP 8.1 — Roster/channel/log context menus

Status: **done**.

Opened by a direct question from the user about a real gap (no way to clear the chat, kick/ban,
private/channel message) confirmed not covered by STEP 9 with a meticulous analysis of
`mumble/src/mumble/MainWindow.cpp` (original Qt client, read-only) against `rumble/crates/rumble/src/
ui/*.rs`, then a full `/grill-me` session before implementing (13 rounds of questions + answers, plus
2 additional questions that emerged mid-implementation — see below). The design decisions are recorded
in the STEP 8.1 paragraph of `PLAN.md`; this document describes the implementation.

## Scope boundary

Within this STEP only actions that require a single protobuf delta (the already-established pattern
`ConnectionCommand` → `UserState`/`UserRemove`/`TextMessage` → `Connection::send_raw`) or only client-side
state, with no new complex dialogs. The rest (ACL editor, channel structure management, Register,
Friend list, Comment/Avatar, User Information, full `BanDialog`) remains STEP 11, but already appears in
this STEP as a disabled menu entry in the same position as in Qt — avoiding having to touch the menu
structure for every piece of future STEP 11.

## What was implemented

### Network (`net::bridge`)
`ConnectionCommand` grows by 11 variants — `KickUser`/`BanUser` (`UserRemove`), `MoveUserToChannel`/
`SetUserMute`/`SetUserDeaf`/`SetPrioritySpeaker` (`UserState` aimed at a session other than
`my_session`, unlike the existing `MoveToChannel`/`SetSelfMute`/`SetSelfDeaf`), `ToggleChannelListening`
(`UserState.listening_channel_add/remove`, always on `my_session`), `SendPrivateMessage`/
`SendChannelMessage` (`TextMessage`, `session`/`tree_id` vs `channel_id` respectively), `SetLocalMute`/
`SetLocalVolume` (no message on the wire — local state in `drive_connection`, see below). Each has its
own wrapper method on `NetworkBridge` and an arm in the `drive_connection` match, verified with a
dedicated `tokio::io::duplex` test for each delta shape (14 new tests in `net::bridge`'s `mod tests`).
`librumble` required no changes: `UserRemove`/`TextMessage` were already decodable/constructible.

### Local Mute and Local Volume: real audio muting/volume
Verified by reading `audio/mixer.rs`/`audio/jitter.rs` that the `Mixer` summed every speaker in the
`JitterBuffer` indiscriminately — no existing filter. `JitterBuffer::render_into`/`Mixer::render` grow
two parameters (`muted: &HashSet<u32>`, `volumes: &HashMap<u32, f32>`), both owned by
`drive_connection` (the same thread that already owns the `JitterBuffer` — **no new `Arc<Mutex<>>`**,
consistent with the project's preference for channels/single owners). A muted speaker is still
drained (the queue does not accumulate, its talk-spurt boundaries keep working) — only the final
sum into the mix is skipped; the volume scales the sample before the sum, and mute always has
priority over volume (never multiplied together). Covered by dedicated tests in `audio::jitter`/`audio::mixer`.

**Note**: the per-user local volume was not in the original `LocalUserPrefs` schema decided in
the grilling (only `local_mute`/`local_ignore`/`local_ignore_tts`/`nickname`) — it emerged mid-implementation
that a "per-user local volume slider" was nonetheless in the design text ("inline in the
menu") without the data schema providing for it. Added `local_volume: f32` (default `1.0`, which is why
`LocalUserPrefs` no longer derives `Default` but has a manual `impl Default`).

### Per-user local state (`state::Settings`)
`Settings::local_user_prefs: BTreeMap<String, LocalUserPrefs>`, keyed by certificate hash
(`state::roster::User::cert_hash`, a new field populated from `UserState.hash`), persisted in the same existing TOML
with the same save-on-change pattern as `favorites`. An all-default entry is removed
rather than kept (never a file that accumulates no-op rows). A user without a hash (anonymous) uses
`RosterView::session_only_prefs` — state kept only in-session, never persisted, consistent with the original's
`logChangeNotPermanent`.

`RosterView::reapply_local_prefs` solves a real problem: `drive_connection` resets
`muted`/`volumes` on every reconnection (`session_id`s are not stable across different connections), while
the persisted preferences survive. `main.rs` calls `reapply_local_prefs` every time a
`UserState` with a `hash` field arrives — the only point where this session learns which certificate
hash corresponds to which session.

### User context menu (`ui::roster_actions::user_menu`)
Join, Move Here (requires the `Move` permission, verified by the server — not tracked locally), Kick/Ban
(dialog with optional reason, Ban is the simplified version: reason only, not the full `BanDialog` with
IP/duration), server-side Mute/Deafen, Priority Speaker (checkable item), separator, Local Mute/Local
Ignore (checkmark, persisted), Local Ignore TTS (**deliberate stub** even though TTS does not exist at all
yet — an explicit request from the user in the grilling, different from the other deferred items which at least have
a nearby target STEP), Local Volume... (dedicated dialog, see below), Local Nickname... (dialog with
input), Send Message... (private message). Everything disabled when the target is oneself, except
Priority Speaker. STEP 11 stubs: View Comment, Reset Avatar, User Information, Register, Friend
Add/Update/Remove.

### Channel context menu (`ui::roster_actions::channel_menu`)
Join, Listen (checkmark, `ToggleChannelListening`), Copy URL (`mumble:///<encoded-name>?channel_id=<id>` —
no host/port/user as in the original: there is no single point with the live connection info
reachable from `RosterView` today), Send Message... (with an "Include sub-channels" checkbox for recursive
sending/`tree_id`), Hide/Pin (new client-side filter/ordering, see below). STEP 11 stubs: Add
Channel, ACL..., Remove Channel, Link, Unlink, Unlink All.

**Hide/Pin**: `RosterView` gains `hidden_channels`/`pinned_channels: BTreeSet<u32>` (UI state, like
`collapsed` — cleared on `reset()`). `Roster::visible_rows` grows two parameters: a hidden channel skips its own row *and* everything it contains (the same recursive behavior as `collapsed`,
but it also hides the channel's own row, not just the content); a pinned channel sorts before
non-pinned siblings, otherwise the normal position/name order is unchanged.

### Log context menu (`ui::chat`, on the `#chat-log` container)
Copy, Select All (new `select_all` flag on `SelectionState`, honored by `range_in` independently of
a real drag), separator, Clear (`ChatLog::clear`, no confirmation — an exact mirror of the original, which
does not ask for confirmation either).

**Technical note**: `gpui-component`'s `ListItem` does not implement `InteractiveElement` in the `git`
revision pinned by this project (unlike the crates.io release, which has a more permissive bound on
`ContextMenuExt` — verified by reading both sources), so `.context_menu(...)` cannot be
chained directly onto a `ListItem`. The roster rows wrap the `ListItem` in a `div()` that carries
the context menu, with the `ListItem` as its only child.

### Private/arbitrary-channel messages
They reuse the existing Markdown→HTML compose engine (`chat::markdown_to_html`, STEP 5), not a
plain text input. They appear inline in the same main log (no separate window/tab), with a
clickable prefix "To \<name\>"/"From \<name\>" (private, distinguished by direction: an outgoing private message
shows the recipient through a new `ChatMessage::target_session` field, since its own
`sender_session` for an outgoing message is one's own session, not the recipient's) or "To
#\<channel\>" (+" (Tree)" if recursive, replacing the old generic "(channel name)" badge), the same
`clientid:`/`channelid:` mechanism as STEP 5.5 for selecting in the tree.

`RosterView` gains `chat: Option<Entity<ChatView>>`, wired right after the construction of `ChatView`
in `main.rs` (`RosterView` exists before `ChatView`, so it cannot be a constructor
parameter) — necessary because the local echo of an outgoing message composed from the roster's context
menu must end up in the log, which `ChatView` owns.

### Local Volume: a real slider, but in its own dialog
Decided in a second round of `/grill-me` mid-implementation, after finding a technical constraint:
`PopupMenuItem::element` (custom content inside a menu item) dismisses the menu on the first click/
release on the whole row (verified by reading `menu/popup_menu.rs`), so dragging a slider inside it
would have interrupted it mid-drag. Options proposed: submenu with preset levels, separate popover
with a real slider, or a stub deferred to STEP 11. The user's choice: **separate popover with a real
slider** — implemented with the same `AlertDialog` mechanism already used for Kick/Ban/Nickname (not a
real `gpui_component::Popover`, whose trigger+content model does not lend itself to being opened by a
click from an unrelated menu), with a `gpui-component` `Slider`/`SliderState`. It applies the value on
close ("Apply"), not live during the drag — `SliderEvent::Change` would require a `Subscription` that
this one-shot dialog has nowhere to keep alive, the same "read on confirm" pattern already used by the other
`ui::settings` dialogs for their `Input`s.

## Bug found and fixed during the work (not in the original scope of this STEP)

Reported by the user mid-session: `<a href>` links in chat were clickable but did not open (nor
did the external-link warning appear), and had no visual decoration. Two real causes,
both in `ui::chat`:

1. **The click never opened the link**: `SelectableTextRow::paint` registered the "this
   mouse-up opens a link" listener only inside the `else { }` of `if self.selection.is_dragging() { ... } else { ... }`.
   The log container sets `dragging = true` and requests a repaint on *every* left mouse-down,
   including one that lands on a link — that repaint arrives before the corresponding mouse-up, takes the
   `if` branch, and never re-registers the listener that knows how to open a link. The warning dialog
   (`handle_link_click`) was correct and reachable, it was simply never called. The listener
   is now registered unconditionally; `SelectionState::is_click` (computed from the real position of the
   mouse-up, not from the drag state at paint time) still correctly distinguishes a real drag
   from a click.
2. **No decoration**: the text of `Inline::Link` went through the same `text_run_for` as normal
   text, which only applies bold/italic/color/etc. *already present in the HTML* — nothing marked "this is
   a link". Now colored with the `link` theme token and underlined.

## Test coverage

380 → 401 tests in total in the crate (honestly declared): all new `ConnectionCommand`s covered with
`duplex` tests on the exact wire delta, `JitterBuffer`/`Mixer` for mute/volume/mute-over-volume priority,
`Roster::visible_rows` for hide/pin, `SettingsStore`/`LocalUserPrefs` for persistence and defaults,
`SelectionState` for select-all/clear, `ChatLog` for `clear`/`target_session`. **Not tested
automatically** (requires real interaction with a gpui window — the same limit as every UI feature of
this project): the actual opening/closing of the context menus, the dialogs (Kick/Ban/Nickname/Volume/
Send Message), the draggable slider, and the sequence of mouse events that caused the link bug — the
correctness of these is verified by reading the code and the documentation of the vendored `gpui-component`
widgets, not by an automated test.

## Live verification

Build/test/clippy clean in the devcontainer. Smoke-test startup of the binary (without a real GPU/audio available
in the build environment, with the `VK_ICD_FILENAMES` software fallback) confirmed: no panic at startup.
**The real interactive verification of the context menus, dialogs and slider remains to be done live by the user**
(no GUI control tool available in this session to click/drag autonomously) —
the same limit already present for every previous UI STEP of this project.

## Explicit open notes for the future (not to be lost)

- **The receive-side HTML sanitizer does not support `<ul>/<ol>/<li>`**: verified by reading `Log::validHtml`
  that the Qt client does not have a tag-allowlist sanitizer at all (it uses a real `QTextDocument`,
  it only checks the link scheme and the size). `rumble`'s `chat::sanitize` has a hand-written allowlist
  that does not recognize lists. Neither the original `Markdown.cpp` nor `RichTextEditor` offers a way to
  *compose* a list, so the gap only concerns receiving. Noted at the user's explicit request,
  not addressed in this STEP.
- **"Listener" node in the tree** (dedicated representation of listened channels, with its own menu/volume slider):
  this STEP only brings the toggle in the channel menu (checkable item), no dedicated
  node/slider — requires work on the tree's data model, deferred.
- **Kick/Ban with the full `BanDialog`**, **ACL editor**, **channel structure management**, **Register**,
  **Friend list**, **Comment/Avatar**, **User Information** — deferred to STEP 11, already present as
  disabled stubs in this STEP.
