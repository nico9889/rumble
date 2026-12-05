# STEP 7 — Talking UI

A minimal always-on-top window: only the current channel + the "who is talking" state of the users inside it
(PLAN.md). Opened by a direct request from the user (not by `/grill-me`, but with several
clarifying questions asked along the way — see below): the Talking UI must be disableable
on request as in the original, through a menu with the same shortcuts as Mumble, and the setting
must be persisted.

## What was done

**Window content — clarified with the user before writing code**, because PLAN.md does not
specify which of the two possible lists (the original distinguishes "users in the channel" from "users who
are actually talking right now"): a user appears in the Talking UI **only while
transmitting voice** (`User::talking`, STEP 6b), disappearing when they stop — the same
"decluttering" behavior as the original (`TalkingUI::on_talkingStateChanged`,
`mumble/src/mumble/TalkingUI.cpp`), deliberately without the
`Settings::bTalkingUI_LocalUserStaysVisible` option (a second persisted setting that the user did not
ask for here). `ui::talking_ui::talking_users_in_channel` is the tested pure function (filters by
channel + `talking`, sorts by name); the rest of the rendering reuses the same building blocks as
`ui::roster` (`Avatar`, mute/deafen icons) — both modules now share
`ui::decode_avatar`/`ui::user_status_icon_path`, previously private to `ui::roster` (a small dedup done
along with the STEP, not a separate `/simplify` pass).

**Persistence — a first in `rumble`**: new `state::settings::SettingsStore` (TOML,
`directories::ProjectDirs` with the same identifier `("info.mumble", "rumble", "rumble")` already
used by `identity::IdentityStore`, but under `config_dir()` instead of `data_dir()`), a single field
(`show_talking_ui`) — PLAN.md's STEP 9 is expected to grow this into a real settings
surface, this STEP stays minimal as far as needed here. `serde`/`toml` promoted from transitive
dependencies to direct ones (`toml 0.8.23` already arrives via `rust-i18n-support`, used internally by
`gpui-component`) — zero new crates in the build graph, same precedent as `rtrb` in STEP 6b.

**Application menu — new in `rumble`, it did not exist before**: `ui::app_menu`, a single menu
("Settings") with a single item ("Talking UI", checkable). It deliberately does not replicate the rest of the
original "Settings" menu (audio/certificate wizard, minimal interface, channel filter, text-to-speech) — they belong to STEPs that do not exist yet (8/9/post-v1), adding
disabled items now would be half-baked speculative UI, against the project's conventions.
`gpui::App::set_menus` **renders nothing on Linux** (verified in
`gpui_linux::linux::platform::LinuxPlatform::set_menus`: it only stores the data, no
integration with a global GNOME menu) — `gpui_component::menu::AppMenuBar` is the library's in-window
fallback for this exact case ("for Windows and Linux", the source's own comment),
rendered as a child of the main window's `TitleBar`. **Shortcuts**: the original's
`qaTalkingUIToggle` item carries no local shortcut (`MainWindow.ui`), only a
*global shortcut* slot (`gsToggleTalkingUI`) with no default key combination — "copy the same
shortcuts as Mumble" therefore translates to: no shortcut on this item, exactly as upstream.

**Window — `WindowKind`, two rounds, both driven by live verification, not by a
theoretical choice that got it right the first time.** First choice: `WindowKind::PopUp`, after reading the source of
all four backends — real always-on-top on macOS (`NSPopUpWindowLevel`) and Windows
(`WS_EX_TOPMOST`), verified from source only (no Mac/Windows in this environment); on X11
it becomes `override_redirect` + "notification" type. **On Wayland it did nothing special** —
confirmed by reading `WaylandSurfaceState::new`: `PopUp` fell into the "all other `WindowKind`s
produce an ordinary xdg surface" branch, no parent, no stacking hint — and live the window
did not stay on top **even of the main window**. The user rightly rejected "it's a
known Wayland limitation" as the final answer as long as a more targeted alternative was on the table:
**switched to `WindowKind::Floating`**, which on the same Wayland backend (`WaylandClient::open_window`:
"Popups name their parent explicitly. Other kinds are parented to the focused window") calls
`xdg_toplevel::set_parent` towards the window that has keyboard focus at the time of opening —
`set_parent` is a *core* `xdg_shell` request, not a wlr extension, so Mutter really honors it.
Result confirmed live: the Talking UI now stays on top of `rumble`'s main window when re-enabled from the menu
(the main window always has focus at that moment).
**Accepted cost**: the `gpui_windows` source shows that `Floating` does not carry `WS_EX_TOPMOST` on
Windows (`PopUp` had it) — verified from source only, never tested live anyway. **Declared
residual limit**: the automatic restore at startup (`restore_startup_visibility`, called
right after opening the main window) can in theory race against the asynchronous Wayland
keyboard-focus event of the just-created main window — not solvable with a
"wait a bit" (the same principle already set in STEP 5.8), `gpui` does not expose a public hook for
observing window activation; left as a note, the interactive path (toggle from the menu)
is not affected.

**Investigated all the way, then closed as a permanent platform limit, not a bug to
chase**: even with `Floating`, the Talking UI does not stay on top of windows of *other*
applications on this desktop (only above `rumble`'s own main window) —
behavior different from the original Qt client, as reported by the user. Verified with `wayland-info`
against the real Mutter session (not just from source/assumption): `zwlr_layer_shell_v1` (the only
Wayland extension that would actually give above-everything stacking) **is not among the protocols advertised by the
compositor**. `xdg_shell` by itself has no "stay above everything" request; even switching to the
X11 backend would not help, since `gpui`'s `_NET_WM_STATE` atom table
(`gpui_linux::linux::x11::window`) does not include `_NET_WM_STATE_ABOVE`. **The user verified in
person that the original Qt client has the exact same limit on this same Wayland session** —
independent confirmation that it is not a `rumble` shortfall. Recorded as an accepted platform limit
once and for all (see the dedicated comment in `ui::talking_ui`), not reopened every time it
resurfaces.

## Four real fixes, all found by the user verifying live (not hypothesized)

(the fourth, the `PopUp` → `Floating` change, is described above together with the rest of the
"Window" section — listed here only to complete the count.)

**1. No decoration/drag/close on the Talking UI.** First version: `window_decorations`
left at the default, no close button, on the assumption that it was "just a read-only panel, closed
from the menu". Reported by the user as the exact same mistake already made (and
fixed) in STEP 5.8 for `ui::image_viewer`. Fixed with the same pattern already established:
`window_decorations: Client`, `window_border()` for resizing, a draggable top strip
(`Window::start_window_move()` on mouse-down) as a flex sibling of the close button — never
geometrically overlapping, so as not to repeat the "whole draggable background eats the
click on the buttons" regression already hit in STEP 5.8. Closing via the X and disabling from the menu now converge on the
same persisted state (`ui::app_menu`'s `on_close`, shared between the two paths).

**2. Label order in the main window's title bar.** Explicit request from the user
during verification: "Rumble" as the first label, then the "Settings" menu, then the rest. `TitleBar`
from `gpui-component` wraps its children in a `justify_between` row — two separate children
(label and menu) would have ended up at the two opposite ends; fixed by grouping them into a single child
(`h_flex` with gap) so they stay adjacent at the start of the row.

**3. Closing the main window did not terminate the app.** A real bug, pre-existing to this STEP but
never noticed before: `gpui`'s default `QuitMode` (`LastWindowClosed` on Linux/Windows) terminates
the app only when **every** window is closed, not when specifically the main one is closed —
and neither the Talking UI nor `ui::image_viewer` were ever "children" (parent) of the main window
(no `WM_TRANSIENT_FOR`/`set_parent`, wired by `gpui` only for `WindowKind::Floating`/`Dialog`,
not `PopUp`/`Normal`). Reported by the user for the Talking UI; verified that `ui::image_viewer` has
exactly the same latent gap (just less likely to be noticed, a viewer is usually
closed well before the main window). Fixed once, in `main.rs`, not window by
window: `cx.on_window_closed` compares the id of the just-closed window with that of the main
window and calls `cx.quit()` if they match — automatically covering every present and future
secondary window.

## Test coverage

8 new tests (231 → 239), clippy clean (apart from the one pre-existing warning on
`chat::model::Inline::CodeBlock`, not touched):
- `state::settings`: hidden default, missing/corrupt file falls back to the default, a set value
  survives a `SettingsStore` reopened on the same path, missing parent directories are
  created on save.
- `ui::talking_ui::talking_users_in_channel`: only users in the right channel AND who are talking,
  sorting by name, empty/unknown channel produces an empty list.

No pure logic to test for `ui::app_menu` (action/menu wiring, only verifiable live)
nor for the `TitleBar`/`on_window_closed` fix (pure `gpui` runtime behavior).

## Verified live (not just from source)

Build/test/clippy in the devcontainer; app launched live against the host's real Wayland session
(no working screenshot tool from inside the container against Mutter — both `grim`
and `gnome-screenshot` fail due to protocol/D-Bus limits, not relevant beyond this note)
— every visual check was done directly by the user, not from screenshots captured by this
session. Confirmed live: menu visible and working, toggle opens/closes the Talking UI, the
window is draggable and closable with the X, closing the main window terminates everything, the
persistence survives a real restart of the process (`show_talking_ui = true` written to disk,
re-read on the next launch, window automatically reopened with the menu item already checked), and
the Talking UI stays on top of `rumble`'s main window after the switch to `Floating`. The only
behavior **not** achieved, for either client (confirmed by the user on the original as
well), is staying on top of the windows of *other* applications — a platform limit
verified empirically (not just from source) and accepted once and for all, see above.

## Open notes for future STEPs

- **Open problem, permanent, not `rumble`'s**: the Talking UI does not stay on top of windows of
  other applications on Wayland/Mutter (only above `rumble`'s main window) — shared
  with the original, verified empirically not solvable from application code on this
  compositor (no Wayland protocol available). To be reconsidered only if Mutter
  one day implements `wlr-layer-shell` or an equivalent standardized protocol — nothing `rumble`
  can force on its own.
- **Window position not persisted** (only visibility) — the original saves
  `qpTalkingUI_Position` on app close; `rumble` does not yet have a dedicated "on app close" hook
  and the user did not ask for it for this STEP.
- **No automatic resizing to content** — fixed size with scroll, so as not to
  reopen the class of Wayland timing bugs (asynchronous `configure`) already hit and solved in STEP 5.8
  for another dynamic-sizing feature.
- **`Settings::bTalkingUI_LocalUserStaysVisible`** (local user always visible even when silent)
  not implemented — deliberately, see above.
- The rest of the original "Settings" menu (audio/certificate wizard, minimal interface,
  channel filter, text-to-speech) remains to be added when the respective STEPs (8/9/post-v1)
  land — `ui::app_menu::build_menus` is already structured to grow without rework.
