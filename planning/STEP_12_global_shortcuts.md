# STEP 12: shortcuts that work in other programs

Planned in `WP-R19-global-shortcuts.md`, which says what the user sees. Built and tried here on 2026-12-23 against a small program that plays
the desktop, in and outside of the Flatpak; not yet tried on a real GNOME or KDE.

## Where things are

- `desktop/linux/shortcuts.rs`: the session with the portal. It takes orders and gives reports (`desktop.rs`: `ShortcutOrder`,
  `ShortcutReport`), so another system can put its own way behind the same two types. `desktop/other.rs` has none yet.
- `global_shortcuts.rs`: what stands between the two sides. It offers what the settings say, remembers the desktop's keys, and passes the
  presses on.
- `state/global_shortcuts.rs`: the names of the actions for the desktop, the keys as wishes, and which presses count.
- `ui/main_window.rs`: each held action knows who holds it, a key in the window or the desktop. Losing the keyboard, a dialog or the
  background end only the first kind.

## Changed from the plan

- **`zbus` instead of `ashpd` (decision D-4).** `ashpd` 0.13.13, the version that gpui brings, demands a text for the key of every action, and
  GNOME leaves it out for an action without a key. The whole answer is then an error; tried with a small program on 2026-12-23. As only
  push to talk has a key at first, that would have been the usual case. It is the second option of D-4, and adds no dependency.
- An action that the user refuses later, such as a new whisper key, is remembered as declined and not offered again. Otherwise the
  desktop would ask at each start. Turning the switch off and on offers everything again.

## Found on the way

- All signals of the portal come through one stream. With one stream for each kind the end of a press could overtake its beginning.
- A session takes its list only once, so a new whisper key needs a new session. The desktop asks only about what it does not know.
- GNOME reports a held key again and again. Only the first report counts. For an action that is not held, a report more than a second after
  the last one is a new press, because the end of the one before may have been lost.
- Keys that type when pressed alone are not wished for: they would type nowhere any more.
- The keys for users and channels have an id in the settings. Another target gets another id, because GNOME keeps the first text.

## Limits

- GNOME (from its sources): with Ctrl+F8, letting go of Ctrl first seems to lose the end of the press, and rumble would go on talking until the
  key is pressed again. The settings advise a key without Ctrl, Alt or Shift for push to talk.
- GNOME's text for a key is a sentence in the language of the desktop ("Press F8"), and rumble shows it as it is.
- GNOME before 48, and desktops with only the GTK or wlroots portal, have no such shortcuts. The switch is disabled there.
- While rumble is in the background, nothing shows the new volume, or that a server does not have the channel of a key.
- Windows: see `STEP_10.3_windows.md`. macOS and X11 without the portal: not yet (decision D-5).
