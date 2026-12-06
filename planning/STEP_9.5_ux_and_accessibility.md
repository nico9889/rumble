# STEP 9.5 — UX and accessibility fixes from the December 2026 UI/UX review — ✅ done (needs a live check)

Done on 2026-12-05 on work branch `wip/ui-fixes` (worktree `wt-rumble-ui`), in parallel with STEP 9.4 (non-UI
fixes, branch `wip/core-fixes`). Source: `planning/reviews/2026-12_ui_ux_review.md` (findings F01..F35). Each
finding was checked against the code before it was fixed. All of them still applied.

Only `ui/` and the UI parts of `main.rs` changed. No `net/` change was needed: the connection status (UX-03)
is built in `ui/` from the existing `NetEvent` stream.


## Headline items

- **The chat box no longer throws away text** (UX-01). If you are not connected, or still joining, Enter
  keeps the text and says why it was not sent.
- **The connection state is visible** (UX-03): window title, title-bar status with Cancel, a
  "Connecting…" row in the Server List, and errors shown there too.
- **Push-to-talk can be found and works while typing** (UX-04): a transmit indicator under the roster
  toolbar, F-keys that fire while the chat box has focus, and the PTT key named in the audio wizard.
- **Keyboard and screen-reader basics for the roster** (F05, F06, F26), and **contrast derived from the
  theme** for bubbles, names, status text and the talking ring (F08-F12). A test sweeps every bundled theme.
- **Owner request UX-05:** show-password toggles on the two password fields.


## Commits

| Commit | Item | Review ids |
|---|---|---|
| `144e499` fix(chat): keep unsent text and say why it was not sent | UX-01, compose placeholder | F01, F14 |
| `45f1d16` fix(settings): confirm before deleting an identity | UX-02 | F02 |
| `806e1bb` feat(ui): show connection state in the title bar and server list | UX-03 | F03 |
| `cf73132` feat(ptt): let function keys fire while typing and name the PTT key | UX-04 (part 1) | F04, F27 (part) |
| `a4bc04d` fix(a11y): give icon-only buttons an accessible name | accessibility | F05 (part 1) |
| `3fce3ec` feat(roster): keyboard navigation, collapse, accessible rows and a transmit indicator | UX-04 (part 2), accessibility | F04, F05, F06, F26 |
| `4f073fb` fix(a11y): derive readable colours from the theme instead of raw tokens | contrast | F08, F09, F10, F11, F12 |
| `08fb363` feat(ui): add a show-password toggle to password fields | UX-05 (owner request) | — |
| `569bacd` fix(chat): drop the "Server:" label from notice lines | optional | F13 |
| `c2955f9` fix(server-list): validate the favorite form before saving | optional | F15 |

Every commit builds on its own: `cargo check --tests` was run on each one.


## Test counts and clippy

| | Baseline | After |
|---|---|---|
| `cargo test` | 514 | 543 (+29) |
| `cargo clippy --all-targets` | 1 warning (`enum_variant_names`, `chat/model.rs:87`) | the same 1 warning, nothing new |

New tests, by item:

- **UX-01/F14:** `compose_target`, the placeholder text, the blocked-send reason, and a gpui test: Enter
  while not connected keeps the text, logs nothing and shows the notice.
- **UX-02:** the dialog text names the identity and the consequence.
- **UX-03:** six unit tests of the `ConnectionStatus` fold, plus a gpui test: the title bar shows an
  attempt and the OS title follows.
- **UX-04:**
  - `fires_while_composing`;
  - a gpui test that F9 (bound to MuteSelf) fires while the chat box has focus;
  - the transmit indicator labels;
  - the wizard's push-to-talk hint.
- **F05/F06/F26:**
  - the `roster_nav` cases;
  - the row accessible-name text;
  - a gpui test that walks, collapses and expands the roster from the keyboard.
- **F08-F12:**
  - WCAG reference values;
  - `readable_on` / `readable_on_all`, translucent surfaces, own and other bubbles;
  - 2000 user names on both default bubbles;
  - a gpui test that applies **every bundled theme plus the two defaults** and checks each derived colour
    against its surface.
- **F15:** two unit tests of `validate_favorite`.


## What was done

### UX-01 — Chat box (F01, F14) — `ui/chat.rs`

- Enter while not connected, or before the local user has a channel, no longer clears the box. The text
  stays (Enter's newline is removed again), and a notice above the box says why. Examples: "Not sent:
  you're not connected to a server. Your text is kept." and "Not sent: still joining the server. Try again
  in a moment." The notice goes away once a channel is available.
- The placeholder names the target: "Message Lobby", "Not connected", "Joining the server…" (F14).

### UX-02 — Deleting an identity (F02) — `ui/settings.rs`

- "Delete…" opens an AlertDialog like the "Remove favorite?" one:
  - Title: `Delete identity “<label>”?`
  - Text: "Its private key is deleted. Servers where you registered an account with this identity will no
    longer recognise you. This can't be undone."
  - Buttons: "Delete identity" (Danger) and Cancel.

### UX-03 — Connection state (F03) — new `ui/connection_status.rs`, `main.rs`, `ui/server_list.rs`, `ui/cert_trust.rs`

- A `ConnectionStatus` global holds the target (label and favorite id) and the phase: Idle, Connecting,
  AwaitingTrust, Connected, ConnectFailed or ConnectionLost.
  - The Server List and the certificate window's Trust start an attempt.
  - `main.rs`'s event loop folds every `NetEvent` into it.
  - The fold is plain data, tested without gpui.
- OS window title: "Lobby on Home - rumble" or "Connecting to Home… - rumble".
- Title bar:
  - the same status line;
  - Cancel while connecting (`NetworkBridge::disconnect`, which already aborts an attempt);
  - after a failure, an alert icon with the reason.
- Server List:
  - the favorite being connected shows a disabled "Connecting…" button plus Cancel;
  - a failed attempt is shown at the top of the window (icon plus `foreground` text), not only as a chat line.
- Closing or rejecting the certificate window ends the waiting state.

### UX-04 — Push-to-talk (F04, F27 in part) — `main.rs`, `ui/roster.rs`, `ui/audio_wizard.rs`, `ui/settings.rs`

- **Transmit indicator:** a line under the roster toolbar shows one of:
  - "Hold F8 to talk"
  - "Talking"
  - "Muted"
  - "Voice activation"
  - "Continuous transmission"
  - "Push-to-talk: no key set"

  It is bold and highlighted (`sidebar_accent`) while you transmit. "Transmitting" is the roster's own
  `talking` flag for the local session (`TalkingChanged`), so no new state comes from `net/`. The main
  window re-renders the roster when settings change.
- **Shortcuts while typing:** while the chat box has focus, bindings on F1-F24 (any modifiers) still fire,
  so PTT on F8 works right after sending a message. Other bindings stay suppressed (see Deviations).
- **Audio wizard:** the last screen names the key, for example "Hold F8 to talk. The key works while the
  rumble window is in front."
- **Settings > Shortcuts:** the Record/Esc instructions appear once for the group, together with the
  focus limit and which keys work while typing. They were repeated on every row before (F27, in part).
  There is no Clear button yet.

### Accessibility, first tranche (F05, F06, F26) — `ui/roster.rs`, `ui/chat.rs`, `ui/image_viewer.rs`, `ui/talking_ui.rs`

- **F05, accessible names:**
  - GPUI Kit 0.12's `Button` takes its accessible name only from `.label()`; the tooltip becomes the
    description. Every icon-only button now sets `.accessibility_label()`: scroll to bottom, the image
    viewer's minimize/maximize/close/save, the Talking UI's close, and the roster's mute, deafen and
    disconnect. The collapse chevron is a mouse target only (an unnamed element); the collapsed state is in
    the channel row's name and is changed with Left/Right.
  - Mute and deafen use `.toggled(..)`, so their pressed state is exposed.
  - Roster rows have names such as "me (you), talking, muted" and "Lobby, channel" (", collapsed" when collapsed).
- **F06, roster keyboard:**
  - The list is a focusable `Role::Tree` labelled "Channels and users".
  - Keys:
    - Up/Down/Home/End move the selection and scroll it into view.
    - Left collapses a channel or goes to the parent; Right expands it or goes to the first child.
    - Enter joins the selected channel, or opens a private message to the selected user.
    - Shift+F10 opens the selected row's context menu (the selected row's wrapper tracks a focus handle).
  - Navigation is a pure function (`roster_nav`).
- **F26, collapse:** channels with children get a chevron that toggles them. The click does not also select
  or join the channel.

### Contrast at the token level (F08-F12) — new `ui/colors.rs`, used in `ui/chat.rs`, `ui/roster.rs`, `ui/talking_ui.rs`, `ui/settings.rs`, `ui/server_list.rs`, `ui/keystroke_capture.rs`

- **`ui::colors`:**
  - WCAG luminance and contrast ratio.
  - `readable_on` / `readable_on_all`: keeps the token's hue and moves it toward black or white only as far
    as needed for 4.5:1 (text) or 3:1 (non-text) against the real surface.
  - `distinct_surface`, and `username_color`.
  - Theme-derived rather than hard-coded shades, so bundled and user themes keep their character.
- **F09:** your own bubble is `muted` moved toward `primary` until at least 1.3:1 apart from other people's
  bubbles. Bubble text uses `foreground`, checked against each bubble.
- **F10:** timestamps, "To #channel" badges, list markers and links are re-derived for each bubble surface.
  Notice lines are checked against the log background.
- **F11:** user-name hues are kept, with lightness clamped to at least 4.5:1 against the other-bubble surface.
- **F12:** `danger`, `success` and `warning` used as text are clamped to at least 4.5:1:
  - identity errors, "(active)" and the stereo warning in Settings;
  - the recording state of the shortcut capture, against its own 8% tint.

  The Server List's alert icon gets at least 3:1.
- **F08:**
  - The talking ring is at least 3:1 against the sidebar, a selected or hovered row, and the Talking UI
    background.
  - The ring is no longer colour-only: the name is bold while talking (roster and Talking UI), and the row's
    accessible name says "talking".
- **Review scripts:** `planning/reviews/tools/contrast.py` and `themes.py` were re-run. They measure the
  raw theme tokens, which this STEP deliberately leaves unchanged, so their numbers match the review. The
  derived colours are checked by the Rust sweep test instead (`ui::colors::tests::every_bundled_theme_meets_the_minimums`).

### UX-05 — Show password (owner request) — `ui/server_list.rs`, `ui/settings.rs`

- The two masked inputs now use GPUI Kit's own `Input::mask_toggle()`, an eye button:
  - the favorite form's server password;
  - the PKCS#12 import password.
- The kit gives the button the accessible name "Show password" or "Hide password" (its English locale
  strings). That matches the F05 naming without a local wrapper.
- No other input in `ui/` holds a secret.

### Optional items

- **F13:** notice lines no longer start with "Server:". Almost all of them come from the client.
- **F14:** done with UX-01.
- **F15:** Add/Save refuses an empty host, a host with spaces, or a port outside 1-65535. The dialog stays
  open with a message under the field. An empty port still means 64738; an empty name falls back to the host.


## Deviations

- **UX-01, Enter handling:** `TextareaState::submit_on_enter(true)` was tried and rejected. It propagates
  the key and the newline is inserted anyway through the text-input fallback. The newline is removed at
  the cursor instead (`EntityInputHandler::replace_text_in_range`).
- **UX-04, PTT while typing is limited to function keys.** Any other binding (letters, Ctrl+..., Alt+...)
  could steal a keystroke or an editing shortcut meant for the message, and gpui has no way to tell
  "would this key type text" ahead of dispatch. F8 (the default) works; a PTT key bound to a letter still
  does not fire while typing. The Shortcuts page says so.
- **UX-04, the transmit indicator landed with the roster commit**, not with the rest of UX-04:
  `ui/roster.rs` held the indicator, the F05 row names and the F06 keyboard work in the same functions,
  so they are one commit (`3fce3ec`) rather than three.
- **F06, no "Menu" key binding.** GPUI Kit opens context menus with Shift+F10 (`ShowContextMenu`) only; the
  Menu/Application key was not added.
- **F06, API change:** `RosterView::new` now takes the view's `Context` to create its focus handles, so
  every call site changed (main window and tests).
- **UX-03 is UI-only state.** `state::ConnectionState` was left alone (it is shared with non-UI code). The
  new `ui::connection_status` keeps the server label because `NetEvent` never carries one.
- **UX-05:** GPUI Kit's toggle has no tooltip API, and it is `tab_stop(false)`, so a keyboard user cannot
  reach it with Tab. Changing that means patching the kit or writing our own suffix button around a
  crate-private `toggle_masked`. Left as is.
- **F13:** the server's welcome text also loses the label. It is the one notice that really comes from the
  server, and it reads as a welcome text without one.
- **F12:** the review suggested an `Alert` surface with an icon for status text. Only the Server List error
  got the icon plus `foreground` pattern. The Settings status lines keep plain text in a clamped colour, and
  "(active)" is still text, not a badge.
- **STEP 9.4 overlap:** STEP 9.4 changes `StoredIdentity` to `{path, label}` and remembers the self-mute
  state in `NetworkBridge`. This branch still uses `stored.identity.label` and leaves `main.rs`'s re-send
  of mute on `ServerConnected`, as the coordinator asked. Both are reconciled at merge.


## Not done

- F07 (roles and labels for the chat log and VU meters) and the real screen-reader pass.
- F27's Clear button for shortcuts.
- F34 (roster empty state) and the rest of the review's sections 5-7.

F07, F27 and F34 were done in STEP 9.8 (`STEP_9.8_remaining_ux.md`); the live screen-reader pass is still open.


## Needs a live check (not possible here, no display)

- **Title bar (UX-03):**
  - the status line and Cancel next to the app menu at narrow widths (ellipsis);
  - the OS title on X11 and Wayland, the task bar and the window switcher.
- **Server List (UX-03):** the "Connecting…" row and Cancel during a real slow connect; a wrong password
  shown at the top of the window; the certificate window's Trust and Reject paths.
- **Push-to-talk (UX-04):**
  - F8 held while the chat box has focus transmits, and releasing it stops;
  - the indicator switches between "Hold F8 to talk" and "Talking";
  - it follows the Settings window and the CycleTransmitMode shortcut.
- **Roster keyboard (F06/F26):**
  - the focus ring on the list (Tab in, `tab_stop` only while nothing is selected);
  - the selected row scrolls into view;
  - Shift+F10 opens the menu on the selected row;
  - the chevron's position and hit area, and that a chevron click does not join.
- **Screen readers:** what Orca, NVDA and VoiceOver announce for the tree, the rows (names and
  talking/muted state), the mute and deafen pressed state, and the show-password button.
- **Contrast:**
  - own and other bubbles look distinct but calm in light and dark;
  - name colours on bubbles;
  - the talking ring on selected rows;
  - `danger` text in the Settings identity page, in a few bundled themes (e.g. gruvbox, tokyonight,
    flexoki) besides the defaults.
- **Dialogs:**
  - the identity delete confirmation;
  - the favorite form's field errors (the dialog must stay open on an invalid Save);
  - the eye button in both password fields.
