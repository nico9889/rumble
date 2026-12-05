# STEP 9 — Settings & config persistence

Status: **done** (implementation + automated tests + clean build/clippy in the devcontainer; real
interactive live verification — an actual click-through of the shortcut conflict dialog, the theme picker, the
quit confirmation dialog — still to be done by the user, see "Live verification" at the bottom).

Planned in a dedicated `/grill-me` session after the close of STEP 8.3, a single STEP. It covers
four areas: local shortcuts framework, UI preferences, corrupt-config robustness,
per-OS config format/path. **Deviation from the original plan**: the grilling session had
agreed on a separate commit per area instead of numbered sub-STEPs like 7.1-7.7 — in practice
`state::settings`/`ui::settings` are touched by several areas at once (the new shortcuts fields,
theme/geometry/quit-confirmation, and the corrupt-backup coexist in the same file), and a split by hunk
done after the fact on the whole diff would have risked incoherent intermediate commits for minimal real benefit
(nobody will ever bisect between "shortcuts" and "corrupt backup" inside the same STEP) — it ended up
as a single, well-organized commit, the same pragmatic treatment already used for STEP 8.3.

## A. Local shortcuts framework, general and unified

Entirely replaces the single PTT binding of STEP 7.2. New `state::shortcuts::ShortcutAction`
(fixed-variant enum: `PushToTalk`, `MuteSelf`, `DeafenSelf`, `ToggleTalkingUi`, `ServerDisconnect`,
`OpenSettings`, `CycleTransmitMode`), each with a `TriggerKind` (`Hold` or `Press`) decided by the code,
not configurable by the user — only `PushToTalk` is `Hold`. `Settings::shortcuts:
BTreeMap<ShortcutAction, KeyCombo>` replaces `Settings::ptt_key`; **no migration** from the old
field (explicit decision by the user: the project is not yet released) — only `PushToTalk → f8`
remains preset, the other actions start unbound, the same "no default" behavior
as the original for `MuteSelf`/`DeafenSelf` (verified: `MainWindow.cpp:240-247` constructs them with a
trailing `0`).

`main.rs`'s `RumbleWindow::fire_shortcut`/`release_shortcut` replace the old PTT-only logic in
`on_key_down`/`on_key_up`: each binding is read fresh from `SettingsStore` on every event (as before),
a single iteration over the map dispatches to the action that matches. `ToggleTalkingUi`/`ServerDisconnect`/
`OpenSettings` reuse the `gpui` actions already existing in `ui::app_menu` via `Window::dispatch_action`
instead of duplicating the logic of their `cx.on_action` — confirmed by reading `dispatch_action_on_node_inner`
(`gpui` pinned `1764c2f`) that it first checks the global listeners registered with `cx.on_action`, so
this reaches exactly the same code as a click on the menu.

**Total suppression while typing**: no shortcut (PTT included) fires while the chat
compose box has keyboard focus — no exception for modifiers. A decision made after
verifying that `InputState::on_key_down` (`gpui-component`, pinned checkout `bc174a7`) never calls
`stop_propagation`, so every key typed in chat would still reach `RumbleWindow`'s listener;
and after verifying that a validation "does this key produce text?" at capture time is not provably
complete for every layout/IME (in particular IME composition for CJK,
where a single romaji keystroke does not necessarily correspond to an inserted character) by reading only
the source. Implemented as a *focus check*, not per-key: `ChatView::compose_is_focused`. The **release**
(key-up) is instead not suppressed — it never triggers a new side effect (only `PushToTalk` does
anything there, and it only stops audio already in progress), suppressing it would risk leaving PTT stuck
active if focus moves to the compose box mid-press.

"Shortcuts" page: one `KeystrokeCapture` row per action (the widget was already designed for this reuse,
per a doc comment left in STEP 7.2). Capturing a combination already assigned to another action opens
a confirmation `AlertDialog` ("already used by X — reassign?"); on confirming, the old binding is
removed (a single owner per combination, never multiple dispatch on the same combo); on cancelling, the
row goes back to showing the previous value. `KeystrokeCapture::on_change` was extended to also receive
`&mut Window` (needed to open the dialog) and gained `set_value` (lets an
external caller correct the displayed value without a real capture — used both for the cancellation and
to update the "losing" row after a confirmed reassignment).

**Tests**: `state::shortcuts` (trigger kind per action, TOML round-trip as a map key, distinct
labels), `state::settings` (PTT-only default, binding/unbinding persist), a `#[gpui::test]` test
in `main.rs` (`typing_in_the_compose_box_does_not_trigger_a_bound_shortcut`) that binds `MuteSelf` to the
letter "h", types "hello" into the real box and verifies both that the message comes out intact and that
self-mute does not fire — a direct regression on the most-discussed design decision of this STEP.

## B. UI preferences

New "Appearance" page in `ui::settings`: theme picker (dropdown "Follow system" + every theme
registered in `ThemeRegistry`, the 22 built-ins loaded since STEP 5.9) and "Confirm before quitting while
connected" (switch, default `true`). `ui::settings::apply_theme_preference` sets *both* `Theme::
light_theme` and `dark_theme` to the same chosen `ThemeConfig` when the user pins a specific theme
— this makes the subsequent automatic light/dark switch of the operating system (the
`sync_system_appearance` observer from STEP 5.1, unchanged) keep reapplying the same pinned theme instead of
silently going back to the registry defaults.

Remembers the main window's size/position: `state::WindowGeometry` (plain `f32` fields, not
`gpui::Bounds` directly), captured only once in `Window::on_window_should_close` (not on every
resize/move) and used to compute the initial bounds at the next startup. Deliberately does not also remember
the maximized/fullscreen state (`WindowBounds::Maximized`/`Fullscreen` carry the *restore*
dimensions anyway, not the live ones — the same lesson as STEP 5.8 — so this is already the correct choice,
not just the simplest).

Quit confirmation while connected: `gpui` 0.2.2's `on_window_should_close` is synchronous (`Fn(&mut Window,
&mut App) -> bool`, no room for an asynchronous dialog inside it) — the pattern used is
cancel-and-reopen-via-dialog: the callback returns `false` to stop the close attempt, opens a
confirmation `AlertDialog` as a side effect, and its `on_ok` calls `Window::remove_window()`
directly (a real, unconditional close, not another round of `on_should_close`) only after
confirmation. Simplified from the original's 5-state "Quit behavior" — the other states depend on the
tray icon, not present in `rumble` (see `MISSING_FEATURES.md`).

**Always on top removed from the scope**, decided live with the user during implementation: `gpui` 0.2.2
offers no live-togglable primitive for the main window (`WindowKind::PopUp`/`Floating` are
set only at window creation, and `Floating` is in any case relative to a *parent* window,
which the main window does not have) — and on Wayland the `xdg-shell` protocol does not expose the
concept for a normal top-level window at all, not just a `gpui` gap. Logged in `MISSING_FEATURES.md`
instead of shipping a toggle that would do nothing.

**Explicitly non-goals** (not in `MISSING_FEATURES.md` — architectural choices already made, not gaps to
recover): the original's Hybrid/Custom/Stacked/Classic layout modes (replaced by `gpui`'s fixed
resizable panels, from STEP 4); the "Developer" menu (replaced by `RUST_LOG`/
`tracing`); the channel hierarchy separator string and "show context menu in the menu bar"
(cosmetic Qt-specific details).

**Tests**: `state::window_geometry` (`gpui::Bounds` and TOML round-trip), `state::settings` (defaults and
persistence of the three new fields).

## C. Corrupt-config robustness

`SettingsStore::open`/`at`: if `settings.toml` exists but fails to parse (invalid TOML syntax, or a
shape that `Settings` no longer accepts), the file is renamed to `settings.toml.bck` (overwriting a previous
backup — no history accumulates, explicit decision by the user) before starting over from
`Settings::default()`. A file that is simply absent (a true first launch) generates no backup. **No
selective recovery of "fundamental" fields** (e.g. `active_identity_path`, `favorites`) in this STEP —
explicitly deferred at the user's request, not a parity gap with the original.

**Tests**: `state::settings` (`a_corrupt_file_is_renamed_to_a_bck_backup`,
`a_second_corruption_overwrites_the_previous_backup`, `no_backup_is_created_for_a_missing_file`).

## D. Per-OS config format/path

No open design question: `directories::ProjectDirs` + TOML remain the choice, cross-platform by
construction (already used by `Settings`/`IdentityStore`/`FavoritesStore`). Verified only on Linux in this
session (devcontainer) — remains to be verified live on Windows/macOS when available, it does not block the
closing of the STEP.

## MISSING_FEATURES.md

New entries: six features with no underlying functionality in `rumble` (global output volume,
in-app search, whisper/shout, listen-to-channel, sending preset messages, system tray/minimize-to-tray),
Talking UI appearance customization, and always-on-top (infeasible with the current `gpui`).

## Real bug found by the user at first live launch: only 2 themes instead of 22

The user's screenshot: the Appearance page's dropdown showed only "Follow system"/"Default
Light"/"Default Dark", not the 22 expected themes. **Real cause** (not a defect of the STEP 9 UI itself,
but a pre-existing bug from STEP 5.9 that never surfaced until something listed the themes): `main.rs` loaded the themes
with `gpui_component::ThemeRegistry::watch_dir`, which reads from a **filesystem path resolved at runtime**
starting from `env!("CARGO_MANIFEST_DIR")` — a **compile-time** constant embedded in the binary. The
binary had been compiled inside the devcontainer (workspace mounted on `/workspace`), but run
on the real host, where `/workspace` does not exist at all — confirmed with `strings target/debug/rumble |
grep assets/themes`, which literally shows `/workspace/rumble/crates/rumble` embedded in the
binary. `ThemeRegistry` therefore silently fell back to only the 2 default themes, with no errors
visible to the user. Every other asset in this project (icons, sounds, `ui::assets::Assets`) already uses
`include_bytes!`/`include_str!` — a path *relative to the source file*, embedded at compile time,
correct regardless of where the binary is later run — themes were the only exception to this
convention. **Fix**: the 22 theme JSONs are now embedded with `include_str!`
(`ui::assets::BUILTIN_THEME_JSONS`) and loaded with `ThemeRegistry::load_themes_from_str`, no more
`watch_dir`/runtime path. New regression test
(`tests::every_builtin_theme_json_loads_successfully`) that really loads all 22 embedded JSONs
and verifies that the registry grows beyond the 2 defaults — it would have caught this bug in CI had it
existed earlier.

## Follow-up requested by the user: custom themes folder

After the fix of the 22-themes bug, the user asked to be able to add their own themes. Added a
`themes/` subfolder next to `settings.toml` (same `directories::ProjectDirs`), where the user can
drop `.json` files in the same `ThemeSet` format as the bundled themes. Loaded at startup and again
every time the Settings window is opened (`SettingsWindow::new`) — no need to restart the app after
adding a file, just reopen Settings. No file watcher (unlike STEP 5.9's removed
`watch_dir`): a scan on open is simple, cheap, and does not depend on a path
resolved the wrong way — exactly the bug just fixed for the bundled themes.

An "Open themes folder" button on the Appearance page opens the folder in the default file manager
via `gpui::App::reveal_path` (the XDG desktop portal on Linux, Finder on macOS, Explorer on
Windows — a real API, verified by reading `crates/gpui_linux/src/linux/platform.rs` in the pinned checkout,
not assumed).

The theme dropdown was rebuilt by hand (no longer `SettingField::dropdown`, which accepts only a flat
`Vec<(value, label)>` list without section support) replicating `gpui_component`'s internal widget
(`Button` + `dropdown_menu_with_anchor`) in order to insert the "Bundled themes"/
"User themes" labels (`gpui_component::menu::PopupMenu::label`/`separator`, real ones, not fake clickable items).
The bundled/user distinction is not inferred at runtime (it would require a new `serde_json` dependency
to re-parse `BUILTIN_THEME_JSONS`) but from a snapshot of the names already in the registry
right after loading the bundled themes and before loading the user themes (`snapshot_bundled_theme_names`,
a new `Global` internal to `ui::settings`) — the order of these two calls in `main.rs` is therefore
significant, not merely incidental.

**Tests**: `load_themes_from_dir_loads_valid_json_and_skips_invalid_or_non_json` (reuses a real vendored
theme file instead of inventing JSON by hand, so as not to have to know `ThemeConfig`'s full color
schema) and `load_themes_from_dir_is_a_noop_for_an_empty_directory`.

**Real bug found by the user right after, same session**: the theme dropdown no longer scrolled.
Cause (verified by reading `PopupMenu::render`, `popup_menu.rs:1358-1375` in the pinned checkout, not
assumed): without `.scrollable(true)` the menu applies no `max_h`/`overflow_y_scroll`/scrollbar —
it simply renders at its full natural height, and with "Follow system" + 2 defaults + 22
bundled themes + the section labels (plus any user themes) the list is long enough to end up off
screen with no way to reach the excess items. The hand-rebuilt dropdown did not call
`.scrollable(true)` anywhere (unlike what a generic widget might have done
implicitly). Fix: `menu.scrollable(true)` at the end of the menu construction chain.

## Test coverage and quality

452 tests in total, all green in the devcontainer. `cargo clippy --all-targets` clean (only the
pre-existing unrelated `CodeBlock` warning, present since earlier STEPs). Binary started for 8s in the
devcontainer (`timeout 8 ./target/debug/rumble`, Vulkan software fallback `lvp_icd`): no panic,
graceful "no audio device" degradation expected in this sandboxed environment.

## Live verification (not done in this session)

It was not possible to test interactively in this environment (no working screenshot/click tool
on the user's real compositor, the same limit already encountered in STEP 8). To be verified
live:
- The shortcut conflict dialog (capture → reassignment → cancellation) on the Shortcuts page.
- The suppression of shortcuts while typing in chat (covered by an automated test, but not
  observed on a real display).
- The theme picker on the Appearance page, including the behavior after a light/dark theme
  switch of the operating system with a pinned theme.
- The restoration of window size/position across a restart.
- The quit confirmation dialog while connected to a server.
